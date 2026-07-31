use std::{
    ffi::OsStr,
    fs,
    future::Future,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    pin::Pin,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use aardvark::native_locations::load_native_smb_location_runtime;
use aardvark_core::{
    location::{EntryKind, ExistingEntryPolicy, LocationSession},
    operation::{
        CancellationToken, ConfirmationPolicy, FileOperation, FileOperationDecision,
        FileOperationEntry, FileOperationInteraction, FileOperationKind, FileOperationPrompt,
        FileOperationRequest, FileOperationUpdate, OperationConfig,
    },
};
use aardvark_plugin_sdk::typed::{Credential, DataMode, LocationConnection, Security};
use tempfile::TempDir;
use tokio::sync::Mutex;

mod support;

use support::package_smb_plugin;

const LIVE_ENVIRONMENT: &str = "AARDVARK_SMB_LIVE";
const QUALIFICATION_BYTES: usize = 32 * 1024 * 1024;
const QUALIFICATION_PASSWORD: &str = "aardvark-password";
const QUALIFICATION_PASSWORD_NT_HASH: &str = "C386D2ADF34DCED13A3B712E7A240E63";

struct SambaFixture {
    _root: TempDir,
    share: PathBuf,
    port: u16,
    process: Child,
}

impl SambaFixture {
    fn start(encryption: &str) -> Self {
        let mut failures = Vec::new();
        for _ in 0..4 {
            match Self::try_start(encryption) {
                Ok(fixture) => return fixture,
                Err(error) => failures.push(error),
            }
        }
        panic!(
            "local Samba qualification fixture did not start after four port attempts:\n{}",
            failures.join("\n---\n")
        );
    }

    fn try_start(encryption: &str) -> Result<Self, String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let share = root.path().join("share");
        for directory in [
            share.clone(),
            root.path().join("lock"),
            root.path().join("state"),
            root.path().join("cache"),
            root.path().join("private"),
            root.path().join("pid"),
            root.path().join("ncalrpc"),
            root.path().join("winbindd"),
            root.path().join("logs"),
        ] {
            fs::create_dir(&directory).map_err(|error| error.to_string())?;
        }
        let probe = TcpListener::bind("127.0.0.1:0").map_err(|error| error.to_string())?;
        let port = probe
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        drop(probe);

        let config = root.path().join("smb.conf");
        let user = current_user()?;
        let passdb = root.path().join("smbpasswd");
        fs::write(
            &passdb,
            format!(
                "{user}:{}:XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX:{QUALIFICATION_PASSWORD_NT_HASH}:[U          ]:LCT-{:08X}:\n",
                current_uid()?,
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|error| format!("resolve password timestamp: {error}"))?
                    .as_secs(),
            ),
        )
        .map_err(|error| format!("write isolated Samba password database: {error}"))?;
        fs::write(
            &config,
            format!(
                r#"[global]
server role = standalone server
workgroup = WORKGROUP
security = user
map to guest = Never
passdb backend = smbpasswd:{passdb}
smb ports = {port}
interfaces = 127.0.0.1
bind interfaces only = yes
pid directory = {pid}
lock directory = {lock}
state directory = {state}
cache directory = {cache}
private dir = {private}
ncalrpc dir = {ncalrpc}
winbindd socket directory = {winbindd}
log file = {log}
logging = file
server signing = mandatory
smb encrypt = {encryption}
unix password sync = no

[qualification]
path = {share}
read only = no
guest ok = no
valid users = {user}
"#,
                user = user,
                passdb = passdb.display(),
                pid = root.path().join("pid").display(),
                lock = root.path().join("lock").display(),
                state = root.path().join("state").display(),
                cache = root.path().join("cache").display(),
                private = root.path().join("private").display(),
                ncalrpc = root.path().join("ncalrpc").display(),
                winbindd = root.path().join("winbindd").display(),
                log = root.path().join("smbd.log").display(),
                share = share.display(),
            ),
        )
        .map_err(|error| error.to_string())?;
        let stderr = fs::File::create(root.path().join("smbd.stderr"))
            .map_err(|error| format!("create smbd stderr capture: {error}"))?;
        let mut process = Command::new("smbd")
            .args([
                "--foreground",
                "--no-process-group",
                "--configfile",
                config.to_str().ok_or("non-Unicode Samba config path")?,
            ])
            .arg("--log-basename")
            .arg(root.path().join("logs"))
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .spawn()
            .map_err(|error| format!("start smbd: {error}"))?;

        for _ in 0..200 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                let authentication = Command::new("smbclient")
                    .arg("//127.0.0.1/qualification")
                    .args(["-p", &port.to_string(), "-U"])
                    .arg(format!("{user}%{QUALIFICATION_PASSWORD}"))
                    .args(["-c", "quit", "--configfile"])
                    .arg(&config)
                    .output()
                    .map_err(|error| format!("run smbclient fixture preflight: {error}"))?;
                if !authentication.status.success() {
                    let _ = process.kill();
                    let _ = process.wait();
                    return Err(format!(
                        "smbclient fixture authentication failed with {}: stdout: {}; stderr: {}; smbd log: {}",
                        authentication.status,
                        String::from_utf8_lossy(&authentication.stdout),
                        String::from_utf8_lossy(&authentication.stderr),
                        fs::read_to_string(root.path().join("smbd.log")).unwrap_or_default(),
                    ));
                }
                return Ok(Self {
                    _root: root,
                    share,
                    port,
                    process,
                });
            }
            if let Some(status) = process.try_wait().map_err(|error| error.to_string())? {
                return Err(format!(
                    "smbd exited with {status}; stderr: {}; log: {}",
                    fs::read_to_string(root.path().join("smbd.stderr")).unwrap_or_default(),
                    fs::read_to_string(root.path().join("smbd.log")).unwrap_or_default(),
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = process.kill();
        Err(format!(
            "smbd did not listen on 127.0.0.1:{port}; stderr: {}; log: {}",
            fs::read_to_string(root.path().join("smbd.stderr")).unwrap_or_default(),
            fs::read_to_string(root.path().join("smbd.log")).unwrap_or_default(),
        ))
    }

    fn connection(&self, security: Security) -> LocationConnection {
        LocationConnection {
            host: "127.0.0.1/qualification".into(),
            port: self.port,
            security,
            mode: DataMode::Passive,
            username: Credential::from(current_user().expect("current user remains available")),
            password: Credential::from(QUALIFICATION_PASSWORD),
            additional_trust_root: Vec::new(),
        }
    }
}

impl Drop for SambaFixture {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[derive(Default)]
struct Interaction {
    decisions: Vec<FileOperationDecision>,
    updates: Vec<FileOperationUpdate>,
}

impl Interaction {
    fn deciding(decisions: impl IntoIterator<Item = FileOperationDecision>) -> Self {
        let mut decisions = decisions.into_iter().collect::<Vec<_>>();
        decisions.reverse();
        Self {
            decisions,
            ..Self::default()
        }
    }
}

impl FileOperationInteraction for Interaction {
    fn update(&mut self, update: FileOperationUpdate) {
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
async fn packaged_smb_plugin_qualifies_against_local_samba_through_location_runtime() {
    if !live_qualification_requested() {
        return;
    }
    let _serial = live_test_lock().lock().await;
    assert_live_prerequisites();
    let package = package_smb_plugin();
    let samba = SambaFixture::start("off");
    fs::write(samba.share.join("server report.txt"), b"server bytes").unwrap();
    fs::write(
        samba.share.join("résumé from server.txt"),
        b"unicode server bytes",
    )
    .unwrap();
    fs::create_dir(samba.share.join("empty folder")).unwrap();

    let (runtime, location) =
        load_native_smb_location_runtime(package.path(), samba.connection(Security::Plain))
            .unwrap();
    let remote = runtime.resolve(location.identity()).unwrap();
    let entries = remote.list().await.unwrap();
    assert!(entries.iter().any(|entry| {
        entry.name() == OsStr::new("résumé from server.txt") && entry.kind() == EntryKind::File
    }));
    assert!(entries.iter().any(|entry| {
        entry.name() == OsStr::new("empty folder") && entry.kind() == EntryKind::Directory
    }));

    let local = tempfile::tempdir().unwrap();
    fs::write(
        local.path().join("résumé upload with spaces.txt"),
        b"uploaded through production runtime",
    )
    .unwrap();
    let local_session = runtime.open_local(local.path()).unwrap();
    let upload = named(&local_session, "résumé upload with spaces.txt").await;
    let operation = FileOperation::new(
        runtime.clone(),
        OperationConfig::new(7, ConfirmationPolicy::NotRequired),
    )
    .unwrap();
    let mut interaction = Interaction::deciding([FileOperationDecision::Confirm]);
    operation
        .run(
            &copy_request(&upload, location.identity().clone()),
            &CancellationToken::default(),
            &mut interaction,
        )
        .await;
    assert_completed(&interaction);
    assert_eq!(
        fs::read(samba.share.join("résumé upload with spaces.txt")).unwrap(),
        b"uploaded through production runtime"
    );

    let remote = runtime.resolve(location.identity()).unwrap();
    let uploaded = named(&remote, "résumé upload with spaces.txt").await;
    let renamed = remote
        .rename(
            uploaded.id(),
            OsStr::new("renamed üpload.txt"),
            ExistingEntryPolicy::Fail,
        )
        .await
        .unwrap();
    assert!(samba.share.join("renamed üpload.txt").is_file());

    let download_root = tempfile::tempdir().unwrap();
    let download_session = runtime.open_local(download_root.path()).unwrap();
    let mut interaction = Interaction::default();
    operation
        .run(
            &copy_request(&renamed, download_session.identity().clone()),
            &CancellationToken::default(),
            &mut interaction,
        )
        .await;
    assert_completed(&interaction);
    assert_eq!(
        fs::read(download_root.path().join("renamed üpload.txt")).unwrap(),
        b"uploaded through production runtime"
    );

    let remote = runtime.resolve(location.identity()).unwrap();
    let uploaded = named(&remote, "renamed üpload.txt").await;
    remote.delete(uploaded.id()).await.unwrap();
    let directory = named(&remote, "empty folder").await;
    remote.delete(directory.id()).await.unwrap();
    assert!(!samba.share.join("renamed üpload.txt").exists());
    assert!(!samba.share.join("empty folder").exists());

    // A second independent host load proves a fresh session can reconnect.
    let (reconnected_runtime, reconnected_location) =
        load_native_smb_location_runtime(package.path(), samba.connection(Security::Plain))
            .unwrap();
    let reconnected = reconnected_runtime
        .resolve(reconnected_location.identity())
        .unwrap();
    assert!(
        reconnected
            .list()
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.name() == OsStr::new("server report.txt"))
    );
}

#[tokio::test]
async fn live_samba_rejects_bad_auth_and_an_unmet_encryption_policy() {
    if !live_qualification_requested() {
        return;
    }
    let _serial = live_test_lock().lock().await;
    assert_live_prerequisites();
    let package = package_smb_plugin();
    let samba = SambaFixture::start("off");

    let mut bad_auth = samba.connection(Security::Plain);
    bad_auth.password = Credential::from("do-not-log-this-password");
    let auth_error = match load_native_smb_location_runtime(package.path(), bad_auth) {
        Ok(_) => panic!("unknown credentials unexpectedly received a guest session"),
        Err(error) => error,
    };
    let auth_message = error_chain(&auth_error);
    assert!(
        auth_message.contains("authentication rejected"),
        "{auth_message}"
    );
    assert!(!auth_message.contains("do-not-log-this-password"));

    let encryption_error = match load_native_smb_location_runtime(
        package.path(),
        samba.connection(Security::ExplicitTls),
    ) {
        Ok(_) => panic!("an unencrypted share satisfied encryption-required policy"),
        Err(error) => error,
    };
    let encryption_message = error_chain(&encryption_error);
    assert!(
        encryption_message.contains("did not negotiate required encryption"),
        "{encryption_message}"
    );
}

#[tokio::test]
async fn cancelled_smb_transfers_remove_local_and_remote_partial_outputs() {
    if !live_qualification_requested() {
        return;
    }
    let _serial = live_test_lock().lock().await;
    assert_live_prerequisites();
    let package = package_smb_plugin();
    let samba = SambaFixture::start("off");
    let (runtime, location) =
        load_native_smb_location_runtime(package.path(), samba.connection(Security::Plain))
            .unwrap();
    let operation = FileOperation::new(
        runtime.clone(),
        OperationConfig::new(64 * 1024, ConfirmationPolicy::NotRequired),
    )
    .unwrap();

    let local = tempfile::tempdir().unwrap();
    fs::write(
        local.path().join("cancel upload.bin"),
        vec![0x5a; QUALIFICATION_BYTES],
    )
    .unwrap();
    let local_session = runtime.open_local(local.path()).unwrap();
    let upload = named(&local_session, "cancel upload.bin").await;
    let cancellation = CancellationToken::default();
    let upload_watcher = cancel_when_new_partial(cancellation.clone(), samba.share.clone(), None);
    let mut interaction = Interaction::default();
    interaction.decisions.push(FileOperationDecision::Confirm);
    operation
        .run(
            &copy_request(&upload, location.identity().clone()),
            &cancellation,
            &mut interaction,
        )
        .await;
    assert!(
        upload_watcher.join().unwrap().is_some(),
        "upload never exposed a new remote partial output"
    );
    assert_cancelled(&interaction);
    assert!(!samba.share.join("cancel upload.bin").exists());
    assert_no_partial_output(&samba.share);

    fs::write(
        samba.share.join("cancel download.bin"),
        vec![0xa5; QUALIFICATION_BYTES],
    )
    .unwrap();
    let remote = runtime.resolve(location.identity()).unwrap();
    let download = named(&remote, "cancel download.bin").await;
    let destination = tempfile::tempdir().unwrap();
    let destination_session = runtime.open_local(destination.path()).unwrap();
    let cancellation = CancellationToken::default();
    let adapter_prefix = format!(".aardvark-ftp-read-{}-", std::process::id());
    let download_watcher = cancel_when_new_partial(
        cancellation.clone(),
        std::env::temp_dir(),
        Some(adapter_prefix),
    );
    let mut interaction = Interaction::default();
    operation
        .run(
            &copy_request(&download, destination_session.identity().clone()),
            &cancellation,
            &mut interaction,
        )
        .await;
    let download_partial = download_watcher
        .join()
        .unwrap()
        .expect("download never exposed its process-owned local partial output");
    assert_cancelled(&interaction);
    assert!(
        !download_partial.exists(),
        "download partial output remained at {}",
        download_partial.display()
    );
    assert!(!destination.path().join("cancel download.bin").exists());
    assert_no_partial_output(destination.path());
    assert_eq!(
        fs::metadata(samba.share.join("cancel download.bin"))
            .unwrap()
            .len(),
        QUALIFICATION_BYTES as u64
    );
}

fn live_qualification_requested() -> bool {
    std::env::var_os(LIVE_ENVIRONMENT).is_some()
}

fn current_user() -> Result<String, String> {
    std::env::var("USER")
        .ok()
        .filter(|user| !user.is_empty())
        .ok_or_else(|| "USER must name the guest account for local Samba qualification".into())
}

fn current_uid() -> Result<String, String> {
    let output = Command::new("id")
        .arg("-u")
        .output()
        .map_err(|error| format!("resolve current uid: {error}"))?;
    if !output.status.success() {
        return Err(format!("id -u failed with {}", output.status));
    }
    String::from_utf8(output.stdout)
        .map(|uid| uid.trim().to_owned())
        .map_err(|error| format!("id -u returned non-UTF-8 output: {error}"))
}

fn assert_command(command: &str) {
    let status = Command::new(command)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap_or_else(|error| {
            panic!("{command} is required for live SMB qualification: {error}")
        });
    assert!(status.success(), "{command} --version failed with {status}");
}

fn assert_live_prerequisites() {
    assert_command("smbd");
    assert_command("smbclient");
}

async fn named(session: &impl LocationSession, name: &str) -> aardvark_core::location::Entry {
    session
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.name() == OsStr::new(name))
        .unwrap_or_else(|| panic!("entry {name:?} was absent"))
}

fn copy_request(
    entry: &aardvark_core::location::Entry,
    destination: aardvark_core::location::LocationId,
) -> FileOperationRequest {
    FileOperationRequest::new(
        FileOperationKind::Copy,
        vec![FileOperationEntry::new(entry.id().clone(), entry.name())],
        destination,
    )
}

fn assert_completed(interaction: &Interaction) {
    assert!(
        matches!(
            interaction.updates.last(),
            Some(FileOperationUpdate::Completed { .. })
        ),
        "operation updates: {:#?}",
        interaction.updates
    );
}

fn assert_cancelled(interaction: &Interaction) {
    assert!(
        matches!(
            interaction.updates.last(),
            Some(FileOperationUpdate::Cancelled)
        ),
        "operation updates: {:#?}",
        interaction.updates
    );
}

fn cancel_when_new_partial(
    cancellation: CancellationToken,
    directory: PathBuf,
    required_prefix: Option<String>,
) -> thread::JoinHandle<Option<PathBuf>> {
    let existing = partial_outputs(&directory, required_prefix.as_deref());
    thread::spawn(move || {
        for _ in 0..10_000 {
            if let Some(partial) = partial_outputs(&directory, required_prefix.as_deref())
                .into_iter()
                .find(|partial| !existing.contains(partial))
            {
                cancellation.cancel();
                return Some(partial);
            }
            thread::sleep(Duration::from_millis(1));
        }
        None
    })
}

fn has_partial_output(directory: &Path) -> bool {
    !partial_outputs(directory, None).is_empty()
}

fn partial_outputs(directory: &Path, required_prefix: Option<&str>) -> Vec<PathBuf> {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.contains(".partial")
                && required_prefix.is_none_or(|prefix| name.starts_with(prefix))
        })
        .map(|entry| entry.path())
        .collect()
}

fn assert_no_partial_output(directory: &Path) {
    assert!(
        !has_partial_output(directory),
        "partial output remained in {}",
        directory.display()
    );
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

fn live_test_lock() -> &'static Mutex<()> {
    static LOCK: Mutex<()> = Mutex::const_new(());
    &LOCK
}
