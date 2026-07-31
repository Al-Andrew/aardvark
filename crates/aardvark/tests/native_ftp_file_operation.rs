use std::{
    ffi::OsStr,
    fs,
    future::Future,
    net::{TcpListener, TcpStream},
    path::PathBuf,
    pin::Pin,
    process::Command as ProcessCommand,
    thread,
    time::Duration,
};

use aardvark::native_locations::load_native_ftp_location_runtime;
use aardvark_core::{
    location::{ExistingEntryPolicy, LocationSession, Mutation},
    operation::{
        CancellationToken, ConfirmationPolicy, FileOperation, FileOperationDecision,
        FileOperationEntry, FileOperationInteraction, FileOperationKind, FileOperationPrompt,
        FileOperationRequest, FileOperationUpdate, OperationConfig,
    },
};
use aardvark_plugin_host::platform_library_name;
use aardvark_plugin_sdk::typed::{Credential, DataMode, LocationConnection, Security};
use libunftp::ServerBuilder;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::runtime::Runtime;
use tokio::sync::{Mutex, MutexGuard};
use unftp_sbe_fs::Filesystem;

struct FtpEnvironment {
    root: TempDir,
    runtime: Option<Runtime>,
    address: std::net::SocketAddr,
}

impl FtpEnvironment {
    fn qualified() -> Self {
        let root = tempfile::tempdir().unwrap();
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);
        let path = root.path().to_owned();
        let server = ServerBuilder::new(Box::new(move || Filesystem::new(path.clone()).unwrap()))
            .passive_ports(49300..=49400)
            .build()
            .unwrap();
        let runtime = Runtime::new().unwrap();
        runtime.spawn(async move {
            server.listen(address.to_string()).await.unwrap();
        });
        for _ in 0..100 {
            if TcpStream::connect(address).is_ok() {
                return Self {
                    root,
                    runtime: Some(runtime),
                    address,
                };
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("qualified FTP environment did not start")
    }

    fn connection(&self) -> LocationConnection {
        LocationConnection {
            host: self.address.ip().to_string(),
            port: self.address.port(),
            security: Security::Plain,
            mode: DataMode::Passive,
            username: Credential::from("user"),
            password: Credential::from("ignored"),
            additional_trust_root: Vec::new(),
        }
    }
}

impl Drop for FtpEnvironment {
    fn drop(&mut self) {
        self.runtime.take().unwrap().shutdown_background();
    }
}

#[derive(Default)]
struct Interaction {
    decisions: Vec<FileOperationDecision>,
    updates: Vec<FileOperationUpdate>,
    cancel_on_progress: Option<CancellationToken>,
    network_probe: Option<NetworkProbe>,
    observed_network_progress: bool,
}

enum NetworkProbe {
    Remote(PathBuf),
    LocalDownload,
}

impl Interaction {
    fn deciding(decisions: impl IntoIterator<Item = FileOperationDecision>) -> Self {
        let mut decisions = decisions.into_iter().collect::<Vec<_>>();
        decisions.reverse();
        Self {
            decisions,
            updates: Vec::new(),
            cancel_on_progress: None,
            network_probe: None,
            observed_network_progress: false,
        }
    }

    fn cancelling(token: CancellationToken, network_probe: NetworkProbe) -> Self {
        Self {
            cancel_on_progress: Some(token),
            network_probe: Some(network_probe),
            ..Self::default()
        }
    }
}

impl FileOperationInteraction for Interaction {
    fn update(&mut self, update: FileOperationUpdate) {
        if matches!(update, FileOperationUpdate::Progress { .. }) {
            let network_progress = self
                .network_probe
                .as_ref()
                .is_some_and(|probe| match probe {
                    NetworkProbe::Remote(root) => has_partial_name(root),
                    NetworkProbe::LocalDownload => has_adapter_download_partial(),
                });
            self.observed_network_progress |= network_progress;
            if network_progress && let Some(token) = self.cancel_on_progress.take() {
                token.cancel();
            }
        }
        self.updates.push(update);
    }

    fn decide<'a>(
        &'a mut self,
        _prompt: &'a FileOperationPrompt,
    ) -> Pin<Box<dyn Future<Output = FileOperationDecision> + Send + 'a>> {
        Box::pin(async move {
            self.decisions
                .pop()
                .unwrap_or(FileOperationDecision::Cancel)
        })
    }
}

