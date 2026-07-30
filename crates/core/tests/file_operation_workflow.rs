use std::{collections::VecDeque, future::Future, pin::Pin};

use aardvark_core::{
    location::{LocationRuntime, LocationSession, memory::MemoryLocationAdapter},
    operation::{
        CancellationToken, ConfirmationPolicy, FileOperation, FileOperationDecision,
        FileOperationEntry, FileOperationFailureKind, FileOperationInteraction, FileOperationKind,
        FileOperationPrompt, FileOperationRequest, FileOperationUpdate, OperationConfig,
    },
};

#[derive(Default)]
struct Interaction {
    decisions: VecDeque<FileOperationDecision>,
    updates: Vec<FileOperationUpdate>,
}

impl FileOperationInteraction for Interaction {
    fn update(&mut self, update: FileOperationUpdate) {
        self.updates.push(update);
    }

    fn decide<'a>(
        &'a mut self,
        _prompt: &'a FileOperationPrompt,
    ) -> Pin<Box<dyn Future<Output = FileOperationDecision> + Send + 'a>> {
        Box::pin(async {
            self.decisions
                .pop_front()
                .expect("the workflow requested an unexpected decision")
        })
    }
}

#[tokio::test]
async fn copy_lifecycle_resolves_conflict_and_reports_progress_and_completion() {
    let source = MemoryLocationAdapter::new("workflow-copy-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "same.txt", b"replacement")
        .unwrap();
    let destination =
        MemoryLocationAdapter::new("workflow-copy-destination", "Destination").unwrap();
    let destination_root = destination.root();
    destination
        .create_file(&destination_root, "same.txt", b"old")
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
    let request = FileOperationRequest::new(
        FileOperationKind::Copy,
        vec![FileOperationEntry::new(entry.id().clone(), entry.name())],
        destination_root,
    );
    let mut interaction = Interaction {
        decisions: VecDeque::from([FileOperationDecision::Confirm]),
        ..Interaction::default()
    };

    FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .run(&request, &CancellationToken::default(), &mut interaction)
    .await;

    assert!(matches!(
        interaction.updates.first(),
        Some(FileOperationUpdate::Prompt(
            FileOperationPrompt::ResolveConflict { name }
        )) if name == "same.txt"
    ));
    assert!(interaction.updates.iter().any(|update| matches!(
        update,
        FileOperationUpdate::Progress { progress, .. }
            if progress.bytes_transferred == 11 && progress.total_bytes == 11
    )));
    assert!(matches!(
        interaction.updates.last(),
        Some(FileOperationUpdate::Completed { skipped: 0, destination, .. })
            if destination.entries().iter().any(|entry| entry.name() == "same.txt")
    ));
}

#[tokio::test]
async fn move_lifecycle_owns_confirmation_conflict_resumption_and_completion() {
    let source = MemoryLocationAdapter::new("workflow-move-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "alpha.txt", b"alpha")
        .unwrap();
    source
        .create_file(&source_root, "bravo.txt", b"new bravo")
        .unwrap();
    let destination =
        MemoryLocationAdapter::new("workflow-move-destination", "Destination").unwrap();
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
    let request = FileOperationRequest::new(
        FileOperationKind::Move,
        entries
            .iter()
            .map(|entry| FileOperationEntry::new(entry.id().clone(), entry.name()))
            .collect(),
        destination_root,
    );
    let mut interaction = Interaction {
        decisions: VecDeque::from([
            FileOperationDecision::Confirm,
            FileOperationDecision::Confirm,
        ]),
        ..Interaction::default()
    };

    FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .run(&request, &CancellationToken::default(), &mut interaction)
    .await;

    assert!(matches!(
        interaction.updates.first(),
        Some(FileOperationUpdate::Prompt(
            FileOperationPrompt::ConfirmMove { entries: 2 }
        ))
    ));
    assert!(interaction.updates.iter().any(|update| matches!(
        update,
        FileOperationUpdate::Prompt(FileOperationPrompt::ResolveConflict { name })
            if name == "bravo.txt"
    )));
    let conflict_prompt = interaction
        .updates
        .iter()
        .position(|update| {
            matches!(
                update,
                FileOperationUpdate::Prompt(FileOperationPrompt::ResolveConflict { name })
                    if name == "bravo.txt"
            )
        })
        .unwrap();
    assert!(
        interaction.updates[..conflict_prompt]
            .iter()
            .any(|update| matches!(
                update,
                FileOperationUpdate::Progress { entry, progress }
                    if entry == entries[0].id()
                        && progress.bytes_transferred == 5
                        && progress.total_bytes == 5
            ))
    );
    assert!(
        interaction.updates[conflict_prompt + 1..]
            .iter()
            .any(|update| matches!(
                update,
                FileOperationUpdate::Progress { entry, progress }
                    if entry == entries[1].id()
                        && progress.bytes_transferred == 9
                        && progress.total_bytes == 9
            ))
    );
    assert!(matches!(
        interaction.updates.last(),
        Some(FileOperationUpdate::Completed {
            source,
            destination,
            skipped: 0,
        }) if source.entries().is_empty() && destination.entries().len() == 2
    ));
}

#[tokio::test]
async fn move_lifecycle_skips_confirmation_when_configuration_does_not_require_it() {
    let source = MemoryLocationAdapter::new("unconfirmed-move-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", b"contents")
        .unwrap();
    let destination =
        MemoryLocationAdapter::new("unconfirmed-move-destination", "Destination").unwrap();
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
    let request = FileOperationRequest::new(
        FileOperationKind::Move,
        vec![FileOperationEntry::new(entry.id().clone(), entry.name())],
        destination_root,
    );
    let mut interaction = Interaction::default();

    FileOperation::new(
        runtime,
        OperationConfig::new(4, ConfirmationPolicy::NotRequired),
    )
    .unwrap()
    .run(&request, &CancellationToken::default(), &mut interaction)
    .await;

    assert!(!interaction.updates.iter().any(|update| matches!(
        update,
        FileOperationUpdate::Prompt(FileOperationPrompt::ConfirmMove { .. })
    )));
    assert!(matches!(
        interaction.updates.last(),
        Some(FileOperationUpdate::Completed { skipped: 0, .. })
    ));
}

#[tokio::test]
async fn same_location_copy_and_move_fail_through_the_lifecycle_with_affected_identities() {
    for kind in [FileOperationKind::Copy, FileOperationKind::Move] {
        let provider = match kind {
            FileOperationKind::Copy => "same-location-copy",
            FileOperationKind::Move => "same-location-move",
        };
        let location = MemoryLocationAdapter::new(provider, "Same location").unwrap();
        let root = location.root();
        location
            .create_file(&root, "source.txt", b"contents")
            .unwrap();
        let runtime = LocationRuntime::new().with_adapter(location).unwrap();
        let entry = runtime
            .resolve(&root)
            .unwrap()
            .list()
            .await
            .unwrap()
            .remove(0);
        let request = FileOperationRequest::new(
            kind,
            vec![FileOperationEntry::new(entry.id().clone(), entry.name())],
            root.clone(),
        );
        let mut interaction = Interaction::default();

        FileOperation::new(
            runtime,
            OperationConfig::new(4, ConfirmationPolicy::Require),
        )
        .unwrap()
        .run(&request, &CancellationToken::default(), &mut interaction)
        .await;

        let [FileOperationUpdate::Failed(failure)] = interaction.updates.as_slice() else {
            panic!("{kind:?} did not fail before prompting or transferring");
        };
        assert_eq!(failure.kind(), FileOperationFailureKind::Conflict);
        assert_eq!(failure.entry().id(), entry.id());
        assert_eq!(failure.destination(), &root);
        assert_eq!(failure.source_location_name(), "Same location");
        assert_eq!(failure.destination_location_name(), "Same location");
        assert_eq!(
            failure.summary(),
            "source and destination panels show the same location"
        );
    }
}

#[tokio::test]
async fn lifecycle_reports_cancellation_and_typed_runtime_failure_as_terminal_updates() {
    let source = MemoryLocationAdapter::new("workflow-terminal-source", "Source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", b"contents")
        .unwrap();
    let destination =
        MemoryLocationAdapter::new("workflow-terminal-destination", "Destination").unwrap();
    let destination_root = destination.root();
    let fixture_runtime = LocationRuntime::new()
        .with_adapter(source.clone())
        .unwrap()
        .with_adapter(destination.clone())
        .unwrap();
    let entry = fixture_runtime
        .resolve(&source_root)
        .unwrap()
        .list()
        .await
        .unwrap()
        .remove(0);
    let request = FileOperationRequest::new(
        FileOperationKind::Copy,
        vec![FileOperationEntry::new(entry.id().clone(), entry.name())],
        destination_root,
    );

    let cancellation = CancellationToken::default();
    cancellation.cancel();
    let mut cancelled = Interaction::default();
    FileOperation::new(
        fixture_runtime,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .run(&request, &cancellation, &mut cancelled)
    .await;
    assert!(matches!(
        cancelled.updates.last(),
        Some(FileOperationUpdate::Cancelled)
    ));

    let runtime_without_source = LocationRuntime::new().with_adapter(destination).unwrap();
    let mut failed = Interaction::default();
    FileOperation::new(
        runtime_without_source,
        OperationConfig::new(4, ConfirmationPolicy::Require),
    )
    .unwrap()
    .run(&request, &CancellationToken::default(), &mut failed)
    .await;
    assert!(matches!(
        failed.updates.last(),
        Some(FileOperationUpdate::Failed(failure))
            if failure.kind() == FileOperationFailureKind::UnknownProvider
    ));
}
