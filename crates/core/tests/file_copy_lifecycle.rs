use std::{ffi::OsStr, fs};

use aardvark_core::{
    location::{
        Entry, LocationId, LocationRuntime, LocationSession, memory::MemoryLocationAdapter,
    },
    operation::{
        CancellationToken, Confirmation, ConfirmationPolicy, ConflictPolicy, CopyDisposition,
        CopyRequest, FileOperation, OperationConfig, OperationError,
    },
};

async fn copy_and_observe_refresh(
    runtime: LocationRuntime,
    source: LocationId,
    destination: LocationId,
) {
    let source_session = runtime.resolve(&source).unwrap();
    let entry = source_session.list().await.unwrap().remove(0);
    let request = CopyRequest::new(
        entry.id().clone(),
        destination.clone(),
        "copied.txt",
        ConflictPolicy::Fail,
        Confirmation::NotConfirmed,
    );
    let mut progress = Vec::new();

    let outcome = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .copy(&request, &CancellationToken::default(), |update| {
        progress.push(update)
    })
    .await
    .unwrap();

    assert_eq!(outcome.disposition(), CopyDisposition::Copied);
    assert_eq!(outcome.source().id(), &source);
    assert_eq!(outcome.destination().id(), &destination);
    assert!(has_entry(outcome.source().entries(), "source.txt"));
    assert!(has_entry(outcome.destination().entries(), "copied.txt"));
    assert_eq!(
        progress.last().map(|update| update.bytes_transferred),
        Some(13)
    );
    assert!(progress[0].bytes_transferred <= 4);
    assert!(
        progress
            .windows(2)
            .all(|updates| updates[1].bytes_transferred - updates[0].bytes_transferred <= 4)
    );
}

fn has_entry(entries: &[Entry], name: &str) -> bool {
    entries.iter().any(|entry| entry.name() == OsStr::new(name))
}

#[tokio::test]
async fn local_and_in_memory_adapters_copy_through_the_same_file_operation_interface() {
    let source_directory = tempfile::tempdir().unwrap();
    let destination_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source.txt"), b"same surface!").unwrap();
    let local_runtime = LocationRuntime::new();
    let local_source = local_runtime
        .open_local(source_directory.path())
        .unwrap()
        .identity()
        .clone();
    let local_destination = local_runtime
        .open_local(destination_directory.path())
        .unwrap()
        .identity()
        .clone();
    copy_and_observe_refresh(local_runtime, local_source, local_destination).await;

    let source = MemoryLocationAdapter::new("copy-source", "Memory source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", b"same surface!")
        .unwrap();
    let destination = MemoryLocationAdapter::new("copy-destination", "Memory destination").unwrap();
    let destination_root = destination.root();
    let memory_runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination)
        .unwrap();
    copy_and_observe_refresh(memory_runtime, source_root, destination_root).await;
}

#[tokio::test]
async fn conflict_fail_observes_current_destination_without_partial_output() {
    let source = MemoryLocationAdapter::new("fail-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", b"new")
        .unwrap();
    let destination = MemoryLocationAdapter::new("fail-destination", "Destination").unwrap();
    let destination_root = destination.root();
    destination
        .create_file(&destination_root, "target.txt", b"old")
        .unwrap();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination)
        .unwrap();
    let entry = runtime
        .resolve(&source_root)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = CopyRequest::new(
        entry.id().clone(),
        destination_root,
        "target.txt",
        ConflictPolicy::Fail,
        Confirmation::NotConfirmed,
    );

    let failure = FileOperation::new(
        runtime,
        OperationConfig::new(8, ConfirmationPolicy::Require),
    )
    .unwrap()
    .copy(&request, &CancellationToken::default(), |_| {})
    .await
    .unwrap_err();

    assert!(matches!(failure.error(), OperationError::Conflict));
    assert_eq!(
        failure.destination().unwrap().entries().len(),
        1,
        "the existing destination remains the only observable entry"
    );
    assert!(has_entry(
        failure.destination().unwrap().entries(),
        "target.txt"
    ));
}

