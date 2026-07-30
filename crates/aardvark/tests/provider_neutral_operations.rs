use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fmt,
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use aardvark::execute_file_operation;
use aardvark_core::{
    application::{ApplicationState, Command, Effect, Event, LocationSnapshot, OperationStatus},
    location::{
        Capabilities, Entry, EntryId, EntryKind, EntryMetadata, EntryReader, ExistingEntryPolicy,
        IdentityFactory, LocationAdapter, LocationId, LocationRuntime, LocationSession, Mutation,
        PendingWrite, ProviderId, PublishOutcome, RuntimeError, RuntimeSession, SessionFuture,
    },
    operation::{
        CancellationToken, ConfirmationPolicy, FileOperation, FileOperationDecision,
        FileOperationEntry, FileOperationInteraction, FileOperationKind, FileOperationPrompt,
        FileOperationRequest, FileOperationUpdate, OperationConfig,
    },
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
};

#[derive(Clone, Debug)]
struct FakeError(&'static str);

impl fmt::Display for FakeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for FakeError {}

#[derive(Default)]
struct MemoryState {
    files: HashMap<EntryId, (Entry, Vec<u8>)>,
    staged: Vec<u8>,
}

#[derive(Clone)]
struct MemoryLocation {
    factory: IdentityFactory,
    identity: LocationId,
    display_name: OsString,
    state: Arc<Mutex<MemoryState>>,
    cancel_during_read: Option<CancellationToken>,
    fail_listing: Arc<AtomicBool>,
}

impl MemoryLocation {
    fn new(provider: &str, display_name: &str) -> Self {
        let factory = IdentityFactory::new(provider).unwrap();
        let identity = factory.location_from_bytes(b"root");
        Self {
            factory,
            identity,
            display_name: display_name.into(),
            state: Arc::new(Mutex::new(MemoryState::default())),
            cancel_during_read: None,
            fail_listing: Arc::new(AtomicBool::new(false)),
        }
    }

    fn with_file(self, name: &str, contents: &[u8]) -> Self {
        self.insert_file(name, contents);
        self
    }

    fn insert_file(&self, name: &str, contents: &[u8]) {
        let entry = self
            .factory
            .entry_from_bytes(
                &self.identity,
                name.as_bytes(),
                name.into(),
                EntryKind::File,
            )
            .unwrap();
        self.state
            .lock()
            .unwrap()
            .files
            .insert(entry.id().clone(), (entry, contents.to_vec()));
    }

    fn cancel_during_read(mut self, token: CancellationToken) -> Self {
        self.cancel_during_read = Some(token);
        self
    }

    async fn snapshot(&self) -> LocationSnapshot {
        LocationSnapshot::new(
            self.identity.clone(),
            self.display_name.clone(),
            self.list().await.unwrap(),
        )
        .unwrap()
    }

    fn contains(&self, name: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .files
            .values()
            .any(|(entry, _)| entry.name() == name)
    }

    fn staged_is_empty(&self) -> bool {
        self.state.lock().unwrap().staged.is_empty()
    }

    fn fail_future_listings(&self) {
        self.fail_listing.store(true, Ordering::Relaxed);
    }
}

impl LocationSession for MemoryLocation {
    type Error = FakeError;

    fn identity(&self) -> &LocationId {
        &self.identity
    }

    fn display_name(&self) -> &OsStr {
        &self.display_name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::none()
            .with(Mutation::WriteFile)
            .with(Mutation::Delete)
    }

    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error> {
        Box::pin(async move {
            if self.fail_listing.load(Ordering::Relaxed) {
                return Err(FakeError("injected listing failure"));
            }
            let mut entries: Vec<_> = self
                .state
                .lock()
                .unwrap()
                .files
                .values()
                .map(|(entry, _)| entry.clone())
                .collect();
            entries.sort_by(|left, right| left.name().cmp(right.name()));
            Ok(entries)
        })
    }

    fn inspect<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error> {
        Box::pin(async move {
            self.state
                .lock()
                .unwrap()
                .files
                .get(entry)
                .map(|(_, contents)| EntryMetadata::new(EntryKind::File, contents.len() as u64))
                .ok_or(FakeError("missing entry"))
        })
    }

    fn open_read<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryReader, Self::Error> {
        Box::pin(async move {
            let contents = self
                .state
                .lock()
                .unwrap()
                .files
                .get(entry)
                .map(|(_, contents)| contents.clone())
                .ok_or(FakeError("missing entry"))?;
            Ok(Box::pin(MemoryReader {
                contents,
                offset: 0,
                cancellation: self.cancel_during_read.clone(),
                cancelled: false,
            }) as EntryReader)
        })
    }

    fn begin_write<'a>(
        &'a self,
        name: &'a OsStr,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        Box::pin(async move {
            self.state.lock().unwrap().staged.clear();
            Ok(Box::new(MemoryPendingWrite {
                writer: MemoryWriter {
                    state: self.state.clone(),
                },
                state: self.state.clone(),
                factory: self.factory.clone(),
                identity: self.identity.clone(),
                name: name.to_owned(),
            }) as Box<dyn PendingWrite<Error = FakeError>>)
        })
    }

    fn create_directory<'a>(&'a self, _name: &'a OsStr) -> SessionFuture<'a, Entry, Self::Error> {
        Box::pin(async { Err(FakeError("unsupported")) })
    }

    fn rename<'a>(
        &'a self,
        _entry: &'a EntryId,
        _new_name: &'a OsStr,
        _existing: ExistingEntryPolicy,
    ) -> SessionFuture<'a, Entry, Self::Error> {
        Box::pin(async { Err(FakeError("unsupported")) })
    }

    fn delete<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, (), Self::Error> {
        Box::pin(async move {
            self.state
                .lock()
                .unwrap()
                .files
                .remove(entry)
                .map(|_| ())
                .ok_or(FakeError("missing entry"))
        })
    }
}

