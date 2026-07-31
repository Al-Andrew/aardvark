use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt, fs, io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

use aardvark_core::{
    location::{
        Capabilities, Entry, EntryId, EntryKind, EntryMetadata, EntryReader, ExistingEntryPolicy,
        IdentityFactory, LocationAdapter, LocationId, LocationRuntime, LocationSession, Mutation,
        PendingWrite, ProviderId, PublishOutcome, RuntimeError, RuntimeSession, SessionFuture,
        local::LocalLocation,
    },
    operation::{
        CancellationToken, Confirmation, ConfirmationPolicy, ConflictPolicy, CopyRequest,
        FileCopyFailure, FileOperation, MoveEntry, MoveRequest, OperationConfig, OperationEngine,
        OperationError, OperationEvent,
    },
};
use tokio::io::AsyncWrite;

fn engine(buffer_size: usize, confirmation: ConfirmationPolicy) -> OperationEngine {
    OperationEngine::new(OperationConfig::new(buffer_size, confirmation)).unwrap()
}

async fn named_entry(location: &LocalLocation, name: &str) -> Entry {
    location
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.name() == OsStr::new(name))
        .unwrap()
}

#[tokio::test]
async fn create_rename_and_delete_obey_capabilities_and_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("before"), b"value").unwrap();
    let location = LocalLocation::new(directory.path()).unwrap();
    let operation = engine(32, ConfirmationPolicy::Require);
    let cancellation = CancellationToken::default();
    let mut events = Vec::new();
    let entry = named_entry(&location, "before").await;

    let renamed = operation
        .rename(
            &location,
            entry.id(),
            OsStr::new("after"),
            ConflictPolicy::Fail,
            Confirmation::NotConfirmed,
            &cancellation,
            |event| events.push(event),
        )
        .await
        .unwrap();
    let aardvark_core::operation::RenameOutcome::Renamed(renamed) = renamed else {
        panic!("rename unexpectedly skipped");
    };
    operation
        .create_directory(&location, OsStr::new("directory"), &cancellation, |event| {
            events.push(event);
        })
        .await
        .unwrap();
    let error = operation
        .delete(
            &location,
            renamed.id(),
            Confirmation::NotConfirmed,
            &cancellation,
            |event| events.push(event),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, OperationError::ConfirmationRequired));
    assert!(directory.path().join("after").exists());

    operation
        .delete(
            &location,
            renamed.id(),
            Confirmation::Confirmed,
            &cancellation,
            |event| events.push(event),
        )
        .await
        .unwrap();
    assert!(!directory.path().join("after").exists());
    assert!(directory.path().join("directory").is_dir());
    assert_eq!(events, vec![OperationEvent::Completed; 3]);
}

#[tokio::test]
async fn rename_replace_obeys_destructive_confirmation_policy() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("source"), b"new").unwrap();
    fs::write(directory.path().join("target"), b"old").unwrap();
    let location = LocalLocation::new(directory.path()).unwrap();
    let source = named_entry(&location, "source").await;
    let cancellation = CancellationToken::default();

    let required = engine(16, ConfirmationPolicy::Require);
    let error = required
        .rename(
            &location,
            source.id(),
            OsStr::new("target"),
            ConflictPolicy::Replace,
            Confirmation::NotConfirmed,
            &cancellation,
            |_| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(error, OperationError::ConfirmationRequired));
    assert_eq!(fs::read(directory.path().join("source")).unwrap(), b"new");
    assert_eq!(fs::read(directory.path().join("target")).unwrap(), b"old");

    let mut events = Vec::new();
    engine(16, ConfirmationPolicy::NotRequired)
        .rename(
            &location,
            source.id(),
            OsStr::new("target"),
            ConflictPolicy::Replace,
            Confirmation::NotConfirmed,
            &cancellation,
            |event| events.push(event),
        )
        .await
        .unwrap();
    assert!(!directory.path().join("source").exists());
    assert_eq!(fs::read(directory.path().join("target")).unwrap(), b"new");
    assert_eq!(events, vec![OperationEvent::Completed]);
}

