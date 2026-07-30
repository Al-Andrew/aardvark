use std::{fs, path::Path, sync::mpsc, time::Duration};

use aardvark_archive_plugin::{ArchivePlugin, CAPABILITIES, PLUGIN_ID, aardvark_plugin_entry_v0};
use aardvark_plugin_api::{
    ApiHeader, ByteSpan, HostApi, OperationCallbacks, OperationHandle, OperationRequest, Status,
    capability,
};
use aardvark_plugin_sdk::{
    CancellationToken, Reporter, TypedArchivePlugin,
    contract_test::{decode_result, encode_request},
    typed::{
        ArchiveEntryKind, ArchiveRequest, ArchiveResult, OperationResult, Request as TypedRequest,
    },
};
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

#[allow(unsafe_code)]
fn run_through_abi(request: &TypedRequest) -> (Status, Vec<u8>, Vec<u8>) {
    let raw = encode_request(request).unwrap();
    let request = OperationRequest {
        header: ApiHeader::for_type::<OperationRequest>(),
        kind: raw.kind,
        payload_version: raw.payload_version,
        payload: ByteSpan::from_slice(&raw.payload),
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
    receiver.recv_timeout(Duration::from_secs(2)).unwrap()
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
    let request = TypedRequest::Archive(ArchiveRequest::Browse { archive });
    let (status, result, error) = run_through_abi(&request);
    assert_eq!(status, Status::CORRUPT_DATA);
    assert!(result.is_empty());
    assert!(!error.is_empty());
}

#[test]
fn create_browse_and_extract_use_the_typed_archive_interface() {
    let temp = tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("hello.txt"), b"typed archive").unwrap();
    let archive = temp.path().join("typed.zip");
    let destination = temp.path().join("destination");
    let plugin = ArchivePlugin::default();

    assert_eq!(
        plugin
            .run(
                ArchiveRequest::Create {
                    source,
                    archive: archive.clone(),
                },
                CancellationToken::default(),
                Reporter::noop(),
            )
            .unwrap(),
        ArchiveResult::Completed
    );
    let ArchiveResult::Browse { entries } = plugin
        .run(
            ArchiveRequest::Browse {
                archive: archive.clone(),
            },
            CancellationToken::default(),
            Reporter::noop(),
        )
        .unwrap()
    else {
        panic!("browse must return archive entries");
    };
    assert!(entries.iter().any(|entry| {
        entry.path == Path::new("hello.txt")
            && entry.kind == ArchiveEntryKind::File
            && entry.size == 13
    }));
    assert_eq!(
        plugin
            .run(
                ArchiveRequest::Extract {
                    archive,
                    destination: destination.clone(),
                },
                CancellationToken::default(),
                Reporter::noop(),
            )
            .unwrap(),
        ArchiveResult::Completed
    );
    assert_eq!(
        fs::read(destination.join("hello.txt")).unwrap(),
        b"typed archive"
    );
}

#[test]
fn create_browse_and_extract_cross_the_stable_abi_adapter() {
    let temp = tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("hello.txt"), b"stable ABI").unwrap();
    let archive = temp.path().join("abi.zip");
    let destination = temp.path().join("destination");

    let create = TypedRequest::Archive(ArchiveRequest::Create {
        source,
        archive: archive.clone(),
    });
    let (status, payload, error) = run_through_abi(&create);
    assert_eq!(status, Status::OK);
    assert!(error.is_empty());
    assert_eq!(
        decode_result(&create, payload).unwrap(),
        OperationResult::Archive(ArchiveResult::Completed)
    );

    let browse = TypedRequest::Archive(ArchiveRequest::Browse {
        archive: archive.clone(),
    });
    let (status, payload, error) = run_through_abi(&browse);
    assert_eq!(status, Status::OK);
    assert!(error.is_empty());
    let OperationResult::Archive(ArchiveResult::Browse { entries }) =
        decode_result(&browse, payload).unwrap()
    else {
        panic!("browse must return archive entries");
    };
    assert!(entries.iter().any(|entry| {
        entry.path == Path::new("hello.txt")
            && entry.kind == ArchiveEntryKind::File
            && entry.size == 10
    }));

    let extract = TypedRequest::Archive(ArchiveRequest::Extract {
        archive,
        destination: destination.clone(),
    });
    let (status, payload, error) = run_through_abi(&extract);
    assert_eq!(status, Status::OK);
    assert!(error.is_empty());
    assert_eq!(
        decode_result(&extract, payload).unwrap(),
        OperationResult::Archive(ArchiveResult::Completed)
    );
    assert_eq!(
        fs::read(destination.join("hello.txt")).unwrap(),
        b"stable ABI"
    );
}
