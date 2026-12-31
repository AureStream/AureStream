import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { AuthError, parseAuthInvokeError } from "./auth-errors";

export type User = {
  id: string;
  email: string;
  created_at: number;
};

export type RegisterPending = {
  email: string;
  expires_in: number;
};

export type AuthChangedPayload = {
  user: User | null;
};

export const AUTH_CHANGED_EVENT = "auth-changed";

async function invokeAuth<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(cmd, args);
  } catch (raw) {
    throw parseAuthInvokeError(raw);
  }
}

export async function authLogin(email: string, password: string): Promise<User> {
  return invokeAuth<User>("auth_login", { email, password });
}

export async function authRegister(
  email: string,
  password: string,
): Promise<RegisterPending> {
  return invokeAuth<RegisterPending>("auth_register", { email, password });
}

export async function authVerify(email: string, code: string): Promise<User> {
  return invokeAuth<User>("auth_verify", { email, code });
}

export async function authPasswordReset(email: string): Promise<RegisterPending> {
  return invokeAuth<RegisterPending>("auth_password_reset", { email });
}

export async function authPasswordResetVerify(
  email: string,
  code: string,
  newPassword: string,
): Promise<{ email: string }> {
  return invokeAuth<{ email: string }>("auth_password_reset_verify", {
    email,
    code,
    newPassword,
  });
}

export async function authLogout(): Promise<void> {
  try {
    await invoke<void>("auth_logout");
  } catch (raw) {
    throw parseAuthInvokeError(raw);
  }
}

/** Restore only after Rust refreshes and persists a valid token pair. */
export async function authRestore(): Promise<User | null> {
  return invokeAuth<User | null>("auth_restore");
}

export async function onAuthChanged(
  handler: (payload: AuthChangedPayload) => void,
): Promise<UnlistenFn> {
  if (!isTauri()) return () => {};
  return listen<AuthChangedPayload>(AUTH_CHANGED_EVENT, (event) => {
    handler(event.payload);
  });
}

export type SubSummary = {
  id: string;
  name: string;
  trafficUsed: number;
  trafficTotal: number;
  expireTime: number;
};

export type NodeInfo = {
  /**
   * Stable identity of the node, computed by Rust from the endpoint (see
   * `node_key.rs`). The ONLY value the UI may key a node by: `tag`/`name` are
   * provider display text and change on every sync (live speed in the name),
   * which is what used to break remembered selections.
   *
   * Optional only for payloads produced before this field existed.
   */
  id?: string;
  tag: string;
  name: string;
  protocol: string;
  /** Transport network (e.g. `ws`, `xhttp`, `grpc`). */
  transport?: string;
  /** Server host for TCP latency probe. */
  server?: string;
  /** Server port for TCP latency probe. */
  port?: number;
  /** Whether the active kernel supports this node. */
  compatible?: boolean;
  /** Human-readable reason when `compatible === false`. */
  incompatibleReason?: string;
};

export type NodePingResult = {
  nodeId: string;
  success: boolean;
  delayMs: number;
  error?: string;
};

/** Direct TCP connect latency for node server endpoints, including while connected. */
export async function pingNodes(
  nodeIds: string[],
  timeoutSec?: number,
): Promise<NodePingResult[]> {
  return invoke<NodePingResult[]>("ping_nodes", {
    nodeIds,
    timeoutSec: timeoutSec ?? null,
  });
}

export type SubsUpdatedPayload = {
  subscriptions: SubSummary[];
  activeId: string | null;
  nodes: NodeInfo[];
};

export const SUBS_UPDATED_EVENT = "subs-updated";

/** Fire-and-forget friendly: returns when sync finishes, but callers should not await before navigate. */
export async function subsSync(): Promise<SubsUpdatedPayload> {
  return invoke<SubsUpdatedPayload>("subs_sync");
}

export async function subsList(): Promise<SubsUpdatedPayload> {
  return invoke<SubsUpdatedPayload>("subs_list");
}

export async function onSubsUpdated(
  handler: (payload: SubsUpdatedPayload) => void,
): Promise<UnlistenFn> {
  if (!isTauri()) return () => {};
  return listen<SubsUpdatedPayload>(SUBS_UPDATED_EVENT, (event) => {
    handler(event.payload);
  });
}

export type PendingTraffic = {
  subscriptionId: string;
  upload: number;
  download: number;
};

export type TrafficLocalUpdatedPayload = {
  pending: PendingTraffic[];
};

export const TRAFFIC_LOCAL_UPDATED_EVENT = "traffic-local-updated";

