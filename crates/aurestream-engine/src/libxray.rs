//! FFI wrapper around `XTLS/libXray` (`cgo_bridge` shared library).
//!
//! Only two C symbols are used: `CGoInvoke` and `CGoFree`. To respect Go's
//! single-runtime-per-process rule, the underlying `libloading::Library` is
//! loaded at most once per OS process and shared via `Arc`.

use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use libloading::Library;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{EngineError, ParsedNode};

const API_VERSION: u32 = 3;
const MAX_PING_BATCH: usize = 5;
const GEOIP_FILE: &str = "geoip.dat";
const GEOSITE_FILE: &str = "geosite.dat";
const LINUX_PRODUCT_DIR: &str = "AureStream";

type CGoInvokeFn = unsafe extern "C" fn(*const c_char) -> *mut c_char;
type CGoFreeFn = unsafe extern "C" fn(*mut c_char);

/// Process-wide singleton so `dlopen` never initializes a second Go runtime.
static LOADED_LIB: Mutex<Option<Arc<LibXray>>> = Mutex::new(None);

/// Single item passed to [`LibXray::ping_batch`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PingBatchItem {
    pub xray_json: String,
    pub outbound_tag: String,
}

/// Per-item result returned by [`LibXray::ping_batch`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PingBatchResult {
    pub success: bool,
    pub delay_ms: i64,
    pub error: Option<String>,
}

/// Handle to the loaded `libXray` shared library.
pub struct LibXray {
    lib: Arc<Library>,
}

// `libloading::Library` is `Send + Sync`; wrapping in `Arc` preserves both.
unsafe impl Send for LibXray {}
unsafe impl Sync for LibXray {}

impl std::fmt::Debug for LibXray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibXray").finish_non_exhaustive()
    }
}

/// Drop guard that ensures every non-null pointer from `CGoInvoke` is freed.
struct CGoOwnedStr {
    ptr: *mut c_char,
    free_fn: CGoFreeFn,
}

impl Drop for CGoOwnedStr {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.free_fn)(self.ptr) };
        }
    }
}

impl LibXray {
    /// Load `libXray` from `path` (or reuse the process-wide loaded instance).
    pub fn load(path: &Path) -> Result<Self, EngineError> {
        let shared = shared_libxray(path)?;
        Ok(Self {
            lib: Arc::clone(&shared.lib),
        })
    }

    fn invoke_json(&self, method: &str, payload: Option<Value>) -> Result<Value, EngineError> {
        let req = match payload {
            Some(p) => json!({ "apiVersion": API_VERSION, "method": method, "payload": p }),
            None => json!({ "apiVersion": API_VERSION, "method": method }),
        };
        let req_text = serde_json::to_string(&req)
            .map_err(|e| EngineError::config(format!("serialize libXray {method} request: {e}")))?;
        let c_req = CString::new(req_text)
            .map_err(|_| EngineError::config(format!("libXray {method} request contains NUL")))?;

        let raw_resp = unsafe {
            let invoke: libloading::Symbol<'_, CGoInvokeFn> = self
                .lib
                .get(b"CGoInvoke\0")
                .map_err(|e| EngineError::io(format!("missing symbol CGoInvoke: {e}")))?;
            let free: libloading::Symbol<'_, CGoFreeFn> = self
                .lib
                .get(b"CGoFree\0")
                .map_err(|e| EngineError::io(format!("missing symbol CGoFree: {e}")))?;

            let ptr = invoke(c_req.as_ptr());
            if ptr.is_null() {
                return Err(EngineError::io(format!(
                    "libXray CGoInvoke({method}) returned null"
                )));
            }
            let _guard = CGoOwnedStr {
                ptr,
                free_fn: *free,
            };
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        };

        let envelope: Value = serde_json::from_str(&raw_resp).map_err(|e| {
            EngineError::io(format!("invalid JSON from libXray {method}: {e}"))
        })?;

        let success = envelope
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !success {
            let err_msg = envelope
                .get("error")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown libXray error");
            return Err(EngineError::io(format!("libXray {method}: {err_msg}")));
        }

        Ok(envelope.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Return the embedded Xray-core version string.
    pub fn xray_version(&self) -> Result<String, EngineError> {
        let data = self.invoke_json("xrayVersion", None)?;
        data.get("version")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| EngineError::io("libXray xrayVersion missing version field"))
    }

    /// Parse subscription text (base64, share-link lines, or Xray JSON) into nodes.
    pub fn convert_share_links(&self, text: &str) -> Result<Vec<ParsedNode>, EngineError> {
        let data = self.invoke_json(
            "convertShareLinksToXrayJson",
            Some(json!({ "text": text })),
        )?;
        let outbounds = data
            .get("outbounds")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                EngineError::config("libXray convertShareLinksToXrayJson missing outbounds array")
            })?;

