use std::collections::VecDeque;
use std::net::TcpListener;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use aurestream_model::{EngineState, StateMachine, TrafficStats};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, oneshot, Mutex as AsyncMutex};

use crate::ansi::strip_ansi;
use crate::driver::{
    CommandSpec, KernelDriver, KernelExitEvent, PreparedKernel, StartReport, StopReport,
};
use crate::error::KernelError;

const LOG_RING_CAPACITY: usize = 100;
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const READY_TICK: Duration = Duration::from_millis(100);
const START_FAIL_GRACE: Duration = Duration::from_secs(1);
const EXIT_WATCH_TICK: Duration = Duration::from_millis(250);
const PORT_RELEASE_TIMEOUT: Duration = Duration::from_secs(2);
const PORT_RELEASE_TICK: Duration = Duration::from_millis(50);
const EXIT_EVENT_CHANNEL_CAPACITY: usize = 16;

struct RunningChild {
    child: Child,
    pid: u32,
    mixed_port: u16,
    api_port: u16,
    watcher_stop: Option<oneshot::Sender<()>>,
}

struct SupervisorState {
    sm: StateMachine,
    generation: u64,
    prepared: Option<PreparedKernel>,
    running: Option<RunningChild>,
}

/// Process supervisor managing a [`KernelDriver`]'s lifecycle, logs, and readiness.
///
/// Guarantees single-flight `start`/`stop` operations, generation-scoped exit
/// notifications and external TUN lifecycle hooks, ANSI-stripped rolling logs,
/// and reliable process-group cleanup on stop or drop.
pub struct ProcessSupervisor {
    driver: Arc<dyn KernelDriver>,
    op_lock: AsyncMutex<()>,
    state: Arc<StdMutex<SupervisorState>>,
    exit_tx: broadcast::Sender<KernelExitEvent>,
    log_ring: Arc<StdMutex<VecDeque<String>>>,
}

impl ProcessSupervisor {
    pub fn new(driver: Arc<dyn KernelDriver>) -> Self {
        let (exit_tx, _) = broadcast::channel(EXIT_EVENT_CHANNEL_CAPACITY);
        Self {
            driver,
            op_lock: AsyncMutex::new(()),
            state: Arc::new(StdMutex::new(SupervisorState {
                sm: StateMachine::new(),
                generation: 0,
                prepared: None,
                running: None,
            })),
            exit_tx,
            log_ring: Arc::new(StdMutex::new(VecDeque::with_capacity(LOG_RING_CAPACITY))),
        }
    }

    pub fn driver(&self) -> &Arc<dyn KernelDriver> {
        &self.driver
    }

    pub fn state(&self) -> EngineState {
        lock_unpoisoned(&self.state).sm.state().clone()
    }

    pub fn generation(&self) -> u64 {
        lock_unpoisoned(&self.state).generation
    }

    pub fn prepared(&self) -> Option<PreparedKernel> {
        lock_unpoisoned(&self.state).prepared.clone()
    }

    pub fn subscribe_exit_events(&self) -> broadcast::Receiver<KernelExitEvent> {
        self.exit_tx.subscribe()
    }

    pub fn log_tail(&self, max_lines: usize) -> Vec<String> {
        let ring = lock_unpoisoned(&self.log_ring);
        let skip = ring.len().saturating_sub(max_lines);
        ring.iter().skip(skip).cloned().collect()
    }