#[tokio::test]
async fn cancellation_reports_clean_refreshed_locations() {
    let source = MemoryLocationAdapter::new("cancel-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", vec![7; 32])
        .unwrap();
    let destination = MemoryLocationAdapter::new("cancel-destination", "Destination").unwrap();
    let destination_root = destination.root();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination)
        .unwrap();
    let entry = runtime
        .resolve(&source_root)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = CopyRequest::new(
        entry.id().clone(),
        destination_root,
        "target.txt",
        ConflictPolicy::Fail,
        Confirmation::NotConfirmed,
    );
    let cancellation = CancellationToken::default();
    let callback_cancellation = cancellation.clone();

    let failure = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .copy(&request, &cancellation, move |_| {
        callback_cancellation.cancel()
    })
    .await
    .unwrap_err();

    assert!(matches!(failure.error(), OperationError::Cancelled));
    assert!(
        failure.destination().unwrap().entries().is_empty(),
        "the refreshed destination must not expose staged or final output"
    );
    assert!(has_entry(failure.source().unwrap().entries(), "source.txt"));
}

#[tokio::test]
async fn conflict_skip_returns_the_current_destination_as_a_terminal_outcome() {
    let source = MemoryLocationAdapter::new("skip-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", b"new")
        .unwrap();
    let destination = MemoryLocationAdapter::new("skip-destination", "Destination").unwrap();
    let destination_root = destination.root();
    destination
        .create_file(&destination_root, "target.txt", b"old")
        .unwrap();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination)
        .unwrap();
    let entry = runtime
        .resolve(&source_root)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = CopyRequest::new(
        entry.id().clone(),
        destination_root,
        "target.txt",
        ConflictPolicy::Skip,
        Confirmation::NotConfirmed,
    );

    let outcome = FileOperation::new(
        runtime,
        OperationConfig::new(8, ConfirmationPolicy::Require),
    )
    .unwrap()
    .copy(&request, &CancellationToken::default(), |_| {})
    .await
    .unwrap();

    assert_eq!(outcome.disposition(), CopyDisposition::Skipped);
    assert_eq!(outcome.destination().entries().len(), 1);
    assert!(has_entry(outcome.destination().entries(), "target.txt"));
}

#[tokio::test]
async fn conflict_replace_requires_confirmation_and_then_publishes() {
    let source = MemoryLocationAdapter::new("replace-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", b"replacement")
        .unwrap();
    let destination = MemoryLocationAdapter::new("replace-destination", "Destination").unwrap();
    let destination_root = destination.root();
    destination
        .create_file(&destination_root, "target.txt", b"old")
        .unwrap();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination)
        .unwrap();
    let entry = runtime
        .resolve(&source_root)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let operation = FileOperation::new(
        runtime,
        OperationConfig::new(8, ConfirmationPolicy::Require),
    )
    .unwrap();
    let unconfirmed = CopyRequest::new(
        entry.id().clone(),
        destination_root.clone(),
        "target.txt",
        ConflictPolicy::Replace,
        Confirmation::NotConfirmed,
    );

    let failure = operation
        .copy(&unconfirmed, &CancellationToken::default(), |_| {})
        .await
        .unwrap_err();
    assert!(matches!(
        failure.error(),
        OperationError::ConfirmationRequired
    ));
    assert_eq!(failure.destination().unwrap().entries().len(), 1);

    let confirmed = CopyRequest::new(
        entry.id().clone(),
        destination_root,
        "target.txt",
        ConflictPolicy::Replace,
        Confirmation::Confirmed,
    );
    let outcome = operation
        .copy(&confirmed, &CancellationToken::default(), |_| {})
        .await
        .unwrap();

    assert_eq!(outcome.disposition(), CopyDisposition::Copied);
    assert_eq!(outcome.destination().entries().len(), 1);
    assert!(has_entry(outcome.destination().entries(), "target.txt"));
}

