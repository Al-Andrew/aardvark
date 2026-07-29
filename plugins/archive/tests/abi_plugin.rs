use std::{fs, sync::mpsc, time::Duration};

use aardvark_archive_plugin::{
    CAPABILITIES, PLUGIN_ID, aardvark_plugin_entry_v0, encode_native_path,
};
use aardvark_plugin_api::{
    ApiHeader, ByteSpan, HostApi, OperationCallbacks, OperationHandle, OperationKind,
    OperationRequest, Status, capability,
};
use aardvark_plugin_sdk::wire;
use tempfile::tempdir;

#[allow(unsafe_code)]
unsafe extern "C" fn complete(
    context: *mut core::ffi::c_void,
    _handle: OperationHandle,
    status: Status,
    payload: ByteSpan,
    error: ByteSpan,
) {
    let sender = unsafe { &*context.cast::<mpsc::Sender<(Status, Vec<u8>, Vec<u8>)>>() };
    let copy = |span: ByteSpan| {
        if span.len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(span.ptr, span.len) }.to_vec()
        }
    };
    sender.send((status, copy(payload), copy(error))).unwrap();
}

#[test]
#[allow(unsafe_code)]
fn archive_is_an_ordinary_abi_consumer_with_no_host_services() {
    assert_eq!(std::mem::size_of::<HostApi>(), 16);
    assert_eq!(
        CAPABILITIES,
        capability::LOCATION_BROWSE
            | capability::ARCHIVE_BROWSE
            | capability::ARCHIVE_EXTRACT
            | capability::ARCHIVE_CREATE
    );
    let host = HostApi {
        header: ApiHeader::for_type::<HostApi>(),
        _reserved: 0,
    };
    let api = unsafe { aardvark_plugin_entry_v0(&host) };
    assert!(!api.is_null());
    let id = unsafe {
        let span = (*api).plugin_id;
        std::str::from_utf8(std::slice::from_raw_parts(span.ptr, span.len)).unwrap()
    };
    assert_eq!(id, PLUGIN_ID);
}

#[test]
#[allow(unsafe_code)]
fn browse_result_and_errors_cross_the_real_plugin_abi() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("bad.zip");
    fs::write(&archive, b"bad").unwrap();
    let payload = wire::encode(&[&encode_native_path(&archive)]).unwrap();
    let request = OperationRequest {
        header: ApiHeader::for_type::<OperationRequest>(),
        kind: OperationKind::ARCHIVE_BROWSE,
        payload_version: 0,
        payload: ByteSpan::from_slice(&payload),
    };
    let (sender, receiver) = mpsc::channel::<(Status, Vec<u8>, Vec<u8>)>();
    let sender = Box::new(sender);
    let callbacks = OperationCallbacks {
        header: ApiHeader::for_type::<OperationCallbacks>(),
        context: (&*sender as *const _ as *mut _),
        progress: None,
        complete: Some(complete),
    };
    let host = HostApi {
        header: ApiHeader::for_type::<HostApi>(),
        _reserved: 0,
    };
    let api = unsafe { aardvark_plugin_entry_v0(&host) };
    let mut handle = 0;
    let status = unsafe {
        ((*api).start_operation.unwrap())((*api).plugin_context, &request, &callbacks, &mut handle)
    };
    assert_eq!(status, Status::OK);
    let (status, result, error) = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(status, Status::CORRUPT_DATA);
    assert!(result.is_empty());
    assert!(!error.is_empty());
}
