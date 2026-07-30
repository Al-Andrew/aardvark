use std::ffi::OsStr;

use aardvark_core::location::{
    LocationRuntime, LocationSession, RuntimeError, memory::MemoryLocationAdapter,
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
