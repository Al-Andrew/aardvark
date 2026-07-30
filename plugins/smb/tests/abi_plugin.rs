use std::{sync::mpsc, time::Duration};

use aardvark_plugin_api::{
    ApiHeader, ByteSpan, HostApi, OperationCallbacks, OperationHandle, OperationRequest, Status,
};
use aardvark_plugin_sdk::{
    contract_test::{decode_result, encode_request},
    typed::{
        Credential, DataMode, LocationConnection, LocationRequest, Request as TypedRequest,
        Security,
    },
};
use aardvark_smb_plugin::aardvark_plugin_entry_v0;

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

#[allow(unsafe_code)]
fn invoke(request: LocationRequest) -> (Status, Vec<u8>) {
    let typed = TypedRequest::Location(request);
    let encoded = encode_request(&typed).unwrap();
    let raw = OperationRequest {
        header: ApiHeader::for_type::<OperationRequest>(),
        kind: encoded.kind,
        payload_version: encoded.payload_version,
        payload: ByteSpan::from_slice(&encoded.payload),
    };
    let (sender, receiver) = mpsc::channel();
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
    assert_eq!(
        unsafe {
            ((*api).start_operation.unwrap())((*api).plugin_context, &raw, &callbacks, &mut handle)
        },
        Status::OK
    );
    let (status, payload, error) = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    if status == Status::OK {
        let _ = decode_result(&typed, payload).unwrap();
    }
    (status, error)
}

fn connection(mode: DataMode) -> LocationConnection {
    LocationConnection {
        host: "server/share".into(),
        port: 445,
        security: Security::Plain,
        mode,
        username: Credential::from("user"),
        password: Credential::from("password"),
        additional_trust_root: Vec::new(),
    }
}

#[test]
fn abi_invocation_rejects_ftp_active_mode_before_network_io() {
    let (status, error) = invoke(LocationRequest::Connect {
        connection: connection(DataMode::Active),
    });
    assert_eq!(status, Status::UNSUPPORTED);
    assert_eq!(
        String::from_utf8(error).unwrap(),
        "SMB location.v0 does not support FTP active data mode"
    );
}

#[test]
fn abi_invocation_rejects_custom_tls_roots_before_network_io() {
    let mut connection = connection(DataMode::Passive);
    connection.additional_trust_root = b"not-used-by-smb".to_vec();
    let (status, error) = invoke(LocationRequest::Connect { connection });
    assert_eq!(status, Status::UNSUPPORTED);
    assert_eq!(
        String::from_utf8(error).unwrap(),
        "SMB location.v0 does not support custom trust roots"
    );
}
