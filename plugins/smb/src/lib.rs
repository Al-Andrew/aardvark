//! Pure-Rust SMB2/3 location plugin.

use std::{
    collections::HashMap,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use aardvark_plugin_api::{HostApi, PluginApi, ProgressUnit, Status, capability};
use aardvark_plugin_sdk::{
    AbiAdapter, CancellationToken, PluginError, Reporter, TypedLocationPlugin,
    typed::{
        DataMode, DeleteKind, LocationConnection, LocationEntry, LocationEntryKind,
        LocationRequest, LocationResult, Security,
    },
};
use smb2::{ClientConfig, Error as SmbError, ErrorKind, SmbClient};
use tokio::runtime::{Builder, Runtime};

pub const PLUGIN_ID: &str = "org.aardvark.smb";
pub const CAPABILITIES: u64 = capability::LOCATION_BROWSE
    | capability::LOCATION_DOWNLOAD
    | capability::LOCATION_UPLOAD
    | capability::LOCATION_RENAME
    | capability::LOCATION_DELETE;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Protection {
    Signing,
    Encryption,
}

struct Connection {
    address: String,
    share: String,
    username: String,
    password: String,
    domain: String,
    protection: Protection,
}

impl fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Connection")
            .field("address", &self.address)
            .field("share", &self.share)
            .field("username", &"<redacted>")
            .field("password", &"<redacted>")
            .field("domain", &self.domain)
            .field("protection", &self.protection)
            .finish()
    }
}

impl Connection {
    fn from_typed(connection: LocationConnection) -> Result<Self, PluginError> {
        if connection.mode == DataMode::Active {
            return Err(PluginError::new(
                Status::UNSUPPORTED,
                "SMB location.v0 does not support FTP active data mode",
            ));
        }
        let (server, share) = parse_service(&connection.host)?;
        if !connection.additional_trust_root.is_empty() {
            return Err(PluginError::new(
                Status::UNSUPPORTED,
                "SMB location.v0 does not support custom trust roots",
            ));
        }
        let (domain, username) = connection
            .username
            .as_str()
            .split_once(['/', '\\'])
            .map_or(("", connection.username.as_str()), |(domain, user)| {
                (domain, user)
            });
        Ok(Self {
            address: format!("{server}:{}", connection.port),
            share,
            username: username.to_owned(),
            password: connection.password.as_str().to_owned(),
            domain: domain.to_owned(),
            protection: match connection.security {
                Security::Plain => Protection::Signing,
                Security::ExplicitTls => Protection::Encryption,
            },
        })
    }

    async fn connect_once(&self) -> Result<(SmbClient, smb2::client::Tree), PluginError> {
        let mut client = SmbClient::connect(ClientConfig {
            addr: self.address.clone(),
            timeout: Duration::from_secs(10),
            username: self.username.clone(),
            password: self.password.clone(),
            domain: self.domain.clone(),
            // smb2 0.13.1 does not implement transparent reconnect. Aardvark
            // retries only this pre-operation handshake; it never replays an
            // operation whose outcome may be ambiguous.
            auto_reconnect: false,
            compression: true,
            dfs_enabled: true,
            dfs_target_overrides: HashMap::new(),
        })
        .await
        .map_err(|error| smb_error("connect", error))?;
        let tree = client
            .connect_share(&self.share)
            .await
            .map_err(|error| smb_error("connect share", error))?;
        let diagnostics = client.diagnostics();
        let signed = diagnostics.primary.signing.active;
        let encrypted = encryption_active(diagnostics.primary.encryption.active, tree.encrypt_data);
        match self.protection {
            Protection::Signing if !signed && !encrypted => {
                return Err(PluginError::new(
                    Status::UNSUPPORTED,
                    "SMB server/session did not negotiate required signing",
                ));
            }
            Protection::Encryption if !encrypted => {
                return Err(PluginError::new(
                    Status::UNSUPPORTED,
                    "SMB server/share did not negotiate required encryption",
                ));
            }
            _ => {}
        }
        Ok((client, tree))
    }

    async fn connect(&self) -> Result<(SmbClient, smb2::client::Tree), PluginError> {
        match self.connect_once().await {
            Ok(session) => Ok(session),
            Err(_) => self.connect_once().await,
        }
    }
}

#[derive(Default)]
struct SmbPlugin;

