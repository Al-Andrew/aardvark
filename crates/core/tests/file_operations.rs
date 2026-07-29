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
        IdentityFactory, LocationId, LocationSession, Mutation, PendingWrite, SessionFuture,
        local::LocalLocation,
    },
    operation::{
        CancellationToken, Confirmation, ConfirmationPolicy, ConflictPolicy, CopyOutcome,
        OperationConfig, OperationEngine, OperationError, OperationEvent,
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
async fn large_copy_is_chunked_and_reports_monotonic_progress() {
    let source_directory = tempfile::tempdir().unwrap();
    let destination_directory = tempfile::tempdir().unwrap();
    let contents = vec![0x5a; 128 * 1024 + 17];
    fs::write(source_directory.path().join("large.bin"), &contents).unwrap();
    let source = LocalLocation::new(source_directory.path()).unwrap();
    let destination = LocalLocation::new(destination_directory.path()).unwrap();
    let entry = named_entry(&source, "large.bin").await;
    let cancellation = CancellationToken::default();
    let mut previous = 0;
    let mut largest_progress_step = 0;

    let outcome = engine(1024, ConfirmationPolicy::Require)
        .copy(
            &source,
            entry.id(),
            &destination,
            OsStr::new("copy.bin"),
            ConflictPolicy::Fail,
            Confirmation::NotConfirmed,
            &cancellation,
            |progress| {
                assert!(progress.bytes_transferred > previous);
                assert_eq!(progress.total_bytes, contents.len() as u64);
                largest_progress_step =
                    largest_progress_step.max(progress.bytes_transferred - previous);
                previous = progress.bytes_transferred;
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome, CopyOutcome::Copied);
    assert_eq!(previous, contents.len() as u64);
    assert!(largest_progress_step <= 1024);
    assert_eq!(
        fs::read(destination_directory.path().join("copy.bin")).unwrap(),
        contents
    );
}

#[tokio::test]
async fn cancellation_removes_temporary_and_final_outputs() {
    let source_directory = tempfile::tempdir().unwrap();
    let destination_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), vec![1; 32 * 1024]).unwrap();
    let source = LocalLocation::new(source_directory.path()).unwrap();
    let destination = LocalLocation::new(destination_directory.path()).unwrap();
    let entry = named_entry(&source, "source").await;
    let cancellation = CancellationToken::default();
    let callback_token = cancellation.clone();

    let error = engine(512, ConfirmationPolicy::NotRequired)
        .copy(
            &source,
            entry.id(),
            &destination,
            OsStr::new("output"),
            ConflictPolicy::Fail,
            Confirmation::NotConfirmed,
            &cancellation,
            move |_| callback_token.cancel(),
        )
        .await
        .unwrap_err();

    assert!(matches!(error, OperationError::Cancelled));
    assert!(
        fs::read_dir(destination_directory.path())
            .unwrap()
            .next()
            .is_none()
    );
}

#[tokio::test]
async fn conflict_policies_fail_skip_and_replace_without_partial_outputs() {
    let source_directory = tempfile::tempdir().unwrap();
    let destination_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), b"new").unwrap();
    fs::write(destination_directory.path().join("target"), b"old").unwrap();
    let source = LocalLocation::new(source_directory.path()).unwrap();
    let destination = LocalLocation::new(destination_directory.path()).unwrap();
    let entry = named_entry(&source, "source").await;
    let operation = engine(16, ConfirmationPolicy::NotRequired);
    let cancellation = CancellationToken::default();

    let error = operation
        .copy(
            &source,
            entry.id(),
            &destination,
            OsStr::new("target"),
            ConflictPolicy::Fail,
            Confirmation::NotConfirmed,
            &cancellation,
            |_| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(error, OperationError::Conflict));
    assert_eq!(
        fs::read(destination_directory.path().join("target")).unwrap(),
        b"old"
    );

    assert_eq!(
        operation
            .copy(
                &source,
                entry.id(),
                &destination,
                OsStr::new("target"),
                ConflictPolicy::Skip,
                Confirmation::NotConfirmed,
                &cancellation,
                |_| {},
            )
            .await
            .unwrap(),
        CopyOutcome::Skipped
    );
    assert_eq!(
        fs::read(destination_directory.path().join("target")).unwrap(),
        b"old"
    );

    operation
        .copy(
            &source,
            entry.id(),
            &destination,
            OsStr::new("target"),
            ConflictPolicy::Replace,
            Confirmation::NotConfirmed,
            &cancellation,
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(
        fs::read(destination_directory.path().join("target")).unwrap(),
        b"new"
    );
}

