//! Safe Rust authoring boundary for the Aardvark C ABI.
//!
//! [`AbiAdapter`] owns operation threads, cancellation tokens, panic
//! containment, and the exactly-once completion rule. Plugin implementations
//! only handle owned Rust values.

use std::{
    collections::HashMap,
    error::Error,
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use aardvark_plugin_api::{
    ApiHeader, ByteSpan, CancelOperationFn, CompletionCallback, OperationCallbacks,
    OperationHandle, OperationKind, OperationRequest, PluginApi, Progress, ProgressUnit,
    StartOperationFn, Status,
};

#[derive(Clone, Debug)]
struct RawRequest {
    pub kind: OperationKind,
    pub payload_version: u32,
    pub payload: Vec<u8>,
}

pub struct PluginError {
    status: Status,
    message: String,
    source: Option<Box<dyn Error + Send + Sync>>,
}

impl PluginError {
    pub fn new(status: Status, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            source: None,
        }
    }

    pub fn with_source(
        status: Status,
        message: impl Into<String>,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            status,
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(Status::INVALID_ARGUMENT, message)
    }

    pub fn status(&self) -> Status {
        self.status
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl fmt::Debug for PluginError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PluginError")
            .field("status", &self.status)
            .field("message", &self.message)
            .field("source", &self.source)
            .finish()
    }
}

impl Error for PluginError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn Error + 'static))
    }
}

#[derive(Clone, Debug, Default)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub fn check(&self) -> Result<(), PluginError> {
        if self.is_cancelled() {
            Err(PluginError::new(
                Status::CANCELLED,
                "operation was cancelled",
            ))
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy)]
struct CallbackCopy {
    context: usize,
    progress: Option<aardvark_plugin_api::ProgressCallback>,
    complete: CompletionCallback,
}

struct CallbackLifecycle {
    callbacks: CallbackCopy,
    handle: OperationHandle,
    active: Mutex<bool>,
}

impl CallbackLifecycle {
    #[allow(unsafe_code)]
    fn progress(&self, value: Progress) {
        let active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*active {
            return;
        }
        if let Some(callback) = self.callbacks.progress {
            // SAFETY: The ABI contract keeps the context alive through
            // completion. Holding `active` serializes this call before finish.
            unsafe { callback(self.callbacks.context as *mut _, self.handle, value) };
        }
    }

    #[allow(unsafe_code)]
    fn finish(&self, status: Status, payload: &[u8], error: &[u8]) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*active {
            return;
        }
        // Disable reporters before entering completion. The mutex remains held
        // until the callback returns, establishing a total callback order.
        *active = false;
        // SAFETY: This is the one completion invocation for an accepted
        // operation. Spans remain valid for the callback duration.
        unsafe {
            (self.callbacks.complete)(
                self.callbacks.context as *mut _,
                self.handle,
                status,
                ByteSpan::from_slice(payload),
                ByteSpan::from_slice(error),
            )
        };
    }
}

#[derive(Clone)]
pub struct Reporter {
    lifecycle: Arc<CallbackLifecycle>,
}

impl Reporter {
    pub fn noop() -> Self {
        #[allow(unsafe_code)]
        unsafe extern "C" fn complete(
            _context: *mut core::ffi::c_void,
            _handle: OperationHandle,
            _status: Status,
            _payload: ByteSpan,
            _error: ByteSpan,
        ) {
        }

        Self {
            lifecycle: Arc::new(CallbackLifecycle {
                callbacks: CallbackCopy {
                    context: 0,
                    progress: None,
                    complete,
                },
                handle: 0,
                active: Mutex::new(true),
            }),
        }
    }

    pub fn progress(&self, completed: u64, total: Option<u64>, unit: ProgressUnit) {
        self.lifecycle.progress(Progress {
            completed,
            total: total.unwrap_or(0),
            unit,
            _reserved: 0,
        });
    }
}

trait RawPlugin: Send + Sync + 'static {
    fn run(
        &self,
        request: RawRequest,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<Vec<u8>, PluginError>;
}

/// Native-plugin implementation interface for Location domain operations.
///
/// The ABI adapter owns operation numbers, payload versions, positional
/// fields, and result encoding. Implementations receive only owned,
/// domain-shaped values.
pub trait TypedLocationPlugin: Send + Sync + 'static {
    fn run(
        &self,
        request: typed::LocationRequest,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<typed::LocationResult, PluginError>;
}

/// Native-plugin implementation interface for archive domain operations.
///
/// The ABI adapter owns operation numbers, payload versions, positional
/// fields, native-path translation, and result encoding. Implementations
/// receive only owned, domain-shaped values.
pub trait TypedArchivePlugin: Send + Sync + 'static {
    fn run(
        &self,
        request: typed::ArchiveRequest,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<typed::ArchiveResult, PluginError>;
}

struct TypedLocationPluginAdapter<T>(T);

impl<T: TypedLocationPlugin> RawPlugin for TypedLocationPluginAdapter<T> {
    fn run(
        &self,
        request: RawRequest,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<Vec<u8>, PluginError> {
        let typed::Request::Location(request) = typed::Request::from_raw(request)? else {
            return Err(PluginError::new(
                Status::UNSUPPORTED,
                "unsupported Location operation",
            ));
        };
        typed::OperationResult::Location(self.0.run(request, cancellation, reporter)?).to_raw()
    }
}

struct TypedArchivePluginAdapter<T>(T);

impl<T: TypedArchivePlugin> RawPlugin for TypedArchivePluginAdapter<T> {
    fn run(
        &self,
        request: RawRequest,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<Vec<u8>, PluginError> {
        let typed::Request::Archive(request) = typed::Request::from_raw(request)? else {
            return Err(PluginError::new(
                Status::UNSUPPORTED,
                "unsupported archive operation",
            ));
        };
        typed::OperationResult::Archive(self.0.run(request, cancellation, reporter)?).to_raw()
    }
}

/// Process-lifetime ABI adapter. Native libraries are intentionally never
/// unloaded, matching the host's no-hot-unload policy.
pub struct AbiAdapter {
    api: PluginApi,
    plugin: Arc<dyn RawPlugin>,
    operations: Arc<Mutex<HashMap<OperationHandle, CancellationToken>>>,
    next_handle: AtomicU64,
}

impl AbiAdapter {
    /// Leak an adapter and return its immutable ABI table.
    ///
    /// Calling this once from the versioned entry point is the intended use.
    fn export(plugin_id: &str, capabilities: u64, plugin: impl RawPlugin) -> *const PluginApi {
        let id: &'static [u8] = Box::leak(plugin_id.as_bytes().to_vec().into_boxed_slice());
        let mut adapter = Box::new(Self {
            api: PluginApi {
                header: ApiHeader::for_type::<PluginApi>(),
                plugin_id: ByteSpan::from_slice(id),
                capabilities,
                plugin_context: std::ptr::null_mut(),
                shutdown: Some(Self::shutdown),
                start_operation: Some(Self::start_operation as StartOperationFn),
                cancel_operation: Some(Self::cancel_operation as CancelOperationFn),
            },
            plugin: Arc::new(plugin),
            operations: Arc::new(Mutex::new(HashMap::new())),
            next_handle: AtomicU64::new(1),
        });
        adapter.api.plugin_context = (&mut *adapter as *mut Self).cast();
        &Box::leak(adapter).api
    }