#[tokio::test]
async fn conflict_fail_is_decided_atomically_when_destination_appears_during_streaming() {
    let source = MemoryLocationAdapter::new("late-fail-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", vec![1; 32])
        .unwrap();
    let destination = MemoryLocationAdapter::new("late-fail-destination", "Destination").unwrap();
    let destination_root = destination.root();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination.clone())
        .unwrap();
    let entry = runtime
        .resolve(&source_root)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = CopyRequest::new(
        entry.id().clone(),
        destination_root.clone(),
        "target.txt",
        ConflictPolicy::Fail,
        Confirmation::NotConfirmed,
    );
    let late_destination = destination.clone();
    let late_root = destination_root.clone();
    let mut inserted = false;

    let failure = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .copy(&request, &CancellationToken::default(), move |_| {
        if !inserted {
            late_destination
                .create_file(&late_root, "target.txt", b"late")
                .unwrap();
            inserted = true;
        }
    })
    .await
    .unwrap_err();

    assert!(matches!(failure.error(), OperationError::Conflict));
    assert_eq!(failure.destination().unwrap().entries().len(), 1);
}

#[tokio::test]
async fn conflict_skip_is_decided_atomically_when_destination_appears_during_streaming() {
    let source = MemoryLocationAdapter::new("late-skip-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", vec![1; 32])
        .unwrap();
    let destination = MemoryLocationAdapter::new("late-skip-destination", "Destination").unwrap();
    let destination_root = destination.root();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination.clone())
        .unwrap();
    let entry = runtime
        .resolve(&source_root)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = CopyRequest::new(
        entry.id().clone(),
        destination_root.clone(),
        "target.txt",
        ConflictPolicy::Skip,
        Confirmation::NotConfirmed,
    );
    let late_destination = destination.clone();
    let late_root = destination_root.clone();
    let mut inserted = false;

    let outcome = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .copy(&request, &CancellationToken::default(), move |_| {
        if !inserted {
            late_destination
                .create_file(&late_root, "target.txt", b"late")
                .unwrap();
            inserted = true;
        }
    })
    .await
    .unwrap();

    assert_eq!(outcome.disposition(), CopyDisposition::Skipped);
    assert_eq!(outcome.destination().entries().len(), 1);
}

#[tokio::test]
async fn late_replace_requires_confirmation_before_atomic_publish() {
    let source = MemoryLocationAdapter::new("late-replace-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", vec![1; 32])
        .unwrap();
    let destination =
        MemoryLocationAdapter::new("late-replace-destination", "Destination").unwrap();
    let destination_root = destination.root();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination.clone())
        .unwrap();
    let entry = runtime
        .resolve(&source_root)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = CopyRequest::new(
        entry.id().clone(),
        destination_root.clone(),
        "target.txt",
        ConflictPolicy::Replace,
        Confirmation::NotConfirmed,
    );
    let late_destination = destination.clone();
    let late_root = destination_root.clone();
    let mut inserted = false;

    let failure = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .copy(&request, &CancellationToken::default(), move |_| {
        if !inserted {
            late_destination
                .create_file(&late_root, "target.txt", b"late")
                .unwrap();
            inserted = true;
        }
    })
    .await
    .unwrap_err();

    assert!(matches!(
        failure.error(),
        OperationError::ConfirmationRequired
    ));
    assert_eq!(failure.destination().unwrap().entries().len(), 1);
}

#[tokio::test]
async fn confirmed_late_replace_publishes_atomically() {
    let source = MemoryLocationAdapter::new("late-confirmed-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", vec![1; 32])
        .unwrap();
    let destination =
        MemoryLocationAdapter::new("late-confirmed-destination", "Destination").unwrap();
    let destination_root = destination.root();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination.clone())
        .unwrap();
    let entry = runtime
        .resolve(&source_root)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = CopyRequest::new(
        entry.id().clone(),
        destination_root.clone(),
        "target.txt",
        ConflictPolicy::Replace,
        Confirmation::Confirmed,
    );
    let late_destination = destination.clone();
    let late_root = destination_root.clone();
    let mut inserted = false;

    let outcome = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .copy(&request, &CancellationToken::default(), move |_| {
        if !inserted {
            late_destination
                .create_file(&late_root, "target.txt", b"late")
                .unwrap();
            inserted = true;
        }
    })
    .await
    .unwrap();

    assert_eq!(outcome.disposition(), CopyDisposition::Copied);
    assert_eq!(outcome.destination().entries().len(), 1);
}
