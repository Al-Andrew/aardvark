use std::{ffi::OsStr, path::PathBuf};

use aardvark_core::location::{
    EntryId, ExternalEntry, LocationAdapter, LocationId, LocationRuntime, LocationSession,
    ProviderId, RuntimeError, RuntimeSession, memory::MemoryLocationAdapter,
};

#[tokio::test]
async fn runtime_resolves_and_navigates_an_in_memory_location() {
    let memory = MemoryLocationAdapter::new("test-memory", "Memory").unwrap();
    let root = memory.root();
    memory.create_directory(&root, "documents").unwrap();
    memory
        .create_file(&root, "notes.txt", b"provider neutral")
        .unwrap();
    let runtime = LocationRuntime::new().with_adapter(memory).unwrap();

    let session = runtime.resolve(&root).unwrap();
    let entries = session.list().await.unwrap();
    let documents = entries
        .iter()
        .find(|entry| entry.name() == OsStr::new("documents"))
        .unwrap();
    let child = runtime.open_entry(&root, documents.id()).unwrap();

    assert_eq!(child.display_name(), OsStr::new("documents"));
}

#[test]
fn runtime_reports_unknown_and_mismatched_provider_identities() {
    let registered = MemoryLocationAdapter::new("memory", "Registered").unwrap();
    let unknown = MemoryLocationAdapter::new("unknown", "Unknown").unwrap();
    let mismatched = MemoryLocationAdapter::new("memory", "Other memory").unwrap();
    let runtime = LocationRuntime::new()
        .with_adapter(registered.clone())
        .unwrap();

    assert!(matches!(
        runtime.resolve(&unknown.root()),
        Err(RuntimeError::UnknownProvider { .. })
    ));
    assert!(matches!(
        runtime.resolve(&mismatched.root()),
        Err(RuntimeError::MismatchedProviderIdentity { .. })
    ));

    let foreign_root = unknown.root();
    let foreign_entry = unknown.create_file(&foreign_root, "foreign", b"x").unwrap();
    assert!(matches!(
        runtime.open_entry(&registered.root(), foreign_entry.id()),
        Err(RuntimeError::MismatchedLocation { .. })
    ));
}

#[tokio::test]
async fn owning_adapter_projects_opaque_entries_for_external_location_openers() {
    let owner = MemoryLocationAdapter::new("opaque-owner", "Opaque owner").unwrap();
    let owner_root = owner.root();
    owner
        .create_file(&owner_root, "not-a-native-path", b"opaque")
        .unwrap();
    let opened = MemoryLocationAdapter::new("external-opener", "Projected location").unwrap();
    let opened_root = opened.root();
    opened
        .create_file(&opened_root, "inside.txt", b"through projection")
        .unwrap();
    let runtime = LocationRuntime::new()
        .with_adapter(ProjectingOwner(owner))
        .unwrap()
        .with_adapter(ProjectedOpener {
            adapter: opened,
            root: opened_root,
        })
        .unwrap();

    let source = runtime.resolve(&owner_root).unwrap();
    let entries = source.list().await.unwrap();
    assert!(entries[0].is_browsable());
    let target = runtime.open_entry(&owner_root, entries[0].id()).unwrap();

    assert_eq!(target.display_name(), OsStr::new("Projected location"));
    assert_eq!(
        target.list().await.unwrap()[0].name(),
        OsStr::new("inside.txt")
    );
}

#[derive(Clone)]
struct ProjectingOwner(MemoryLocationAdapter);

impl LocationAdapter for ProjectingOwner {
    fn provider(&self) -> &ProviderId {
        self.0.provider()
    }

    fn resolve(&self, location: &LocationId) -> Result<RuntimeSession, RuntimeError> {
        self.0.resolve(location)
    }

    fn open_entry(
        &self,
        location: &LocationId,
        entry: &EntryId,
    ) -> Result<RuntimeSession, RuntimeError> {
        self.0.open_entry(location, entry)
    }

    fn project_external_entry(
        &self,
        _location: &LocationId,
        entry: &EntryId,
    ) -> Result<Option<ExternalEntry>, RuntimeError> {
        Ok(Some(ExternalEntry::local_file(
            entry.clone(),
            PathBuf::from("owner-projected.arc"),
        )))
    }
}

#[derive(Clone)]
struct ProjectedOpener {
    adapter: MemoryLocationAdapter,
    root: LocationId,
}

impl LocationAdapter for ProjectedOpener {
    fn provider(&self) -> &ProviderId {
        self.adapter.provider()
    }

    fn resolve(&self, location: &LocationId) -> Result<RuntimeSession, RuntimeError> {
        self.adapter.resolve(location)
    }

    fn open_entry(
        &self,
        location: &LocationId,
        entry: &EntryId,
    ) -> Result<RuntimeSession, RuntimeError> {
        self.adapter.open_entry(location, entry)
    }

    fn supports_external_entry(&self, entry: &ExternalEntry) -> bool {
        entry
            .local_path()
            .is_some_and(|path| path.extension() == Some(OsStr::new("arc")))
    }

    fn open_external_entry(&self, _entry: ExternalEntry) -> Result<RuntimeSession, RuntimeError> {
        self.adapter.resolve(&self.root)
    }
}