    /// Leak an adapter that translates the stable C ABI to typed built-in
    /// requests and results before calling the plugin implementation.
    pub fn export_typed_location(
        plugin_id: &str,
        capabilities: u64,
        plugin: impl TypedLocationPlugin,
    ) -> *const PluginApi {
        Self::export(plugin_id, capabilities, TypedLocationPluginAdapter(plugin))
    }

    /// Leak an adapter that translates stable archive ABI operations to typed
    /// requests and results before calling the plugin implementation.
    pub fn export_typed_archive(
        plugin_id: &str,
        capabilities: u64,
        plugin: impl TypedArchivePlugin,
    ) -> *const PluginApi {
        Self::export(plugin_id, capabilities, TypedArchivePluginAdapter(plugin))
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn start_operation(
        context: *mut core::ffi::c_void,
        request: *const OperationRequest,
        callbacks: *const OperationCallbacks,
        handle_out: *mut OperationHandle,
    ) -> Status {
        match catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: This function validates nulls before creating references.
            unsafe { Self::start_operation_inner(context, request, callbacks, handle_out) }
        })) {
            Ok(status) => status,
            Err(_) => Status::PLUGIN_PANICKED,
        }
    }

    #[allow(unsafe_code)]
    unsafe fn start_operation_inner(
        context: *mut core::ffi::c_void,
        request: *const OperationRequest,
        callbacks: *const OperationCallbacks,
        handle_out: *mut OperationHandle,
    ) -> Status {
        if context.is_null() || request.is_null() || callbacks.is_null() || handle_out.is_null() {
            return Status::INVALID_ARGUMENT;
        }
        // SAFETY: Non-null pointers are supplied for this call by the host.
        let adapter = unsafe { &*(context.cast::<Self>()) };
        // SAFETY: Every request/callback structure begins with a readable
        // universal header. Validate the advertised size before forming a
        // reference to either full structure.
        let request_header = unsafe { &*request.cast::<ApiHeader>() };
        // SAFETY: Same prefix contract as `request_header`.
        let callbacks_header = unsafe { &*callbacks.cast::<ApiHeader>() };
        if !request_header.supports(core::mem::size_of::<OperationRequest>() as u32)
            || !callbacks_header.supports(core::mem::size_of::<OperationCallbacks>() as u32)
        {
            return Status::INCOMPATIBLE_ABI;
        }
        // SAFETY: The validated sizes cover both complete structures, and they
        // are borrowed only for this call.
        let request = unsafe { &*request };
        // SAFETY: The validated size covers the complete callback structure.
        let callbacks = unsafe { &*callbacks };
        let Some(complete) = callbacks.complete else {
            return Status::INVALID_ARGUMENT;
        };
        if request.payload.len != 0 && request.payload.ptr.is_null() {
            return Status::INVALID_ARGUMENT;
        }
        let payload = if request.payload.len == 0 {
            Vec::new()
        } else {
            // SAFETY: The host promises a readable span for this call; copy it
            // before returning so the worker never borrows host memory.
            unsafe { std::slice::from_raw_parts(request.payload.ptr, request.payload.len).to_vec() }
        };
        let handle = adapter.next_handle.fetch_add(1, Ordering::Relaxed);
        if handle == 0 {
            return Status::INTERNAL;
        }
        let cancellation = CancellationToken::default();
        adapter
            .operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(handle, cancellation.clone());
        let plugin = Arc::clone(&adapter.plugin);
        let operations = Arc::clone(&adapter.operations);
        let callback_copy = CallbackCopy {
            context: callbacks.context as usize,
            progress: callbacks.progress,
            complete,
        };
        let lifecycle = Arc::new(CallbackLifecycle {
            callbacks: callback_copy,
            handle,
            active: Mutex::new(true),
        });
        let owned_request = RawRequest {
            kind: request.kind,
            payload_version: request.payload_version,
            payload,
        };
        let thread = std::thread::Builder::new()
            .name(format!("aardvark-plugin-{handle}"))
            .spawn(move || {
                let reporter = Reporter {
                    lifecycle: Arc::clone(&lifecycle),
                };
                let result = catch_unwind(AssertUnwindSafe(|| {
                    plugin.run(owned_request, cancellation, reporter)
                }));
                operations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&handle);
                let (status, payload, error) = match result {
                    Ok(Ok(payload)) => (Status::OK, payload, Vec::new()),
                    Ok(Err(error)) => (error.status(), Vec::new(), error.to_string().into_bytes()),
                    Err(_) => (
                        Status::PLUGIN_PANICKED,
                        Vec::new(),
                        b"plugin panicked".to_vec(),
                    ),
                };
                lifecycle.finish(status, &payload, &error);
            });
        if thread.is_err() {
            adapter
                .operations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&handle);
            return Status::INTERNAL;
        }
        // SAFETY: Checked non-null; host owns this out pointer for the call.
        unsafe { *handle_out = handle };
        Status::OK
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn cancel_operation(
        context: *mut core::ffi::c_void,
        handle: OperationHandle,
    ) -> Status {
        match catch_unwind(AssertUnwindSafe(|| {
            if context.is_null() || handle == 0 {
                return Status::INVALID_ARGUMENT;
            }
            // SAFETY: Context was installed from a leaked Self.
            let adapter = unsafe { &*(context.cast::<Self>()) };
            let operations = adapter
                .operations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(token) = operations.get(&handle) else {
                return Status::INVALID_ARGUMENT;
            };
            token.cancel();
            Status::OK
        })) {
            Ok(status) => status,
            Err(_) => Status::PLUGIN_PANICKED,
        }
    }

    #[allow(unsafe_code)]
    unsafe extern "C" fn shutdown(context: *mut core::ffi::c_void) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if context.is_null() {
                return;
            }
            // SAFETY: Context was installed from a leaked Self.
            let adapter = unsafe { &*(context.cast::<Self>()) };
            for token in adapter
                .operations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .values()
            {
                token.cancel();
            }
        }));
    }
}