#[tokio::test]
async fn metadata_mutations_stop_before_mutation_when_cancelled() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("source"), b"value").unwrap();
    fs::write(directory.path().join("delete-me"), b"value").unwrap();
    let location = LocalLocation::new(directory.path()).unwrap();
    let source = named_entry(&location, "source").await;
    let deleted = named_entry(&location, "delete-me").await;
    let operation = engine(16, ConfirmationPolicy::NotRequired);
    let cancellation = CancellationToken::default();
    cancellation.cancel();
    let mut events = Vec::new();

    let rename_error = operation
        .rename(
            &location,
            source.id(),
            OsStr::new("renamed"),
            ConflictPolicy::Fail,
            Confirmation::NotConfirmed,
            &cancellation,
            |event| events.push(event),
        )
        .await
        .unwrap_err();
    let create_error = operation
        .create_directory(&location, OsStr::new("created"), &cancellation, |event| {
            events.push(event);
        })
        .await
        .unwrap_err();
    let delete_error = operation
        .delete(
            &location,
            deleted.id(),
            Confirmation::NotConfirmed,
            &cancellation,
            |event| events.push(event),
        )
        .await
        .unwrap_err();

    assert!(matches!(rename_error, OperationError::Cancelled));
    assert!(matches!(create_error, OperationError::Cancelled));
    assert!(matches!(delete_error, OperationError::Cancelled));
    assert!(directory.path().join("source").exists());
    assert!(!directory.path().join("renamed").exists());
    assert!(!directory.path().join("created").exists());
    assert!(directory.path().join("delete-me").exists());
    assert!(events.is_empty());
}

#[tokio::test]
async fn partial_write_failure_aborts_provider_temporary_output() {
    let source_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), vec![7; 4096]).unwrap();
    let destination = FakeDestination::new(Some(700), None);

    let failure =
        copy_failure_through_file_operation(source_directory.path(), destination.clone(), 256)
            .await;

    assert!(matches!(failure.error(), OperationError::Io { .. }));
    assert!(failure.destination().unwrap().entries().is_empty());
}

#[tokio::test]
async fn transfer_and_refresh_failures_are_both_observable_through_file_operation_interface() {
    let source_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), vec![7; 4096]).unwrap();
    let destination =
        FakeDestination::new(Some(700), None).with_listing_failure_after_write_failure();

    let failure =
        copy_failure_through_file_operation(source_directory.path(), destination, 256).await;

    assert!(matches!(failure.error(), OperationError::Io { .. }));
    assert!(failure.source().is_some());
    assert!(
        Error::source(failure.destination_refresh_error().unwrap())
            .unwrap()
            .to_string()
            .contains("test-destination")
    );
}

#[tokio::test]
async fn inspect_failure_after_commit_removes_published_output() {
    let source_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), b"verify me").unwrap();
    let destination = FakeDestination::new(None, None).with_inspect_failure();

    let failure =
        copy_failure_through_file_operation(source_directory.path(), destination, 32).await;

    assert!(matches!(
        failure.error(),
        OperationError::Location {
            operation: "verify output",
            ..
        }
    ));
    assert!(failure.destination().unwrap().entries().is_empty());
}

#[tokio::test]
async fn inspect_and_committed_output_cleanup_failures_are_both_reported() {
    let source_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), b"verify me").unwrap();
    let destination = FakeDestination::new(None, None)
        .with_inspect_failure()
        .with_delete_failure();

    let failure =
        copy_failure_through_file_operation(source_directory.path(), destination, 32).await;

    let OperationError::Cleanup { operation, cleanup } = failure.error() else {
        panic!("inspection and cleanup failures were not preserved");
    };
    assert!(matches!(
        operation.as_ref(),
        OperationError::Location {
            operation: "verify output",
            ..
        }
    ));
    assert_eq!(
        cleanup.to_string(),
        "provider 'test-destination' could not delete entry"
    );
    assert!(
        failure
            .destination()
            .unwrap()
            .entries()
            .iter()
            .any(|entry| entry.name() == OsStr::new("output"))
    );
}

#[tokio::test]
async fn verification_failure_cleans_published_output_through_file_operation_interface() {
    let source_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), b"verify me").unwrap();
    let destination = FakeDestination::new(None, Some(0));

    let failure =
        copy_failure_through_file_operation(source_directory.path(), destination, 32).await;

    assert!(matches!(
        failure.error(),
        OperationError::VerificationFailed {
            expected: 9,
            actual: 0
        }
    ));
    assert!(failure.destination().unwrap().entries().is_empty());
}

async fn copy_failure_through_file_operation(
    source_directory: &std::path::Path,
    destination: FakeDestination,
    buffer_size: usize,
) -> FileCopyFailure {
    let runtime = LocationRuntime::new()
        .with_adapter(destination.clone())
        .unwrap();
    let source = runtime.open_local(source_directory).unwrap();
    let entry = source.list().await.unwrap().remove(0);
    let request = CopyRequest::new(
        entry.id().clone(),
        destination.identity.clone(),
        "output",
        ConflictPolicy::Fail,
        Confirmation::NotConfirmed,
    );
    FileOperation::new(
        runtime,
        OperationConfig::new(buffer_size, ConfirmationPolicy::NotRequired),
    )
    .unwrap()
    .copy(&request, &CancellationToken::default(), |_| {})
    .await
    .unwrap_err()
}

