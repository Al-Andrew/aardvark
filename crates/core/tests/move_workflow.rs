use std::{ffi::OsStr, fs};

use aardvark_core::{
    location::{LocationId, LocationRuntime, LocationSession, memory::MemoryLocationAdapter},
    operation::{
        CancellationToken, Confirmation, ConfirmationPolicy, FileOperation, MoveConflictDecision,
        MoveEntry, MoveRequest, MoveStep, OperationConfig, OperationError,
    },
};

async fn same_location_same_name_move_is_a_no_op(runtime: LocationRuntime, location: LocationId) {
    let entry = runtime
        .resolve(&location)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = MoveRequest::new(
        vec![MoveEntry::new(entry.id().clone(), entry.name())],
        location,
        Confirmation::Confirmed,
    );
    let mut progress = Vec::new();

    let step = FileOperation::new(
        runtime,
        OperationConfig::new(2, ConfirmationPolicy::Require),
    )
    .unwrap()
    .move_entries(&request, &CancellationToken::default(), |update| {
        progress.push(update)
    })
    .await
    .unwrap();

    let MoveStep::Completed(completion) = step else {
        panic!("moving an entry onto itself unexpectedly paused");
    };
    assert_eq!(completion.completed_entries(), 1);
    assert_eq!(completion.skipped_entries(), 0);
    assert!(progress.is_empty());
    assert_eq!(
        completion.source().entries(),
        completion.destination().entries()
    );
    assert_eq!(completion.source().entries().len(), 1);
    assert_eq!(completion.source().entries()[0].id(), entry.id());
}

#[tokio::test]
async fn local_and_in_memory_same_location_same_name_moves_are_no_ops() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("same.txt"), b"local").unwrap();
    let local_runtime = LocationRuntime::new();
    let local_location = local_runtime
        .open_local(directory.path())
        .unwrap()
        .identity()
        .clone();
    same_location_same_name_move_is_a_no_op(local_runtime, local_location).await;
    assert_eq!(
        fs::read(directory.path().join("same.txt")).unwrap(),
        b"local"
    );

    let memory = MemoryLocationAdapter::new("same-move", "Memory").unwrap();
    let memory_root = memory.root();
    memory
        .create_file(&memory_root, "same.txt", b"memory")
        .unwrap();
    let memory_runtime = LocationRuntime::new().with_adapter(memory).unwrap();
    same_location_same_name_move_is_a_no_op(memory_runtime, memory_root).await;
}

#[tokio::test]
async fn one_lifecycle_moves_entries_in_order_and_refreshes_both_locations() {
    let source = MemoryLocationAdapter::new("move-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "alpha.txt", b"alpha")
        .unwrap();
    source
        .create_file(&source_root, "bravo.txt", b"bravo")
        .unwrap();
    let destination = MemoryLocationAdapter::new("move-destination", "Destination").unwrap();
    let destination_root = destination.root();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination)
        .unwrap();
    let entries = runtime.resolve(&source_root).unwrap().list().await.unwrap();
    let request = MoveRequest::new(
        entries
            .iter()
            .map(|entry| MoveEntry::new(entry.id().clone(), entry.name()))
            .collect(),
        destination_root,
        Confirmation::Confirmed,
    );
    let mut progress_entries = Vec::new();

    let step = FileOperation::new(
        runtime,
        OperationConfig::new(2, ConfirmationPolicy::Require),
    )
    .unwrap()
    .move_entries(&request, &CancellationToken::default(), |update| {
        progress_entries.push(update.entry().clone())
    })
    .await
    .unwrap();

    let MoveStep::Completed(completion) = step else {
        panic!("conflict unexpectedly paused the move");
    };
    assert_eq!(completion.completed_entries(), 2);
    assert_eq!(completion.skipped_entries(), 0);
    assert!(completion.source().entries().is_empty());
    assert_eq!(
        completion
            .destination()
            .entries()
            .iter()
            .map(|entry| entry.name())
            .collect::<Vec<_>>(),
        vec![OsStr::new("alpha.txt"), OsStr::new("bravo.txt")]
    );
    assert_eq!(progress_entries.first(), Some(entries[0].id()));
    assert_eq!(progress_entries.last(), Some(entries[1].id()));
}

