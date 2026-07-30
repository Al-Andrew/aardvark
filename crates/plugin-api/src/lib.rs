#![no_std]

//! Pre-1.0 C ABI shared by Aardvark and trusted native plugins.
//!
//! Every table starts with [`ApiHeader`] and may only grow by appending fields.
//! Pointers are borrowed for the duration of a call or callback. No allocation
//! crosses the ABI.
//!
//! Plugins must complete every accepted operation exactly once. Progress and
//! completion callbacks for one operation must be serialized: no progress
//! callback may begin after completion begins. Callback contexts must be safe
//! to use from the plugin's worker thread until completion returns.

use core::ffi::c_void;

include!(concat!(env!("OUT_DIR"), "/abi_v0_generated.rs"));

/// Prefix for every append-only ABI structure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct ApiHeader {
    /// Total byte size made available by the producer.
    pub size: u32,
    /// ABI revision used for the shared prefix.
    pub abi_version: u32,
}

impl ApiHeader {
    /// Construct a header for `T`.
    pub const fn for_type<T>() -> Self {
        Self {
            size: size_u32::<T>(),
            abi_version: ABI_VERSION,
        }
    }

    /// Whether the producer supplies the required shared prefix.
    pub const fn supports(&self, required_size: u32) -> bool {
        self.abi_version == ABI_VERSION && self.size >= required_size
    }
}

const fn size_u32<T>() -> u32 {
    let size = core::mem::size_of::<T>();
    assert!(size <= u32::MAX as usize);
    size as u32
}

/// Borrowed bytes. A null pointer is valid only when `len == 0`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct ByteSpan {
    pub ptr: *const u8,
    pub len: usize,
}

impl ByteSpan {
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null(),
        len: 0,
    };

    pub const fn from_slice(value: &[u8]) -> Self {
        Self {
            ptr: value.as_ptr(),
            len: value.len(),
        }
    }
}

/// Stable result code. Unknown nonzero values must be treated as failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct Status(pub i32);

impl Status {
    pub const OK: Self = Self(status_value::OK);
    pub const INVALID_ARGUMENT: Self = Self(status_value::INVALID_ARGUMENT);
    pub const INCOMPATIBLE_ABI: Self = Self(status_value::INCOMPATIBLE_ABI);
    pub const UNSUPPORTED: Self = Self(status_value::UNSUPPORTED);
    pub const CANCELLED: Self = Self(status_value::CANCELLED);
    pub const IO: Self = Self(status_value::IO);
    pub const CORRUPT_DATA: Self = Self(status_value::CORRUPT_DATA);
    pub const RESOURCE_LIMIT: Self = Self(status_value::RESOURCE_LIMIT);
    pub const PLUGIN_PANICKED: Self = Self(status_value::PLUGIN_PANICKED);
    pub const INTERNAL: Self = Self(status_value::INTERNAL);

    pub const fn is_ok(self) -> bool {
        self.0 == 0
    }
}

/// Opaque, plugin-assigned operation identity.
pub type OperationHandle = u64;

/// Built-in operation kinds. Plugins may use values at or above 65,536.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct OperationKind(pub u32);

impl OperationKind {
    pub const ARCHIVE_BROWSE: Self = operation::ARCHIVE_BROWSE;
    pub const ARCHIVE_EXTRACT: Self = operation::ARCHIVE_EXTRACT;
    pub const ARCHIVE_CREATE: Self = operation::ARCHIVE_CREATE;
    pub const LOCATION_CONNECT: Self = operation::LOCATION_CONNECT;
    pub const LOCATION_BROWSE: Self = operation::LOCATION_BROWSE;
    pub const LOCATION_DOWNLOAD: Self = operation::LOCATION_DOWNLOAD;
    pub const LOCATION_UPLOAD: Self = operation::LOCATION_UPLOAD;
    pub const LOCATION_RENAME: Self = operation::LOCATION_RENAME;
    pub const LOCATION_DELETE: Self = operation::LOCATION_DELETE;
}

/// Unit attached to progress values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct ProgressUnit(pub u32);

impl ProgressUnit {
    pub const UNKNOWN: Self = Self(progress_value::UNKNOWN);
    pub const BYTES: Self = Self(progress_value::BYTES);
    pub const ENTRIES: Self = Self(progress_value::ENTRIES);
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Progress {
    pub completed: u64,
    /// Zero means unknown.
    pub total: u64,
    pub unit: ProgressUnit,
    pub _reserved: u32,
}

/// A request payload is interface-specific and versioned independently.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct OperationRequest {
    pub header: ApiHeader,
    pub kind: OperationKind,
    pub payload_version: u32,
    pub payload: ByteSpan,
}

pub type ProgressCallback =
    unsafe extern "C" fn(context: *mut c_void, handle: OperationHandle, progress: Progress);
pub type CompletionCallback = unsafe extern "C" fn(
    context: *mut c_void,
    handle: OperationHandle,
    status: Status,
    payload: ByteSpan,
    error: ByteSpan,
);

/// Host callbacks copied by the plugin before `start_operation` returns.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct OperationCallbacks {
    pub header: ApiHeader,
    pub context: *mut c_void,
    pub progress: Option<ProgressCallback>,
    /// Required callback. The nullable representation lets consumers reject a
    /// malformed foreign table without first creating an invalid Rust value.
    pub complete: Option<CompletionCallback>,
}

/// Minimal host table. ABI v0 deliberately grants no filesystem or UI access.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct HostApi {
    pub header: ApiHeader,
    /// Reserved append-only space. Must be zero in ABI v0.
    pub _reserved: u64,
}

pub type ShutdownFn = unsafe extern "C" fn(plugin_context: *mut c_void);
pub type StartOperationFn = unsafe extern "C" fn(
    plugin_context: *mut c_void,
    request: *const OperationRequest,
    callbacks: *const OperationCallbacks,
    handle_out: *mut OperationHandle,
) -> Status;
pub type CancelOperationFn =
    unsafe extern "C" fn(plugin_context: *mut c_void, handle: OperationHandle) -> Status;

/// Append-only table returned by the plugin entry point.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct PluginApi {
    pub header: ApiHeader,
    pub plugin_id: ByteSpan,
    pub capabilities: u64,
    pub plugin_context: *mut c_void,
    pub shutdown: Option<ShutdownFn>,
    /// Required entry. Consumers must validate this is `Some` before calling.
    pub start_operation: Option<StartOperationFn>,
    /// Required entry. Consumers must validate this is `Some` before calling.
    pub cancel_operation: Option<CancelOperationFn>,
}

pub type PluginEntry = unsafe extern "C" fn(host: *const HostApi) -> *const PluginApi;

#[cfg(test)]
mod generated_layout_tests {
    #[test]
    fn rust_layouts_match_the_schema_that_generates_the_c_contract() {
        super::assert_generated_layouts();
    }
}