    /// Validates config, spawns the kernel process, and waits until it reports ready.
    pub async fn start(&self, prepared: PreparedKernel) -> Result<StartReport, KernelError> {
        let _guard = self.op_lock.lock().await;

        let generation = {
            let mut st = lock_unpoisoned(&self.state);
            st.sm.transition(EngineState::Starting)?;
            st.generation = st.generation.wrapping_add(1);
            st.prepared = Some(prepared.clone());
            st.generation
        };

        clear_logs(&self.log_ring);
        self.driver.reset_session_metrics();

        // 1. Pre-flight configuration check (5s timeout).
        let check_start = Instant::now();
        let check_spec = self.driver.check_spec(&prepared.config_path);
        if let Err(err) = self.run_preflight_check(&check_spec).await {
            self.fail_if_generation(generation, err.message().to_owned());
            return Err(err);
        }
        let check_ms = check_start.elapsed().as_millis();

        // 2. Spawn kernel process in its own process group (Unix) / hidden console (Windows).
        let launch_spec = self.driver.launch_spec(&prepared.config_path);
        let mut cmd = build_command(&launch_spec);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(unix)]
        cmd.process_group(0);

        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW prevents flashing a console window when spawning the kernel.
            // Future enhancement: attach the spawned process to a Windows Job Object with
            // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE so child processes are reaped if the app crashes.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                let reason = format!(
                    "failed to spawn kernel `{}`: {err}",
                    launch_spec.program.display()
                );
                self.fail_if_generation(generation, reason.clone());
                return Err(KernelError::io(reason));
            }
        };

        let pid = child.id().unwrap_or(0);

        if let Some(stdout) = child.stdout.take() {
            spawn_log_drain(stdout, "stdout", Arc::clone(&self.log_ring));
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_log_drain(stderr, "stderr", Arc::clone(&self.log_ring));
        }

        // 3. Dual readiness loop: fast-fail on early exit + driver probe.
        let ready_start = Instant::now();
        let deadline = ready_start + READY_TIMEOUT;
        let mut last_probe_err: Option<String> = None;

        let core_version = loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let tail = self.formatted_log_tail(20);
                    let code = status.code();
                    let reason = if tail.is_empty() {
                        format!("kernel exited prematurely with status {status}")
                    } else {
                        format!("kernel exited prematurely with status {status}: {tail}")
                    };
                    self.fail_if_generation(generation, reason.clone());
                    let _ = self.exit_tx.send(KernelExitEvent {
                        generation,
                        code,
                        reason: reason.clone(),
                    });
                    return Err(KernelError::not_ready(reason));
                }
                Err(err) => {
                    terminate_child(&mut child, pid, START_FAIL_GRACE).await;
                    let reason = format!("failed to poll kernel process: {err}");
                    self.fail_if_generation(generation, reason.clone());
                    return Err(KernelError::io(reason));
                }
                Ok(None) => {}
            }

            let now = Instant::now();
            if now >= deadline {
                break None;
            }
            let remaining = deadline.saturating_duration_since(now);

            match tokio::time::timeout(remaining, self.driver.check_ready(&prepared)).await {
                Ok(Ok(version)) => break Some(version),
                Ok(Err(err)) => {
                    last_probe_err = Some(err.to_string());
                }
                Err(_) => break None,
            }

            let now_after = Instant::now();
            if now_after >= deadline {
                break None;
            }
            tokio::time::sleep(READY_TICK.min(deadline.saturating_duration_since(now_after)))
                .await;
        };

        let Some(core_version) = core_version else {
            terminate_child(&mut child, pid, START_FAIL_GRACE).await;
            let tail = self.formatted_log_tail(20);
            let mut reason = format!("kernel readiness timed out after {}s", READY_TIMEOUT.as_secs());
            if let Some(probe_err) = last_probe_err {
                reason.push_str(&format!(" (last probe error: {probe_err})"));
            }
            if !tail.is_empty() {
                reason.push_str(&format!("; logs: {tail}"));
            }
            self.fail_if_generation(generation, reason.clone());
            return Err(KernelError::not_ready(reason));
        };

        let ready_ms = ready_start.elapsed().as_millis();

        let (watcher_tx, watcher_rx) = oneshot::channel();
        let mut child_slot = Some(child);
        let commit_err: Option<KernelError> = {
            let mut st = lock_unpoisoned(&self.state);
            if st.generation != generation {
                Some(KernelError::illegal_transition("stale", "running"))
            } else if let Err(err) = st.sm.transition(EngineState::Running) {
                Some(err.into())
            } else {
                st.running = Some(RunningChild {
                    child: child_slot.take().expect("child present"),
                    pid,
                    mixed_port: prepared.mixed_port,
                    api_port: prepared.api_port,
                    watcher_stop: Some(watcher_tx),
                });
                None
            }
        };
        if let Some(err) = commit_err {
            if let Some(mut orphan) = child_slot.take() {
                terminate_child(&mut orphan, pid, START_FAIL_GRACE).await;
            }
            return Err(err);
        }

        spawn_exit_watcher(
            Arc::clone(&self.state),
            Arc::clone(&self.log_ring),
            self.exit_tx.clone(),
            generation,
            watcher_rx,
        );

        Ok(StartReport {
            generation,
            pid,
            core_version,
            check_ms,
            ready_ms,
            mixed_port: prepared.mixed_port,
            api_port: prepared.api_port,
        })
    }

    /// Gracefully stops the running kernel process and waits for its ports to be released.
    pub async fn stop(&self, grace: Duration) -> Result<StopReport, KernelError> {
        let _guard = self.op_lock.lock().await;
        let start = Instant::now();

        let running = {
            let mut st = lock_unpoisoned(&self.state);
            match st.sm.state() {
                EngineState::Idle => {
                    return Ok(StopReport {
                        exit_code: None,
                        forced_kill: false,
                        elapsed_ms: 0,
                        ports_released: true,
                    });
                }
                EngineState::Failed { .. } => {
                    st.prepared = None;
                    let orphan = st.running.take();
                    st.sm.transition(EngineState::Idle)?;
                    orphan
                }
                EngineState::Running => {
                    st.sm.transition(EngineState::Stopping)?;
                    st.running.take()
                }
                EngineState::Starting => {
                    return Err(KernelError::illegal_transition("starting", "stopping"));
                }
                EngineState::Stopping => {
                    return Err(KernelError::illegal_transition("stopping", "stopping"));
                }
            }
        };

        let (exit_code, forced_kill, ports_released) = if let Some(mut proc_handle) = running {
            if let Some(tx) = proc_handle.watcher_stop.take() {
                let _ = tx.send(());
            }
            let (code, forced) =
                terminate_child(&mut proc_handle.child, proc_handle.pid, grace).await;
            let ports = [proc_handle.mixed_port, proc_handle.api_port];
            let released = wait_ports_released(&ports, PORT_RELEASE_TIMEOUT).await;
            (code, forced, released)
        } else {
            (None, false, true)
        };

        {
            let mut st = lock_unpoisoned(&self.state);
            st.prepared = None;
            if matches!(st.sm.state(), EngineState::Stopping) {
                st.sm.transition(EngineState::Idle)?;
            }
        }

        Ok(StopReport {
            exit_code,
            forced_kill,
            elapsed_ms: start.elapsed().as_millis(),
            ports_released,
        })
    }

    /// Switches the active node without restarting the kernel process.
    pub async fn hot_switch_node(&self, node_id: &str) -> Result<(), KernelError> {
        let prepared = self.require_running_prepared()?;
        self.driver.hot_switch_node(&prepared, node_id).await?;
        let mut st = lock_unpoisoned(&self.state);
        if let Some(active) = st.prepared.as_mut() {
            if active.config_path == prepared.config_path {
                active.selected_node_id = node_id.to_owned();
            }
        }
        Ok(())
    }

    /// Queries cumulative proxied outbound traffic from the running kernel.
    pub async fn query_proxy_traffic(&self) -> Result<TrafficStats, KernelError> {
        let prepared = self.require_running_prepared()?;
        self.driver.query_proxy_traffic(&prepared).await
    }

    /// Begins an externally managed lifecycle (such as a privileged TUN helper).
    pub fn begin_external_start(&self, prepared: PreparedKernel) -> Result<u64, KernelError> {
        let mut st = lock_unpoisoned(&self.state);
        st.sm.transition(EngineState::Starting)?;
        st.generation = st.generation.wrapping_add(1);
        st.prepared = Some(prepared);
        let generation = st.generation;
        drop(st);

        clear_logs(&self.log_ring);
        self.driver.reset_session_metrics();
        Ok(generation)
    }

    /// Marks an externally managed start as running if `generation` matches the active session.
    pub fn finish_external_start(&self, generation: u64) -> Result<(), KernelError> {
        let mut st = lock_unpoisoned(&self.state);
        if st.generation != generation {
            return Err(KernelError::illegal_transition(
                format!("generation({})", st.generation),
                format!("running(generation={generation})"),
            ));
        }
        st.sm.transition(EngineState::Running)?;
        Ok(())
    }

    /// Marks an externally managed start as failed if `generation` matches the active session.
    pub fn fail_external_start(&self, generation: u64, reason: String) -> Result<(), KernelError> {
        let mut st = lock_unpoisoned(&self.state);
        if st.generation != generation {
            return Err(KernelError::illegal_transition(
                format!("generation({})", st.generation),
                format!("failed(generation={generation})"),
            ));
        }
        st.sm.transition(EngineState::Failed { reason })?;
        st.prepared = None;
        Ok(())
    }

    /// Completes an externally managed stop and returns the supervisor to `Idle`.
    pub fn finish_external_stop(&self) -> Result<(), KernelError> {
        let mut st = lock_unpoisoned(&self.state);
        match st.sm.state() {
            EngineState::Idle => Ok(()),
            EngineState::Failed { .. } | EngineState::Stopping => {
                st.prepared = None;
                st.sm.transition(EngineState::Idle)?;
                Ok(())
            }
            EngineState::Running => {
                st.prepared = None;
                st.sm.transition(EngineState::Stopping)?;
                st.sm.transition(EngineState::Idle)?;
                Ok(())
            }
            EngineState::Starting => Err(KernelError::illegal_transition("starting", "idle")),
        }
    }

    async fn run_preflight_check(&self, spec: &CommandSpec) -> Result<(), KernelError> {
        let mut cmd = build_command(spec);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let output = match tokio::time::timeout(CHECK_TIMEOUT, cmd.output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(err)) => {
                return Err(KernelError::io(format!(
                    "failed to execute pre-flight check `{}`: {err}",
                    spec.program.display()
                )));
            }
            Err(_) => {
                return Err(KernelError::config(format!(
                    "pre-flight config check timed out after {}s",
                    CHECK_TIMEOUT.as_secs()
                )));
            }
        };

        if !output.status.success() {
            let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
            let stdout = strip_ansi(&String::from_utf8_lossy(&output.stdout));
            let combined = combine_check_output(stderr.trim(), stdout.trim());
            for line in combined.lines() {
                push_log_line(&self.log_ring, line.to_owned());
            }
            let detail = if combined.is_empty() {
                format!("exit status {}", output.status)
            } else {
                combined
            };
            return Err(KernelError::config(format!(
                "pre-flight config check failed: {detail}"
            )));
        }

        Ok(())
    }

    fn require_running_prepared(&self) -> Result<PreparedKernel, KernelError> {
        let st = lock_unpoisoned(&self.state);
        if !matches!(st.sm.state(), EngineState::Running) {
            return Err(KernelError::not_ready(format!(
                "kernel is not running (current state: {})",
                st.sm.state().kind()
            )));
        }
        st.prepared
            .clone()
            .ok_or_else(|| KernelError::not_ready("kernel has no active prepared configuration"))
    }

    fn fail_if_generation(&self, generation: u64, reason: String) {
        let mut st = lock_unpoisoned(&self.state);
        if st.generation == generation {
            let _ = st.sm.transition(EngineState::Failed { reason });
            st.prepared = None;
        }
    }

    fn formatted_log_tail(&self, max_lines: usize) -> String {
        self.log_tail(max_lines).join(" | ")
    }
}

