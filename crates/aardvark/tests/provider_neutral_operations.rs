use std::{
    ffi::OsStr,
    fmt,
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use aardvark::{execute_file_operation, load_location_snapshot};
use aardvark_core::{
    application::{ApplicationState, Command, Effect, Event, LocationSnapshot, OperationStatus},
    location::{
        Capabilities, Entry, EntryId, EntryMetadata, EntryReader, ExistingEntryPolicy,
        LocationAdapter, LocationId, LocationRuntime, LocationSession, PendingWrite, ProviderId,
        RuntimeError, RuntimeSession, SessionFuture, TransferContext,
        memory::MemoryLocationAdapter,
    },
    operation::{
        CancellationToken, ConfirmationPolicy, FileOperation, FileOperationDecision,
        FileOperationEntry, FileOperationInteraction, FileOperationKind, FileOperationPrompt,
        FileOperationRequest, FileOperationUpdate, OperationConfig,
    },
};
use tokio::{io::AsyncRead, sync::mpsc};

#[derive(Clone, Debug)]
struct InjectedFailure(&'static str);

impl fmt::Display for InjectedFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for InjectedFailure {}

#[derive(Clone)]
struct TestLocation {
    adapter: MemoryLocationAdapter,
    root: LocationId,
}

impl TestLocation {
    fn new(provider: &str, display_name: &str) -> Self {
        let adapter = MemoryLocationAdapter::new(provider, display_name).unwrap();
        let root = adapter.root();
        Self { adapter, root }
    }

    fn with_file(self, name: &str, contents: &[u8]) -> Self {
        self.insert_file(name, contents);
        self
    }

    fn insert_file(&self, name: &str, contents: &[u8]) {
        self.adapter
            .create_file(&self.root, name, contents)
            .unwrap();
    }

    async fn snapshot(&self, runtime: &LocationRuntime) -> LocationSnapshot {
        load_location_snapshot(runtime, &self.root).await.unwrap()
    }

    async fn contains(&self, runtime: &LocationRuntime, name: &str) -> bool {
        runtime
            .resolve(&self.root)
            .unwrap()
            .list()
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.name() == OsStr::new(name))
    }
}

#[derive(Clone)]
struct FaultAdapter {
    inner: MemoryLocationAdapter,
    fail_listing: Arc<AtomicBool>,
    cancel_during_read: Option<CancellationToken>,
}

impl FaultAdapter {
    fn new(inner: MemoryLocationAdapter) -> Self {
        Self {
            inner,
            fail_listing: Arc::new(AtomicBool::new(false)),
            cancel_during_read: None,
        }
    }

    fn cancel_during_read(mut self, cancellation: CancellationToken) -> Self {
        self.cancel_during_read = Some(cancellation);
        self
    }

    fn fail_future_listings(&self) {
        self.fail_listing.store(true, Ordering::Relaxed);
    }

    fn wrap_session(&self, inner: RuntimeSession) -> RuntimeSession {
        RuntimeSession::from_runtime(FaultSession {
            inner,
            provider: self.provider().as_str().to_owned(),
            fail_listing: self.fail_listing.clone(),
            cancel_during_read: self.cancel_during_read.clone(),
        })
    }
}

impl LocationAdapter for FaultAdapter {
    fn provider(&self) -> &ProviderId {
        self.inner.provider()
    }

    fn resolve(&self, location: &LocationId) -> Result<RuntimeSession, RuntimeError> {
        self.inner
            .resolve(location)
            .map(|inner| self.wrap_session(inner))
    }

    fn open_entry(
        &self,
        location: &LocationId,
        entry: &EntryId,
    ) -> Result<RuntimeSession, RuntimeError> {
        self.inner
            .open_entry(location, entry)
            .map(|inner| self.wrap_session(inner))
    }
}

struct FaultSession {
    inner: RuntimeSession,
    provider: String,
    fail_listing: Arc<AtomicBool>,
    cancel_during_read: Option<CancellationToken>,
}

impl FaultSession {
    async fn wrap_reader(
        &self,
        reader: SessionFuture<'_, EntryReader, RuntimeError>,
    ) -> Result<EntryReader, RuntimeError> {
        let reader = reader.await?;
        Ok(match &self.cancel_during_read {
            Some(cancellation) => Box::pin(CancellingReader {
                inner: reader,
                cancellation: cancellation.clone(),
                cancelled: false,
            }),
            None => reader,
        })
    }
}

impl LocationSession for FaultSession {
    type Error = RuntimeError;

    fn identity(&self) -> &LocationId {
        self.inner.identity()
    }

    fn display_name(&self) -> &OsStr {
        self.inner.display_name()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error> {
        Box::pin(async move {
            if self.fail_listing.load(Ordering::Relaxed) {
                return Err(RuntimeError::adapter(
                    self.provider.clone(),
                    "list location",
                    InjectedFailure("injected listing failure"),
                ));
            }
            self.inner.list().await
        })
    }

    fn inspect<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error> {
        self.inner.inspect(entry)
    }

    fn open_read<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryReader, Self::Error> {
        Box::pin(async move { self.wrap_reader(self.inner.open_read(entry)).await })
    }

    fn open_read_controlled<'a>(
        &'a self,
        entry: &'a EntryId,
        context: TransferContext,
    ) -> SessionFuture<'a, EntryReader, Self::Error> {
        Box::pin(async move {
            self.wrap_reader(self.inner.open_read_controlled(entry, context))
                .await
        })
    }

    fn begin_write<'a>(
        &'a self,
        name: &'a OsStr,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        self.inner.begin_write(name)
    }

    fn begin_write_controlled<'a>(
        &'a self,
        name: &'a OsStr,
        context: TransferContext,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        self.inner.begin_write_controlled(name, context)
    }

    fn reports_read_progress(&self) -> bool {
        self.inner.reports_read_progress()
    }

    fn reports_write_progress(&self) -> bool {
        self.inner.reports_write_progress()
    }

    fn create_directory<'a>(&'a self, name: &'a OsStr) -> SessionFuture<'a, Entry, Self::Error> {
        self.inner.create_directory(name)
    }

    fn rename<'a>(
        &'a self,
        entry: &'a EntryId,
        new_name: &'a OsStr,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'a, Entry, Self::Error> {
        self.inner.rename(entry, new_name, existing)
    }

    fn delete<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, (), Self::Error> {
        self.inner.delete(entry)
    }
}

