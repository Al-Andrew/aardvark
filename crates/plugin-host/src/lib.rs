//! Manifest discovery, ABI negotiation, and safe host-side operation handles.

use std::{
    error::Error,
    ffi::OsStr,
    fmt, fs,
    mem::ManuallyDrop,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
};

use aardvark_plugin_api::{
    ABI_VERSION, ApiHeader, ByteSpan, CancelOperationFn, ENTRY_POINT_SYMBOL, HostApi,
    OperationCallbacks, OperationHandle, OperationKind, OperationRequest, PluginApi, PluginEntry,
    Progress, ShutdownFn, StartOperationFn, Status,
};
use libloading::Library;
use serde::Deserialize;

mod crash_attribution;

pub use crash_attribution::{AttributionError, CrashAttribution, CrashReport, NativeBoundary};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub library: PathBuf,
    pub abi: AbiCompatibility,
    #[serde(default)]
    pub interfaces: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AbiCompatibility {
    pub min: u32,
    pub max: u32,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, HostError> {
        let manifest: Self = toml::from_str(text)
            .map_err(|source| HostError::InvalidManifest(source.to_string()))?;
        if manifest.id.is_empty()
            || !manifest
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            return Err(HostError::InvalidManifest(
                "id must contain only ASCII letters, digits, '.', '-', or '_'".into(),
            ));
        }
        if manifest.version.is_empty() {
            return Err(HostError::InvalidManifest("version cannot be empty".into()));
        }
        if manifest.library.as_os_str().is_empty() || manifest.library.is_absolute() {
            return Err(HostError::InvalidManifest(
                "library must be a relative path".into(),
            ));
        }
        if manifest
            .library
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(HostError::InvalidManifest(
                "library cannot escape the plugin directory".into(),
            ));
        }
        if manifest.abi.min > manifest.abi.max {
            return Err(HostError::InvalidManifest(
                "abi.min cannot exceed abi.max".into(),
            ));
        }
        Ok(manifest)
    }

    pub fn is_host_compatible(&self) -> bool {
        (self.abi.min..=self.abi.max).contains(&ABI_VERSION)
    }
}

#[derive(Clone, Debug)]
pub struct DiscoveredPlugin {
    pub directory: PathBuf,
    pub manifest: Manifest,
}

pub fn discover(root: &Path) -> Result<Vec<DiscoveredPlugin>, HostError> {
    let mut plugins = Vec::new();
    let entries = fs::read_dir(root).map_err(|source| HostError::Io {
        operation: "read plugin directory",
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| HostError::Io {
            operation: "read plugin directory entry",
            source,
        })?;
        let directory = entry.path();
        if !directory.is_dir() {
            continue;
        }
        let path = directory.join("plugin.toml");
        if !path.is_file() {
            continue;
        }
        let text = fs::read_to_string(&path).map_err(|source| HostError::Io {
            operation: "read plugin manifest",
            source,
        })?;
        let manifest = Manifest::parse(&text)?;
        plugins.push(DiscoveredPlugin {
            directory,
            manifest,
        });
    }
    plugins.sort_by(|left, right| left.manifest.id.cmp(&right.manifest.id));
    Ok(plugins)
}

#[derive(Debug)]
pub enum HostError {
    Attribution(AttributionError),
    InvalidManifest(String),
    IncompatibleAbi {
        min: u32,
        max: u32,
    },
    Library(String),
    MalformedPlugin(&'static str),
    PluginIdMismatch {
        manifest: String,
        runtime: String,
    },
    CapabilityMismatch,
    StartFailed(Status),
    Io {
        operation: &'static str,
        source: std::io::Error,
    },
}

impl fmt::Display for HostError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Attribution(source) => write!(formatter, "native crash attribution: {source}"),
            Self::InvalidManifest(message) => {
                write!(formatter, "invalid plugin manifest: {message}")
            }
            Self::IncompatibleAbi { min, max } => {
                write!(
                    formatter,
                    "plugin supports ABI {min}..={max}, host uses {ABI_VERSION}"
                )
            }
            Self::Library(message) => write!(formatter, "cannot load plugin library: {message}"),
            Self::MalformedPlugin(message) => write!(formatter, "malformed plugin: {message}"),
            Self::PluginIdMismatch { manifest, runtime } => {
                write!(
                    formatter,
                    "manifest plugin id {manifest:?} differs from runtime id {runtime:?}"
                )
            }
            Self::CapabilityMismatch => {
                formatter.write_str("runtime capabilities exceed those declared by the manifest")
            }
            Self::StartFailed(status) => write!(
                formatter,
                "plugin rejected operation with status {}",
                status.0
            ),
            Self::Io { operation, source } => write!(formatter, "{operation}: {source}"),
        }
    }
}