        let mut nodes = Vec::with_capacity(outbounds.len());
        for ob in outbounds {
            nodes.push(ParsedNode::from_outbound(ob.clone())?);
        }
        Ok(nodes)
    }

    /// Measure proxy latency for a batch of configs, chunking by `libXray`'s
    /// 5-item cap automatically.
    pub fn ping_batch(
        &self,
        items: &[PingBatchItem],
        timeout_sec: u32,
        url: &str,
    ) -> Result<Vec<PingBatchResult>, EngineError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let mut all = Vec::with_capacity(items.len());
        for chunk in items.chunks(MAX_PING_BATCH) {
            let configs: Vec<Value> = chunk
                .iter()
                .map(|item| {
                    json!({
                        "xrayJson": item.xray_json,
                        "outboundTag": item.outbound_tag,
                    })
                })
                .collect();
            let payload = json!({
                "configs": configs,
                "timeout": timeout_sec,
                "url": url,
            });
            let data = self.invoke_json("pingBatch", Some(payload))?;
            let results = data
                .get("results")
                .and_then(Value::as_array)
                .ok_or_else(|| EngineError::io("libXray pingBatch missing results array"))?;
            for entry in results {
                let success = entry
                    .get("success")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let delay_ms = entry.get("delay").and_then(Value::as_i64).unwrap_or(-1);
                let error = entry
                    .get("error")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                all.push(PingBatchResult {
                    success,
                    delay_ms,
                    error,
                });
            }
        }
        Ok(all)
    }

    /// Start the in-process Xray instance with `xray_json`.
    ///
    /// When `asset_dir` is provided, sets `XRAY_LOCATION_ASSET` and injects
    /// `env["xray.location.asset"]` into the JSON root so Xray-core inside Go
    /// reliably resolves `geoip.dat` / `geosite.dat`.
    pub fn run_xray(&self, xray_json: &str, asset_dir: Option<&Path>) -> Result<(), EngineError> {
        let effective_json = if let Some(dir) = asset_dir {
            if std::env::var_os("XRAY_LOCATION_ASSET").as_deref() != Some(dir.as_os_str()) {
                std::env::set_var("XRAY_LOCATION_ASSET", dir);
            }
            inject_asset_dir_env(xray_json, dir)?
        } else {
            xray_json.to_string()
        };

        self.invoke_json("runXray", Some(json!({ "xrayJson": effective_json })))?;
        Ok(())
    }

    /// Stop the in-process Xray instance (no-op if already stopped).
    pub fn stop_xray(&self) -> Result<(), EngineError> {
        self.invoke_json("stopXray", None)?;
        Ok(())
    }

    /// Return whether the in-process Xray instance is currently running.
    pub fn get_xray_state(&self) -> Result<bool, EngineError> {
        let data = self.invoke_json("getXrayState", None)?;
        data.get("running")
            .and_then(Value::as_bool)
            .ok_or_else(|| EngineError::io("libXray getXrayState missing running field"))
    }
}

/// Load `libXray` at most once per process and return the shared handle.
pub fn shared_libxray(path: &Path) -> Result<Arc<LibXray>, EngineError> {
    let mut slot = LOADED_LIB.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = slot.as_ref() {
        return Ok(Arc::clone(existing));
    }
    if !path.is_file() {
        return Err(EngineError::not_ready(format!(
            "libXray library not found: {}",
            path.display()
        )));
    }
    let library = unsafe { Library::new(path) }
        .map_err(|e| EngineError::io(format!("load libXray ({}): {e}", path.display())))?;
    let handle = Arc::new(LibXray {
        lib: Arc::new(library),
    });
    *slot = Some(Arc::clone(&handle));
    Ok(handle)
}