struct CancellingReader {
    inner: EntryReader,
    cancellation: CancellationToken,
    cancelled: bool,
}

impl AsyncRead for CancellingReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let filled = buffer.filled().len();
        match self.inner.as_mut().poll_read(context, buffer) {
            Poll::Ready(Ok(())) => {
                if !self.cancelled && buffer.filled().len() > filled {
                    self.cancellation.cancel();
                    self.cancelled = true;
                }
                Poll::Ready(Ok(()))
            }
            other => other,
        }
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
async fn memory_cross_provider_move_executes_through_the_provider_neutral_seam() {
    let source = TestLocation::new("memory-source-provider", "Source cloud")
        .with_file("cross.txt", b"cross provider");
    let destination = TestLocation::new("memory-destination-provider", "Destination cloud");
    let runtime = operation_runtime(&source, &destination);
    let mut application = ApplicationState::new(
        source.snapshot(&runtime).await,
        destination.snapshot(&runtime).await,
    );
    application.handle_event(Event::Command(Command::ToggleSelection));
    let effects = application.handle_event(Event::Command(Command::MoveSelected));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("move did not start");
    };
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (decisions, decision_receiver) = mpsc::unbounded_channel();
    decisions.send(FileOperationDecision::Confirm).unwrap();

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

    assert!(!source.contains(&runtime, "cross.txt").await);
    assert!(destination.contains(&runtime, "cross.txt").await);
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Completed { .. })
    ));
}