export async function onTrafficLocalUpdated(
  handler: (payload: TrafficLocalUpdatedPayload) => void,
): Promise<UnlistenFn> {
  if (!isTauri()) return () => {};
  return listen<TrafficLocalUpdatedPayload>(
    TRAFFIC_LOCAL_UPDATED_EVENT,
    (event) => {
      handler(event.payload);
    },
  );
}

export type CaptureMode = "off" | "system" | "tun";

export type EngineStatePayload = {
  state: string;
  reason?: string;
  /** Display tag of the selection — for showing, not for matching. */
  selectedNode?: string;
  /** Stable id of the selection; match rows by this. */
  selectedNodeId?: string;
  /** `off` | `system` | `tun` */
  captureMode?: CaptureMode | string;
};

export const ENGINE_STATE_EVENT = "engine-state";

export type EngineStartOptions = {
  nodeTag?: string;
  /** Stable node id; preferred over `nodeTag` by the backend. */
  nodeId?: string;
  /** default `system` */
  mode?: "system" | "tun";
  smartRouting?: boolean;
};

export async function engineStart(
  nodeTagOrOpts?: string | EngineStartOptions,
): Promise<EngineStatePayload> {
  const opts: EngineStartOptions =
    typeof nodeTagOrOpts === "string" || nodeTagOrOpts === undefined
      ? { nodeTag: nodeTagOrOpts }
      : nodeTagOrOpts;
  return invoke<EngineStatePayload>("engine_start", {
    nodeTag: opts.nodeTag ?? null,
    nodeId: opts.nodeId ?? null,
    mode: opts.mode ?? "system",
    smartRouting: opts.smartRouting ?? null,
  });
}

export async function engineProbeTun(): Promise<"notInstalled" | "ready" | "running" | string> {
  return invoke<string>("engine_probe_tun");
}

/** Uninstall elevated TUN helper/service (macOS / Windows). May prompt admin once. */
export async function engineUninstallHelper(): Promise<void> {
  await invoke("engine_uninstall_helper");
}

export async function engineStop(): Promise<EngineStatePayload> {
  return invoke<EngineStatePayload>("engine_stop");
}

export async function engineSelectNode(
  nodeTag: string,
  nodeId?: string,
): Promise<EngineStatePayload> {
  return invoke<EngineStatePayload>("engine_select_node", {
    nodeTag,
    nodeId: nodeId ?? null,
  });
}

export async function engineGetState(): Promise<EngineStatePayload> {
  return invoke<EngineStatePayload>("engine_get_state");
}

export async function onEngineState(
  handler: (payload: EngineStatePayload) => void,
): Promise<UnlistenFn> {
  if (!isTauri()) return () => {};
  return listen<EngineStatePayload>(ENGINE_STATE_EVENT, (event) => {
    handler(event.payload);
  });
}

export type AutoConnectMode = "last" | "system" | "tun";

export type AppSettings = {
  autoConnect: boolean;
  autoConnectMode: AutoConnectMode;
  lastCaptureMode?: "system" | "tun" | string | null;
};

export type AppSettingsUpdate = {
  autoConnect?: boolean;
  autoConnectMode?: AutoConnectMode;
};

export const APP_SETTINGS_CHANGED_EVENT = "app-settings-changed";

export async function settingsGet(): Promise<AppSettings> {
  return invoke<AppSettings>("settings_get");
}

export async function settingsSet(update: AppSettingsUpdate): Promise<AppSettings> {
  return invoke<AppSettings>("settings_set", { update });
}

export async function onSettingsChanged(
  handler: (payload: AppSettings) => void,
): Promise<UnlistenFn> {
  if (!isTauri()) return () => {};
  return listen<AppSettings>(APP_SETTINGS_CHANGED_EVENT, (event) => {
    handler(event.payload);
  });
}

export type KernelCapabilities = {
  supportsTun: boolean;
  supportsHotSwitch: boolean;
  supportedProtocols: string[];
  supportedTransports: string[];
};

export type KernelStatusInfo = {
  id: string;
  displayName: string;
  version?: string | null;
  installed: boolean;
  binaryPath?: string | null;
  active: boolean;
  capabilities: KernelCapabilities;
};

export const KERNEL_STATUS_CHANGED_EVENT = "kernel-status-changed";

export async function kernelList(): Promise<KernelStatusInfo[]> {
  return invoke<KernelStatusInfo[]>("kernel_list");
}

export async function kernelGetStatus(): Promise<KernelStatusInfo | null> {
  return invoke<KernelStatusInfo | null>("kernel_get_status");
}

export async function onKernelStatusChanged(
  handler: (payload: KernelStatusInfo[]) => void,
): Promise<UnlistenFn> {
  if (!isTauri()) return () => {};
  return listen<KernelStatusInfo[]>(KERNEL_STATUS_CHANGED_EVENT, (event) => {
    handler(event.payload);
  });
}

export { AuthError };
