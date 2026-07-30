use std::{
    ffi::c_void,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender},
    },
    time::Duration,
};

use super::{
    AbiAdapter, CancellationToken, PluginError, RawPlugin, RawRequest, Reporter,
    TypedArchivePlugin, TypedLocationPlugin,
    typed::{
        ArchiveEntry, ArchiveEntryKind, ArchiveRequest, ArchiveResult, DataMode,
        LocationConnection, LocationRequest, LocationResult, OperationResult,
        Request as TypedRequest, Security,
    },
};
use aardvark_plugin_api::{
    ApiHeader, ByteSpan, OperationCallbacks, OperationHandle, OperationKind, OperationRequest,
    Progress, ProgressUnit, Status,
};

struct ConformingPlugin;

impl RawPlugin for ConformingPlugin {
    fn run(
        &self,
        request: RawRequest,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<Vec<u8>, PluginError> {
        if request.kind.0 == 99 {
            panic!("panic must not cross the ABI");
        }
        for step in 1..=100 {
            cancellation.check()?;
            reporter.progress(step, Some(100), ProgressUnit::ENTRIES);
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(request.payload)
    }
}

#[derive(Debug)]
struct Completion {
    status: Status,
    payload: Vec<u8>,
    error: Vec<u8>,
}

struct CallbackContext {
    progress: Sender<Progress>,
    completion: Sender<Completion>,
    completed: AtomicBool,
    progress_after_completion: AtomicBool,
}

#[allow(unsafe_code)]
unsafe extern "C" fn progress(context: *mut c_void, _handle: OperationHandle, value: Progress) {
    let context = unsafe { &*context.cast::<CallbackContext>() };
    if context.completed.load(Ordering::Acquire) {
        context
            .progress_after_completion
            .store(true, Ordering::Release);
    }
    context.progress.send(value).unwrap();
}

#[allow(unsafe_code)]
unsafe extern "C" fn complete(
    context: *mut c_void,
    _handle: OperationHandle,
    status: Status,
    payload: ByteSpan,
    error: ByteSpan,
) {
    let context = unsafe { &*context.cast::<CallbackContext>() };
    context.completed.store(true, Ordering::Release);
    context
        .completion
        .send(Completion {
            status,
            payload: copy_span(payload),
            error: copy_span(error),
        })
        .unwrap();
}

#[allow(unsafe_code)]
fn copy_span(span: ByteSpan) -> Vec<u8> {
    if span.len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(span.ptr, span.len) }.to_vec()
    }
}

struct Harness {
    api: *const aardvark_plugin_api::PluginApi,
    context: *mut CallbackContext,
    progress: mpsc::Receiver<Progress>,
    completion: mpsc::Receiver<Completion>,
}

impl Harness {
    fn new() -> Self {
        Self::with_plugin(ConformingPlugin)
    }

    fn with_plugin(plugin: impl RawPlugin) -> Self {
        Self::with_api(AbiAdapter::export("test.conformance", 0, plugin))
    }

    fn with_typed_location_plugin(plugin: impl TypedLocationPlugin) -> Self {
        Self::with_api(AbiAdapter::export_typed_location(
            "test.typed-location",
            0,
            plugin,
        ))
    }

    fn with_typed_archive_plugin(plugin: impl TypedArchivePlugin) -> Self {
        Self::with_api(AbiAdapter::export_typed_archive(
            "test.typed-archive",
            0,
            plugin,
        ))
    }

    fn with_api(api: *const aardvark_plugin_api::PluginApi) -> Self {
        let (progress_tx, progress) = mpsc::channel();
        let (completion_tx, completion) = mpsc::channel();
        let context = Box::into_raw(Box::new(CallbackContext {
            progress: progress_tx,
            completion: completion_tx,
            completed: AtomicBool::new(false),
            progress_after_completion: AtomicBool::new(false),
        }));
        Self {
            api,
            context,
            progress,
            completion,
        }
    }

    #[allow(unsafe_code)]
    fn start(&self, kind: OperationKind, payload: &[u8]) -> OperationHandle {
        let request = OperationRequest {
            header: ApiHeader::for_type::<OperationRequest>(),
            kind,
            payload_version: 0,
            payload: ByteSpan::from_slice(payload),
        };
        let callbacks = OperationCallbacks {
            header: ApiHeader::for_type::<OperationCallbacks>(),
            context: self.context.cast(),
            progress: Some(progress),
            complete: Some(complete),
        };
        let mut handle = 0;
        let status = unsafe {
            ((*self.api).start_operation.unwrap())(
                (*self.api).plugin_context,
                &request,
                &callbacks,
                &mut handle,
            )
        };
        assert_eq!(status, Status::OK);
        assert_ne!(handle, 0);
        handle
    }
}

struct DomainShapedPlugin;