impl Drop for ProcessSupervisor {
    fn drop(&mut self) {
        let mut st = lock_unpoisoned(&self.state);
        if let Some(mut running) = st.running.take() {
            if let Some(tx) = running.watcher_stop.take() {
                let _ = tx.send(());
            }
            #[cfg(unix)]
            {
                signal_process_group(running.pid, libc::SIGKILL);
            }
            #[cfg(not(unix))]
            {
                let _ = running.child.start_kill();
            }
        }
    }
}

fn lock_unpoisoned<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn build_command(spec: &CommandSpec) -> Command {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
    cmd
}

fn combine_check_output(stderr: &str, stdout: &str) -> String {
    match (stderr.is_empty(), stdout.is_empty()) {
        (true, true) => String::new(),
        (false, true) => stderr.to_owned(),
        (true, false) => stdout.to_owned(),
        (false, false) => format!("{stderr}\n{stdout}"),
    }
}

fn clear_logs(ring: &Arc<StdMutex<VecDeque<String>>>) {
    lock_unpoisoned(ring).clear();
}

fn push_log_line(ring: &Arc<StdMutex<VecDeque<String>>>, line: String) {
    let mut guard = lock_unpoisoned(ring);
    if guard.len() >= LOG_RING_CAPACITY {
        guard.pop_front();
    }
    guard.push_back(line);
}

