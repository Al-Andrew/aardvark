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

/// Current pre-1.0 ABI revision.
pub const ABI_VERSION: u32 = 0;
/// Versioned symbol exported by an ABI v0 plugin.
pub const ENTRY_POINT_SYMBOL: &[u8] = b"aardvark_plugin_entry_v0\0";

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
    pub const OK: Self = Self(0);
    pub const INVALID_ARGUMENT: Self = Self(1);
    pub const INCOMPATIBLE_ABI: Self = Self(2);
    pub const UNSUPPORTED: Self = Self(3);
    pub const CANCELLED: Self = Self(4);
    pub const IO: Self = Self(5);
    pub const CORRUPT_DATA: Self = Self(6);
    pub const RESOURCE_LIMIT: Self = Self(7);
    pub const PLUGIN_PANICKED: Self = Self(8);
    pub const INTERNAL: Self = Self(9);

    pub const fn is_ok(self) -> bool {
        self.0 == 0
    }
}

/// Opaque, plugin-assigned operation identity.
pub type OperationHandle = u64;

/// Capability flags negotiated from manifest and runtime table.
pub mod capability {
    pub const LOCATION_BROWSE: u64 = 1 << 0;
    pub const ARCHIVE_BROWSE: u64 = 1 << 1;
    pub const ARCHIVE_EXTRACT: u64 = 1 << 2;
    pub const ARCHIVE_CREATE: u64 = 1 << 3;
    pub const LOCATION_DOWNLOAD: u64 = 1 << 4;
    pub const LOCATION_UPLOAD: u64 = 1 << 5;
    pub const LOCATION_RENAME: u64 = 1 << 6;
    pub const LOCATION_DELETE: u64 = 1 << 7;
}

/// Built-in operation kinds. Plugins may use values at or above 65,536.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct OperationKind(pub u32);

impl OperationKind {
    pub const ARCHIVE_BROWSE: Self = Self(1);
    pub const ARCHIVE_EXTRACT: Self = Self(2);
    pub const ARCHIVE_CREATE: Self = Self(3);
    pub const LOCATION_CONNECT: Self = Self(4);
    pub const LOCATION_BROWSE: Self = Self(5);
    pub const LOCATION_DOWNLOAD: Self = Self(6);
    pub const LOCATION_UPLOAD: Self = Self(7);
    pub const LOCATION_RENAME: Self = Self(8);
    pub const LOCATION_DELETE: Self = Self(9);
}

/// Unit attached to progress values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct ProgressUnit(pub u32);

impl ProgressUnit {
    pub const UNKNOWN: Self = Self(0);
    pub const BYTES: Self = Self(1);
    pub const ENTRIES: Self = Self(2);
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