/// Length-prefixed field codec for interface payloads.
mod wire {
    use super::PluginError;

    pub fn encode(fields: &[&[u8]]) -> Result<Vec<u8>, PluginError> {
        let mut output = Vec::new();
        output.extend_from_slice(
            &u32::try_from(fields.len())
                .map_err(|_| PluginError::invalid("too many request fields"))?
                .to_le_bytes(),
        );
        for field in fields {
            output.extend_from_slice(
                &u32::try_from(field.len())
                    .map_err(|_| PluginError::invalid("request field is too large"))?
                    .to_le_bytes(),
            );
            output.extend_from_slice(field);
        }
        Ok(output)
    }

    pub fn decode(input: &[u8]) -> Result<Vec<&[u8]>, PluginError> {
        let mut cursor = 0;
        let count = read_u32(input, &mut cursor)? as usize;
        let mut fields = Vec::with_capacity(count.min(32));
        if count > 65_536 {
            return Err(PluginError::invalid("request has too many fields"));
        }
        for _ in 0..count {
            let len = read_u32(input, &mut cursor)? as usize;
            let end = cursor
                .checked_add(len)
                .ok_or_else(|| PluginError::invalid("request length overflow"))?;
            let field = input
                .get(cursor..end)
                .ok_or_else(|| PluginError::invalid("truncated request field"))?;
            fields.push(field);
            cursor = end;
        }
        if cursor != input.len() {
            return Err(PluginError::invalid("trailing bytes in request"));
        }
        Ok(fields)
    }

    fn read_u32(input: &[u8], cursor: &mut usize) -> Result<u32, PluginError> {
        let end = cursor
            .checked_add(4)
            .ok_or_else(|| PluginError::invalid("request length overflow"))?;
        let bytes: [u8; 4] = input
            .get(*cursor..end)
            .ok_or_else(|| PluginError::invalid("truncated request"))?
            .try_into()
            .expect("slice length was checked");
        *cursor = end;
        Ok(u32::from_le_bytes(bytes))
    }
}

/// Typed contracts for the built-in native-plugin operations.
///
/// This module is the authoring interface at the native ABI seam. It owns
/// domain-shaped requests and results; the adapter keeps ABI operation numbers,
/// positional fields, payload versions, native-path encoding, and validation
/// inside its implementation. Rust values never cross the C ABI.
pub mod typed {
    use std::{
        fmt,
        path::{Path, PathBuf},
    };

    use aardvark_plugin_api::{FieldKind, OperationKind, Status, operation};
    use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

    use super::{PluginError, RawRequest, wire};

