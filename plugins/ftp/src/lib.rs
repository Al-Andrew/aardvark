//! Ordinary native ABI plugin for FTP and explicit FTPS locations.
//!
//! Plain FTP sends credentials and content without encryption. Explicit FTPS
//! upgrades the control channel with `AUTH TLS` and validates the certificate
//! and server name by default.

use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use aardvark_plugin_api::{HostApi, PluginApi, ProgressUnit, Status, capability};
use aardvark_plugin_sdk::{
    AbiAdapter, CancellationToken, Plugin, PluginError, Reporter, Request,
    typed::{
        self, DataMode as TypedDataMode, DeleteKind, LocationConnection, LocationRequest,
        LocationResult, OperationResult, Security,
    },
};
use suppaftp::{FtpError, Mode, RustlsConnector, RustlsFtpStream, Status as FtpStatus, rustls};

pub const PLUGIN_ID: &str = "org.aardvark.ftp";
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(1);
const DEFAULT_MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
pub const CAPABILITIES: u64 = capability::LOCATION_BROWSE
    | capability::LOCATION_DOWNLOAD
    | capability::LOCATION_UPLOAD
    | capability::LOCATION_RENAME
    | capability::LOCATION_DELETE;

struct Credentials {
    username: typed::Credential,
    password: typed::Credential,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Credentials")
            .field("username", &"<redacted>")
            .field("password", &"<redacted>")
            .finish()
    }
}

#[derive(Debug)]
struct Connection {
    host: String,
    port: u16,
    secure: bool,
    mode: DataMode,
    additional_root: Vec<u8>,
    credentials: Credentials,
    policy: Policy,
}

#[derive(Clone, Copy, Debug)]
enum DataMode {
    Passive,
    Active,
}

#[derive(Clone, Copy, Debug)]
struct Policy {
    connect_timeout: Duration,
    io_timeout: Duration,
    max_list_bytes: usize,
}

impl Policy {
    fn from_environment() -> Result<Self, PluginError> {
        Ok(Self {
            connect_timeout: duration_setting(
                "AARDVARK_FTP_CONNECT_TIMEOUT_MS",
                DEFAULT_CONNECT_TIMEOUT,
            )?,
            io_timeout: duration_setting("AARDVARK_FTP_IO_TIMEOUT_MS", DEFAULT_IO_TIMEOUT)?,
            max_list_bytes: usize_setting("AARDVARK_FTP_MAX_LIST_BYTES", DEFAULT_MAX_LIST_BYTES)?,
        })
    }
}

impl Connection {
    fn from_typed(connection: LocationConnection) -> Result<Self, PluginError> {
        Ok(Self {
            host: connection.host,
            port: connection.port,
            secure: connection.security == Security::ExplicitTls,
            mode: match connection.mode {
                TypedDataMode::Passive => DataMode::Passive,
                TypedDataMode::Active => DataMode::Active,
            },
            additional_root: connection.additional_trust_root,
            credentials: Credentials {
                username: connection.username,
                password: connection.password,
            },
            policy: Policy::from_environment()?,
        })
    }

