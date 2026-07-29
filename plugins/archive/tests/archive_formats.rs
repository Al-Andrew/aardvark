use std::{fs, io::Write, path::Path};

use aardvark_archive_plugin::{
    ArchiveError, ArchiveFormat, ArchiveService, EntryKind, ResourceLimits,
};
use aardvark_plugin_sdk::{CancellationToken, Reporter};
use tar::{Builder as TarBuilder, EntryType, Header};
use tempfile::tempdir;
use zip::{ZipWriter, write::SimpleFileOptions};

fn fixture(root: &Path) {
    fs::create_dir_all(root.join("nested")).unwrap();
    fs::write(root.join("hello.txt"), b"hello archive").unwrap();
    fs::write(root.join("nested/data.bin"), [0, 1, 2, 3]).unwrap();
}

#[test]
fn all_formats_create_browse_and_extract() {
    for extension in ["zip", "tar", "tar.gz", "7z"] {
        let temp = tempdir().unwrap();
        let source = temp.path().join("source");
        fixture(&source);
        let archive = temp.path().join(format!("fixture.{extension}"));
        let extracted = temp.path().join("extracted");
        let service = ArchiveService::default();
        let cancellation = CancellationToken::default();
        service
            .create(&source, &archive, &cancellation, &Reporter::noop())
            .unwrap_or_else(|error| panic!("{extension} create failed: {error}"));

        let entries = service
            .browse(&archive, &cancellation)
            .unwrap_or_else(|error| panic!("{extension} browse failed: {error}"));
        assert!(entries.iter().any(|entry| {
            entry.path == Path::new("hello.txt")
                && entry.kind == EntryKind::File
                && entry.size == 13
        }));

        service
            .extract(&archive, &extracted, &cancellation, &Reporter::noop())
            .unwrap_or_else(|error| panic!("{extension} extract failed: {error}"));
        assert_eq!(
            fs::read(extracted.join("hello.txt")).unwrap(),
            b"hello archive"
        );
        assert_eq!(
            fs::read(extracted.join("nested/data.bin")).unwrap(),
            [0, 1, 2, 3]
        );
    }
}

#[test]
fn format_detection_is_explicit() {
    assert_eq!(
        ArchiveFormat::from_path(Path::new("a.TGZ")).unwrap(),
        ArchiveFormat::TarGz
    );
    assert!(ArchiveFormat::from_path(Path::new("a.rar")).is_err());
}

#[test]
fn zip_traversal_is_rejected_without_writing_outside() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("hostile.zip");
    let mut zip = ZipWriter::new(fs::File::create(&archive).unwrap());
    zip.start_file("../escape.txt", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"escaped").unwrap();
    zip.finish().unwrap();
    let destination = temp.path().join("output");

    let error = ArchiveService::default()
        .extract(
            &archive,
            &destination,
            &CancellationToken::default(),
            &Reporter::noop(),
        )
        .unwrap_err();
    assert!(matches!(error, ArchiveError::UnsafePath(_)));
    assert!(!temp.path().join("escape.txt").exists());
}

#[test]
fn archive_symlinks_are_rejected() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("hostile.tar");
    let mut tar = TarBuilder::new(fs::File::create(&archive).unwrap());
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    header.set_link_name("../../outside").unwrap();
    header.set_cksum();
    tar.append_data(&mut header, "link", std::io::empty())
        .unwrap();
    tar.finish().unwrap();

    let error = ArchiveService::default()
        .browse(&archive, &CancellationToken::default())
        .unwrap_err();
    assert!(matches!(error, ArchiveError::LinkNotAllowed(_)));
}

#[test]
fn corrupt_input_and_resource_limits_are_structured() {
    let temp = tempdir().unwrap();
    let corrupt = temp.path().join("corrupt.zip");
    fs::write(&corrupt, b"not a zip").unwrap();
    assert!(matches!(
        ArchiveService::default().browse(&corrupt, &CancellationToken::default()),
        Err(ArchiveError::Corrupt(_))
    ));

    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("large"), vec![0; 64]).unwrap();
    let limited = ArchiveService::new(ResourceLimits {
        max_entry_bytes: 32,
        ..ResourceLimits::default()
    });
    let error = limited
        .create(
            &source,
            &temp.path().join("limited.zip"),
            &CancellationToken::default(),
            &Reporter::noop(),
        )
        .unwrap_err();
    assert!(matches!(error, ArchiveError::ResourceLimit(_)));
}