impl TypedLocationPlugin for SmbPlugin {
    fn run(
        &self,
        request: LocationRequest,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<LocationResult, PluginError> {
        cancellation.check()?;
        runtime()?.block_on(async {
            match request {
                LocationRequest::Connect { connection } => {
                    let connection = Connection::from_typed(connection)?;
                    let (client, tree) = connection.connect().await?;
                    let diagnostics = client.diagnostics();
                    let encrypted =
                        encryption_active(diagnostics.primary.encryption.active, tree.encrypt_data);
                    let negotiated = diagnostics
                        .primary
                        .negotiated
                        .as_ref()
                        .map(|summary| summary.dialect.to_string())
                        .unwrap_or_else(|| "SMB2/3".into());
                    Ok(LocationResult::Connected {
                        display_name: format!(
                            "{negotiated} (signed={}, encrypted={})",
                            diagnostics.primary.signing.active, encrypted
                        ),
                    })
                }
                LocationRequest::Browse { connection, path } => {
                    validate_remote_path(&path)?;
                    let (mut client, mut tree) =
                        Connection::from_typed(connection)?.connect().await?;
                    cancellation.check()?;
                    let entries = client
                        .list_directory(&mut tree, &path)
                        .await
                        .map_err(|error| smb_error("browse", error))?
                        .into_iter()
                        .map(|entry| {
                            format!(
                                "{}\t{}\t{}",
                                if entry.is_directory {
                                    "directory"
                                } else {
                                    "file"
                                },
                                entry.size,
                                entry.name
                            )
                        })
                        .collect();
                    Ok(LocationResult::Browse { entries })
                }
                LocationRequest::BrowseEntries { connection, path } => {
                    validate_remote_path(&path)?;
                    let (mut client, mut tree) =
                        Connection::from_typed(connection)?.connect().await?;
                    cancellation.check()?;
                    let entries = client
                        .list_directory(&mut tree, &path)
                        .await
                        .map_err(|error| smb_error("browse", error))?
                        .into_iter()
                        .filter(|entry| !matches!(entry.name.as_str(), "." | ".."))
                        .map(|entry| LocationEntry {
                            name: entry.name,
                            kind: if entry.is_directory {
                                LocationEntryKind::Directory
                            } else {
                                LocationEntryKind::File
                            },
                            size: entry.size,
                        })
                        .collect();
                    Ok(LocationResult::BrowseEntries { entries })
                }
                LocationRequest::Download {
                    connection,
                    remote,
                    local,
                } => {
                    validate_remote_path(&remote)?;
                    download(
                        Connection::from_typed(connection)?,
                        &remote,
                        &local,
                        &cancellation,
                        &reporter,
                    )
                    .await?;
                    Ok(LocationResult::Completed)
                }
                LocationRequest::Upload {
                    connection,
                    local,
                    remote,
                } => {
                    validate_remote_path(&remote)?;
                    upload(
                        Connection::from_typed(connection)?,
                        &local,
                        &remote,
                        &cancellation,
                        &reporter,
                    )
                    .await?;
                    Ok(LocationResult::Completed)
                }
                LocationRequest::Rename {
                    connection,
                    from,
                    to,
                } => {
                    validate_remote_path(&from)?;
                    validate_remote_path(&to)?;
                    let (mut client, mut tree) =
                        Connection::from_typed(connection)?.connect().await?;
                    cancellation.check()?;
                    client
                        .rename(&mut tree, &from, &to)
                        .await
                        .map_err(|error| smb_error("rename", error))?;
                    Ok(LocationResult::Completed)
                }
                LocationRequest::Delete {
                    connection,
                    path,
                    kind,
                } => {
                    validate_remote_path(&path)?;
                    let (mut client, mut tree) =
                        Connection::from_typed(connection)?.connect().await?;
                    cancellation.check()?;
                    match kind {
                        DeleteKind::File => client.delete_file(&mut tree, &path).await,
                        DeleteKind::Directory => client.delete_directory(&mut tree, &path).await,
                    }
                    .map_err(|error| smb_error("delete", error))?;
                    Ok(LocationResult::Completed)
                }
            }
        })
    }
}

async fn download(
    connection: Connection,
    remote: &str,
    destination: &Path,
    cancellation: &CancellationToken,
    reporter: &Reporter,
) -> Result<(), PluginError> {
    let temporary = local_temporary(destination);
    let result = async {
        let (mut client, tree) = connection.connect().await?;
        let mut transfer = client
            .download(&tree, remote)
            .await
            .map_err(|error| smb_error("start download", error))?;
        let total = transfer.size();
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| io_error("create download temporary", error))?;
        while let Some(chunk) = transfer.next_chunk().await {
            cancellation.check()?;
            let chunk = chunk.map_err(|error| smb_error("download", error))?;
            output
                .write_all(&chunk)
                .map_err(|error| io_error("write download", error))?;
            reporter.progress(
                transfer.progress().bytes_transferred,
                Some(total),
                ProgressUnit::BYTES,
            );
        }
        output
            .sync_all()
            .map_err(|error| io_error("flush download", error))
    }
    .await;
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    fs::hard_link(&temporary, destination).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        io_error("publish SMB download", error)
    })?;
    fs::remove_file(&temporary).map_err(|error| io_error("finish SMB download", error))
}