impl Error for HostError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Attribution(source) => Some(source),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub struct LoadedPlugin {
    // Libraries deliberately remain mapped until process exit. Keeping this
    // first documents that every pointer below depends on it.
    _library: ManuallyDrop<Library>,
    calls: Arc<PluginCalls>,
    id: String,
    capabilities: u64,
}

struct PluginCalls {
    context: usize,
    shutdown: Option<ShutdownFn>,
    start_operation: StartOperationFn,
    cancel_operation: CancelOperationFn,
    // Foreign plugin contexts are not assumed to be thread-safe. All calls
    // made through the safe host API are serialized on this gate.
    gate: Mutex<()>,
    attribution: Option<CrashAttribution>,
    plugin_id: String,
}

impl Drop for PluginCalls {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        let _guard = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(shutdown) = self.shutdown {
            let attribution = self
                .attribution
                .as_ref()
                .map(|tracker| tracker.enter(&self.plugin_id, NativeBoundary::Shutdown))
                .transpose()
                .ok()
                .flatten();
            // SAFETY: The validated plugin context remains process-lifetime,
            // and this is its final serialized host call.
            unsafe { shutdown(self.context as *mut _) };
            if let Some(attribution) = attribution {
                let _ = attribution.returned();
            }
        }
    }
}

impl LoadedPlugin {
    /// Load and negotiate a native plugin on Linux or Windows.
    #[allow(unsafe_code)]
    pub fn load(plugin: &DiscoveredPlugin) -> Result<Self, HostError> {
        Self::load_inner(plugin, None)
    }

    /// Loads a plugin while durably attributing process-fatal native calls.
    pub fn load_attributed(
        plugin: &DiscoveredPlugin,
        attribution: &CrashAttribution,
    ) -> Result<Self, HostError> {
        Self::load_inner(plugin, Some(attribution.clone()))
    }