#[tokio::test]
async fn move_keeps_source_until_destination_passes_verification() {
    let source_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), b"verify me").unwrap();
    let destination = FakeDestination::new(None, Some(0));
    let runtime = LocationRuntime::new()
        .with_adapter(destination.clone())
        .unwrap();
    let source = runtime.open_local(source_directory.path()).unwrap();
    let entry = source.list().await.unwrap().remove(0);
    let request = MoveRequest::new(
        vec![MoveEntry::new(entry.id().clone(), "output")],
        destination.identity.clone(),
        Confirmation::Confirmed,
    );

    let failure = FileOperation::new(
        runtime,
        OperationConfig::new(32, ConfirmationPolicy::Require),
    )
    .unwrap()
    .move_entries(&request, &CancellationToken::default(), |_| {})
    .await
    .unwrap_err();

    assert!(matches!(
        failure.error(),
        OperationError::VerificationFailed { .. }
    ));
    assert_eq!(failure.completed_entries(), 0);
    assert_eq!(failure.source().unwrap().entries().len(), 1);
    assert!(failure.destination().unwrap().entries().is_empty());
}

#[tokio::test]
async fn move_cleanup_failure_is_observable_without_deleting_the_source() {
    let source_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), b"verify me").unwrap();
    let destination = FakeDestination::new(None, None)
        .with_inspect_failure()
        .with_delete_failure();
    let runtime = LocationRuntime::new()
        .with_adapter(destination.clone())
        .unwrap();
    let source = runtime.open_local(source_directory.path()).unwrap();
    let entry = source.list().await.unwrap().remove(0);
    let request = MoveRequest::new(
        vec![MoveEntry::new(entry.id().clone(), "output")],
        destination.identity.clone(),
        Confirmation::Confirmed,
    );

    let failure = FileOperation::new(
        runtime,
        OperationConfig::new(32, ConfirmationPolicy::Require),
    )
    .unwrap()
    .move_entries(&request, &CancellationToken::default(), |_| {})
    .await
    .unwrap_err();

    assert!(matches!(failure.error(), OperationError::Cleanup { .. }));
    assert_eq!(failure.completed_entries(), 0);
    assert_eq!(failure.source().unwrap().entries().len(), 1);
    assert_eq!(failure.destination().unwrap().entries().len(), 1);
}

#[derive(Debug)]
struct FakeError(&'static str);

impl fmt::Display for FakeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl Error for FakeError {}

#[derive(Default)]
struct FakeState {
    staged: Vec<u8>,
    output: Vec<u8>,
    aborted: bool,
    committed: bool,
    deleted: bool,
    fail_listing: bool,
}

#[derive(Clone)]
struct FakeDestination {
    identity: LocationId,
    factory: IdentityFactory,
    state: Arc<Mutex<FakeState>>,
    fail_after: Option<usize>,
    reported_len: Option<u64>,
    fail_inspect: bool,
    fail_delete: bool,
    fail_listing_after_write_failure: bool,
}

impl FakeDestination {
    fn new(fail_after: Option<usize>, reported_len: Option<u64>) -> Self {
        let factory = IdentityFactory::new("test-destination").unwrap();
        let identity = factory.location_from_bytes(b"root");
        Self {
            identity,
            factory,
            state: Arc::new(Mutex::new(FakeState::default())),
            fail_after,
            reported_len,
            fail_inspect: false,
            fail_delete: false,
            fail_listing_after_write_failure: false,
        }
    }

    fn with_inspect_failure(mut self) -> Self {
        self.fail_inspect = true;
        self
    }

    fn with_delete_failure(mut self) -> Self {
        self.fail_delete = true;
        self
    }

    fn with_listing_failure_after_write_failure(mut self) -> Self {
        self.fail_listing_after_write_failure = true;
        self
    }

    fn output_entry(&self) -> Entry {
        self.factory
            .entry_from_bytes(
                &self.identity,
                b"output",
                OsString::from("output"),
                EntryKind::File,
            )
            .unwrap()
    }
}

impl LocationSession for FakeDestination {
    type Error = FakeError;

    fn identity(&self) -> &LocationId {
        &self.identity
    }

    fn display_name(&self) -> &OsStr {
        OsStr::new("fake")
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::none()
            .with(Mutation::WriteFile)
            .with(Mutation::WriteFileNoReplace)
            .with(Mutation::Delete)
    }

    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error> {
        Box::pin(async move {
            let state = self.state.lock().unwrap();
            if state.fail_listing {
                return Err(FakeError("injected listing failure"));
            }
            if state.output.is_empty() {
                Ok(Vec::new())
            } else {
                Ok(vec![self.output_entry()])
            }
        })
    }

    fn inspect<'a>(&'a self, _entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error> {
        Box::pin(async move {
            if self.fail_inspect {
                return Err(FakeError("injected inspect failure"));
            }
            let len = self
                .reported_len
                .unwrap_or(self.state.lock().unwrap().output.len() as u64);
            Ok(EntryMetadata::new(EntryKind::File, len))
        })
    }

    fn open_read<'a>(&'a self, _entry: &'a EntryId) -> SessionFuture<'a, EntryReader, Self::Error> {
        Box::pin(async { Err(FakeError("not readable")) })
    }

    fn begin_write<'a>(
        &'a self,
        _name: &'a OsStr,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        Box::pin(async move {
            Ok(Box::new(FakePendingWrite {
                writer: FakeWriter {
                    state: self.state.clone(),
                    fail_after: self.fail_after,
                    fail_listing_after_write_failure: self.fail_listing_after_write_failure,
                },
                state: self.state.clone(),
                entry: self.output_entry(),
            }) as Box<dyn PendingWrite<Error = FakeError>>)
        })
    }

    fn create_directory<'a>(&'a self, _name: &'a OsStr) -> SessionFuture<'a, Entry, Self::Error> {
        Box::pin(async { Err(FakeError("not supported")) })
    }

    fn rename<'a>(
        &'a self,
        _entry: &'a EntryId,
        _new_name: &'a OsStr,
        _existing: ExistingEntryPolicy,
    ) -> SessionFuture<'a, Entry, Self::Error> {
        Box::pin(async { Err(FakeError("not supported")) })
    }

    fn delete<'a>(&'a self, _entry: &'a EntryId) -> SessionFuture<'a, (), Self::Error> {
        Box::pin(async move {
            if self.fail_delete {
                return Err(FakeError("injected delete failure"));
            }
            let mut state = self.state.lock().unwrap();
            state.deleted = true;
            state.output.clear();
            Ok(())
        })
    }
}