#[tokio::test]
async fn production_runtime_lists_typed_entries_at_ftp_root_and_nested_locations() {
    if !qualified_ftp_environment() {
        return;
    }
    let _qualified_test = qualified_ftp_test_lock().await;
    let package = package_ftp_plugin();
    let ftp = FtpEnvironment::qualified();
    fs::create_dir(ftp.root.path().join("nested folder")).unwrap();
    fs::write(ftp.root.path().join("root report.txt"), b"root").unwrap();
    fs::write(
        ftp.root
            .path()
            .join("nested folder")
            .join("nested report.txt"),
        b"nested",
    )
    .unwrap();

    let (runtime, ftp_location) =
        load_native_ftp_location_runtime(package.path(), ftp.connection()).unwrap();
    let root = runtime.resolve(ftp_location.identity()).unwrap();
    let root_entries = root.list().await.unwrap();
    let folder = root_entries
        .iter()
        .find(|entry| entry.name() == OsStr::new("nested folder"))
        .unwrap();
    let report = root_entries
        .iter()
        .find(|entry| entry.name() == OsStr::new("root report.txt"))
        .unwrap();
    assert_eq!(root.inspect(report.id()).await.unwrap().len(), 4);

    let nested = runtime
        .open_entry(ftp_location.identity(), folder.id())
        .unwrap();
    let nested_entries = nested.list().await.unwrap();
    let nested_report = nested_entries
        .iter()
        .find(|entry| entry.name() == OsStr::new("nested report.txt"))
        .unwrap();
    assert_eq!(nested.inspect(nested_report.id()).await.unwrap().len(), 6);
}

#[tokio::test]
async fn location_v0_only_package_lists_through_the_legacy_browse_contract() {
    if !qualified_ftp_environment() {
        return;
    }
    let _qualified_test = qualified_ftp_test_lock().await;
    let package = package_ftp_plugin_with_interfaces(&["location.v0"]);
    let ftp = FtpEnvironment::qualified();
    fs::write(ftp.root.path().join("legacy report.txt"), b"legacy").unwrap();

    let (runtime, ftp_location) =
        load_native_ftp_location_runtime(package.path(), ftp.connection()).unwrap();
    let remote = runtime.resolve(ftp_location.identity()).unwrap();
    let entries = remote.list().await.unwrap();
    let report = entries
        .iter()
        .find(|entry| entry.name() == OsStr::new("legacy report.txt"))
        .expect("location.v0 Browse result should be decoded into a runtime entry");

    assert_eq!(remote.inspect(report.id()).await.unwrap().len(), 6);
}

#[tokio::test]
async fn cancellation_cleans_local_and_remote_partial_outputs_in_both_directions() {
    if !qualified_ftp_environment() {
        return;
    }
    let _qualified_test = qualified_ftp_test_lock().await;
    let package = package_ftp_plugin();
    let ftp = FtpEnvironment::qualified();
    let (runtime, ftp_location) =
        load_native_ftp_location_runtime(package.path(), ftp.connection()).unwrap();
    let local_source = tempfile::tempdir().unwrap();
    fs::write(
        local_source.path().join("cancel-upload.txt"),
        vec![7; 8 * 1024 * 1024],
    )
    .unwrap();
    let source = runtime.open_local(local_source.path()).unwrap();
    let upload = named(&source, "cancel-upload.txt").await;
    let operation = FileOperation::new(
        runtime.clone(),
        OperationConfig::new(4, ConfirmationPolicy::NotRequired),
    )
    .unwrap();
    let cancellation = CancellationToken::default();
    let mut interaction = Interaction::cancelling(
        cancellation.clone(),
        NetworkProbe::Remote(ftp.root.path().to_owned()),
    );
    interaction.decisions.push(FileOperationDecision::Confirm);

    operation
        .run(
            &request(&upload, ftp_location.identity().clone()),
            &cancellation,
            &mut interaction,
        )
        .await;

    assert!(matches!(
        interaction.updates.last(),
        Some(FileOperationUpdate::Cancelled)
    ));
    assert!(interaction.observed_network_progress);
    assert!(!ftp.root.path().join("cancel-upload.txt").exists());
    assert_no_partial_names(ftp.root.path());
    assert_no_adapter_staging("aardvark-ftp-write");

    fs::write(
        ftp.root.path().join("cancel-download.txt"),
        vec![11; 8 * 1024 * 1024],
    )
    .unwrap();
    let remote = runtime.resolve(ftp_location.identity()).unwrap();
    let download = named(&remote, "cancel-download.txt").await;
    let local_destination = tempfile::tempdir().unwrap();
    let destination = runtime.open_local(local_destination.path()).unwrap();
    let cancellation = CancellationToken::default();
    let mut interaction =
        Interaction::cancelling(cancellation.clone(), NetworkProbe::LocalDownload);
    operation
        .run(
            &request(&download, destination.identity().clone()),
            &cancellation,
            &mut interaction,
        )
        .await;

    assert!(matches!(
        interaction.updates.last(),
        Some(FileOperationUpdate::Cancelled)
    ));
    assert!(interaction.observed_network_progress);
    assert!(
        !local_destination
            .path()
            .join("cancel-download.txt")
            .exists()
    );
    assert_no_partial_names(local_destination.path());
    assert_no_adapter_staging("aardvark-ftp-read");
    assert_eq!(
        fs::metadata(ftp.root.path().join("cancel-download.txt"))
            .unwrap()
            .len(),
        8 * 1024 * 1024
    );
}