#[tokio::test]
async fn copy_replace_obeys_destructive_confirmation_policy() {
    let source_directory = tempfile::tempdir().unwrap();
    let destination_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), b"new").unwrap();
    fs::write(destination_directory.path().join("target"), b"old").unwrap();
    let source = LocalLocation::new(source_directory.path()).unwrap();
    let destination = LocalLocation::new(destination_directory.path()).unwrap();
    let entry = named_entry(&source, "source").await;
    let operation = engine(16, ConfirmationPolicy::Require);
    let cancellation = CancellationToken::default();

    let error = operation
        .copy(
            &source,
            entry.id(),
            &destination,
            OsStr::new("target"),
            ConflictPolicy::Replace,
            Confirmation::NotConfirmed,
            &cancellation,
            |_| {},
        )
        .await
        .unwrap_err();

    assert!(matches!(error, OperationError::ConfirmationRequired));
    assert_eq!(
        fs::read(destination_directory.path().join("target")).unwrap(),
        b"old"
    );

    operation
        .copy(
            &source,
            entry.id(),
            &destination,
            OsStr::new("target"),
            ConflictPolicy::Replace,
            Confirmation::Confirmed,
            &cancellation,
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(
        fs::read(destination_directory.path().join("target")).unwrap(),
        b"new"
    );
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
    let source = LocalLocation::new(source_directory.path()).unwrap();
    let entry = named_entry(&source, "source").await;
    let destination = FakeDestination::new(Some(700), None);

    let error = engine(256, ConfirmationPolicy::NotRequired)
        .copy(
            &source,
            entry.id(),
            &destination,
            OsStr::new("output"),
            ConflictPolicy::Fail,
            Confirmation::NotConfirmed,
            &CancellationToken::default(),
            |_| {},
        )
        .await
        .unwrap_err();

    assert!(matches!(error, OperationError::Io { .. }));
    let state = destination.state.lock().unwrap();
    assert!(state.aborted);
    assert!(!state.committed);
    assert!(state.output.is_empty());
}

#[tokio::test]
async fn inspect_failure_after_commit_removes_published_output() {
    let source_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), b"verify me").unwrap();
    let source = LocalLocation::new(source_directory.path()).unwrap();
    let entry = named_entry(&source, "source").await;
    let destination = FakeDestination::new(None, None).with_inspect_failure();

    let error = engine(32, ConfirmationPolicy::NotRequired)
        .copy(
            &source,
            entry.id(),
            &destination,
            OsStr::new("output"),
            ConflictPolicy::Fail,
            Confirmation::NotConfirmed,
            &CancellationToken::default(),
            |_| {},
        )
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        OperationError::Location {
            operation: "verify output",
            ..
        }
    ));
    let state = destination.state.lock().unwrap();
    assert!(state.committed);
    assert!(state.deleted);
    assert!(state.output.is_empty());
}

#[tokio::test]
async fn inspect_and_committed_output_cleanup_failures_are_both_reported() {
    let source_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), b"verify me").unwrap();
    let source = LocalLocation::new(source_directory.path()).unwrap();
    let entry = named_entry(&source, "source").await;
    let destination = FakeDestination::new(None, None)
        .with_inspect_failure()
        .with_delete_failure();

    let error = engine(32, ConfirmationPolicy::NotRequired)
        .copy(
            &source,
            entry.id(),
            &destination,
            OsStr::new("output"),
            ConflictPolicy::Fail,
            Confirmation::NotConfirmed,
            &CancellationToken::default(),
            |_| {},
        )
        .await
        .unwrap_err();

    let OperationError::Cleanup { operation, cleanup } = error else {
        panic!("inspection and cleanup failures were not preserved");
    };
    assert!(matches!(
        *operation,
        OperationError::Location {
            operation: "verify output",
            ..
        }
    ));
    assert_eq!(cleanup.to_string(), "injected delete failure");
    let state = destination.state.lock().unwrap();
    assert!(state.committed);
    assert!(!state.deleted);
    assert!(!state.output.is_empty());
}

#[tokio::test]
async fn move_keeps_source_until_destination_passes_verification() {
    let source_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source"), b"verify me").unwrap();
    let source = LocalLocation::new(source_directory.path()).unwrap();
    let entry = named_entry(&source, "source").await;
    let destination = FakeDestination::new(None, Some(0));

    let error = engine(32, ConfirmationPolicy::Require)
        .move_entry(
            &source,
            entry.id(),
            &destination,
            OsStr::new("output"),
            ConflictPolicy::Fail,
            Confirmation::Confirmed,
            &CancellationToken::default(),
            |_| {},
        )
        .await
        .unwrap_err();

    assert!(matches!(error, OperationError::VerificationFailed { .. }));
    assert!(source_directory.path().join("source").exists());
    assert!(destination.state.lock().unwrap().deleted);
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
}

struct FakeDestination {
    identity: LocationId,
    factory: IdentityFactory,
    state: Arc<Mutex<FakeState>>,
    fail_after: Option<usize>,
    reported_len: Option<u64>,
    fail_inspect: bool,
    fail_delete: bool,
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
            .with(Mutation::Delete)
    }

    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error> {
        Box::pin(async { Ok(Vec::new()) })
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

struct FakeWriter {
    state: Arc<Mutex<FakeState>>,
    fail_after: Option<usize>,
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

impl PendingWrite for FakePendingWrite {
    type Error = FakeError;

    fn writer(&mut self) -> Pin<&mut (dyn AsyncWrite + Send)> {
        let pinned: Pin<&mut FakeWriter> = Pin::new(&mut self.writer);
        pinned
    }

    fn commit(
        self: Box<Self>,
        _existing: ExistingEntryPolicy,
    ) -> SessionFuture<'static, Entry, Self::Error> {
        Box::pin(async move {
            let mut state = self.state.lock().unwrap();
            state.output = std::mem::take(&mut state.staged);
            state.committed = true;
            Ok(self.entry)
        })
    }

    fn abort(self: Box<Self>) -> SessionFuture<'static, (), Self::Error> {
        Box::pin(async move {
            let mut state = self.state.lock().unwrap();
            state.staged.clear();
            state.aborted = true;
            Ok(())
        })
    }
}