async fn upload(
    connection: Connection,
    source: &Path,
    remote: &str,
    cancellation: &CancellationToken,
    reporter: &Reporter,
) -> Result<(), PluginError> {
    let mut input = File::open(source).map_err(|error| io_error("open upload source", error))?;
    let total = input
        .metadata()
        .map_err(|error| io_error("inspect upload source", error))?
        .len();
    let temporary = remote_temporary(remote);
    let (client, mut tree) = connection.connect().await?;
    let mut writer = Some(
        client
            .create_file_writer(&tree, &temporary)
            .await
            .map_err(|error| smb_error("start upload", error))?,
    );
    let mut buffer = [0_u8; 64 * 1024];
    let mut completed = 0_u64;
    let transfer = loop {
        if let Err(error) = cancellation.check() {
            break Err(error);
        }
        let read = match input.read(&mut buffer) {
            Ok(read) => read,
            Err(error) => break Err(io_error("read upload source", error)),
        };
        if read == 0 {
            break writer
                .take()
                .expect("SMB writer is present until finalization")
                .finish()
                .await
                .map(|_| ())
                .map_err(|error| smb_error("finish upload", error));
        }
        if let Err(error) = writer
            .as_mut()
            .expect("SMB writer is present during transfer")
            .write_chunk(&buffer[..read])
            .await
        {
            break Err(smb_error("upload", error));
        }
        completed += read as u64;
        reporter.progress(completed, Some(total), ProgressUnit::BYTES);
    };
    if let Err(error) = transfer {
        // CLOSE the open handle before deleting its path. Some SMB servers
        // reject deletion while the writer still owns the handle.
        if let Some(writer) = writer.take() {
            let _ = writer.abort().await;
        }
        let mut cleanup_client = client;
        let _ = cleanup_client.delete_file(&mut tree, &temporary).await;
        return Err(error);
    }
    let mut client = client;
    if let Err(error) = client.rename(&mut tree, &temporary, remote).await {
        let _ = client.delete_file(&mut tree, &temporary).await;
        return Err(smb_error("publish upload", error));
    }
    Ok(())
}

fn runtime() -> Result<&'static Runtime, PluginError> {
    static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| {
            PluginError::new(Status::IO, format!("create SMB runtime failed: {error}"))
        })
}

fn parse_service(host: &str) -> Result<(String, String), PluginError> {
    let value = host.trim().trim_start_matches(['/', '\\']);
    let Some((server, share)) = value.split_once(['/', '\\']) else {
        return Err(PluginError::invalid(
            "SMB host must include a share (server/share)",
        ));
    };
    if server.is_empty() || share.is_empty() || share.contains(['/', '\\', '\r', '\n']) {
        return Err(PluginError::invalid("invalid SMB server/share"));
    }
    Ok((server.to_owned(), share.to_owned()))
}

fn validate_remote_path(path: &str) -> Result<(), PluginError> {
    if path.contains(['\r', '\n', '\0']) {
        Err(PluginError::invalid("SMB path contains control characters"))
    } else {
        Ok(())
    }
}

fn local_temporary(destination: &Path) -> PathBuf {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let name = destination
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("download"));
    parent.join(format!(
        ".{}.aardvark-{}.partial",
        name.to_string_lossy(),
        unique_id()
    ))
}

fn remote_temporary(destination: &str) -> String {
    let (parent, name) = destination
        .rsplit_once('/')
        .map_or(("", destination), |pair| pair);
    let temporary = format!(".{name}.aardvark-{}.partial", unique_id());
    if parent.is_empty() {
        temporary
    } else {
        format!("{parent}/{temporary}")
    }
}

fn unique_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    ((std::process::id() as u64) << 32) | NEXT.fetch_add(1, Ordering::Relaxed)
}

fn encryption_active(session: bool, share: bool) -> bool {
    session || share
}

fn smb_error(operation: &str, error: SmbError) -> PluginError {
    let status = match error.kind() {
        ErrorKind::Unsupported | ErrorKind::SigningRequired => Status::UNSUPPORTED,
        ErrorKind::Cancelled => Status::CANCELLED,
        ErrorKind::InvalidData => Status::INVALID_ARGUMENT,
        _ => Status::IO,
    };
    let message = match error.kind() {
        ErrorKind::AuthRequired => "SMB authentication rejected".to_owned(),
        ErrorKind::SigningRequired => "SMB server requires unsupported signing policy".to_owned(),
        ErrorKind::Unsupported => format!("SMB {operation} is unsupported by the server"),
        _ => format!("SMB {operation} failed: {error}"),
    };
    PluginError::new(status, message)
}