impl LocationAdapter for MemoryLocation {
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

struct MemoryReader {
    contents: Vec<u8>,
    offset: usize,
    cancellation: Option<CancellationToken>,
    cancelled: bool,
}

impl AsyncRead for MemoryReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let remaining = &self.contents[self.offset..];
        if remaining.is_empty() {
            return Poll::Ready(Ok(()));
        }
        let count = remaining.len().min(buffer.remaining()).min(4);
        buffer.put_slice(&remaining[..count]);
        self.offset += count;
        if !self.cancelled {
            if let Some(cancellation) = &self.cancellation {
                cancellation.cancel();
            }
            self.cancelled = true;
        }
        Poll::Ready(Ok(()))
    }
}

struct MemoryWriter {
    state: Arc<Mutex<MemoryState>>,
}

impl AsyncWrite for MemoryWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.state.lock().unwrap().staged.extend_from_slice(buffer);
        Poll::Ready(Ok(buffer.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

struct MemoryPendingWrite {
    writer: MemoryWriter,
    state: Arc<Mutex<MemoryState>>,
    factory: IdentityFactory,
    identity: LocationId,
    name: OsString,
}

impl Drop for MemoryPendingWrite {
    fn drop(&mut self) {
        self.state.lock().unwrap().staged.clear();
    }
}

impl PendingWrite for MemoryPendingWrite {
    type Error = FakeError;

    fn writer(&mut self) -> Pin<&mut (dyn AsyncWrite + Send)> {
        let pinned: Pin<&mut MemoryWriter> = Pin::new(&mut self.writer);
        pinned
    }

    fn commit(
        self: Box<Self>,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'static, PublishOutcome<Self::Error>, Self::Error> {
        Box::pin(async move {
            let key = self.name.to_string_lossy().as_bytes().to_vec();
            let entry = self
                .factory
                .entry_from_bytes(&self.identity, key, self.name.clone(), EntryKind::File)
                .map_err(|_| FakeError("invalid identity"))?;
            let mut state = self.state.lock().unwrap();
            if existing == ExistingEntryPolicy::Fail
                && state
                    .files
                    .values()
                    .any(|(candidate, _)| candidate.name() == entry.name())
            {
                let conflict = state
                    .files
                    .values()
                    .find(|(candidate, _)| candidate.name() == entry.name())
                    .expect("conflict was found")
                    .0
                    .clone();
                drop(state);
                return Ok(PublishOutcome::Conflict {
                    existing: conflict,
                    pending: self,
                });
            }
            let contents = std::mem::take(&mut state.staged);
            state
                .files
                .insert(entry.id().clone(), (entry.clone(), contents));
            drop(state);
            Ok(PublishOutcome::Published(entry))
        })
    }

    fn abort(self: Box<Self>) -> SessionFuture<'static, (), Self::Error> {
        Box::pin(async move {
            {
                self.state.lock().unwrap().staged.clear();
            }
            Ok(())
        })
    }
}

fn select_first(
    application: &mut ApplicationState,
    command: Command,
) -> aardvark_core::application::FileOperationExecution {
    application.handle_event(Event::Command(Command::ToggleSelection));
    let effects = application.handle_event(Event::Command(command));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("operation did not start");
    };
    request.clone()
}

