use std::fs;

use aardvark::native_locations::{NativeLocationError, verify_native_plugin_package};
use aardvark_plugin_api::ABI_VERSION;
use aardvark_plugin_host::Manifest;

#[test]
fn bundled_manifests_match_the_host_release_and_frozen_abi() {
    let manifests = [
        include_str!("../../../plugins/archive/plugin.toml"),
        include_str!("../../../plugins/ftp/plugin.toml"),
        include_str!("../../../plugins/smb/plugin.toml"),
    ];

    for source in manifests {
        let manifest = Manifest::parse(source).unwrap();
        assert_eq!(
            manifest.version,
            env!("CARGO_PKG_VERSION"),
            "{}",
            manifest.id
        );
        assert_eq!(manifest.abi.min, ABI_VERSION, "{}", manifest.id);
        assert_eq!(manifest.abi.max, ABI_VERSION, "{}", manifest.id);
    }
}

#[test]
fn bundled_ftp_plugin_advertises_additive_location_versions() {
    let manifest = Manifest::parse(include_str!("../../../plugins/ftp/plugin.toml")).unwrap();

    assert!(
        manifest
            .interfaces
            .iter()
            .any(|value| value == "location.v0")
    );
    assert!(
        manifest
            .interfaces
            .iter()
            .any(|value| value == "location.v1")
    );
    assert_eq!(manifest.abi.min, ABI_VERSION);
    assert_eq!(manifest.abi.max, ABI_VERSION);
}

#[test]
fn package_verification_rejects_an_empty_plugin_directory() {
    let package = tempfile::tempdir().unwrap();

    let error = verify_native_plugin_package(package.path()).unwrap_err();

    assert!(matches!(error, NativeLocationError::EmptyPackage(_)));
    assert!(error.to_string().contains(package.path().to_str().unwrap()));
}

#[test]
fn package_verification_attributes_an_incompatible_plugin() {
    let package = tempfile::tempdir().unwrap();
    let directory = package.path().join("fixture");
    fs::create_dir(&directory).unwrap();
    fs::write(
        directory.join("plugin.toml"),
        r#"
id = "org.example.future"
version = "1.0.0"
library = "future"
[abi]
min = 99
max = 99
"#,
    )
    .unwrap();

    let error = verify_native_plugin_package(package.path()).unwrap_err();

    assert!(matches!(
        error,
        NativeLocationError::PackagePlugin { ref plugin, .. }
            if plugin == "org.example.future"
    ));
    assert!(error.to_string().contains("org.example.future"));
    assert!(error.to_string().contains("host uses 0"));
}