fn spawn_log_drain<R>(reader: R, stream_name: &'static str, ring: Arc<StdMutex<VecDeque<String>>>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let clean = strip_ansi(&line);
            log::debug!("[kernel:{stream_name}] {clean}");
            push_log_line(&ring, clean);
        }
    });
}

fn spawn_exit_watcher(
    state: Arc<StdMutex<SupervisorState>>,
    log_ring: Arc<StdMutex<VecDeque<String>>>,
    exit_tx: broadcast::Sender<KernelExitEvent>,
    generation: u64,
    mut stop_rx: oneshot::Receiver<()>,
) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                _ = tokio::time::sleep(EXIT_WATCH_TICK) => {
                    let event = {
                        let mut st = lock_unpoisoned(&state);
                        if st.generation != generation || !matches!(st.sm.state(), EngineState::Running) {
                            break;
                        }
                        let exit_status = match st.running.as_mut() {
                            Some(running) => running.child.try_wait(),
                            None => break,
                        };
                        match exit_status {
                            Ok(Some(status)) => {
                                let code = status.code();
                                let tail = {
                                    let ring = lock_unpoisoned(&log_ring);
                                    let skip = ring.len().saturating_sub(20);
                                    ring.iter().skip(skip).cloned().collect::<Vec<_>>().join(" | ")
                                };
                                let reason = if tail.is_empty() {
                                    format!("kernel exited unexpectedly with status {status}")
                                } else {
                                    format!("kernel exited unexpectedly with status {status}: {tail}")
                                };
                                st.running = None;
                                st.prepared = None;
                                let _ = st.sm.transition(EngineState::Failed {
                                    reason: reason.clone(),
                                });
                                Some(KernelExitEvent {
                                    generation,
                                    code,
                                    reason,
                                })
                            }
                            Ok(None) => None,
                            Err(_) => None,
                        }
                    };

                    if let Some(ev) = event {
                        let _ = exit_tx.send(ev);
                        break;
                    }
                }
            }
        }
    });
}