    #[allow(unsafe_code)]
    fn load_inner(
        plugin: &DiscoveredPlugin,
        attribution: Option<CrashAttribution>,
    ) -> Result<Self, HostError> {
        if !plugin.manifest.is_host_compatible() {
            return Err(HostError::IncompatibleAbi {
                min: plugin.manifest.abi.min,
                max: plugin.manifest.abi.max,
            });
        }
        let library_name = if plugin.manifest.library.extension().is_none() {
            PathBuf::from(platform_library_name(
                plugin.manifest.library.to_str().ok_or_else(|| {
                    HostError::InvalidManifest("library stem is not UTF-8".into())
                })?,
            ))
        } else {
            plugin.manifest.library.clone()
        };
        let library_path = plugin.directory.join(library_name);
        // SAFETY: Loading native code is the explicit trusted-plugin boundary.
        let _load_attribution = attribution
            .as_ref()
            .map(|tracker| tracker.enter(&plugin.manifest.id, NativeBoundary::LibraryLoad))
            .transpose()
            .map_err(HostError::Attribution)?;
        let library = unsafe { Library::new(&library_path) };
        if let Some(attribution) = _load_attribution {
            attribution.returned().map_err(HostError::Attribution)?;
        }
        let library = library.map_err(|source| HostError::Library(source.to_string()))?;
        // SAFETY: Symbol bytes are NUL terminated and the manifest opts into v0.
        let entry = unsafe { library.get::<PluginEntry>(ENTRY_POINT_SYMBOL) }
            .map_err(|source| HostError::Library(source.to_string()))?;
        let host = HostApi {
            header: ApiHeader::for_type::<HostApi>(),
            _reserved: 0,
        };
        // SAFETY: Trusted entry point is called with a valid table for this call.
        let _entry_attribution = attribution
            .as_ref()
            .map(|tracker| tracker.enter(&plugin.manifest.id, NativeBoundary::EntryPoint))
            .transpose()
            .map_err(HostError::Attribution)?;
        let api = unsafe { entry(&host) };
        let validated = validate_api(api);
        if let Some(attribution) = _entry_attribution {
            attribution.returned().map_err(HostError::Attribution)?;
        }
        let validated = validated?;
        if validated.id != plugin.manifest.id {
            return Err(HostError::PluginIdMismatch {
                manifest: plugin.manifest.id.clone(),
                runtime: validated.id,
            });
        }
        let declared = capability_names_to_bits(&plugin.manifest.capabilities)?;
        if validated.capabilities & !declared != 0 {
            return Err(HostError::CapabilityMismatch);
        }
        Ok(Self {
            _library: ManuallyDrop::new(library),
            calls: Arc::new(PluginCalls {
                context: validated.context,
                shutdown: validated.shutdown,
                start_operation: validated.start_operation,
                cancel_operation: validated.cancel_operation,
                gate: Mutex::new(()),
                attribution,
                plugin_id: plugin.manifest.id.clone(),
            }),
            id: plugin.manifest.id.clone(),
            capabilities: validated.capabilities,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn capabilities(&self) -> u64 {
        self.capabilities
    }

    #[allow(unsafe_code)]
    pub fn start(
        &self,
        kind: OperationKind,
        payload_version: u32,
        payload: &[u8],
    ) -> Result<Operation, HostError> {
        let state = Arc::new(OperationState {
            inner: Mutex::new(OperationInner {
                progress: Vec::new(),
                completion: None,
            }),
            completed: Condvar::new(),
            attribution: Mutex::new(
                self.calls
                    .attribution
                    .as_ref()
                    .map(|tracker| tracker.enter(&self.id, NativeBoundary::OperationActive))
                    .transpose()
                    .map_err(HostError::Attribution)?,
            ),
        });
        let callback_owner = Box::new(Arc::clone(&state));
        let context = Box::into_raw(callback_owner).cast();
        let callbacks = OperationCallbacks {
            header: ApiHeader::for_type::<OperationCallbacks>(),
            context,
            progress: Some(progress_callback),
            complete: Some(completion_callback),
        };
        let request = OperationRequest {
            header: ApiHeader::for_type::<OperationRequest>(),
            kind,
            payload_version,
            payload: ByteSpan::from_slice(payload),
        };
        let mut handle = 0;
        let _call_guard = self
            .calls
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: Negotiation validated the function and all call arguments
        // remain alive for this call.
        let status = unsafe {
            (self.calls.start_operation)(
                self.calls.context as *mut _,
                &request,
                &callbacks,
                &mut handle,
            )
        };
        if !status.is_ok() {
            if let Some(attribution) = state
                .attribution
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                attribution.returned().map_err(HostError::Attribution)?;
            }
            // SAFETY: The plugin did not accept the operation, so it cannot use
            // or free this callback context.
            unsafe { drop(Box::from_raw(context.cast::<Arc<OperationState>>())) };
            return Err(HostError::StartFailed(status));
        }
        if handle == 0 {
            if let Some(attribution) = state
                .attribution
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                attribution.returned().map_err(HostError::Attribution)?;
            }
            // SAFETY: An accepted operation must return a non-zero handle. With
            // no valid operation identity, the plugin cannot lawfully retain or
            // invoke the callback context.
            unsafe { drop(Box::from_raw(context.cast::<Arc<OperationState>>())) };
            return Err(HostError::MalformedPlugin(
                "accepted operation returned a zero handle",
            ));
        }
        Ok(Operation {
            calls: Arc::clone(&self.calls),
            handle,
            state,
        })
    }
}

struct ValidatedApi {
    id: String,
    capabilities: u64,
    context: usize,
    shutdown: Option<ShutdownFn>,
    start_operation: StartOperationFn,
    cancel_operation: CancelOperationFn,
}

#[allow(unsafe_code)]
fn validate_api(api: *const PluginApi) -> Result<ValidatedApi, HostError> {
    if api.is_null() {
        return Err(HostError::MalformedPlugin("entry point returned null"));
    }
    // SAFETY: Trusted plugin returned non-null; read only the universal header.
    let header = unsafe { &*api.cast::<ApiHeader>() };
    if !header.supports(core::mem::size_of::<PluginApi>() as u32) {
        return Err(HostError::MalformedPlugin(
            "plugin table is too small or has an incompatible ABI",
        ));
    }
    // SAFETY: The full v0 prefix was checked.
    let table = unsafe { &*api };
    let id_bytes = copy_span(table.plugin_id)?;
    let id = std::str::from_utf8(&id_bytes)
        .map_err(|_| HostError::MalformedPlugin("plugin id is not UTF-8"))?
        .to_owned();
    if id.is_empty() {
        return Err(HostError::MalformedPlugin("plugin id is empty"));
    }
    let start_operation = table
        .start_operation
        .ok_or(HostError::MalformedPlugin("start_operation is null"))?;
    let cancel_operation = table
        .cancel_operation
        .ok_or(HostError::MalformedPlugin("cancel_operation is null"))?;
    Ok(ValidatedApi {
        id,
        capabilities: table.capabilities,
        context: table.plugin_context as usize,
        shutdown: table.shutdown,
        start_operation,
        cancel_operation,
    })
}

#[allow(unsafe_code)]
fn copy_span(span: ByteSpan) -> Result<Vec<u8>, HostError> {
    if span.len == 0 {
        return Ok(Vec::new());
    }
    if span.ptr.is_null() {
        return Err(HostError::MalformedPlugin(
            "non-empty byte span has a null pointer",
        ));
    }
    // SAFETY: Trusted plugin promises span readability for table lifetime.
    Ok(unsafe { std::slice::from_raw_parts(span.ptr, span.len) }.to_vec())
}

fn capability_names_to_bits(names: &[String]) -> Result<u64, HostError> {
    names.iter().try_fold(0, |bits, name| {
        let bit = aardvark_plugin_api::capability::from_manifest_name(name)
            .ok_or_else(|| HostError::InvalidManifest(format!("unknown capability {name:?}")))?;
        Ok(bits | bit)
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Completion {
    pub status: Status,
    pub payload: Vec<u8>,
    pub error: String,
}

struct OperationInner {
    progress: Vec<Progress>,
    completion: Option<Completion>,
}

struct OperationState {
    inner: Mutex<OperationInner>,
    completed: Condvar,
    attribution: Mutex<Option<crash_attribution::NativeCallGuard>>,
}

pub struct Operation {
    calls: Arc<PluginCalls>,
    handle: OperationHandle,
    state: Arc<OperationState>,
}

impl Operation {
    pub fn handle(&self) -> OperationHandle {
        self.handle
    }

    #[allow(unsafe_code)]
    pub fn cancel(&self) -> Result<(), HostError> {
        let _call_guard = self
            .calls
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _attribution = self
            .calls
            .attribution
            .as_ref()
            .map(|tracker| tracker.enter(&self.calls.plugin_id, NativeBoundary::CancelOperation))
            .transpose()
            .map_err(HostError::Attribution)?;
        // SAFETY: The function and process-lifetime context were validated.
        let status =
            unsafe { (self.calls.cancel_operation)(self.calls.context as *mut _, self.handle) };
        if let Some(attribution) = _attribution {
            attribution.returned().map_err(HostError::Attribution)?;
        }
        if status.is_ok() {
            Ok(())
        } else {
            Err(HostError::StartFailed(status))
        }
    }

    pub fn progress(&self) -> Vec<Progress> {
        self.state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .progress
            .clone()
    }

    pub fn completion(&self) -> Option<Completion> {
        self.state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .completion
            .clone()
    }

    pub fn wait(self) -> Completion {
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while inner.completion.is_none() {
            inner = self
                .state
                .completed
                .wait(inner)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        inner.completion.clone().expect("completion was checked")
    }
}

#[allow(unsafe_code)]
unsafe extern "C" fn progress_callback(
    context: *mut core::ffi::c_void,
    _handle: OperationHandle,
    progress: Progress,
) {
    if context.is_null() {
        return;
    }
    // SAFETY: Context points to the callback-owner Arc until completion.
    let state = unsafe { &*context.cast::<Arc<OperationState>>() };
    state
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .progress
        .push(progress);
}

#[allow(unsafe_code)]
unsafe extern "C" fn completion_callback(
    context: *mut core::ffi::c_void,
    _handle: OperationHandle,
    status: Status,
    payload: ByteSpan,
    error: ByteSpan,
) {
    if context.is_null() {
        return;
    }
    // SAFETY: Completion takes ownership exactly once by ABI contract.
    let state = unsafe { Box::from_raw(context.cast::<Arc<OperationState>>()) };
    let payload = copy_callback_span(payload);
    let error = String::from_utf8_lossy(&copy_callback_span(error)).into_owned();
    if let Some(attribution) = state
        .attribution
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    {
        let _ = attribution.returned();
    }
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.completion = Some(Completion {
            status,
            payload,
            error,
        });
    }
    state.completed.notify_all();
}

#[allow(unsafe_code)]
fn copy_callback_span(span: ByteSpan) -> Vec<u8> {
    if span.len == 0 || span.ptr.is_null() {
        Vec::new()
    } else {
        // SAFETY: Span is valid for callback duration by ABI contract.
        unsafe { std::slice::from_raw_parts(span.ptr, span.len) }.to_vec()
    }
}

pub fn platform_library_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.dll")
    } else if cfg!(target_os = "macos") {
        format!("lib{stem}.dylib")
    } else {
        format!("lib{stem}.so")
    }
}

pub fn is_dynamic_library(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case(if cfg!(windows) {
                "dll"
            } else if cfg!(target_os = "macos") {
                "dylib"
            } else {
                "so"
            })
        })
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;