fn inject_asset_dir_env(xray_json: &str, asset_dir: &Path) -> Result<String, EngineError> {
    let mut doc: Value = serde_json::from_str(xray_json)
        .map_err(|e| EngineError::config(format!("invalid xray json: {e}")))?;
    if let Some(root) = doc.as_object_mut() {
        let env_obj = root
            .entry("env")
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(map) = env_obj.as_object_mut() {
            map.entry("xray.location.asset".to_string())
                .or_insert_with(|| Value::String(asset_dir.to_string_lossy().into_owned()));
        }
    }
    serde_json::to_string(&doc)
        .map_err(|e| EngineError::config(format!("serialize xray json: {e}")))
}

/// Platform-specific dynamic library filename for `libXray`.
pub fn libxray_filename() -> &'static str {
    if cfg!(target_os = "macos") {
        "libXray.dylib"
    } else if cfg!(target_os = "windows") {
        "libXray.dll"
    } else {
        "libXray.so"
    }
}

/// Locate `libXray.{dylib,so,dll}` across env override, bundled resources, and dev layout.
pub fn resolve_libxray_path() -> Result<PathBuf, EngineError> {
    if let Ok(p) = std::env::var("AURESTREAM_LIBXRAY_PATH") {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Ok(path);
        }
    }

    let name = libxray_filename();
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
            candidates.push(dir.join("resources").join(name));
            candidates.push(dir.join("resources").join("resources").join(name));
            if let Some(grand) = dir.parent() {
                // macOS .app/Contents/MacOS/AureStream -> Contents/Resources/[resources/]libXray.dylib
                candidates.push(grand.join("Resources").join(name));
                candidates.push(grand.join("Resources").join("resources").join(name));
                candidates.push(grand.join("resources").join(name));
                candidates.push(grand.join("resources").join("resources").join(name));
                // Linux deb/rpm: /usr/bin -> /usr/lib/AureStream/[resources/[resources/]]libXray.so
                let linux_dir = grand.join("lib").join(LINUX_PRODUCT_DIR);
                candidates.push(linux_dir.join(name));
                candidates.push(linux_dir.join("resources").join(name));
                candidates.push(linux_dir.join("resources").join("resources").join(name));
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let linux_dir = PathBuf::from("/usr/lib").join(LINUX_PRODUCT_DIR);
        candidates.push(linux_dir.join(name));
        candidates.push(linux_dir.join("resources").join(name));
        candidates.push(linux_dir.join("resources").join("resources").join(name));
    }

    candidates.extend([
        PathBuf::from("resources").join(name),
        PathBuf::from("src-tauri/resources").join(name),
        PathBuf::from("../src-tauri/resources").join(name),
        PathBuf::from("../../src-tauri/resources").join(name),
    ]);

    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }

    Err(EngineError::not_ready(format!(
        "could not locate {name} in resources or dev tree"
    )))
}

fn dir_has_geo_assets(dir: &Path) -> bool {
    dir.join(GEOIP_FILE).is_file() || dir.join(GEOSITE_FILE).is_file()
}

/// Locate the directory holding `geoip.dat` / `geosite.dat`.
pub fn resolve_asset_dir() -> Option<PathBuf> {
    for key in ["AURESTREAM_ASSET_DIR", "XRAY_LOCATION_ASSET"] {
        if let Ok(p) = std::env::var(key) {
            let path = PathBuf::from(p);
            if dir_has_geo_assets(&path) {
                return Some(path);
            }
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(lib_path) = resolve_libxray_path() {
        if let Some(parent) = lib_path.parent() {
            candidates.push(parent.to_path_buf());
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.to_path_buf());
            candidates.push(dir.join("resources"));
            candidates.push(dir.join("resources").join("resources"));
            if let Some(grand) = dir.parent() {
                candidates.push(grand.join("Resources"));
                candidates.push(grand.join("Resources").join("resources"));
                let linux_res = grand.join("lib").join(LINUX_PRODUCT_DIR).join("resources");
                candidates.push(linux_res.join("resources"));
                candidates.push(linux_res);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let linux_res = PathBuf::from("/usr/lib")
            .join(LINUX_PRODUCT_DIR)
            .join("resources");
        candidates.push(linux_res.join("resources"));
        candidates.push(linux_res);
    }
    candidates.extend([
        PathBuf::from("resources"),
        PathBuf::from("src-tauri/resources"),
        PathBuf::from("../src-tauri/resources"),
        PathBuf::from("../../src-tauri/resources"),
    ]);

    candidates.into_iter().find(|dir| dir_has_geo_assets(dir))
}