#[tokio::test]
async fn multi_entry_move_resumes_after_a_runtime_conflict_without_replaying_completed_entries() {
    let source = TestLocation::new("memory-resume-source", "Move source")
        .with_file("alpha.txt", b"already moved")
        .with_file("bravo.txt", b"replace me");
    let destination = TestLocation::new("memory-resume-destination", "Move destination");
    let runtime = operation_runtime(&source, &destination);
    let mut application = ApplicationState::new(
        source.snapshot(&runtime).await,
        destination.snapshot(&runtime).await,
    );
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
    assert!(!source.contains(&runtime, "alpha.txt").await);
    assert!(!source.contains(&runtime, "bravo.txt").await);
    assert!(destination.contains(&runtime, "alpha.txt").await);
    assert!(destination.contains(&runtime, "bravo.txt").await);
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Completed { .. })
    ));
}

#[tokio::test]
async fn cancellation_cleans_staged_output_and_application_input_remains_responsive() {
    let cancellation = CancellationToken::default();
    let source = TestLocation::new("memory-cancel-source", "Slow source")
        .with_file("large.txt", b"more than one read")
        .with_file("other.txt", b"still browsable");
    let destination = TestLocation::new("memory-cancel-destination", "Cancel destination");
    let source_faults =
        FaultAdapter::new(source.adapter.clone()).cancel_during_read(cancellation.clone());
    let runtime = LocationRuntime::new()
        .with_adapter(source_faults)
        .unwrap()
        .with_adapter(destination.adapter.clone())
        .unwrap();
    let mut application = ApplicationState::new(
        source.snapshot(&runtime).await,
        destination.snapshot(&runtime).await,
    );
    let request = select_first(&mut application, Command::CopySelected);
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (_decisions, decision_receiver) = mpsc::unbounded_channel();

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

    assert!(!destination.contains(&runtime, "large.txt").await);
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
    let source = TestLocation::new("memory-refresh-source", "Readable source")
        .with_file("file.txt", b"data");
    let destination = TestLocation::new("memory-refresh-destination", "Writable destination");
    let source_faults = FaultAdapter::new(source.adapter.clone());
    let runtime = LocationRuntime::new()
        .with_adapter(source_faults.clone())
        .unwrap()
        .with_adapter(destination.adapter.clone())
        .unwrap();
    let mut application = ApplicationState::new(
        source.snapshot(&runtime).await,
        destination.snapshot(&runtime).await,
    );
    let request = select_first(&mut application, Command::CopySelected);
    source_faults.fail_future_listings();
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (_decisions, decision_receiver) = mpsc::unbounded_channel();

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

fn operation_runtime(source: &TestLocation, destination: &TestLocation) -> LocationRuntime {
    LocationRuntime::new()
        .with_adapter(source.adapter.clone())
        .unwrap()
        .with_adapter(destination.adapter.clone())
        .unwrap()
}

struct RefreshFailureInteraction {
    source: FaultAdapter,
    destination: FaultAdapter,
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
        TestLocation::new("lifecycle-refresh-source", "Source").with_file("source.txt", b"data");
    let destination = TestLocation::new("lifecycle-refresh-destination", "Destination");
    let source_faults = FaultAdapter::new(source.adapter.clone());
    let destination_faults = FaultAdapter::new(destination.adapter.clone());
    let runtime = LocationRuntime::new()
        .with_adapter(source_faults.clone())
        .unwrap()
        .with_adapter(destination_faults.clone())
        .unwrap();
    let entry = runtime
        .resolve(&source.root)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = FileOperationRequest::new(
        FileOperationKind::Copy,
        vec![FileOperationEntry::new(entry.id().clone(), entry.name())],
        destination.root.clone(),
    );
    let mut interaction = RefreshFailureInteraction {
        source: source_faults,
        destination: destination_faults,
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
    assert_eq!(failure.destination(), &destination.root);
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