#[tokio::test]
async fn skip_keeps_the_conflicting_source_and_continues_the_workflow() {
    let source = MemoryLocationAdapter::new("skip-move-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "conflict.txt", b"source")
        .unwrap();
    let destination = MemoryLocationAdapter::new("skip-move-destination", "Destination").unwrap();
    let destination_root = destination.root();
    destination
        .create_file(&destination_root, "conflict.txt", b"destination")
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
    let request = MoveRequest::new(
        vec![MoveEntry::new(entry.id().clone(), entry.name())],
        destination_root.clone(),
        Confirmation::Confirmed,
    );
    let operation = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap();

    let MoveStep::Paused(pause) = operation
        .move_entries(&request, &CancellationToken::default(), |_| {})
        .await
        .unwrap()
    else {
        panic!("conflict did not pause");
    };
    let MoveStep::Completed(completion) = pause
        .resume(
            MoveConflictDecision::Skip,
            &CancellationToken::default(),
            |_| {},
        )
        .await
        .unwrap()
    else {
        panic!("skip unexpectedly paused");
    };

    assert_eq!(completion.completed_entries(), 0);
    assert_eq!(completion.skipped_entries(), 1);
    assert_eq!(completion.source().entries().len(), 1);
    assert_eq!(completion.destination().entries().len(), 1);
}

#[tokio::test]
async fn cancellation_while_paused_precedes_skip_without_advancing_the_workflow() {
    let source = MemoryLocationAdapter::new("paused-cancel-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "conflict.txt", b"source")
        .unwrap();
    let destination =
        MemoryLocationAdapter::new("paused-cancel-destination", "Destination").unwrap();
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
    let request = MoveRequest::new(
        vec![MoveEntry::new(entry.id().clone(), entry.name())],
        destination_root.clone(),
        Confirmation::Confirmed,
    );
    let operation = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap();
    let late_destination = destination.clone();
    let late_root = destination_root.clone();
    let mut inserted = false;
    let MoveStep::Paused(pause) = operation
        .move_entries(&request, &CancellationToken::default(), |_| {
            if !inserted {
                late_destination
                    .create_file(&late_root, "conflict.txt", b"destination")
                    .unwrap();
                inserted = true;
            }
        })
        .await
        .unwrap()
    else {
        panic!("conflict did not pause");
    };
    let cancellation = CancellationToken::default();
    cancellation.cancel();

    let failure = pause
        .resume(MoveConflictDecision::Skip, &cancellation, |_| {})
        .await
        .unwrap_err();

    assert!(matches!(failure.error(), OperationError::Cancelled));
    assert_eq!(failure.completed_entries(), 0);
    assert_eq!(failure.skipped_entries(), 0);
    assert_eq!(failure.source().unwrap().entries().len(), 1);
    assert_eq!(failure.destination().unwrap().entries().len(), 1);
}

#[tokio::test]
async fn destructive_confirmation_stops_the_workflow_before_the_first_entry() {
    let source = MemoryLocationAdapter::new("confirm-move-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", b"source")
        .unwrap();
    let destination =
        MemoryLocationAdapter::new("confirm-move-destination", "Destination").unwrap();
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
    let request = MoveRequest::new(
        vec![MoveEntry::new(entry.id().clone(), entry.name())],
        destination_root,
        Confirmation::NotConfirmed,
    );

    let failure = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .move_entries(&request, &CancellationToken::default(), |_| {})
    .await
    .unwrap_err();

    assert!(matches!(
        failure.error(),
        OperationError::ConfirmationRequired
    ));
    assert_eq!(failure.completed_entries(), 0);
}

#[tokio::test]
async fn cancellation_cleans_the_current_entry_and_reports_partial_state() {
    let source = MemoryLocationAdapter::new("cancel-move-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "alpha.txt", vec![1; 32])
        .unwrap();
    source
        .create_file(&source_root, "bravo.txt", vec![2; 32])
        .unwrap();
    let destination = MemoryLocationAdapter::new("cancel-move-destination", "Destination").unwrap();
    let destination_root = destination.root();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination)
        .unwrap();
    let entries = runtime.resolve(&source_root).unwrap().list().await.unwrap();
    let request = MoveRequest::new(
        entries
            .iter()
            .map(|entry| MoveEntry::new(entry.id().clone(), entry.name()))
            .collect(),
        destination_root,
        Confirmation::Confirmed,
    );
    let cancellation = CancellationToken::default();
    let callback_cancellation = cancellation.clone();
    let cancelled_entry = entries[1].id().clone();

    let failure = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .move_entries(&request, &cancellation, move |update| {
        if update.entry() == &cancelled_entry {
            callback_cancellation.cancel();
        }
    })
    .await
    .unwrap_err();

    assert!(matches!(failure.error(), OperationError::Cancelled));
    assert_eq!(failure.completed_entries(), 1);
    assert_eq!(failure.source().unwrap().entries().len(), 1);
    assert_eq!(failure.destination().unwrap().entries().len(), 1);
}

#[tokio::test]
async fn partial_failure_keeps_completed_entries_and_the_failing_source_observable() {
    let source = MemoryLocationAdapter::new("partial-move-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "alpha.txt", b"moved")
        .unwrap();
    source.create_directory(&source_root, "bravo").unwrap();
    let destination =
        MemoryLocationAdapter::new("partial-move-destination", "Destination").unwrap();
    let destination_root = destination.root();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination)
        .unwrap();
    let entries = runtime.resolve(&source_root).unwrap().list().await.unwrap();
    let request = MoveRequest::new(
        entries
            .iter()
            .map(|entry| MoveEntry::new(entry.id().clone(), entry.name()))
            .collect(),
        destination_root,
        Confirmation::Confirmed,
    );

    let failure = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .move_entries(&request, &CancellationToken::default(), |_| {})
    .await
    .unwrap_err();

    assert!(matches!(
        failure.error(),
        OperationError::UnsupportedEntryKind(_)
    ));
    assert_eq!(failure.completed_entries(), 1);
    assert_eq!(
        failure.entry().unwrap().destination_name(),
        OsStr::new("bravo")
    );
    assert_eq!(failure.source().unwrap().entries().len(), 1);
    assert_eq!(failure.destination().unwrap().entries().len(), 1);
}

#[tokio::test]
async fn conflict_pause_resumes_with_replace_without_repeating_completed_entries() {
    let source = MemoryLocationAdapter::new("resume-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "alpha.txt", b"alpha")
        .unwrap();
    source
        .create_file(&source_root, "bravo.txt", b"new bravo")
        .unwrap();
    let destination = MemoryLocationAdapter::new("resume-destination", "Destination").unwrap();
    let destination_root = destination.root();
    destination
        .create_file(&destination_root, "bravo.txt", b"old bravo")
        .unwrap();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination)
        .unwrap();
    let entries = runtime.resolve(&source_root).unwrap().list().await.unwrap();
    let request = MoveRequest::new(
        entries
            .iter()
            .map(|entry| MoveEntry::new(entry.id().clone(), entry.name()))
            .collect(),
        destination_root,
        Confirmation::Confirmed,
    );
    let operation = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap();
    let mut initial_progress = Vec::new();

    let MoveStep::Paused(pause) = operation
        .move_entries(&request, &CancellationToken::default(), |update| {
            initial_progress.push(update.entry().clone())
        })
        .await
        .unwrap()
    else {
        panic!("destination conflict did not pause");
    };
    assert_eq!(pause.completed_entries(), 1);
    assert_eq!(pause.entry().destination_name(), OsStr::new("bravo.txt"));
    assert!(
        pause
            .source()
            .entries()
            .iter()
            .all(|entry| entry.name() != OsStr::new("alpha.txt"))
    );

    let mut resumed_progress = Vec::new();
    let MoveStep::Completed(completion) = pause
        .resume(
            MoveConflictDecision::Replace,
            &CancellationToken::default(),
            |update| resumed_progress.push(update.entry().clone()),
        )
        .await
        .unwrap()
    else {
        panic!("replacement unexpectedly paused again");
    };

    assert_eq!(completion.completed_entries(), 2);
    assert!(completion.source().entries().is_empty());
    assert!(
        resumed_progress
            .iter()
            .all(|entry| entry == entries[1].id())
    );
    assert!(
        initial_progress
            .iter()
            .any(|entry| entry == entries[0].id())
    );
}

#[tokio::test]
async fn late_conflict_replace_publishes_the_prepared_transfer_without_restreaming() {
    let source = MemoryLocationAdapter::new("late-resume-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", vec![7; 32])
        .unwrap();
    let destination = MemoryLocationAdapter::new("late-resume-destination", "Destination").unwrap();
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
    let request = MoveRequest::new(
        vec![MoveEntry::new(entry.id().clone(), "target.txt")],
        destination_root.clone(),
        Confirmation::Confirmed,
    );
    let operation = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap();
    let late_destination = destination.clone();
    let late_root = destination_root.clone();
    let mut inserted = false;
    let mut initial_progress = Vec::new();

    let MoveStep::Paused(pause) = operation
        .move_entries(&request, &CancellationToken::default(), |update| {
            initial_progress.push(update.progress());
            if !inserted {
                late_destination
                    .create_file(&late_root, "target.txt", b"late")
                    .unwrap();
                inserted = true;
            }
        })
        .await
        .unwrap()
    else {
        panic!("late conflict did not pause");
    };
    assert!(!initial_progress.is_empty());

    let mut resumed_progress = Vec::new();
    let MoveStep::Completed(completion) = pause
        .resume(
            MoveConflictDecision::Replace,
            &CancellationToken::default(),
            |update| resumed_progress.push(update),
        )
        .await
        .unwrap()
    else {
        panic!("prepared replacement unexpectedly paused");
    };

    assert!(resumed_progress.is_empty());
    assert_eq!(completion.completed_entries(), 1);
    assert!(completion.source().entries().is_empty());
    assert_eq!(completion.destination().entries().len(), 1);
}

#[tokio::test]
async fn local_late_conflict_replace_reuses_the_finalized_staged_file() {
    let source_directory = tempfile::tempdir().unwrap();
    let destination_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source.txt"), vec![9; 32]).unwrap();
    let runtime = LocationRuntime::new();
    let source = runtime
        .open_local(source_directory.path())
        .unwrap()
        .identity()
        .clone();
    let destination = runtime
        .open_local(destination_directory.path())
        .unwrap()
        .identity()
        .clone();
    let entry = runtime
        .resolve(&source)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = MoveRequest::new(
        vec![MoveEntry::new(entry.id().clone(), "target.txt")],
        destination,
        Confirmation::Confirmed,
    );
    let operation = FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap();
    let late_path = destination_directory.path().join("target.txt");
    let mut inserted = false;

    let MoveStep::Paused(pause) = operation
        .move_entries(&request, &CancellationToken::default(), |_| {
            if !inserted {
                fs::write(&late_path, b"late").unwrap();
                inserted = true;
            }
        })
        .await
        .unwrap()
    else {
        panic!("local publish conflict did not pause");
    };
    let mut resumed_progress = Vec::new();
    let MoveStep::Completed(completion) = pause
        .resume(
            MoveConflictDecision::Replace,
            &CancellationToken::default(),
            |update| resumed_progress.push(update),
        )
        .await
        .unwrap()
    else {
        panic!("local prepared replacement unexpectedly paused");
    };

    assert!(resumed_progress.is_empty());
    assert_eq!(completion.completed_entries(), 1);
    assert!(!source_directory.path().join("source.txt").exists());
    assert_eq!(fs::read(late_path).unwrap(), vec![9; 32]);
}