#[tokio::test]
async fn fake_cross_provider_move_executes_through_the_provider_neutral_seam() {
    let source = MemoryLocation::new("fake-source-provider", "Source cloud")
        .with_file("cross.txt", b"cross provider");
    let destination = MemoryLocation::new("fake-destination-provider", "Destination cloud");
    let mut application =
        ApplicationState::new(source.snapshot().await, destination.snapshot().await);
    application.handle_event(Event::Command(Command::ToggleSelection));
    let effects = application.handle_event(Event::Command(Command::MoveSelected));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("move did not start");
    };
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (decisions, decision_receiver) = mpsc::unbounded_channel();
    decisions.send(FileOperationDecision::Confirm).unwrap();

    let runtime = operation_runtime(&source, &destination);
    execute_file_operation(
        &runtime,
        request.clone(),
        CancellationToken::default(),
        sender.clone(),
        decision_receiver,
    )
    .await;
    while let Ok(event) = receiver.try_recv() {
        application.handle_event(event);
    }

    assert!(!source.contains("cross.txt"));
    assert!(destination.contains("cross.txt"));
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Completed { .. })
    ));
}

#[tokio::test]
async fn multi_entry_move_resumes_after_a_runtime_conflict_without_replaying_completed_entries() {
    let source = MemoryLocation::new("fake-resume-source", "Move source")
        .with_file("alpha.txt", b"already moved")
        .with_file("bravo.txt", b"replace me");
    let destination = MemoryLocation::new("fake-resume-destination", "Move destination");
    let mut application =
        ApplicationState::new(source.snapshot().await, destination.snapshot().await);
    application.handle_event(Event::Command(Command::ToggleSelection));
    application.handle_event(Event::Command(Command::CursorDown));
    application.handle_event(Event::Command(Command::ToggleSelection));
    let effects = application.handle_event(Event::Command(Command::MoveSelected));
    let [Effect::RunOperation(initial)] = effects.as_slice() else {
        panic!("move did not start");
    };
    destination.insert_file("bravo.txt", b"runtime conflict");
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (decisions, decision_receiver) = mpsc::unbounded_channel();
    decisions.send(FileOperationDecision::Confirm).unwrap();
    decisions.send(FileOperationDecision::Confirm).unwrap();

    let runtime = operation_runtime(&source, &destination);
    execute_file_operation(
        &runtime,
        initial.clone(),
        CancellationToken::default(),
        sender.clone(),
        decision_receiver,
    )
    .await;
    while let Ok(event) = receiver.try_recv() {
        application.handle_event(event);
    }
    assert!(!source.contains("alpha.txt"));
    assert!(!source.contains("bravo.txt"));
    assert!(destination.contains("alpha.txt"));
    assert!(destination.contains("bravo.txt"));
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Completed { .. })
    ));
}

#[tokio::test]
async fn cancellation_cleans_staged_output_and_application_input_remains_responsive() {
    let cancellation = CancellationToken::default();
    let source = MemoryLocation::new("fake-cancel-source", "Slow source")
        .with_file("large.txt", b"more than one read")
        .with_file("other.txt", b"still browsable")
        .cancel_during_read(cancellation.clone());
    let destination = MemoryLocation::new("fake-cancel-destination", "Cancel destination");
    let mut application =
        ApplicationState::new(source.snapshot().await, destination.snapshot().await);
    let request = select_first(&mut application, Command::CopySelected);
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (_decisions, decision_receiver) = mpsc::unbounded_channel();

    let runtime = operation_runtime(&source, &destination);
    execute_file_operation(
        &runtime,
        request,
        cancellation,
        sender.clone(),
        decision_receiver,
    )
    .await;
    application.handle_event(Event::Command(Command::CursorDown));
    while let Ok(event) = receiver.try_recv() {
        application.handle_event(event);
    }

    assert!(!destination.contains("large.txt"));
    assert!(destination.staged_is_empty());
    assert_eq!(
        application
            .panel(aardvark_core::application::PanelId::Left)
            .cursor_index(),
        Some(1)
    );
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Cancelled)
    ));
}