#[tokio::test]
async fn ftp_location_v0_explicitly_rejects_atomic_no_replace_publication() {
    if !qualified_ftp_environment() {
        return;
    }
    let _qualified_test = qualified_ftp_test_lock().await;
    let package = package_ftp_plugin();
    let ftp = FtpEnvironment::qualified();
    let (runtime, ftp_location) =
        load_native_ftp_location_runtime(package.path(), ftp.connection()).unwrap();
    let remote = runtime.resolve(ftp_location.identity()).unwrap();
    assert!(!remote.capabilities().supports(Mutation::WriteFileNoReplace));

    let mut pending = remote
        .begin_write(OsStr::new("defensive-fail.txt"))
        .await
        .unwrap();
    pending
        .writer()
        .write_all(b"never published")
        .await
        .unwrap();
    let error = pending
        .commit(ExistingEntryPolicy::Fail)
        .await
        .err()
        .expect("FTP location.v0 must reject atomic no-replace publication");

    assert!(error_chain(&error).contains("atomic no-replace publication through location.v0 FTP"));
    assert!(!ftp.root.path().join("defensive-fail.txt").exists());
    assert_no_adapter_staging("aardvark-ftp-write");
}

#[tokio::test]
async fn ftp_inspection_observes_the_current_remote_size() {
    if !qualified_ftp_environment() {
        return;
    }
    let _qualified_test = qualified_ftp_test_lock().await;
    let package = package_ftp_plugin();
    let ftp = FtpEnvironment::qualified();
    fs::write(ftp.root.path().join("current.txt"), b"old").unwrap();
    let (runtime, ftp_location) =
        load_native_ftp_location_runtime(package.path(), ftp.connection()).unwrap();
    let remote = runtime.resolve(ftp_location.identity()).unwrap();
    let entry = named(&remote, "current.txt").await;

    fs::write(ftp.root.path().join("current.txt"), b"current remote bytes").unwrap();

    assert_eq!(remote.inspect(entry.id()).await.unwrap().len(), 20);
}

#[tokio::test]
async fn ftp_no_replace_publication_prompts_before_uploading() {
    if !qualified_ftp_environment() {
        return;
    }
    let _qualified_test = qualified_ftp_test_lock().await;
    let package = package_ftp_plugin();
    let ftp = FtpEnvironment::qualified();
    let (runtime, ftp_location) =
        load_native_ftp_location_runtime(package.path(), ftp.connection()).unwrap();
    let local_source = tempfile::tempdir().unwrap();
    fs::write(
        local_source.path().join("late.txt"),
        vec![5; 8 * 1024 * 1024],
    )
    .unwrap();
    let source = runtime.open_local(local_source.path()).unwrap();
    let upload = named(&source, "late.txt").await;
    let operation = FileOperation::new(
        runtime,
        OperationConfig::new(64 * 1024, ConfirmationPolicy::NotRequired),
    )
    .unwrap();
    let target = ftp.root.path().join("late.txt");
    let mut interaction = Interaction::default();

    operation
        .run(
            &request(&upload, ftp_location.identity().clone()),
            &CancellationToken::default(),
            &mut interaction,
        )
        .await;

    assert!(!interaction.observed_network_progress);
    assert!(interaction.updates.iter().any(|update| {
        matches!(
            update,
            FileOperationUpdate::Prompt(FileOperationPrompt::ResolveConflict { .. })
        )
    }));
    assert!(matches!(
        interaction.updates.last(),
        Some(FileOperationUpdate::Cancelled)
    ));
    assert!(!target.exists());
    assert_no_partial_names(ftp.root.path());

    let mut interaction = Interaction::deciding([FileOperationDecision::Skip]);
    operation
        .run(
            &request(&upload, ftp_location.identity().clone()),
            &CancellationToken::default(),
            &mut interaction,
        )
        .await;
    assert!(matches!(
        interaction.updates.last(),
        Some(FileOperationUpdate::Completed { skipped: 1, .. })
    ));
    assert!(!interaction.observed_network_progress);
    assert!(!target.exists());
    assert_no_partial_names(ftp.root.path());
}

