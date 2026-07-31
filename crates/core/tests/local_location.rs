use std::{ffi::OsStr, fs};

use aardvark_core::location::{
    Capabilities, EntryKind, LocationSession, Mutation, local::LocalLocation,
};

#[tokio::test]
async fn local_location_lists_and_inspects_entries() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("résumé.txt"), b"aardvark").unwrap();
    fs::create_dir(directory.path().join("documents")).unwrap();
    let location = LocalLocation::new(directory.path()).unwrap();

    let entries = location.list().await.unwrap();

    let file = entries
        .iter()
        .find(|entry| entry.name() == OsStr::new("résumé.txt"))
        .unwrap();
    assert_eq!(file.kind(), EntryKind::File);
    let metadata = location.inspect(file.id()).await.unwrap();
    assert_eq!(metadata.kind(), EntryKind::File);
    assert_eq!(metadata.len(), 8);

    let directory = entries
        .iter()
        .find(|entry| entry.name() == OsStr::new("documents"))
        .unwrap();
    assert_eq!(directory.kind(), EntryKind::Directory);
}

#[test]
fn local_location_reports_supported_mutations() {
    let location = LocalLocation::new(".").unwrap();
    let capabilities = location.capabilities();

    for mutation in [
        Mutation::CreateDirectory,
        Mutation::WriteFile,
        Mutation::WriteFileNoReplace,
        Mutation::Rename,
        Mutation::Delete,
        Mutation::ServerSideCopy,
    ] {
        assert!(capabilities.supports(mutation));
    }
}

#[tokio::test]
async fn relative_root_remains_stable_after_current_directory_changes() {
    const HELPER_ENV: &str = "AARDVARK_RELATIVE_ROOT_TEST_HELPER";

    if let Some(second_directory) = std::env::var_os(HELPER_ENV) {
        let root = std::env::current_dir().unwrap().join("root");
        let location = LocalLocation::new("root").unwrap();
        let identity = location.identity().clone();

        std::env::set_current_dir(second_directory).unwrap();

        assert_eq!(location.root(), root);
        assert_eq!(location.identity(), &identity);
        assert_eq!(location.list().await.unwrap().len(), 1);
        return;
    }

    let workspace = tempfile::tempdir().unwrap();
    let first_directory = workspace.path().join("first");
    let second_directory = workspace.path().join("second");
    let root = first_directory.join("root");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir(&second_directory).unwrap();
    fs::write(root.join("entry"), b"stable").unwrap();

    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "relative_root_remains_stable_after_current_directory_changes",
        ])
        .current_dir(first_directory)
        .env(HELPER_ENV, second_directory)
        .status()
        .unwrap();
    assert!(status.success(), "cwd-change test helper failed: {status}");
}

#[test]
fn capabilities_can_negotiate_mutations_independently() {
    let capabilities = Capabilities::none()
        .with(Mutation::CreateDirectory)
        .with(Mutation::Delete);

    assert!(capabilities.supports(Mutation::CreateDirectory));
    assert!(capabilities.supports(Mutation::Delete));
    assert!(!capabilities.supports(Mutation::Rename));
}

#[cfg(unix)]
#[tokio::test]
async fn local_location_preserves_non_utf8_entry_names() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let directory = tempfile::tempdir().unwrap();
    let name = std::ffi::OsString::from_vec(b"invalid-\xff-name".to_vec());
    fs::write(directory.path().join(&name), b"x").unwrap();
    let location = LocalLocation::new(directory.path()).unwrap();

    let entries = location.list().await.unwrap();
    let entry = entries
        .iter()
        .find(|entry| entry.name().as_bytes() == b"invalid-\xff-name")
        .unwrap();

    assert_eq!(location.inspect(entry.id()).await.unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn local_location_keeps_symlink_root_spelling() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target");
    let link = directory.path().join("link");
    fs::create_dir(&target).unwrap();
    symlink(&target, &link).unwrap();

    let location = LocalLocation::new(&link).unwrap();

    assert_eq!(location.root(), link);
    assert_ne!(location.root(), fs::canonicalize(&link).unwrap());
}

#[cfg(windows)]
#[test]
fn local_location_preserves_unc_and_native_windows_paths() {
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
        path::Path,
    };

    for path in [r"\\server\share\folder", r"\\?\C:\folder.\entry "] {
        let location = LocalLocation::new(path).unwrap();
        assert_eq!(location.root(), Path::new(path));
    }

    let native_name = OsString::from_wide(&[b'C' as u16, b':' as u16, b'\\' as u16, 0xd800]);
    let location = LocalLocation::new(&native_name).unwrap();
    assert_eq!(
        location
            .root()
            .as_os_str()
            .encode_wide()
            .collect::<Vec<_>>(),
        [b'C' as u16, b':' as u16, b'\\' as u16, 0xd800]
    );

    let drive_relative = LocalLocation::new(r"C:drive-relative").unwrap();
    assert!(drive_relative.root().is_absolute());
    assert_eq!(
        drive_relative.root().file_name(),
        Some(OsStr::new("drive-relative"))
    );
}

#[cfg(windows)]
#[tokio::test]
async fn local_location_reads_native_windows_entry() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    let directory = tempfile::tempdir().unwrap();
    let native_name = OsString::from_wide(&[
        0x8cc7,
        0x6599,
        b'.' as u16,
        b't' as u16,
        b'x' as u16,
        b't' as u16,
    ]);
    fs::write(directory.path().join(&native_name), b"native").unwrap();
    let location = LocalLocation::new(directory.path()).unwrap();

    let entries = location.list().await.unwrap();
    let entry = entries
        .iter()
        .find(|entry| entry.name() == native_name)
        .unwrap();

    assert_eq!(entry.kind(), EntryKind::File);
    assert_eq!(location.inspect(entry.id()).await.unwrap().len(), 6);
}
