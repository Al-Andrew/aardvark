use aardvark::native_locations::{NativeLocationError, load_native_smb_location_runtime};
use aardvark_plugin_sdk::typed::{Credential, DataMode, LocationConnection, Security};

mod support;

use support::package_smb_plugin;

#[test]
fn packaged_smb_plugin_is_discovered_and_invoked_by_the_location_runtime_path() {
    let package = package_smb_plugin();
    let connection = LocationConnection {
        host: "127.0.0.1/share".into(),
        port: 9,
        security: Security::Plain,
        mode: DataMode::Passive,
        username: Credential::from("user"),
        password: Credential::from("password"),
        additional_trust_root: Vec::new(),
    };

    let error = match load_native_smb_location_runtime(package.path(), connection) {
        Ok(_) => panic!("connection to the closed qualification port unexpectedly succeeded"),
        Err(error) => error,
    };
    assert!(
        matches!(error, NativeLocationError::Runtime(_)),
        "the packaged SMB plugin should be loaded and invoked, got {error}"
    );
}