    static ID: &[u8] = b"sample.old-plugin";

    #[allow(unsafe_code)]
    unsafe extern "C" fn start(
        _context: *mut core::ffi::c_void,
        _request: *const OperationRequest,
        _callbacks: *const OperationCallbacks,
        _handle: *mut OperationHandle,
    ) -> Status {
        Status::UNSUPPORTED
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn cancel(
        _context: *mut core::ffi::c_void,
        _handle: OperationHandle,
    ) -> Status {
        Status::UNSUPPORTED
    }

    #[test]
    fn older_v0_plugin_table_loads_in_a_newer_append_only_host() {
        #[repr(C)]
        struct NewerHostView {
            v0: PluginApi,
            hypothetical_v1_field: usize,
        }

        let old_plugin = PluginApi {
            header: ApiHeader::for_type::<PluginApi>(),
            plugin_id: ByteSpan::from_slice(ID),
            capabilities: 0,
            plugin_context: std::ptr::null_mut(),
            shutdown: None,
            start_operation: Some(start),
            cancel_operation: Some(cancel),
        };
        let newer_host_storage = NewerHostView {
            v0: old_plugin,
            hypothetical_v1_field: 0,
        };
        let validated = validate_api(&newer_host_storage.v0).unwrap();
        assert_eq!(validated.id, "sample.old-plugin");
        assert_eq!(validated.capabilities, 0);
    }

    #[test]
    fn malformed_plugin_table_is_rejected() {
        let malformed = PluginApi {
            header: ApiHeader {
                size: core::mem::size_of::<ApiHeader>() as u32,
                abi_version: ABI_VERSION,
            },
            plugin_id: ByteSpan::EMPTY,
            capabilities: 0,
            plugin_context: std::ptr::null_mut(),
            shutdown: None,
            start_operation: Some(start),
            cancel_operation: Some(cancel),
        };
        assert!(validate_api(&malformed).is_err());
    }

    #[test]
    fn null_required_plugin_functions_are_rejected() {
        let malformed_start = PluginApi {
            header: ApiHeader::for_type::<PluginApi>(),
            plugin_id: ByteSpan::from_slice(ID),
            capabilities: 0,
            plugin_context: std::ptr::null_mut(),
            shutdown: None,
            start_operation: None,
            cancel_operation: Some(cancel),
        };
        assert!(matches!(
            validate_api(&malformed_start),
            Err(HostError::MalformedPlugin("start_operation is null"))
        ));

        let malformed_cancel = PluginApi {
            start_operation: Some(start),
            cancel_operation: None,
            ..malformed_start
        };
        assert!(matches!(
            validate_api(&malformed_cancel),
            Err(HostError::MalformedPlugin("cancel_operation is null"))
        ));
    }
}