#[tokio::test]
async fn refresh_failures_retain_both_provider_display_names() {
    let source = MemoryLocation::new("fake-refresh-source", "Readable source")
        .with_file("file.txt", b"data");
    let destination = MemoryLocation::new("fake-refresh-destination", "Writable destination");
    let mut application =
        ApplicationState::new(source.snapshot().await, destination.snapshot().await);
    let request = select_first(&mut application, Command::CopySelected);
    source.fail_future_listings();
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (_decisions, decision_receiver) = mpsc::unbounded_channel();

    let runtime = operation_runtime(&source, &destination);
    execute_file_operation(
        &runtime,
        request,
        CancellationToken::default(),
        sender.clone(),
        decision_receiver,
    )
    .await;
    while let Ok(event) = receiver.try_recv() {
        application.handle_event(event);
    }

    let Some(OperationStatus::Failed(failure)) = application.operation() else {
        panic!("refresh failure was not retained");
    };
    assert_eq!(
        failure.source_location_name(),
        OsStr::new("Readable source")
    );
    assert_eq!(
        failure.destination_location_name(),
        OsStr::new("Writable destination")
    );
    assert!(failure.summary().contains("source panel failed to refresh"));
}

fn operation_runtime(source: &MemoryLocation, destination: &MemoryLocation) -> LocationRuntime {
    LocationRuntime::new()
        .with_adapter(source.clone())
        .unwrap()
        .with_adapter(destination.clone())
        .unwrap()
}

struct RefreshFailureInteraction {
    source: MemoryLocation,
    destination: MemoryLocation,
    injected: bool,
    updates: Vec<FileOperationUpdate>,
}

impl FileOperationInteraction for RefreshFailureInteraction {
    fn update(&mut self, update: FileOperationUpdate) {
        if !self.injected && matches!(update, FileOperationUpdate::Progress { .. }) {
            self.source.fail_future_listings();
            self.destination.fail_future_listings();
            self.injected = true;
        }
        self.updates.push(update);
    }

    fn decide<'a>(
        &'a mut self,
        _prompt: &'a FileOperationPrompt,
    ) -> Pin<Box<dyn Future<Output = FileOperationDecision> + Send + 'a>> {
        Box::pin(async { panic!("refresh failure workflow did not expect a prompt") })
    }
}

#[tokio::test]
async fn lifecycle_failure_preserves_both_post_transfer_refresh_causes_and_identities() {
    let source =
        MemoryLocation::new("lifecycle-refresh-source", "Source").with_file("source.txt", b"data");
    let destination = MemoryLocation::new("lifecycle-refresh-destination", "Destination");
    let runtime = operation_runtime(&source, &destination);
    let entry = runtime
        .resolve(&source.identity)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = FileOperationRequest::new(
        FileOperationKind::Copy,
        vec![FileOperationEntry::new(entry.id().clone(), entry.name())],
        destination.identity.clone(),
    );
    let mut interaction = RefreshFailureInteraction {
        source: source.clone(),
        destination: destination.clone(),
        injected: false,
        updates: Vec::new(),
    };

    FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::NotRequired),
    )
    .unwrap()
    .run(&request, &CancellationToken::default(), &mut interaction)
    .await;

    let Some(FileOperationUpdate::Failed(failure)) = interaction.updates.last() else {
        panic!("lifecycle did not retain the refresh failure");
    };
    assert_eq!(failure.entry().id(), entry.id());
    assert_eq!(failure.destination(), &destination.identity);
    assert_eq!(failure.source_location_name(), OsStr::new("Source"));
    assert_eq!(
        failure.destination_location_name(),
        OsStr::new("Destination")
    );
    assert_eq!(
        failure.summary(),
        "operation completed, but both panels failed to refresh"
    );
    assert!(
        std::error::Error::source(failure.source_refresh_error().unwrap())
            .unwrap()
            .to_string()
            .contains("lifecycle-refresh-source")
    );
    assert!(
        std::error::Error::source(failure.destination_refresh_error().unwrap())
            .unwrap()
            .to_string()
            .contains("lifecycle-refresh-destination")
    );
}
