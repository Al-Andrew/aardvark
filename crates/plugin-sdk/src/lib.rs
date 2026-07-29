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
pub struct Request {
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

pub trait Plugin: Send + Sync + 'static {
    fn run(
        &self,
        request: Request,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<Vec<u8>, PluginError>;
}

/// Process-lifetime ABI adapter. Native libraries are intentionally never
/// unloaded, matching the host's no-hot-unload policy.
pub struct AbiAdapter {
    api: PluginApi,
    plugin: Arc<dyn Plugin>,
    operations: Arc<Mutex<HashMap<OperationHandle, CancellationToken>>>,
    next_handle: AtomicU64,
}

impl AbiAdapter {
    /// Leak an adapter and return its immutable ABI table.
    ///
    /// Calling this once from the versioned entry point is the intended use.
    pub fn export(plugin_id: &str, capabilities: u64, plugin: impl Plugin) -> *const PluginApi {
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
        let owned_request = Request {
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
pub mod wire {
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