fn io_error(operation: &str, error: io::Error) -> PluginError {
    PluginError::with_source(Status::IO, format!("{operation} failed"), error)
}

/// Versioned ordinary-plugin entry point.
///
/// # Safety
///
/// `host` must point to a readable [`HostApi`] prefix for this call. The
/// returned table has process lifetime.
#[unsafe(no_mangle)]
#[allow(unsafe_code)]
pub unsafe extern "C" fn aardvark_plugin_entry_v0(host: *const HostApi) -> *const PluginApi {
    static API: OnceLock<usize> = OnceLock::new();
    if host.is_null() {
        return std::ptr::null();
    }
    let header = unsafe { &*host }.header;
    if !header.supports(std::mem::size_of::<HostApi>() as u32) {
        return std::ptr::null();
    }
    std::panic::catch_unwind(|| {
        *API.get_or_init(|| {
            AbiAdapter::export_typed_location(PLUGIN_ID, CAPABILITIES, SmbPlugin) as usize
        }) as *const PluginApi
    })
    .unwrap_or(std::ptr::null())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aardvark_plugin_sdk::typed::{Credential, DataMode};

    fn typed(host: &str, security: Security) -> LocationConnection {
        LocationConnection {
            host: host.into(),
            port: 445,
            security,
            mode: DataMode::Passive,
            username: Credential::from("DOMAIN/private-user"),
            password: Credential::from("private-password"),
            additional_trust_root: Vec::new(),
        }
    }

    #[test]
    fn parses_unc_and_redacts_credentials() {
        assert!(Connection::from_typed(typed("server", Security::Plain)).is_err());
        let connection = Connection::from_typed(typed(r"\\server\share", Security::Plain)).unwrap();
        assert_eq!(connection.address, "server:445");
        assert_eq!(connection.share, "share");
        assert_eq!(connection.domain, "DOMAIN");
        let debug = format!("{connection:?}");
        assert!(!debug.contains("private-user"));
        assert!(!debug.contains("private-password"));
    }

    #[test]
    fn maps_abi_security_to_required_smb_protection() {
        assert_eq!(
            Connection::from_typed(typed("s/x", Security::Plain))
                .unwrap()
                .protection,
            Protection::Signing
        );
        assert_eq!(
            Connection::from_typed(typed("s/x", Security::ExplicitTls))
                .unwrap()
                .protection,
            Protection::Encryption
        );
    }

    #[test]
    fn reports_encryption_when_required_by_the_session_or_share() {
        assert!(!encryption_active(false, false));
        assert!(encryption_active(true, false));
        assert!(encryption_active(false, true));
    }

    #[test]
    fn rejects_control_characters_but_accepts_normal_smb_paths() {
        assert!(validate_remote_path("directory/file name.txt").is_ok());
        assert!(validate_remote_path("bad\nname").is_err());
    }

    #[test]
    fn classifies_authentication_without_echoing_server_detail() {
        let error = SmbError::Auth {
            message: "private-password".into(),
        };
        let plugin_error = smb_error("connect", error);
        assert_eq!(plugin_error.status(), Status::IO);
        assert_eq!(plugin_error.to_string(), "SMB authentication rejected");
        assert!(!plugin_error.to_string().contains("private-password"));
    }

    #[test]
    fn partial_names_are_unique_and_stay_beside_the_destination() {
        let first = remote_temporary("directory/file.bin");
        let second = remote_temporary("directory/file.bin");
        assert!(first.starts_with("directory/.file.bin.aardvark-"));
        assert_ne!(first, second);

        let local = local_temporary(Path::new("directory/file.bin"));
        assert_eq!(local.parent(), Some(Path::new("directory")));
        assert!(
            local
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains(".partial")
        );
    }

    #[test]
    #[allow(unsafe_code)]
    fn exports_location_contract() {
        use aardvark_plugin_api::ApiHeader;
        let host = HostApi {
            header: ApiHeader::for_type::<HostApi>(),
            _reserved: 0,
        };
        let api = unsafe { aardvark_plugin_entry_v0(&host) };
        assert!(!api.is_null());
        let api = unsafe { &*api };
        assert_eq!(api.capabilities, CAPABILITIES);
        let id = unsafe { std::slice::from_raw_parts(api.plugin_id.ptr, api.plugin_id.len) };
        assert_eq!(id, PLUGIN_ID.as_bytes());
    }
}