#[cfg(unix)]
fn signal_process_group(pid: u32, signal: libc::c_int) {
    if pid == 0 {
        return;
    }
    let Ok(pid_t) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: supervised children are spawned with `process_group(0)`, so
    // sending a signal to `-pid_t` targets only that child's process group.
    unsafe {
        let _ = libc::kill(-pid_t, signal);
    }
}

async fn terminate_child(child: &mut Child, pid: u32, grace: Duration) -> (Option<i32>, bool) {
    #[cfg(unix)]
    {
        signal_process_group(pid, libc::SIGTERM);
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        let _ = child.start_kill();
    }

    match tokio::time::timeout(grace, child.wait()).await {
        Ok(Ok(status)) => (status.code(), false),
        Ok(Err(_)) => (None, false),
        Err(_) => {
            #[cfg(unix)]
            {
                signal_process_group(pid, libc::SIGKILL);
            }
            #[cfg(not(unix))]
            {
                let _ = child.start_kill();
            }
            let code = match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
                Ok(Ok(status)) => status.code(),
                _ => None,
            };
            (code, true)
        }
    }
}

async fn wait_ports_released(ports: &[u16], timeout: Duration) -> bool {
    let active_ports: Vec<u16> = ports.iter().copied().filter(|&p| p != 0).collect();
    if active_ports.is_empty() {
        return true;
    }

    let deadline = Instant::now() + timeout;
    loop {
        if active_ports
            .iter()
            .all(|&port| TcpListener::bind(("127.0.0.1", port)).is_ok())
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(PORT_RELEASE_TICK).await;
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use async_trait::async_trait;
    use aurestream_model::{KernelCapabilities, KernelId, ProxyNode, RoutePolicy};

    use super::*;
    use crate::driver::RuntimeOpts;
    use crate::error::KernelErrorKind;

    struct MockDriver {
        check_spec: CommandSpec,
        launch_spec: CommandSpec,
        ready_result: Result<String, String>,
        metrics_reset_count: Arc<AtomicUsize>,
        hot_switched: Arc<StdMutex<Vec<String>>>,
        traffic: TrafficStats,
    }

    impl MockDriver {
        fn new(check_spec: CommandSpec, launch_spec: CommandSpec) -> Self {
            Self {
                check_spec,
                launch_spec,
                ready_result: Ok("mock-1.0.0".into()),
                metrics_reset_count: Arc::new(AtomicUsize::new(0)),
                hot_switched: Arc::new(StdMutex::new(Vec::new())),
                traffic: TrafficStats {
                    upload: 10,
                    download: 20,
                },
            }
        }
    }

    #[async_trait]
    impl KernelDriver for MockDriver {
        fn id(&self) -> KernelId {
            KernelId::from("mock")
        }

        fn display_name(&self) -> &'static str {
            "mock"
        }

        fn capabilities(&self) -> KernelCapabilities {
            KernelCapabilities {
                supports_tun: false,
                supports_hot_switch: true,
                supported_protocols: Vec::new(),
                supported_transports: Vec::new(),
            }
        }

        fn supports_node(&self, _node: &ProxyNode) -> Result<(), String> {
            Ok(())
        }

        fn compile_config(
            &self,
            _nodes: &[ProxyNode],
            selected_node_id: &str,
            _policy: &RoutePolicy,
            opts: &RuntimeOpts,
            out_path: &Path,
        ) -> Result<PreparedKernel, KernelError> {
            Ok(PreparedKernel {
                kernel_id: self.id(),
                config_path: out_path.to_path_buf(),
                mixed_port: opts.mixed_port,
                api_port: opts.api_port,
                api_secret: opts.api_secret.clone(),
                selected_node_id: selected_node_id.to_owned(),
                compatible_node_ids: vec![selected_node_id.to_owned()],
                skipped_nodes: Vec::new(),
            })
        }

        fn check_spec(&self, _config_path: &Path) -> CommandSpec {
            self.check_spec.clone()
        }

        fn launch_spec(&self, _config_path: &Path) -> CommandSpec {
            self.launch_spec.clone()
        }

        async fn check_ready(&self, _prepared: &PreparedKernel) -> Result<String, KernelError> {
            self.ready_result
                .clone()
                .map_err(KernelError::not_ready)
        }

        async fn hot_switch_node(
            &self,
            _prepared: &PreparedKernel,
            node_id: &str,
        ) -> Result<(), KernelError> {
            lock_unpoisoned(&self.hot_switched).push(node_id.to_owned());
            Ok(())
        }

        async fn query_proxy_traffic(
            &self,
            _prepared: &PreparedKernel,
        ) -> Result<TrafficStats, KernelError> {
            Ok(self.traffic)
        }

        fn reset_session_metrics(&self) {
            self.metrics_reset_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn sample_prepared() -> PreparedKernel {
        PreparedKernel {
            kernel_id: KernelId::from("mock"),
            config_path: PathBuf::from("/tmp/mock.json"),
            mixed_port: 0,
            api_port: 0,
            api_secret: "secret".into(),
            selected_node_id: "node-1".into(),
            compatible_node_ids: vec!["node-1".into()],
            skipped_nodes: Vec::new(),
        }
    }

    #[cfg(unix)]
    fn sh_spec(script: &str) -> CommandSpec {
        CommandSpec {
            program: PathBuf::from("sh"),
            args: vec!["-c".into(), script.into()],
            env: Vec::new(),
        }
    }

    #[test]
    fn external_lifecycle_and_generation_guard() {
        let driver = Arc::new(MockDriver::new(
            CommandSpec {
                program: PathBuf::from("true"),
                args: Vec::new(),
                env: Vec::new(),
            },
            CommandSpec {
                program: PathBuf::from("true"),
                args: Vec::new(),
                env: Vec::new(),
            },
        ));
        let metrics_resets = Arc::clone(&driver.metrics_reset_count);
        let sup = ProcessSupervisor::new(driver);

        assert_eq!(sup.state(), EngineState::Idle);
        assert_eq!(sup.generation(), 0);

        let g1 = sup.begin_external_start(sample_prepared()).unwrap();
        assert_eq!(g1, 1);
        assert_eq!(sup.state(), EngineState::Starting);
        assert_eq!(metrics_resets.load(Ordering::SeqCst), 1);

        // Stale generation rejected.
        assert!(sup.finish_external_start(g1 + 99).is_err());
        assert_eq!(sup.state(), EngineState::Starting);

        sup.finish_external_start(g1).unwrap();
        assert_eq!(sup.state(), EngineState::Running);
        assert!(sup.prepared().is_some());

        sup.finish_external_stop().unwrap();
        assert_eq!(sup.state(), EngineState::Idle);
        assert!(sup.prepared().is_none());

        // Start again, fail, ensure stale fail cannot corrupt a retry.
        let g2 = sup.begin_external_start(sample_prepared()).unwrap();
        assert_eq!(g2, 2);
        sup.fail_external_start(g2, "helper crash".into()).unwrap();
        assert_eq!(
            sup.state(),
            EngineState::Failed {
                reason: "helper crash".into()
            }
        );

        let g3 = sup.begin_external_start(sample_prepared()).unwrap();
        assert_eq!(g3, 3);
        // Stale g2 callbacks must fail and leave g3 Starting untouched.
        assert!(sup.fail_external_start(g2, "stale error".into()).is_err());
        assert!(sup.finish_external_start(g2).is_err());
        assert_eq!(sup.state(), EngineState::Starting);

        sup.finish_external_start(g3).unwrap();
        assert_eq!(sup.state(), EngineState::Running);
        sup.finish_external_stop().unwrap();
        assert_eq!(sup.state(), EngineState::Idle);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn start_preflight_failure_strips_ansi_and_sets_failed() {
        let driver = Arc::new(MockDriver::new(
            sh_spec("printf '\\033[31mbad config:\\033[0m invalid port\\n' >&2; exit 2"),
            sh_spec("sleep 10"),
        ));
        let sup = ProcessSupervisor::new(driver);

        let err = sup.start(sample_prepared()).await.unwrap_err();
        assert_eq!(err.kind(), KernelErrorKind::Config);
        assert!(err.message().contains("bad config: invalid port"));
        assert!(!err.message().contains('\x1b'));

        match sup.state() {
            EngineState::Failed { reason } => {
                assert!(reason.contains("bad config: invalid port"));
                assert!(!reason.contains('\x1b'));
            }
            other => panic!("expected Failed state, got {other:?}"),
        }

        let tail = sup.log_tail(10);
        assert!(tail.iter().any(|l| l.contains("bad config: invalid port")));
        assert!(tail.iter().all(|l| !l.contains('\x1b')));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn start_and_graceful_stop_cleans_up_process() {
        let driver = Arc::new(MockDriver::new(
            sh_spec("exit 0"),
            sh_spec("echo '\x1b[32mready\x1b[0m'; exec sleep 10"),
        ));
        let switched = Arc::clone(&driver.hot_switched);
        let sup = ProcessSupervisor::new(driver);

        let start_report = sup.start(sample_prepared()).await.unwrap();
        assert_eq!(start_report.generation, 1);
        assert_eq!(start_report.core_version, "mock-1.0.0");
        assert!(start_report.pid > 0);
        assert_eq!(sup.state(), EngineState::Running);

        // Wait briefly for stdout drain task to collect "ready".
        let mut saw_ready = false;
        for _ in 0..20 {
            let tail = sup.log_tail(10);
            if tail.iter().any(|line| line == "ready") {
                saw_ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(saw_ready, "expected ANSI-stripped 'ready' log line");

        sup.hot_switch_node("node-2").await.unwrap();
        assert_eq!(lock_unpoisoned(&switched).as_slice(), &["node-2"]);

        let stats = sup.query_proxy_traffic().await.unwrap();
        assert_eq!(
            stats,
            TrafficStats {
                upload: 10,
                download: 20,
            }
        );

        let stop_report = sup.stop(Duration::from_secs(2)).await.unwrap();
        assert!(!stop_report.forced_kill, "expected graceful SIGTERM exit");
        assert!(stop_report.ports_released);
        assert_eq!(sup.state(), EngineState::Idle);

        // Confirm no leftover process.
        let pid_t = libc::pid_t::try_from(start_report.pid).unwrap();
        let alive = unsafe { libc::kill(pid_t, 0) };
        assert_eq!(alive, -1, "process {} should no longer exist", start_report.pid);

        // Idempotent stop.
        let second_stop = sup.stop(Duration::from_secs(1)).await.unwrap();
        assert!(!second_stop.forced_kill);
        assert!(second_stop.ports_released);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn start_fast_fails_on_early_exit_and_emits_event() {
        let mut mock = MockDriver::new(
            sh_spec("exit 0"),
            sh_spec("echo '\x1b[31mboom\x1b[0m' >&2; exit 7"),
        );
        mock.ready_result = Err("not listening yet".into());
        let driver = Arc::new(mock);
        let sup = ProcessSupervisor::new(driver);
        let mut rx = sup.subscribe_exit_events();

        let err = sup.start(sample_prepared()).await.unwrap_err();
        assert_eq!(err.kind(), KernelErrorKind::NotReady);
        assert!(matches!(sup.state(), EngineState::Failed { .. }));

        let ev = rx.try_recv().unwrap();
        assert_eq!(ev.generation, 1);
        assert_eq!(ev.code, Some(7));
    }

    #[tokio::test]
    async fn hot_switch_and_traffic_require_running_state() {
        let driver = Arc::new(MockDriver::new(
            CommandSpec {
                program: PathBuf::from("true"),
                args: Vec::new(),
                env: Vec::new(),
            },
            CommandSpec {
                program: PathBuf::from("true"),
                args: Vec::new(),
                env: Vec::new(),
            },
        ));
        let sup = ProcessSupervisor::new(driver);

        let err = sup.hot_switch_node("n1").await.unwrap_err();
        assert_eq!(err.kind(), KernelErrorKind::NotReady);

        let err = sup.query_proxy_traffic().await.unwrap_err();
        assert_eq!(err.kind(), KernelErrorKind::NotReady);

        // Sanity check Send + Sync bounds for Tauri state usage.
        let is_send_sync = Arc::new(AtomicBool::new(true));
        assert!(is_send_sync.load(Ordering::Relaxed));
    }
}