#[test]
fn cancellation_is_observed_before_archive_io() {
    let cancellation = CancellationToken::default();
    cancellation.cancel();
    let error = ArchiveService::default()
        .browse(Path::new("does-not-matter.zip"), &cancellation)
        .unwrap_err();
    assert!(matches!(error, ArchiveError::Cancelled));
}

#[test]
fn cancellation_before_create_leaves_no_temporary_archive() {
    for extension in ["zip", "tar", "tar.gz", "7z"] {
        let temp = tempdir().unwrap();
        let source = temp.path().join("source");
        fixture(&source);
        let cancellation = CancellationToken::default();
        cancellation.cancel();
        let archive = temp.path().join(format!("cancelled.{extension}"));
        let error = ArchiveService::default()
            .create(&source, &archive, &cancellation, &Reporter::noop())
            .unwrap_err();
        assert!(matches!(error, ArchiveError::Cancelled));
        assert!(!archive.exists());
        assert!(fs::read_dir(temp.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".aardvark-")
        }));
    }
}

#[test]
fn existing_destination_cleans_up_temporary_archive() {
    for extension in ["zip", "tar", "tar.gz", "7z"] {
        let temp = tempdir().unwrap();
        let source = temp.path().join("source");
        fixture(&source);
        let archive = temp.path().join(format!("existing.{extension}"));
        fs::write(&archive, b"keep me").unwrap();
        assert!(
            ArchiveService::default()
                .create(
                    &source,
                    &archive,
                    &CancellationToken::default(),
                    &Reporter::noop(),
                )
                .is_err()
        );
        assert_eq!(fs::read(&archive).unwrap(), b"keep me");
        assert!(fs::read_dir(temp.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".aardvark-")
        }));
    }
}

#[test]
fn tar_gz_compression_ratio_is_enforced_for_browse_and_extract() {
    let temp = tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("zeros"), vec![0; 256 * 1024]).unwrap();
    let archive = temp.path().join("compressed.tar.gz");
    ArchiveService::default()
        .create(
            &source,
            &archive,
            &CancellationToken::default(),
            &Reporter::noop(),
        )
        .unwrap();
    let limited = ArchiveService::new(ResourceLimits {
        max_compression_ratio: 2,
        ..ResourceLimits::default()
    });
    assert!(matches!(
        limited.browse(&archive, &CancellationToken::default()),
        Err(ArchiveError::ResourceLimit("compression-ratio limit"))
    ));
    let destination = temp.path().join("extracted");
    assert!(matches!(
        limited.extract(
            &archive,
            &destination,
            &CancellationToken::default(),
            &Reporter::noop()
        ),
        Err(ArchiveError::ResourceLimit("compression-ratio limit"))
    ));
    assert!(!destination.join("zeros").exists());
}

#[cfg(unix)]
#[test]
fn preexisting_symlink_ancestor_cannot_escape_destination() {
    use std::os::unix::fs::symlink;

    let temp = tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::write(source.join("nested/file"), b"secret").unwrap();
    let archive = temp.path().join("fixture.tar");
    let service = ArchiveService::default();
    service
        .create(
            &source,
            &archive,
            &CancellationToken::default(),
            &Reporter::noop(),
        )
        .unwrap();
    let destination = temp.path().join("destination");
    let outside = temp.path().join("outside");
    fs::create_dir(&destination).unwrap();
    fs::create_dir(&outside).unwrap();
    symlink(&outside, destination.join("nested")).unwrap();

    let error = service
        .extract(
            &archive,
            &destination,
            &CancellationToken::default(),
            &Reporter::noop(),
        )
        .unwrap_err();
    assert!(matches!(error, ArchiveError::LinkNotAllowed(_)));
    assert!(!outside.join("file").exists());
}

#[cfg(unix)]
#[test]
fn symlink_destination_is_rejected_without_writing_through_it() {
    use std::os::unix::fs::symlink;

    let temp = tempdir().unwrap();
    let source = temp.path().join("source");
    fixture(&source);
    let archive = temp.path().join("fixture.zip");
    let service = ArchiveService::default();
    service
        .create(
            &source,
            &archive,
            &CancellationToken::default(),
            &Reporter::noop(),
        )
        .unwrap();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let destination = temp.path().join("destination");
    symlink(&outside, &destination).unwrap();

    let error = service
        .extract(
            &archive,
            &destination,
            &CancellationToken::default(),
            &Reporter::noop(),
        )
        .unwrap_err();
    assert!(matches!(error, ArchiveError::LinkNotAllowed(_)));
    assert!(!outside.join("hello.txt").exists());
}
