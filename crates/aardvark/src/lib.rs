use std::{future::Future, path::Path, pin::Pin};

use aardvark_core::{
    application::{
        Event, FileOperationExecution, LocationSnapshot, NavigationFailure, NavigationRequest,
        NavigationResult, NavigationTarget, OperationToken,
    },
    location::{LocationRuntime, LocationSession},
    operation::{
        CancellationToken, ConfirmationPolicy, FileOperation, FileOperationDecision,
        FileOperationInteraction, FileOperationPrompt, FileOperationUpdate, OperationConfig,
    },
};
use tokio::sync::mpsc;

pub mod native_locations;
pub mod scripting;
pub mod shell;

pub async fn load_local_snapshot(
    runtime: &LocationRuntime,
    path: impl AsRef<Path>,
) -> Result<LocationSnapshot, NavigationFailure> {
    let location = runtime.open_local(path.as_ref()).map_err(|source| {
        NavigationFailure::with_source(
            format!("could not open local location {}", path.as_ref().display()),
            source,
        )
    })?;
    snapshot(&location).await
}

pub async fn load_location_snapshot(
    runtime: &LocationRuntime,
    location: &aardvark_core::location::LocationId,
) -> Result<LocationSnapshot, NavigationFailure> {
    let session = runtime
        .resolve(location)
        .map_err(|source| NavigationFailure::with_source("could not resolve location", source))?;
    snapshot(&session).await
}

pub async fn execute_navigation(runtime: &LocationRuntime, request: NavigationRequest) -> Event {
    let result = navigate(runtime, &request).await;
    Event::NavigationCompleted {
        token: request.token(),
        result,
    }
}

async fn navigate(runtime: &LocationRuntime, request: &NavigationRequest) -> NavigationResult {
    let target = match request.target() {
        NavigationTarget::Entry(entry) => runtime.open_entry(request.from(), entry),
        NavigationTarget::Location(location) => runtime.resolve(location),
    };
    let target = match target {
        Ok(target) => target,
        Err(error) => {
            return NavigationResult::Failure(NavigationFailure::with_source(
                "could not open the requested location",
                error,
            ));
        }
    };
    match snapshot(&target).await {
        Ok(snapshot) => NavigationResult::Success(snapshot),
        Err(error) => NavigationResult::Failure(error),
    }
}

async fn snapshot<S>(location: &S) -> Result<LocationSnapshot, NavigationFailure>
where
    S: LocationSession,
{
    let entries = location.list().await.map_err(|source| {
        NavigationFailure::with_source(
            format!(
                "could not list location {}",
                location.display_name().to_string_lossy()
            ),
            source,
        )
    })?;
    LocationSnapshot::new(
        location.identity().clone(),
        location.display_name().to_owned(),
        entries,
    )
    .map_err(|source| {
        NavigationFailure::with_source(
            format!(
                "location {} returned inconsistent entry identities",
                location.display_name().to_string_lossy()
            ),
            source,
        )
    })
}

pub async fn execute_file_operation(
    runtime: &LocationRuntime,
    execution: FileOperationExecution,
    cancellation: CancellationToken,
    sender: mpsc::UnboundedSender<Event>,
    decisions: mpsc::UnboundedReceiver<FileOperationDecision>,
) {
    let operation = FileOperation::new(
        runtime.clone(),
        OperationConfig::new(64 * 1024, ConfirmationPolicy::Require),
    )
    .expect("the built-in operation buffer is non-zero");
    let mut interaction = ChannelInteraction {
        token: execution.token(),
        events: sender,
        decisions,
    };
    operation
        .run(execution.request(), &cancellation, &mut interaction)
        .await;
}

struct ChannelInteraction {
    token: OperationToken,
    events: mpsc::UnboundedSender<Event>,
    decisions: mpsc::UnboundedReceiver<FileOperationDecision>,
}

impl FileOperationInteraction for ChannelInteraction {
    fn update(&mut self, update: FileOperationUpdate) {
        let _ = self.events.send(Event::OperationUpdate {
            token: self.token,
            update,
        });
    }

    fn decide<'a>(
        &'a mut self,
        _prompt: &'a FileOperationPrompt,
    ) -> Pin<Box<dyn Future<Output = FileOperationDecision> + Send + 'a>> {
        Box::pin(async {
            self.decisions
                .recv()
                .await
                .unwrap_or(FileOperationDecision::Cancel)
        })
    }
}