#[tokio::test]
async fn local_and_ftp_entries_copy_through_the_production_file_operation_lifecycle() {
    if !qualified_ftp_environment() {
        return;
    }
    let _qualified_test = qualified_ftp_test_lock().await;
    let package = package_ftp_plugin();
    let ftp = FtpEnvironment::qualified();
    let (runtime, ftp_location) =
        load_native_ftp_location_runtime(package.path(), ftp.connection()).unwrap();
    let local_source = tempfile::tempdir().unwrap();
    fs::write(local_source.path().join("upload.txt"), b"bounded upload").unwrap();
    let source = runtime.open_local(local_source.path()).unwrap();
    let upload = source.list().await.unwrap().remove(0);
    let operation = FileOperation::new(
        runtime.clone(),
        OperationConfig::new(3, ConfirmationPolicy::NotRequired),
    )
    .unwrap();
    let mut interaction = Interaction::deciding([FileOperationDecision::Confirm]);

    operation
        .run(
            &request(&upload, ftp_location.identity().clone()),
            &CancellationToken::default(),
            &mut interaction,
        )
        .await;

    assert!(
        matches!(
            interaction.updates.last(),
            Some(FileOperationUpdate::Completed { .. })
        ),
        "upload lifecycle updates: {:#?}",
        interaction.updates
    );
    assert_eq!(
        fs::read(ftp.root.path().join("upload.txt")).unwrap(),
        b"bounded upload"
    );
    assert!(interaction.updates.iter().any(|update| {
        matches!(
            update,
            FileOperationUpdate::Progress { progress, .. }
                if progress.bytes_transferred > 0
        )
    }));

    let remote = runtime.resolve(ftp_location.identity()).unwrap();
    let upload = named(&remote, "upload.txt").await;
    let local_destination = tempfile::tempdir().unwrap();
    let destination = runtime.open_local(local_destination.path()).unwrap();
    let mut interaction = Interaction::default();
    operation
        .run(
            &request(&upload, destination.identity().clone()),
            &CancellationToken::default(),
            &mut interaction,
        )
        .await;

    assert_eq!(
        fs::read(local_destination.path().join("upload.txt")).unwrap(),
        b"bounded upload"
    );
    assert!(matches!(
        interaction.updates.last(),
        Some(FileOperationUpdate::Completed { .. })
    ));
}

#[tokio::test]
async fn conflict_fail_skip_and_replace_are_lifecycle_decisions_in_both_directions() {
    if !qualified_ftp_environment() {
        return;
    }
    let _qualified_test = qualified_ftp_test_lock().await;
    let package = package_ftp_plugin();
    let ftp = FtpEnvironment::qualified();
    fs::write(ftp.root.path().join("conflict.txt"), b"remote old").unwrap();
    let (runtime, ftp_location) =
        load_native_ftp_location_runtime(package.path(), ftp.connection()).unwrap();
    let local = tempfile::tempdir().unwrap();
    fs::write(local.path().join("conflict.txt"), b"local new").unwrap();
    let local_session = runtime.open_local(local.path()).unwrap();
    let local_entry = named(&local_session, "conflict.txt").await;
    let operation = FileOperation::new(
        runtime.clone(),
        OperationConfig::new(4, ConfirmationPolicy::NotRequired),
    )
    .unwrap();
    let upload = request(&local_entry, ftp_location.identity().clone());

    for (decision, expected, terminal) in [
        (
            FileOperationDecision::Cancel,
            b"remote old".as_slice(),
            "cancelled",
        ),
        (
            FileOperationDecision::Skip,
            b"remote old".as_slice(),
            "completed",
        ),
        (
            FileOperationDecision::Confirm,
            b"local new".as_slice(),
            "completed",
        ),
    ] {
        let mut interaction = Interaction::deciding([decision]);
        operation
            .run(&upload, &CancellationToken::default(), &mut interaction)
            .await;
        assert!(
            matches!(
                interaction.updates.last(),
                Some(FileOperationUpdate::Cancelled | FileOperationUpdate::Completed { .. })
            ),
            "upload conflict lifecycle updates: {:#?}",
            interaction.updates
        );
        assert_eq!(
            fs::read(ftp.root.path().join("conflict.txt")).unwrap(),
            expected
        );
        assert_eq!(
            matches!(
                interaction.updates.last(),
                Some(FileOperationUpdate::Cancelled)
            ),
            terminal == "cancelled"
        );
    }

    fs::write(ftp.root.path().join("conflict.txt"), b"remote new").unwrap();
    let remote = runtime.resolve(ftp_location.identity()).unwrap();
    let remote_entry = named(&remote, "conflict.txt").await;
    let download = request(&remote_entry, local_session.identity().clone());
    for (decision, expected) in [
        (FileOperationDecision::Cancel, b"local new".as_slice()),
        (FileOperationDecision::Skip, b"local new".as_slice()),
        (FileOperationDecision::Confirm, b"remote new".as_slice()),
    ] {
        let mut interaction = Interaction::deciding([decision]);
        operation
            .run(&download, &CancellationToken::default(), &mut interaction)
            .await;
        assert_eq!(
            fs::read(local.path().join("conflict.txt")).unwrap(),
            expected
        );
    }
}