impl TypedLocationPlugin for DomainShapedPlugin {
    fn run(
        &self,
        request: LocationRequest,
        _cancellation: CancellationToken,
        _reporter: Reporter,
    ) -> Result<LocationResult, PluginError> {
        let LocationRequest::Connect { connection } = request else {
            return Err(PluginError::invalid("expected typed connect request"));
        };
        Ok(LocationResult::Connected {
            display_name: format!("FTP at {}", connection.host),
        })
    }
}

#[test]
fn typed_location_plugin_receives_location_request_and_returns_location_result_through_abi() {
    let request = TypedRequest::Location(LocationRequest::Connect {
        connection: LocationConnection {
            host: "files.example.test".into(),
            port: 21,
            security: Security::Plain,
            mode: DataMode::Passive,
            username: "guest".into(),
            password: "guest".into(),
            additional_trust_root: Vec::new(),
        },
    });
    let raw = request.to_raw().unwrap();
    let harness = Harness::with_typed_location_plugin(DomainShapedPlugin);

    harness.start(raw.kind, &raw.payload);
    let completion = harness
        .completion
        .recv_timeout(Duration::from_secs(2))
        .unwrap();

    assert_eq!(completion.status, Status::OK);
    assert_eq!(
        OperationResult::from_raw(&request, completion.payload).unwrap(),
        OperationResult::Location(LocationResult::Connected {
            display_name: "FTP at files.example.test".into(),
        })
    );
}

#[test]
fn typed_location_adapter_rejects_archive_before_the_location_interface() {
    let request = TypedRequest::Archive(ArchiveRequest::Browse {
        archive: "backup.zip".into(),
    });
    let raw = request.to_raw().unwrap();
    let harness = Harness::with_typed_location_plugin(DomainShapedPlugin);

    harness.start(raw.kind, &raw.payload);
    let completion = harness
        .completion
        .recv_timeout(Duration::from_secs(2))
        .unwrap();

    assert_eq!(completion.status, Status::UNSUPPORTED);
    assert_eq!(completion.error, b"unsupported Location operation");
}

struct DomainShapedArchivePlugin;

impl TypedArchivePlugin for DomainShapedArchivePlugin {
    fn run(
        &self,
        request: ArchiveRequest,
        _cancellation: CancellationToken,
        _reporter: Reporter,
    ) -> Result<ArchiveResult, PluginError> {
        let ArchiveRequest::Browse { archive } = request else {
            return Err(PluginError::invalid(
                "expected typed archive browse request",
            ));
        };
        Ok(ArchiveResult::Browse {
            entries: vec![ArchiveEntry {
                path: archive.join("entry"),
                kind: ArchiveEntryKind::File,
                size: 42,
            }],
        })
    }
}

#[test]
fn typed_archive_plugin_receives_archive_request_and_returns_archive_result_through_abi() {
    let request = TypedRequest::Archive(ArchiveRequest::Browse {
        archive: "backup.zip".into(),
    });
    let raw = request.to_raw().unwrap();
    let harness = Harness::with_typed_archive_plugin(DomainShapedArchivePlugin);

    harness.start(raw.kind, &raw.payload);
    let completion = harness
        .completion
        .recv_timeout(Duration::from_secs(2))
        .unwrap();

    assert_eq!(completion.status, Status::OK);
    assert_eq!(
        OperationResult::from_raw(&request, completion.payload).unwrap(),
        OperationResult::Archive(ArchiveResult::Browse {
            entries: vec![ArchiveEntry {
                path: std::path::PathBuf::from("backup.zip").join("entry"),
                kind: ArchiveEntryKind::File,
                size: 42,
            }],
        })
    );
}

#[test]
fn typed_archive_adapter_rejects_location_before_the_archive_interface() {
    let request = TypedRequest::Location(LocationRequest::Connect {
        connection: LocationConnection {
            host: "files.example.test".into(),
            port: 21,
            security: Security::Plain,
            mode: DataMode::Passive,
            username: "guest".into(),
            password: "guest".into(),
            additional_trust_root: Vec::new(),
        },
    });
    let raw = request.to_raw().unwrap();
    let harness = Harness::with_typed_archive_plugin(DomainShapedArchivePlugin);

    harness.start(raw.kind, &raw.payload);
    let completion = harness
        .completion
        .recv_timeout(Duration::from_secs(2))
        .unwrap();

    assert_eq!(completion.status, Status::UNSUPPORTED);
    assert_eq!(completion.error, b"unsupported archive operation");
}

impl Drop for Harness {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        unsafe { drop(Box::from_raw(self.context)) };
    }
}

#[test]
fn payload_progress_and_completion_cross_the_abi() {
    let harness = Harness::new();
    harness.start(OperationKind(42), b"owned result");
    let completion = harness
        .completion
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    assert_eq!(completion.status, Status::OK);
    assert_eq!(completion.payload, b"owned result");
    assert!(completion.error.is_empty());
    assert!(harness.progress.try_iter().count() >= 1);
    assert!(harness.completion.try_recv().is_err());
}