    /// Largest built-in interface payload accepted by the typed seam.
    pub const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum Request {
        Location(LocationRequest),
        Archive(ArchiveRequest),
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum ArchiveRequest {
        Browse {
            archive: PathBuf,
        },
        Extract {
            archive: PathBuf,
            destination: PathBuf,
        },
        Create {
            source: PathBuf,
            archive: PathBuf,
        },
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum LocationRequest {
        Connect {
            connection: LocationConnection,
        },
        Browse {
            connection: LocationConnection,
            path: String,
        },
        /// Browse through the additive `location.v1` typed-entry contract.
        BrowseEntries {
            connection: LocationConnection,
            path: String,
        },
        Download {
            connection: LocationConnection,
            remote: String,
            local: PathBuf,
        },
        Upload {
            connection: LocationConnection,
            local: PathBuf,
            remote: String,
        },
        Rename {
            connection: LocationConnection,
            from: String,
            to: String,
        },
        Delete {
            connection: LocationConnection,
            path: String,
            kind: DeleteKind,
        },
    }

    #[derive(Clone, Eq, PartialEq)]
    pub struct LocationConnection {
        pub host: String,
        pub port: u16,
        pub security: Security,
        pub mode: DataMode,
        pub username: Credential,
        pub password: Credential,
        pub additional_trust_root: Vec<u8>,
    }

    /// A credential string whose allocation is cleared before release.
    #[derive(Clone, Default, Eq, PartialEq)]
    pub struct Credential(Zeroizing<String>);

    impl Credential {
        pub fn as_str(&self) -> &str {
            self.0.as_str()
        }
    }

    impl From<String> for Credential {
        fn from(value: String) -> Self {
            Self(Zeroizing::new(value))
        }
    }

    impl From<&str> for Credential {
        fn from(value: &str) -> Self {
            Self::from(value.to_owned())
        }
    }

    impl AsRef<str> for Credential {
        fn as_ref(&self) -> &str {
            self.as_str()
        }
    }

    impl Zeroize for Credential {
        fn zeroize(&mut self) {
            self.0.zeroize();
        }
    }

    impl ZeroizeOnDrop for Credential {}

    impl fmt::Debug for Credential {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("<redacted>")
        }
    }

    impl fmt::Debug for LocationConnection {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter
                .debug_struct("LocationConnection")
                .field("host", &self.host)
                .field("port", &self.port)
                .field("security", &self.security)
                .field("mode", &self.mode)
                .field("username", &"<redacted>")
                .field("password", &"<redacted>")
                .field("additional_trust_root", &self.additional_trust_root)
                .finish()
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum Security {
        Plain,
        ExplicitTls,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum DataMode {
        Passive,
        Active,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum DeleteKind {
        File,
        Directory,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum OperationResult {
        Location(LocationResult),
        Archive(ArchiveResult),
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum LocationResult {
        Connected { display_name: String },
        Browse { entries: Vec<String> },
        BrowseEntries { entries: Vec<LocationEntry> },
        Completed,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct LocationEntry {
        pub name: String,
        pub kind: LocationEntryKind,
        pub size: u64,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum LocationEntryKind {
        File,
        Directory,
        Symlink,
        Other,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum ArchiveResult {
        Browse { entries: Vec<ArchiveEntry> },
        Completed,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct ArchiveEntry {
        pub path: PathBuf,
        pub kind: ArchiveEntryKind,
        pub size: u64,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum ArchiveEntryKind {
        File,
        Directory,
    }

    impl Request {
        pub(crate) fn to_raw(&self) -> Result<RawRequest, PluginError> {
            preflight_request(self)?;
            let (kind, mut fields) = match self {
                Self::Location(request) => encode_location_request(request)?,
                Self::Archive(ArchiveRequest::Browse { archive }) => (
                    OperationKind::ARCHIVE_BROWSE,
                    vec![encode_native_path(archive)?],
                ),
                Self::Archive(ArchiveRequest::Extract {
                    archive,
                    destination,
                }) => (
                    OperationKind::ARCHIVE_EXTRACT,
                    vec![
                        encode_native_path(archive)?,
                        encode_native_path(destination)?,
                    ],
                ),
                Self::Archive(ArchiveRequest::Create { source, archive }) => (
                    OperationKind::ARCHIVE_CREATE,
                    vec![encode_native_path(source)?, encode_native_path(archive)?],
                ),
            };
            let field_refs = fields.iter().map(Vec::as_slice).collect::<Vec<_>>();
            let payload_version = match self {
                Self::Location(LocationRequest::BrowseEntries { .. }) => 1,
                _ => 0,
            };
            validate_schema(kind, payload_version, field_refs.len())?;
            let encoded = wire::encode(&field_refs);
            drop(field_refs);
            // The location fields can contain a password. Keep only the raw
            // payload returned to the caller; scrub translation temporaries.
            for field in &mut fields {
                field.fill(0);
            }
            let mut payload = Zeroizing::new(encoded?);
            enforce_payload_limit(payload.len())?;
            Ok(RawRequest {
                kind,
                payload_version,
                payload: std::mem::take(&mut *payload),
            })
        }

        pub(crate) fn from_raw(mut raw: RawRequest) -> Result<Self, PluginError> {
            let result = (|| {
                let Some(metadata) = operation::metadata(raw.kind) else {
                    return Err(PluginError::new(
                        Status::UNSUPPORTED,
                        "unsupported native-plugin operation",
                    ));
                };
                let typed_browse =
                    raw.kind == OperationKind::LOCATION_BROWSE && raw.payload_version == 1;
                if raw.payload_version != metadata.payload_version && !typed_browse {
                    return Err(PluginError::new(
                        Status::UNSUPPORTED,
                        "unsupported native-plugin payload version",
                    ));
                }
                enforce_payload_limit(raw.payload.len())?;
                let fields = wire::decode(&raw.payload)?;
                validate_schema(raw.kind, raw.payload_version, fields.len())?;
                let fields = validate_schema_fields(raw.kind, &fields)?;
                if raw.kind == OperationKind::ARCHIVE_BROWSE {
                    Ok(Self::Archive(ArchiveRequest::Browse {
                        archive: expect_native_path(fields.into_iter().next())?,
                    }))
                } else if raw.kind == OperationKind::ARCHIVE_EXTRACT {
                    let mut fields = fields.into_iter();
                    Ok(Self::Archive(ArchiveRequest::Extract {
                        archive: expect_native_path(fields.next())?,
                        destination: expect_native_path(fields.next())?,
                    }))
                } else if raw.kind == OperationKind::ARCHIVE_CREATE {
                    let mut fields = fields.into_iter();
                    Ok(Self::Archive(ArchiveRequest::Create {
                        source: expect_native_path(fields.next())?,
                        archive: expect_native_path(fields.next())?,
                    }))
                } else if matches!(
                    raw.kind,
                    OperationKind::LOCATION_CONNECT
                        | OperationKind::LOCATION_BROWSE
                        | OperationKind::LOCATION_DOWNLOAD
                        | OperationKind::LOCATION_UPLOAD
                        | OperationKind::LOCATION_RENAME
                        | OperationKind::LOCATION_DELETE
                ) {
                    decode_location_request(raw.kind, raw.payload_version, fields)
                        .map(Self::Location)
                } else {
                    unreachable!("operation kind was validated before payload decoding")
                }
            })();
            // Raw location payloads can contain credentials. Scrub the owned
            // ABI copy after translating it, on both success and failure.
            raw.payload.fill(0);
            result
        }
    }

    impl OperationResult {
        pub(crate) fn to_raw(&self) -> Result<Vec<u8>, PluginError> {
            preflight_result(self)?;
            let payload = match self {
                Self::Location(LocationResult::Connected { display_name }) => {
                    wire::encode(&[display_name.as_bytes()])?
                }
                Self::Location(LocationResult::Browse { entries }) => {
                    let fields = entries.iter().map(String::as_bytes).collect::<Vec<_>>();
                    wire::encode(&fields)?
                }
                Self::Location(LocationResult::BrowseEntries { entries }) => {
                    encode_location_entries(entries)?
                }
                Self::Location(LocationResult::Completed) => wire::encode(&[])?,
                Self::Archive(ArchiveResult::Browse { entries }) => {
                    encode_archive_entries(entries)?
                }
                Self::Archive(ArchiveResult::Completed) => Vec::new(),
            };
            enforce_payload_limit(payload.len())?;
            Ok(payload)
        }

        pub(crate) fn from_raw(request: &Request, payload: Vec<u8>) -> Result<Self, PluginError> {
            enforce_payload_limit(payload.len())?;
            match request {
                Request::Location(LocationRequest::Connect { .. }) => {
                    let fields = wire::decode(&payload)?;
                    require_fields(&fields, 1, "location connect result")?;
                    Ok(Self::Location(LocationResult::Connected {
                        display_name: utf8(fields[0], "location display name")?,
                    }))
                }
                Request::Location(LocationRequest::Browse { .. }) => {
                    let fields = wire::decode(&payload)?;
                    let entries = fields
                        .into_iter()
                        .map(|field| utf8(field, "location browse entry"))
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(Self::Location(LocationResult::Browse { entries }))
                }
                Request::Location(LocationRequest::BrowseEntries { .. }) => {
                    decode_location_entries(&payload)
                        .map(|entries| Self::Location(LocationResult::BrowseEntries { entries }))
                }
                Request::Location(
                    LocationRequest::Download { .. }
                    | LocationRequest::Upload { .. }
                    | LocationRequest::Rename { .. }
                    | LocationRequest::Delete { .. },
                ) => {
                    let fields = wire::decode(&payload)?;
                    require_fields(&fields, 0, "location completion result")?;
                    Ok(Self::Location(LocationResult::Completed))
                }
                Request::Archive(ArchiveRequest::Browse { .. }) => decode_archive_entries(&payload)
                    .map(|entries| Self::Archive(ArchiveResult::Browse { entries })),
                Request::Archive(
                    ArchiveRequest::Extract { .. } | ArchiveRequest::Create { .. },
                ) => {
                    if !payload.is_empty() {
                        return Err(PluginError::invalid(
                            "archive completion result must be empty",
                        ));
                    }
                    Ok(Self::Archive(ArchiveResult::Completed))
                }
            }
        }
    }

    fn encode_archive_entries(entries: &[ArchiveEntry]) -> Result<Vec<u8>, PluginError> {
        let mut owned = Vec::with_capacity(entries.len().saturating_mul(3));
        for entry in entries {
            owned.push(encode_native_path(&entry.path)?);
            owned.push(vec![match entry.kind {
                ArchiveEntryKind::File => 0,
                ArchiveEntryKind::Directory => 1,
            }]);
            owned.push(entry.size.to_le_bytes().to_vec());
        }
        let fields = owned.iter().map(Vec::as_slice).collect::<Vec<_>>();
        wire::encode(&fields)
    }

    fn preflight_request(request: &Request) -> Result<(), PluginError> {
        let mut size = PayloadSize::new();
        match request {
            Request::Location(request) => {
                let connection = match request {
                    LocationRequest::Connect { connection }
                    | LocationRequest::Browse { connection, .. }
                    | LocationRequest::BrowseEntries { connection, .. }
                    | LocationRequest::Download { connection, .. }
                    | LocationRequest::Upload { connection, .. }
                    | LocationRequest::Rename { connection, .. }
                    | LocationRequest::Delete { connection, .. } => connection,
                };
                size.add_connection(connection)?;
                match request {
                    LocationRequest::Connect { .. } => {}
                    LocationRequest::Browse { path, .. } => {
                        validate_command(path, "browse path")?;
                        size.add(path.len())?;
                    }
                    LocationRequest::BrowseEntries { path, .. } => {
                        validate_command(path, "browse path")?;
                        size.add(path.len())?;
                    }
                    LocationRequest::Download { remote, local, .. } => {
                        validate_command(remote, "remote path")?;
                        size.add(remote.len())?;
                        size.add(native_path_len(local)?)?;
                    }
                    LocationRequest::Upload { local, remote, .. } => {
                        size.add(native_path_len(local)?)?;
                        validate_command(remote, "remote path")?;
                        size.add(remote.len())?;
                    }
                    LocationRequest::Rename { from, to, .. } => {
                        validate_command(from, "source path")?;
                        size.add(from.len())?;
                        validate_command(to, "destination path")?;
                        size.add(to.len())?;
                    }
                    LocationRequest::Delete { path, kind, .. } => {
                        validate_command(path, "delete path")?;
                        size.add(path.len())?;
                        size.add(match kind {
                            DeleteKind::File => b"file".len(),
                            DeleteKind::Directory => b"directory".len(),
                        })?;
                    }
                }
            }
            Request::Archive(ArchiveRequest::Browse { archive }) => {
                size.add(native_path_len(archive)?)?;
            }
            Request::Archive(ArchiveRequest::Extract {
                archive,
                destination,
            }) => {
                size.add(native_path_len(archive)?)?;
                size.add(native_path_len(destination)?)?;
            }
            Request::Archive(ArchiveRequest::Create { source, archive }) => {
                size.add(native_path_len(source)?)?;
                size.add(native_path_len(archive)?)?;
            }
        }
        Ok(())
    }

    fn preflight_result(result: &OperationResult) -> Result<(), PluginError> {
        match result {
            OperationResult::Location(LocationResult::Connected { display_name }) => {
                let mut size = PayloadSize::new();
                size.add(display_name.len())
            }
            OperationResult::Location(LocationResult::Browse { entries }) => {
                let mut size = PayloadSize::new();
                for entry in entries {
                    size.add(entry.len())?;
                }
                Ok(())
            }
            OperationResult::Location(LocationResult::BrowseEntries { entries }) => {
                let mut size = PayloadSize::new();
                for entry in entries {
                    size.add(entry.name.len())?;
                    size.add(1)?;
                    size.add(8)?;
                }
                Ok(())
            }
            OperationResult::Location(LocationResult::Completed) => PayloadSize::new().finish(),
            OperationResult::Archive(ArchiveResult::Browse { entries }) => {
                let mut size = PayloadSize::new();
                for entry in entries {
                    size.add(native_path_len(&entry.path)?)?;
                    size.add(1)?;
                    size.add(8)?;
                }
                Ok(())
            }
            OperationResult::Archive(ArchiveResult::Completed) => Ok(()),
        }
    }

    struct PayloadSize {
        bytes: usize,
    }

    impl PayloadSize {
        fn new() -> Self {
            Self { bytes: 4 }
        }

        fn add(&mut self, field_len: usize) -> Result<(), PluginError> {
            self.bytes = self
                .bytes
                .checked_add(4)
                .and_then(|bytes| bytes.checked_add(field_len))
                .ok_or_else(payload_too_large)?;
            self.finish()
        }

        fn add_connection(&mut self, connection: &LocationConnection) -> Result<(), PluginError> {
            if connection.host.is_empty() {
                return Err(PluginError::invalid("host is empty"));
            }
            validate_command(&connection.host, "host")?;
            validate_command(connection.username.as_str(), "username")?;
            validate_command(connection.password.as_str(), "password")?;
            self.add(connection.host.len())?;
            self.add(connection.port.to_string().len())?;
            self.add(match connection.security {
                Security::Plain => b"ftp".len(),
                Security::ExplicitTls => b"ftps".len(),
            })?;
            self.add(match connection.mode {
                DataMode::Passive => b"passive".len(),
                DataMode::Active => b"active".len(),
            })?;
            self.add(connection.username.as_str().len())?;
            self.add(connection.password.as_str().len())?;
            self.add(connection.additional_trust_root.len())
        }

        fn finish(&self) -> Result<(), PluginError> {
            enforce_payload_limit(self.bytes)
        }
    }

    fn payload_too_large() -> PluginError {
        PluginError::new(
            Status::RESOURCE_LIMIT,
            "native-plugin payload exceeds 16 MiB limit",
        )
    }

    fn decode_archive_entries(payload: &[u8]) -> Result<Vec<ArchiveEntry>, PluginError> {
        let fields = wire::decode(payload)?;
        if !fields.len().is_multiple_of(3) {
            return Err(PluginError::invalid(
                "archive browse result fields must form entry triples",
            ));
        }
        fields
            .chunks_exact(3)
            .map(|entry| {
                let kind = match entry[1] {
                    [0] => ArchiveEntryKind::File,
                    [1] => ArchiveEntryKind::Directory,
                    _ => {
                        return Err(PluginError::invalid("archive entry kind must be 0 or 1"));
                    }
                };
                let size = u64::from_le_bytes(
                    entry[2]
                        .try_into()
                        .map_err(|_| PluginError::invalid("archive entry size must be 8 bytes"))?,
                );
                Ok(ArchiveEntry {
                    path: decode_native_path(entry[0])?,
                    kind,
                    size,
                })
            })
            .collect()
    }

    fn encode_location_entries(entries: &[LocationEntry]) -> Result<Vec<u8>, PluginError> {
        let mut owned = Vec::with_capacity(entries.len().saturating_mul(3));
        for entry in entries {
            validate_command(&entry.name, "location entry name")?;
            if entry.name.is_empty() || entry.name.contains('/') {
                return Err(PluginError::invalid("invalid location entry name"));
            }
            owned.push(entry.name.as_bytes().to_vec());
            owned.push(vec![match entry.kind {
                LocationEntryKind::File => 0,
                LocationEntryKind::Directory => 1,
                LocationEntryKind::Symlink => 2,
                LocationEntryKind::Other => 3,
            }]);
            owned.push(entry.size.to_le_bytes().to_vec());
        }
        let fields = owned.iter().map(Vec::as_slice).collect::<Vec<_>>();
        wire::encode(&fields)
    }

    fn decode_location_entries(payload: &[u8]) -> Result<Vec<LocationEntry>, PluginError> {
        let fields = wire::decode(payload)?;
        if !fields.len().is_multiple_of(3) {
            return Err(PluginError::invalid(
                "location browse result fields must form entry triples",
            ));
        }
        fields
            .chunks_exact(3)
            .map(|entry| {
                let name = command_string(entry[0], "location entry name")?;
                if name.is_empty() || name.contains('/') {
                    return Err(PluginError::invalid("invalid location entry name"));
                }
                let kind = match entry[1] {
                    [0] => LocationEntryKind::File,
                    [1] => LocationEntryKind::Directory,
                    [2] => LocationEntryKind::Symlink,
                    [3] => LocationEntryKind::Other,
                    _ => {
                        return Err(PluginError::invalid(
                            "location entry kind must be between 0 and 3",
                        ));
                    }
                };
                let size =
                    u64::from_le_bytes(entry[2].try_into().map_err(|_| {
                        PluginError::invalid("location entry size must be 8 bytes")
                    })?);
                Ok(LocationEntry { name, kind, size })
            })
            .collect()
    }

    fn encode_location_request(
        request: &LocationRequest,
    ) -> Result<(OperationKind, Vec<Vec<u8>>), PluginError> {
        let (kind, connection, trailing) = match request {
            LocationRequest::Connect { connection } => {
                (OperationKind::LOCATION_CONNECT, connection, Vec::new())
            }
            LocationRequest::Browse { connection, path } => (
                OperationKind::LOCATION_BROWSE,
                connection,
                vec![remote_bytes(path, "browse path")?],
            ),
            LocationRequest::BrowseEntries { connection, path } => (
                OperationKind::LOCATION_BROWSE,
                connection,
                vec![remote_bytes(path, "browse path")?],
            ),
            LocationRequest::Download {
                connection,
                remote,
                local,
            } => (
                OperationKind::LOCATION_DOWNLOAD,
                connection,
                vec![
                    remote_bytes(remote, "remote path")?,
                    encode_native_path(local)?,
                ],
            ),
            LocationRequest::Upload {
                connection,
                local,
                remote,
            } => (
                OperationKind::LOCATION_UPLOAD,
                connection,
                vec![
                    encode_native_path(local)?,
                    remote_bytes(remote, "remote path")?,
                ],
            ),
            LocationRequest::Rename {
                connection,
                from,
                to,
            } => (
                OperationKind::LOCATION_RENAME,
                connection,
                vec![
                    remote_bytes(from, "source path")?,
                    remote_bytes(to, "destination path")?,
                ],
            ),
            LocationRequest::Delete {
                connection,
                path,
                kind,
            } => (
                OperationKind::LOCATION_DELETE,
                connection,
                vec![
                    remote_bytes(path, "delete path")?,
                    match kind {
                        DeleteKind::File => b"file".to_vec(),
                        DeleteKind::Directory => b"directory".to_vec(),
                    },
                ],
            ),
        };
        let mut fields = encode_connection(connection)?;
        fields.extend(trailing);
        Ok((kind, fields))
    }

    fn encode_connection(connection: &LocationConnection) -> Result<Vec<Vec<u8>>, PluginError> {
        if connection.host.is_empty() {
            return Err(PluginError::invalid("host is empty"));
        }
        let host = command_bytes(&connection.host, "host")?;
        validate_command(connection.username.as_str(), "username")?;
        validate_command(connection.password.as_str(), "password")?;
        let username = connection.username.as_str().as_bytes().to_vec();
        let password = connection.password.as_str().as_bytes().to_vec();
        Ok(vec![
            host,
            connection.port.to_string().into_bytes(),
            match connection.security {
                Security::Plain => b"ftp".to_vec(),
                Security::ExplicitTls => b"ftps".to_vec(),
            },
            match connection.mode {
                DataMode::Passive => b"passive".to_vec(),
                DataMode::Active => b"active".to_vec(),
            },
            username,
            password,
            connection.additional_trust_root.clone(),
        ])
    }

    fn decode_location_request(
        kind: OperationKind,
        payload_version: u32,
        fields: Vec<ValidatedField>,
    ) -> Result<LocationRequest, PluginError> {
        let mut fields = fields.into_iter();
        let connection = decode_connection(&mut fields)?;
        if kind == OperationKind::LOCATION_CONNECT {
            Ok(LocationRequest::Connect { connection })
        } else if kind == OperationKind::LOCATION_BROWSE {
            let path = expect_text(fields.next())?;
            if payload_version == 1 {
                Ok(LocationRequest::BrowseEntries { connection, path })
            } else {
                Ok(LocationRequest::Browse { connection, path })
            }
        } else if kind == OperationKind::LOCATION_DOWNLOAD {
            Ok(LocationRequest::Download {
                connection,
                remote: expect_text(fields.next())?,
                local: expect_native_path(fields.next())?,
            })
        } else if kind == OperationKind::LOCATION_UPLOAD {
            Ok(LocationRequest::Upload {
                connection,
                local: expect_native_path(fields.next())?,
                remote: expect_text(fields.next())?,
            })
        } else if kind == OperationKind::LOCATION_RENAME {
            Ok(LocationRequest::Rename {
                connection,
                from: expect_text(fields.next())?,
                to: expect_text(fields.next())?,
            })
        } else {
            Ok(LocationRequest::Delete {
                connection,
                path: expect_text(fields.next())?,
                kind: expect_delete_kind(fields.next())?,
            })
        }
    }

    fn decode_connection(
        fields: &mut impl Iterator<Item = ValidatedField>,
    ) -> Result<LocationConnection, PluginError> {
        let host = expect_text(fields.next())?;
        if host.is_empty() {
            return Err(PluginError::invalid("host is empty"));
        }
        Ok(LocationConnection {
            host,
            port: expect_port(fields.next())?,
            security: expect_security(fields.next())?,
            mode: expect_data_mode(fields.next())?,
            username: expect_credential(fields.next())?,
            password: expect_credential(fields.next())?,
            additional_trust_root: expect_bytes(fields.next())?,
        })
    }

    fn utf8(bytes: &[u8], name: &str) -> Result<String, PluginError> {
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| PluginError::invalid(format!("{name} is not UTF-8")))
    }

    fn command_bytes(value: &str, name: &str) -> Result<Vec<u8>, PluginError> {
        validate_command(value, name)?;
        Ok(value.as_bytes().to_vec())
    }

    fn command_string(bytes: &[u8], name: &str) -> Result<String, PluginError> {
        let value = utf8(bytes, name)?;
        validate_command(&value, name)?;
        Ok(value)
    }

    fn credential(bytes: &[u8], name: &str) -> Result<Credential, PluginError> {
        let value = std::str::from_utf8(bytes)
            .map_err(|_| PluginError::invalid(format!("{name} is not UTF-8")))?;
        validate_command(value, name)?;
        Ok(value.into())
    }

    fn remote_bytes(value: &str, name: &str) -> Result<Vec<u8>, PluginError> {
        command_bytes(value, name)
    }

    fn validate_command(value: &str, name: &str) -> Result<(), PluginError> {
        if value
            .as_bytes()
            .iter()
            .any(|byte| matches!(byte, 0 | b'\r' | b'\n'))
        {
            Err(PluginError::invalid(format!(
                "{name} contains an FTP command delimiter"
            )))
        } else {
            Ok(())
        }
    }

    fn require_fields(
        fields: &[&[u8]],
        expected: usize,
        operation: &str,
    ) -> Result<(), PluginError> {
        require_field_count(fields.len(), expected, operation)
    }

    fn validate_schema(
        kind: OperationKind,
        payload_version: u32,
        field_count: usize,
    ) -> Result<(), PluginError> {
        let metadata = operation::metadata(kind).ok_or_else(|| {
            PluginError::new(Status::UNSUPPORTED, "unsupported native-plugin operation")
        })?;
        if payload_version != metadata.payload_version
            && !(kind == OperationKind::LOCATION_BROWSE && payload_version == 1)
        {
            return Err(PluginError::new(
                Status::UNSUPPORTED,
                "unsupported native-plugin payload version",
            ));
        }
        require_field_count(field_count, metadata.fields.len(), metadata.interface)
    }

    enum ValidatedField {
        Text(String),
        Port(u16),
        Security(Security),
        DataMode(DataMode),
        Credential(Credential),
        Bytes(Vec<u8>),
        NativePath(PathBuf),
        DeleteKind(DeleteKind),
    }

    fn validate_schema_fields(
        kind: OperationKind,
        fields: &[&[u8]],
    ) -> Result<Vec<ValidatedField>, PluginError> {
        let metadata = operation::metadata(kind).expect("operation kind was validated");
        metadata
            .fields
            .iter()
            .zip(fields)
            .map(|(schema, bytes)| match schema.kind {
                FieldKind::Utf8 => utf8(bytes, schema.name).map(ValidatedField::Text),
                FieldKind::CommandText | FieldKind::RemotePath => {
                    command_string(bytes, schema.name).map(ValidatedField::Text)
                }
                FieldKind::U16 => utf8(bytes, schema.name)?
                    .parse::<u16>()
                    .map(ValidatedField::Port)
                    .map_err(|_| PluginError::invalid("invalid port")),
                FieldKind::Security => match *bytes {
                    b"ftp" => Ok(ValidatedField::Security(Security::Plain)),
                    b"ftps" => Ok(ValidatedField::Security(Security::ExplicitTls)),
                    _ => Err(PluginError::invalid("scheme must be ftp or ftps")),
                },
                FieldKind::DataMode => match *bytes {
                    b"passive" => Ok(ValidatedField::DataMode(DataMode::Passive)),
                    b"active" => Ok(ValidatedField::DataMode(DataMode::Active)),
                    _ => Err(PluginError::invalid("data mode must be passive or active")),
                },
                FieldKind::Credential => {
                    credential(bytes, schema.name).map(ValidatedField::Credential)
                }
                FieldKind::Bytes => Ok(ValidatedField::Bytes(bytes.to_vec())),
                FieldKind::NativePath => decode_native_path(bytes).map(ValidatedField::NativePath),
                FieldKind::DeleteKind => match *bytes {
                    b"file" => Ok(ValidatedField::DeleteKind(DeleteKind::File)),
                    b"directory" => Ok(ValidatedField::DeleteKind(DeleteKind::Directory)),
                    _ => Err(PluginError::invalid(
                        "delete kind must be file or directory",
                    )),
                },
            })
            .collect()
    }

    fn schema_decoder_mismatch() -> PluginError {
        PluginError::new(
            Status::INTERNAL,
            "ABI schema does not match typed request decoder",
        )
    }

    fn expect_text(field: Option<ValidatedField>) -> Result<String, PluginError> {
        match field {
            Some(ValidatedField::Text(value)) => Ok(value),
            _ => Err(schema_decoder_mismatch()),
        }
    }

    fn expect_port(field: Option<ValidatedField>) -> Result<u16, PluginError> {
        match field {
            Some(ValidatedField::Port(value)) => Ok(value),
            _ => Err(schema_decoder_mismatch()),
        }
    }

    fn expect_security(field: Option<ValidatedField>) -> Result<Security, PluginError> {
        match field {
            Some(ValidatedField::Security(value)) => Ok(value),
            _ => Err(schema_decoder_mismatch()),
        }
    }

    fn expect_data_mode(field: Option<ValidatedField>) -> Result<DataMode, PluginError> {
        match field {
            Some(ValidatedField::DataMode(value)) => Ok(value),
            _ => Err(schema_decoder_mismatch()),
        }
    }

    fn expect_credential(field: Option<ValidatedField>) -> Result<Credential, PluginError> {
        match field {
            Some(ValidatedField::Credential(value)) => Ok(value),
            _ => Err(schema_decoder_mismatch()),
        }
    }

    fn expect_bytes(field: Option<ValidatedField>) -> Result<Vec<u8>, PluginError> {
        match field {
            Some(ValidatedField::Bytes(value)) => Ok(value),
            _ => Err(schema_decoder_mismatch()),
        }
    }

    fn expect_native_path(field: Option<ValidatedField>) -> Result<PathBuf, PluginError> {
        match field {
            Some(ValidatedField::NativePath(value)) => Ok(value),
            _ => Err(schema_decoder_mismatch()),
        }
    }

    fn expect_delete_kind(field: Option<ValidatedField>) -> Result<DeleteKind, PluginError> {
        match field {
            Some(ValidatedField::DeleteKind(value)) => Ok(value),
            _ => Err(schema_decoder_mismatch()),
        }
    }

    fn require_field_count(
        actual: usize,
        expected: usize,
        operation: &str,
    ) -> Result<(), PluginError> {
        if actual == expected {
            Ok(())
        } else {
            Err(PluginError::invalid(format!(
                "{operation} payload requires {expected} fields"
            )))
        }
    }

    fn enforce_payload_limit(len: usize) -> Result<(), PluginError> {
        if len <= MAX_PAYLOAD_BYTES {
            Ok(())
        } else {
            Err(payload_too_large())
        }
    }

    #[cfg(unix)]
    fn native_path_len(path: &Path) -> Result<usize, PluginError> {
        use std::os::unix::ffi::OsStrExt;

        let bytes = path.as_os_str().as_bytes();
        if bytes.contains(&0) {
            return Err(PluginError::invalid("native path contains NUL"));
        }
        Ok(bytes.len())
    }

    #[cfg(unix)]
    fn encode_native_path(path: &Path) -> Result<Vec<u8>, PluginError> {
        use std::os::unix::ffi::OsStrExt;

        let bytes = path.as_os_str().as_bytes();
        if bytes.contains(&0) {
            return Err(PluginError::invalid("native path contains NUL"));
        }
        Ok(bytes.to_vec())
    }

    #[cfg(unix)]
    fn decode_native_path(bytes: &[u8]) -> Result<PathBuf, PluginError> {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};

        if bytes.contains(&0) {
            return Err(PluginError::invalid("native path contains NUL"));
        }
        Ok(PathBuf::from(OsString::from_vec(bytes.to_vec())))
    }

    #[cfg(windows)]
    fn native_path_len(path: &Path) -> Result<usize, PluginError> {
        use std::os::windows::ffi::OsStrExt;

        let mut units = 0usize;
        for unit in path.as_os_str().encode_wide() {
            if unit == 0 {
                return Err(PluginError::invalid("native path contains NUL"));
            }
            units = units.checked_add(1).ok_or_else(payload_too_large)?;
        }
        units.checked_mul(2).ok_or_else(payload_too_large)
    }

    #[cfg(windows)]
    fn encode_native_path(path: &Path) -> Result<Vec<u8>, PluginError> {
        use std::os::windows::ffi::OsStrExt;

        let wide = path.as_os_str().encode_wide().collect::<Vec<_>>();
        if wide.contains(&0) {
            return Err(PluginError::invalid("native path contains NUL"));
        }
        Ok(wide.into_iter().flat_map(u16::to_le_bytes).collect())
    }

    #[cfg(windows)]
    fn decode_native_path(bytes: &[u8]) -> Result<PathBuf, PluginError> {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};

        if !bytes.len().is_multiple_of(2) {
            return Err(PluginError::invalid(
                "native Windows path has odd byte length",
            ));
        }
        let wide = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        if wide.contains(&0) {
            return Err(PluginError::invalid("native path contains NUL"));
        }
        Ok(PathBuf::from(OsString::from_wide(&wide)))
    }
}

/// Host-side typed translation for invoking a native plugin.
pub mod client {
    use aardvark_plugin_api::OperationKind;

    use super::{PluginError, typed};

    pub struct EncodedRequest {
        pub kind: OperationKind,
        pub payload_version: u32,
        pub payload: Vec<u8>,
    }

    pub fn encode_request(request: &typed::Request) -> Result<EncodedRequest, PluginError> {
        request.to_raw().map(|raw| EncodedRequest {
            kind: raw.kind,
            payload_version: raw.payload_version,
            payload: raw.payload,
        })
    }

    pub fn decode_result(
        request: &typed::Request,
        payload: Vec<u8>,
    ) -> Result<typed::OperationResult, PluginError> {
        typed::OperationResult::from_raw(request, payload)
    }
}

/// Helpers for black-box ABI conformance tests.
#[cfg(feature = "contract-test-support")]
pub mod contract_test {
    pub use super::client::{EncodedRequest, decode_result, encode_request};
    use super::{PluginError, wire};

    pub fn encode_fields(fields: &[&[u8]]) -> Result<Vec<u8>, PluginError> {
        wire::encode(fields)
    }

    pub fn decode_fields(payload: &[u8]) -> Result<Vec<&[u8]>, PluginError> {
        wire::decode(payload)
    }
}

#[cfg(test)]
mod conformance_tests;
#[cfg(test)]
mod typed_contract_tests;