fn request(
    entry: &aardvark_core::location::Entry,
    destination: aardvark_core::location::LocationId,
) -> FileOperationRequest {
    FileOperationRequest::new(
        FileOperationKind::Copy,
        vec![FileOperationEntry::new(entry.id().clone(), entry.name())],
        destination,
    )
}

async fn named(session: &impl LocationSession, name: &str) -> aardvark_core::location::Entry {
    session
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.name() == OsStr::new(name))
        .unwrap()
}

fn package_ftp_plugin() -> TempDir {
    package_ftp_plugin_with_interfaces(&["location.v0", "location.v1"])
}

fn package_ftp_plugin_with_interfaces(interfaces: &[&str]) -> TempDir {
    let build = tempfile::tempdir().unwrap();
    let plugin_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/ftp");
    let status = ProcessCommand::new(env!("CARGO"))
        .args(["build", "--offline", "--manifest-path"])
        .arg(plugin_root.join("Cargo.toml"))
        .args(["--lib", "--target-dir"])
        .arg(build.path().join("target"))
        .status()
        .unwrap();
    assert!(status.success());

    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("ftp");
    fs::create_dir(&package).unwrap();
    let library = platform_library_name("aardvark_ftp_plugin");
    fs::copy(
        build.path().join("target/debug").join(&library),
        package.join(&library),
    )
    .unwrap();
    let manifest = fs::read_to_string(plugin_root.join("plugin.toml")).unwrap();
    let interfaces = interfaces
        .iter()
        .map(|interface| format!("\"{interface}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let manifest = manifest.replace(
        "interfaces = [\"location.v0\", \"location.v1\"]",
        &format!("interfaces = [{interfaces}]"),
    );
    fs::write(package.join("plugin.toml"), manifest).unwrap();
    root
}

fn qualified_ftp_environment() -> bool {
    std::env::var_os("AARDVARK_PLUGIN_DIR").is_some()
}

async fn qualified_ftp_test_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::const_new(());
    LOCK.lock().await
}

fn assert_no_partial_names(directory: &std::path::Path) {
    let partial = fs::read_dir(directory)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .any(|name| {
            let name = name.to_string_lossy();
            name.contains(".partial") || name.starts_with(".aardvark-transfer-")
        });
    assert!(
        !partial,
        "partial output remained in {}",
        directory.display()
    );
}

fn has_partial_name(directory: &std::path::Path) -> bool {
    fs::read_dir(directory)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .any(|name| name.to_string_lossy().contains(".partial"))
}

fn has_adapter_download_partial() -> bool {
    let process = std::process::id().to_string();
    fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .any(|name| {
            let name = name.to_string_lossy();
            name.starts_with(".aardvark-ftp-read")
                && name.contains(&process)
                && name.contains(".partial")
        })
}

fn assert_no_adapter_staging(prefix: &str) {
    let process = std::process::id().to_string();
    let remained = fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .any(|name| {
            let name = name.to_string_lossy();
            name.starts_with(prefix) && name.contains(&process)
        });
    assert!(!remained, "{prefix} staging output remained");
}

fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut messages = Vec::new();
    let mut current = Some(error);
    while let Some(error) = current {
        messages.push(error.to_string());
        current = error.source();
    }
    messages.join(": ")
}