#[test]
#[allow(unsafe_code)]
fn cancellation_crosses_the_abi_and_completes_once() {
    let harness = Harness::new();
    let handle = harness.start(OperationKind(42), b"");
    let first_progress = harness
        .progress
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert!(first_progress.completed > 0);
    let status = unsafe {
        ((*harness.api).cancel_operation.unwrap())((*harness.api).plugin_context, handle)
    };
    assert_eq!(status, Status::OK);
    let completion = harness
        .completion
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    assert_eq!(completion.status, Status::CANCELLED);
    assert!(harness.completion.try_recv().is_err());
}

#[test]
fn plugin_panics_become_structured_errors() {
    let harness = Harness::new();
    harness.start(OperationKind(99), b"");
    let completion = harness
        .completion
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    assert_eq!(completion.status, Status::PLUGIN_PANICKED);
    assert_eq!(completion.error, b"plugin panicked");
}

#[test]
#[allow(unsafe_code)]
fn malformed_requests_are_rejected_before_acceptance() {
    let api = AbiAdapter::export("test.invalid", 0, ConformingPlugin);
    let request = OperationRequest {
        header: ApiHeader {
            size: 1,
            abi_version: 0,
        },
        kind: OperationKind(42),
        payload_version: 0,
        payload: ByteSpan::EMPTY,
    };
    let callbacks = OperationCallbacks {
        header: ApiHeader::for_type::<OperationCallbacks>(),
        context: std::ptr::null_mut(),
        progress: None,
        complete: Some(complete),
    };
    let mut handle = 0;
    let status = unsafe {
        ((*api).start_operation.unwrap())((*api).plugin_context, &request, &callbacks, &mut handle)
    };
    assert_eq!(status, Status::INCOMPATIBLE_ABI);
    assert_eq!(handle, 0);
}

#[test]
#[allow(unsafe_code)]
fn null_required_completion_callback_is_rejected() {
    let api = AbiAdapter::export("test.null-callback", 0, ConformingPlugin);
    let request = OperationRequest {
        header: ApiHeader::for_type::<OperationRequest>(),
        kind: OperationKind(42),
        payload_version: 0,
        payload: ByteSpan::EMPTY,
    };
    let callbacks = OperationCallbacks {
        header: ApiHeader::for_type::<OperationCallbacks>(),
        context: std::ptr::null_mut(),
        progress: None,
        complete: None,
    };
    let mut handle = 0;
    let status = unsafe {
        ((*api).start_operation.unwrap())((*api).plugin_context, &request, &callbacks, &mut handle)
    };
    assert_eq!(status, Status::INVALID_ARGUMENT);
    assert_eq!(handle, 0);
}

struct RetainingPlugin {
    reporter: Arc<Mutex<Option<Reporter>>>,
}

impl RawPlugin for RetainingPlugin {
    fn run(
        &self,
        _request: RawRequest,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<Vec<u8>, PluginError> {
        *self.reporter.lock().unwrap() = Some(reporter);
        loop {
            if cancellation.is_cancelled() {
                return Err(PluginError::new(Status::CANCELLED, "cancelled"));
            }
            std::thread::yield_now();
        }
    }
}

#[test]
#[allow(unsafe_code)]
fn retained_reporter_cannot_cross_racing_cancellation_and_completion() {
    let retained = Arc::new(Mutex::new(None));
    let harness = Harness::with_plugin(RetainingPlugin {
        reporter: Arc::clone(&retained),
    });
    let handle = harness.start(OperationKind(42), b"");
    let reporter = loop {
        if let Some(reporter) = retained.lock().unwrap().clone() {
            break reporter;
        }
        std::thread::yield_now();
    };
    let keep_reporting = Arc::new(AtomicBool::new(true));
    let report_flag = Arc::clone(&keep_reporting);
    let racing_reporter = reporter.clone();
    let reporting = std::thread::spawn(move || {
        while report_flag.load(Ordering::Acquire) {
            racing_reporter.progress(1, None, ProgressUnit::ENTRIES);
        }
    });

    let status = unsafe {
        ((*harness.api).cancel_operation.unwrap())((*harness.api).plugin_context, handle)
    };
    assert_eq!(status, Status::OK);
    let completion = harness
        .completion
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    assert_eq!(completion.status, Status::CANCELLED);
    reporter.progress(2, None, ProgressUnit::ENTRIES);
    keep_reporting.store(false, Ordering::Release);
    reporting.join().unwrap();

    let context = unsafe { &*harness.context };
    assert!(!context.progress_after_completion.load(Ordering::Acquire));
    assert!(harness.completion.try_recv().is_err());
}