impl LocationAdapter for FakeDestination {
    fn provider(&self) -> &ProviderId {
        self.factory.provider()
    }

    fn resolve(&self, location: &LocationId) -> Result<RuntimeSession, RuntimeError> {
        if location != &self.identity {
            return Err(RuntimeError::adapter(
                self.provider().as_str(),
                "resolve location",
                FakeError("unknown location"),
            ));
        }
        Ok(RuntimeSession::new(self.clone()))
    }

    fn open_entry(
        &self,
        _location: &LocationId,
        _entry: &EntryId,
    ) -> Result<RuntimeSession, RuntimeError> {
        Err(RuntimeError::adapter(
            self.provider().as_str(),
            "open entry",
            FakeError("not a directory"),
        ))
    }
}

struct FakeWriter {
    state: Arc<Mutex<FakeState>>,
    fail_after: Option<usize>,
    fail_listing_after_write_failure: bool,
}

impl AsyncWrite for FakeWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut state = self.state.lock().unwrap();
        if self
            .fail_after
            .is_some_and(|limit| state.staged.len() >= limit)
        {
            if self.fail_listing_after_write_failure {
                state.fail_listing = true;
            }
            return Poll::Ready(Err(io::Error::other("injected write failure")));
        }
        state.staged.extend_from_slice(buffer);
        Poll::Ready(Ok(buffer.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

struct FakePendingWrite {
    writer: FakeWriter,
    state: Arc<Mutex<FakeState>>,
    entry: Entry,
}

impl Drop for FakePendingWrite {
    fn drop(&mut self) {
        self.state.lock().unwrap().staged.clear();
    }
}

impl PendingWrite for FakePendingWrite {
    type Error = FakeError;

    fn writer(&mut self) -> Pin<&mut (dyn AsyncWrite + Send)> {
        let pinned: Pin<&mut FakeWriter> = Pin::new(&mut self.writer);
        pinned
    }

    fn commit(
        self: Box<Self>,
        _existing: ExistingEntryPolicy,
    ) -> SessionFuture<'static, PublishOutcome<Self::Error>, Self::Error> {
        Box::pin(async move {
            let entry = self.entry.clone();
            let mut state = self.state.lock().unwrap();
            state.output = std::mem::take(&mut state.staged);
            state.committed = true;
            drop(state);
            Ok(PublishOutcome::Published(entry))
        })
    }

    fn abort(self: Box<Self>) -> SessionFuture<'static, (), Self::Error> {
        Box::pin(async move {
            {
                let mut state = self.state.lock().unwrap();
                state.staged.clear();
                state.aborted = true;
            }
            Ok(())
        })
    }
}
