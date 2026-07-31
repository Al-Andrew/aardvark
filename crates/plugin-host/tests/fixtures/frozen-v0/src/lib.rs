//! Frozen copy of the original ABI v0 prefix. Keep this independent of the
//! current `aardvark-plugin-api` crate so compatibility tests are meaningful.

use std::ffi::c_void;

#[repr(C)]
struct ApiHeader {
    size: u32,
    abi_version: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct ByteSpan {
    ptr: *const u8,
    len: usize,
}

#[repr(C)]
struct OldHostApi {
    header: ApiHeader,
}

type OperationHandle = u64;

#[repr(transparent)]
struct Status(i32);

#[repr(C)]
struct OperationRequest {
    _private: [u8; 0],
}

#[repr(C)]
struct Progress {
    completed: u64,
    total: u64,
    unit: u32,
    reserved: u32,
}

type ProgressCallback = unsafe extern "C" fn(*mut c_void, OperationHandle, Progress);
type CompletionCallback =
    unsafe extern "C" fn(*mut c_void, OperationHandle, Status, ByteSpan, ByteSpan);

#[repr(C)]
struct OperationCallbacks {
    header: ApiHeader,
    context: *mut c_void,
    progress: Option<ProgressCallback>,
    complete: Option<CompletionCallback>,
}

type ShutdownFn = unsafe extern "C" fn(*mut c_void);
type StartOperationFn = unsafe extern "C" fn(
    *mut c_void,
    *const OperationRequest,
    *const OperationCallbacks,
    *mut OperationHandle,
) -> Status;
type CancelOperationFn = unsafe extern "C" fn(*mut c_void, OperationHandle) -> Status;

#[repr(C)]
struct PluginApi {
    header: ApiHeader,
    plugin_id: ByteSpan,
    capabilities: u64,
    plugin_context: *mut c_void,
    shutdown: Option<ShutdownFn>,
    start_operation: Option<StartOperationFn>,
    cancel_operation: Option<CancelOperationFn>,
}

static ID: &[u8] = b"fixture.frozen-v0";

unsafe extern "C" fn start(
    _context: *mut c_void,
    request: *const OperationRequest,
    callbacks: *const OperationCallbacks,
    handle: *mut OperationHandle,
) -> Status {
    if request.is_null() || callbacks.is_null() || handle.is_null() {
        return Status(1);
    }
    let callbacks = &*callbacks;
    let Some(complete) = callbacks.complete else {
        return Status(1);
    };
    if cfg!(feature = "reject-operation") {
        return Status(1);
    }
    if cfg!(feature = "zero-handle") {
        *handle = 0;
        return Status(0);
    }
    *handle = 41;
    if cfg!(feature = "abort-worker") {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            std::process::abort();
        });
        return Status(0);
    }
    if cfg!(feature = "pending-operation") {
        return Status(0);
    }
    complete(
        callbacks.context,
        41,
        Status(0),
        ByteSpan {
            ptr: std::ptr::null(),
            len: 0,
        },
        ByteSpan {
            ptr: std::ptr::null(),
            len: 0,
        },
    );
    Status(0)
}

unsafe extern "C" fn cancel(_context: *mut c_void, _handle: OperationHandle) -> Status {
    Status(3)
}

static mut API: PluginApi = PluginApi {
    header: ApiHeader {
        size: std::mem::size_of::<PluginApi>() as u32,
        abi_version: 0,
    },
    plugin_id: ByteSpan {
        ptr: ID.as_ptr(),
        len: ID.len(),
    },
    capabilities: 0,
    plugin_context: std::ptr::null_mut(),
    shutdown: None,
    start_operation: if cfg!(feature = "null-start") {
        None
    } else {
        Some(start)
    },
    cancel_operation: Some(cancel),
};

#[no_mangle]
unsafe extern "C" fn aardvark_plugin_entry_v0(host: *const OldHostApi) -> *const PluginApi {
    if cfg!(feature = "abort-entry") {
        std::process::abort();
    }
    if host.is_null()
        || (*host).header.abi_version != 0
        || (*host).header.size < std::mem::size_of::<OldHostApi>() as u32
    {
        return std::ptr::null();
    }
    &raw const API
}