    fn connect(&self, cancellation: &CancellationToken) -> Result<RustlsFtpStream, PluginError> {
        cancellation.check()?;
        let addresses: Vec<_> = (&*self.host, self.port)
            .to_socket_addrs()
            .map_err(|error| io_error("resolve FTP server", error))?
            .collect();
        if addresses.is_empty() {
            return Err(PluginError::new(Status::IO, "FTP server has no address"));
        }
        let mut last_error = None;
        let mut connected = None;
        // A failed TCP establishment is safe to retry. Authentication, TLS,
        // and mutating commands are deliberately never retried.
        for _ in 0..2 {
            for address in &addresses {
                cancellation.check()?;
                match connect_stream(*address, self.policy) {
                    Ok(ftp) => {
                        connected = Some(ftp);
                        break;
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            if connected.is_some() {
                break;
            }
        }
        let ftp = connected.ok_or_else(|| {
            last_error.map_or_else(
                || PluginError::new(Status::IO, "FTP connection failed"),
                |error| ftp_error("connect", error),
            )
        })?;
        let mut ftp = if self.secure {
            let mut roots =
                rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            if !self.additional_root.is_empty() {
                roots
                    .add(rustls::pki_types::CertificateDer::from(
                        self.additional_root.clone(),
                    ))
                    .map_err(|_| {
                        PluginError::invalid("invalid additional FTPS root certificate")
                    })?;
            }
            let tls = rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth();
            ftp.into_secure(RustlsConnector::from(Arc::new(tls)), &self.host)
                .map_err(|error| operation_error("establish TLS", error, cancellation))?
        } else {
            ftp
        };
        ftp.login(
            self.credentials.username.as_str(),
            self.credentials.password.as_str(),
        )
        .map_err(|_| PluginError::new(Status::IO, "FTP authentication rejected"))?;
        if matches!(self.mode, DataMode::Active) {
            ftp = ftp.active_mode(self.policy.connect_timeout);
        } else {
            // EPSV derives the data host from the authenticated control peer,
            // preventing a server from redirecting the client via PASV.
            ftp.set_mode(Mode::ExtendedPassive);
        }
        Ok(ftp)
    }

    fn control_peer(&self, ftp: &RustlsFtpStream) -> Result<IpAddr, PluginError> {
        ftp.get_ref()
            .peer_addr()
            .map(|address| address.ip())
            .map_err(|error| io_error("inspect FTP control peer", error))
    }
}

fn connect_stream(address: SocketAddr, policy: Policy) -> Result<RustlsFtpStream, FtpError> {
    let stream = TcpStream::connect_timeout(&address, policy.connect_timeout)
        .map_err(FtpError::ConnectionError)?;
    stream
        .set_read_timeout(Some(policy.io_timeout))
        .map_err(FtpError::ConnectionError)?;
    stream
        .set_write_timeout(Some(policy.io_timeout))
        .map_err(FtpError::ConnectionError)?;
    let peer_ip = stream.peer_addr().map_err(FtpError::ConnectionError)?.ip();
    RustlsFtpStream::connect_with_stream(stream).map(|ftp| {
        ftp.passive_stream_builder(move |mut address| {
            address.set_ip(peer_ip);
            let stream = TcpStream::connect_timeout(&address, policy.connect_timeout)
                .map_err(FtpError::ConnectionError)?;
            stream
                .set_read_timeout(Some(policy.io_timeout))
                .map_err(FtpError::ConnectionError)?;
            stream
                .set_write_timeout(Some(policy.io_timeout))
                .map_err(FtpError::ConnectionError)?;
            Ok(stream)
        })
    })
}

#[derive(Default)]
struct FtpPlugin;

impl Plugin for FtpPlugin {
    fn run(
        &self,
        request: Request,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<Vec<u8>, PluginError> {
        cancellation.check()?;
        let request = typed::Request::from_raw(request)?;
        let result = match request {
            typed::Request::Location(LocationRequest::Connect { connection }) => {
                let connection = Connection::from_typed(connection)?;
                let secure = connection.secure;
                let mut ftp = connection.connect(&cancellation)?;
                let _ = ftp.quit();
                OperationResult::Location(LocationResult::Connected {
                    display_name: if secure {
                        "FTPS (TLS encrypted)"
                    } else {
                        "FTP (UNENCRYPTED)"
                    }
                    .into(),
                })
            }
            typed::Request::Location(LocationRequest::Browse { connection, path }) => {
                let connection = Connection::from_typed(connection)?;
                let entries = browse(&connection, &path, &cancellation)?;
                OperationResult::Location(LocationResult::Browse { entries })
            }
            typed::Request::Location(LocationRequest::Download {
                connection,
                remote,
                local,
            }) => {
                let connection = Connection::from_typed(connection)?;
                download(&connection, &remote, &local, &cancellation, &reporter)?;
                OperationResult::Location(LocationResult::Completed)
            }
            typed::Request::Location(LocationRequest::Upload {
                connection,
                local,
                remote,
            }) => {
                let connection = Connection::from_typed(connection)?;
                upload(&connection, &local, &remote, &cancellation, &reporter)?;
                OperationResult::Location(LocationResult::Completed)
            }
            typed::Request::Location(LocationRequest::Rename {
                connection,
                from,
                to,
            }) => {
                let connection = Connection::from_typed(connection)?;
                let mut ftp = connection.connect(&cancellation)?;
                cancellation.check()?;
                ftp.rename(&from, &to)
                    .map_err(|error| operation_error("rename", error, &cancellation))?;
                let _ = ftp.quit();
                OperationResult::Location(LocationResult::Completed)
            }
            typed::Request::Location(LocationRequest::Delete {
                connection,
                path,
                kind,
            }) => {
                let connection = Connection::from_typed(connection)?;
                let mut ftp = connection.connect(&cancellation)?;
                cancellation.check()?;
                match kind {
                    DeleteKind::File => ftp.rm(&path),
                    DeleteKind::Directory => ftp.rmdir(&path),
                }
                .map_err(|error| operation_error("delete", error, &cancellation))?;
                let _ = ftp.quit();
                OperationResult::Location(LocationResult::Completed)
            }
            typed::Request::Archive(_) => {
                return Err(PluginError::new(
                    Status::UNSUPPORTED,
                    "unsupported FTP operation",
                ));
            }
        };
        result.to_raw()
    }
}

#[cfg(unix)]
pub fn encode_native_path(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(windows)]
pub fn encode_native_path(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn browse(
    connection: &Connection,
    path: &str,
    cancellation: &CancellationToken,
) -> Result<Vec<String>, PluginError> {
    let mut ftp = connection.connect(cancellation)?;
    let peer = connection.control_peer(&ftp)?;
    let command = if path.is_empty() {
        "LIST".to_owned()
    } else {
        format!("LIST {path}")
    };
    let mut stream = ftp
        .custom_data_command(command, &[FtpStatus::AboutToSend, FtpStatus::AlreadyOpen])
        .map_err(|error| operation_error("start browse", error, cancellation))?
        .1;
    validate_data_peer(&stream, peer)?;
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        cancellation.check()?;
        let read = stream.read(&mut buffer).map_err(|error| {
            if cancellation.is_cancelled() {
                PluginError::new(Status::CANCELLED, "operation was cancelled")
            } else {
                io_error("read FTP listing", error)
            }
        })?;
        if read == 0 {
            break;
        }
        if bytes.len().saturating_add(read) > connection.policy.max_list_bytes {
            return Err(PluginError::new(
                Status::IO,
                "FTP listing exceeds configured byte limit",
            ));
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    ftp.close_data_connection(stream)
        .map_err(|error| operation_error("finish browse", error, cancellation))?;
    let _ = ftp.quit();
    Ok(String::from_utf8_lossy(&bytes)
        .lines()
        .map(|line| line.trim_end_matches('\r').to_owned())
        .filter(|line| !line.is_empty())
        .collect())
}

fn download(
    connection: &Connection,
    remote: &str,
    local: &Path,
    cancellation: &CancellationToken,
    reporter: &Reporter,
) -> Result<(), PluginError> {
    let (temporary_path, mut output) = create_local_temporary(local)?;
    let result = download_inner(connection, remote, &mut output, cancellation, reporter);
    drop(output);
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }
    // The temporary is in the destination directory. Linking it into place is
    // an atomic no-replace publication on Unix and Windows; unlike rename it
    // cannot overwrite a destination created concurrently.
    fs::hard_link(&temporary_path, local).map_err(|error| {
        let _ = fs::remove_file(&temporary_path);
        io_error("publish download", error)
    })?;
    fs::remove_file(&temporary_path).map_err(|error| io_error("finish download publish", error))
}

fn download_inner(
    connection: &Connection,
    remote: &str,
    output: &mut File,
    cancellation: &CancellationToken,
    reporter: &Reporter,
) -> Result<(), PluginError> {
    let mut ftp = connection.connect(cancellation)?;
    let peer = connection.control_peer(&ftp)?;
    let total = ftp
        .size(remote)
        .ok()
        .and_then(|size| u64::try_from(size).ok());
    let mut stream = ftp
        .retr_as_stream(remote)
        .map_err(|error| operation_error("start download", error, cancellation))?;
    validate_data_peer(&stream, peer)?;
    let copied = match copy_stream(&mut stream, output, total, cancellation, reporter) {
        Ok(copied) if total.is_some_and(|expected| expected != copied) => {
            let _ = ftp.abort(stream);
            return Err(PluginError::new(
                Status::IO,
                "FTP download ended before the advertised size",
            ));
        }
        Ok(copied) => copied,
        Err(error) => {
            let _ = ftp.abort(stream);
            return Err(error);
        }
    };
    ftp.finalize_retr_stream(stream)
        .map_err(|error| operation_error("finish download", error, cancellation))?;
    output
        .sync_all()
        .map_err(|error| io_error("flush download", error))?;
    let _ = ftp.quit();
    debug_assert!(total.is_none_or(|expected| expected == copied));
    Ok(())
}

fn upload(
    connection: &Connection,
    local: &Path,
    remote: &str,
    cancellation: &CancellationToken,
    reporter: &Reporter,
) -> Result<(), PluginError> {
    let mut input = File::open(local).map_err(|error| io_error("open upload source", error))?;
    let total = input.metadata().ok().map(|metadata| metadata.len());
    let temporary = remote_temporary(remote);
    let mut ftp = connection.connect(cancellation)?;
    let peer = connection.control_peer(&ftp)?;
    let mut stream = ftp
        .put_with_stream(&temporary)
        .map_err(|error| operation_error("start upload", error, cancellation))?;
    validate_data_peer(&stream, peer)?;
    let copied = copy_stream(&mut input, &mut stream, total, cancellation, reporter);
    if let Err(error) = copied {
        let _ = ftp.abort(stream);
        cleanup_remote_partial(connection, &temporary);
        return Err(error);
    }
    if let Err(error) = ftp.finalize_put_stream(stream) {
        drop(ftp);
        cleanup_remote_partial(connection, &temporary);
        return Err(operation_error("finish upload", error, cancellation));
    }
    if let Err(error) = ftp.rename(temporary.as_str(), remote) {
        drop(ftp);
        cleanup_remote_partial(connection, &temporary);
        return Err(operation_error("publish upload", error, cancellation));
    }
    let _ = ftp.quit();
    Ok(())
}

fn cleanup_remote_partial(connection: &Connection, temporary: &str) {
    // An aborted data command can leave the control channel out of sync on
    // some servers. Cleanup therefore reconnects and authenticates afresh.
    let cancellation = CancellationToken::default();
    if let Ok(mut cleanup) = connection.connect(&cancellation) {
        let _ = cleanup.rm(temporary);
        let _ = cleanup.quit();
    }
}

fn validate_data_peer<T>(
    stream: &suppaftp::DataStream<T>,
    expected: IpAddr,
) -> Result<(), PluginError>
where
    T: suppaftp::TlsStream,
{
    let actual = stream
        .get_ref()
        .peer_addr()
        .map_err(|error| io_error("inspect FTP data peer", error))?
        .ip();
    if actual != expected {
        Err(PluginError::new(
            Status::IO,
            "FTP data connection came from an unexpected peer",
        ))
    } else {
        Ok(())
    }
}

fn copy_stream(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    total: Option<u64>,
    cancellation: &CancellationToken,
    reporter: &Reporter,
) -> Result<u64, PluginError> {
    let mut completed = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        cancellation.check()?;
        let read = reader
            .read(&mut buffer)
            .map_err(|error| io_error("stream transfer", error))?;
        if read == 0 {
            break;
        }
        writer
            .write_all(&buffer[..read])
            .map_err(|error| io_error("stream transfer", error))?;
        completed = completed.saturating_add(read as u64);
        reporter.progress(completed, total, ProgressUnit::BYTES);
    }
    Ok(completed)
}

fn create_local_temporary(destination: &Path) -> Result<(PathBuf, File), PluginError> {
    use std::ffi::OsString;

    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let name = destination
        .file_name()
        .ok_or_else(|| PluginError::invalid("download destination needs a file name"))?;
    for _ in 0..16 {
        let mut temporary_name = OsString::from(".");
        temporary_name.push(name);
        temporary_name.push(format!(".aardvark-{}.partial", unique_id()));
        let path = parent.join(temporary_name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_error("create download temporary", error)),
        }
    }
    Err(PluginError::new(
        Status::IO,
        "could not allocate download temporary file",
    ))
}

fn remote_temporary(destination: &str) -> String {
    let (parent, name) = destination
        .rsplit_once('/')
        .map_or(("", destination), |(parent, name)| (parent, name));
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

fn ftp_error(operation: &str, error: FtpError) -> PluginError {
    PluginError::with_source(Status::IO, format!("FTP {operation} failed"), error)
}

fn operation_error(
    operation: &str,
    error: FtpError,
    cancellation: &CancellationToken,
) -> PluginError {
    if cancellation.is_cancelled() {
        PluginError::new(Status::CANCELLED, "operation was cancelled")
    } else {
        ftp_error(operation, error)
    }
}

fn io_error(operation: &str, error: io::Error) -> PluginError {
    PluginError::with_source(Status::IO, format!("{operation} failed"), error)
}

fn duration_setting(name: &str, default: Duration) -> Result<Duration, PluginError> {
    let Some(value) = std::env::var_os(name) else {
        return Ok(default);
    };
    let value = value
        .to_str()
        .ok_or_else(|| PluginError::invalid(format!("{name} is not Unicode")))?
        .parse::<u64>()
        .map_err(|_| PluginError::invalid(format!("{name} must be milliseconds")))?;
    if !(50..=300_000).contains(&value) {
        return Err(PluginError::invalid(format!(
            "{name} must be between 50 and 300000"
        )));
    }
    Ok(Duration::from_millis(value))
}

fn usize_setting(name: &str, default: usize) -> Result<usize, PluginError> {
    let Some(value) = std::env::var_os(name) else {
        return Ok(default);
    };
    let value = value
        .to_str()
        .ok_or_else(|| PluginError::invalid(format!("{name} is not Unicode")))?
        .parse::<usize>()
        .map_err(|_| PluginError::invalid(format!("{name} must be a byte count")))?;
    if !(1..=256 * 1024 * 1024).contains(&value) {
        return Err(PluginError::invalid(format!(
            "{name} must be between 1 and 268435456"
        )));
    }
    Ok(value)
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
        *API.get_or_init(|| AbiAdapter::export(PLUGIN_ID, CAPABILITIES, FtpPlugin) as usize)
            as *const PluginApi
    })
    .unwrap_or(std::ptr::null())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_debug_output_is_redacted() {
        let credentials = Credentials {
            username: "private-user".into(),
            password: "do-not-log-me".into(),
        };
        let debug = format!("{credentials:?}");
        assert_eq!(
            debug,
            "Credentials { username: \"<redacted>\", password: \"<redacted>\" }"
        );
        assert!(!debug.contains("private-user"));
        assert!(!debug.contains("do-not-log-me"));
    }
}
