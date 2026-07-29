use std::path::Path;

use aardvark_core::{
    application::{
        Event, LocationSnapshot, NavigationFailure, NavigationRequest, NavigationResult,
        NavigationTarget,
    },
    location::{LocationSession, local::LocalLocation},
};

pub mod shell;

pub async fn load_local_snapshot(
    path: impl AsRef<Path>,
) -> Result<LocationSnapshot, NavigationFailure> {
    let location = LocalLocation::new(path.as_ref()).map_err(|source| {
        NavigationFailure::with_source(
            format!("could not open local location {}", path.as_ref().display()),
            source,
        )
    })?;
    snapshot(&location).await
}

pub async fn execute_local_navigation(request: NavigationRequest) -> Event {
    let result = navigate(&request).await;
    Event::NavigationCompleted {
        token: request.token(),
        result,
    }
}

async fn navigate(request: &NavigationRequest) -> NavigationResult {
    let source = match LocalLocation::from_identity(request.from()) {
        Ok(source) => source,
        Err(error) => {
            return NavigationResult::Failure(NavigationFailure::with_source(
                "could not restore the current local location",
                error,
            ));
        }
    };
    let target = match request.target() {
        NavigationTarget::Entry(entry) => source.open_entry(entry),
        NavigationTarget::Location(location) => LocalLocation::from_identity(location),
    };
    let target = match target {
        Ok(target) => target,
        Err(error) => {
            return NavigationResult::Failure(NavigationFailure::with_source(
                "could not open the requested local location",
                error,
            ));
        }
    };
    match snapshot(&target).await {
        Ok(snapshot) => NavigationResult::Success(snapshot),
        Err(error) => NavigationResult::Failure(error),
    }
}

async fn snapshot(location: &LocalLocation) -> Result<LocationSnapshot, NavigationFailure> {
    let entries = location.list().await.map_err(|source| {
        NavigationFailure::with_source(
            format!(
                "could not list local location {}",
                location.root().display()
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
                "local location {} returned inconsistent entry identities",
                location.root().display()
            ),
            source,
        )
    })
}
