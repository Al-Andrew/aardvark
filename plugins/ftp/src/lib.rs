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
    AbiAdapter, CancellationToken, PluginError, Reporter, TypedLocationPlugin,
    typed::{
        Credential, DataMode as TypedDataMode, DeleteKind, LocationConnection, LocationRequest,
        LocationResult, Security,
    },
};
use suppaftp::{
    FtpError, Mode, RustlsConnector, RustlsFtpStream, Status as FtpStatus, list::ListParser, rustls,
};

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
    username: Credential,
    password: Credential,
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

impl TypedLocationPlugin for FtpPlugin {
    fn run(
        &self,
        request: LocationRequest,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<LocationResult, PluginError> {
        cancellation.check()?;
        let result = match request {
            LocationRequest::Connect { connection } => {
                let connection = Connection::from_typed(connection)?;
                let secure = connection.secure;
                let mut ftp = connection.connect(&cancellation)?;
                let _ = ftp.quit();
                LocationResult::Connected {
                    display_name: if secure {
                        "FTPS (TLS encrypted)"
                    } else {
                        "FTP (UNENCRYPTED)"
                    }
                    .into(),
                }
            }
            LocationRequest::Browse { connection, path } => {
                let connection = Connection::from_typed(connection)?;
                let entries = browse_raw(&connection, &path, &cancellation)?;
                LocationResult::Browse { entries }
            }
            LocationRequest::BrowseEntries { connection, path } => {
                let connection = Connection::from_typed(connection)?;
                let entries = browse_entries(&connection, &path, &cancellation)?;
                LocationResult::BrowseEntries { entries }
            }
            LocationRequest::Download {
                connection,
                remote,
                local,
            } => {
                let connection = Connection::from_typed(connection)?;
                download(&connection, &remote, &local, &cancellation, &reporter)?;
                LocationResult::Completed
            }
            LocationRequest::Upload {
                connection,
                local,
                remote,
            } => {
                let connection = Connection::from_typed(connection)?;
                upload(&connection, &local, &remote, &cancellation, &reporter)?;
                LocationResult::Completed
            }
            LocationRequest::Rename {
                connection,
                from,
                to,
            } => {
                let connection = Connection::from_typed(connection)?;
                let mut ftp = connection.connect(&cancellation)?;
                cancellation.check()?;
                ftp.rename(&from, &to)
                    .map_err(|error| operation_error("rename", error, &cancellation))?;
                let _ = ftp.quit();
                LocationResult::Completed
            }
            LocationRequest::Delete {
                connection,
                path,
                kind,
            } => {
                let connection = Connection::from_typed(connection)?;
                let mut ftp = connection.connect(&cancellation)?;
                cancellation.check()?;
                match kind {
                    DeleteKind::File => ftp.rm(&path),
                    DeleteKind::Directory => ftp.rmdir(&path),
                }
                .map_err(|error| operation_error("delete", error, &cancellation))?;
                let _ = ftp.quit();
                LocationResult::Completed
            }
        };
        Ok(result)
    }
}

fn browse_raw(
    connection: &Connection,
    path: &str,
    cancellation: &CancellationToken,
) -> Result<Vec<String>, PluginError> {
    let mut ftp = connection.connect(cancellation)?;
    let command = if path.is_empty() {
        "LIST".to_owned()
    } else {
        format!("LIST {path}")
    };
    let lines = read_listing_lines(connection, &mut ftp, command, cancellation)?;
    let _ = ftp.quit();
    Ok(lines)
}

fn read_listing_lines(
    connection: &Connection,
    ftp: &mut RustlsFtpStream,
    command: String,
    cancellation: &CancellationToken,
) -> Result<Vec<String>, PluginError> {
    let peer = connection.control_peer(ftp)?;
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
    decode_listing_lines(bytes)
}

fn decode_listing_lines(bytes: Vec<u8>) -> Result<Vec<String>, PluginError> {
    Ok(String::from_utf8(bytes)
        .map_err(|error| {
            PluginError::with_source(
                Status::CORRUPT_DATA,
                "FTP directory listing is not valid UTF-8",
                error,
            )
        })?
        .lines()
        .map(|line| line.trim_end_matches('\r').to_owned())
        .filter(|line| !line.is_empty())
        .collect())
}

fn browse_entries(
    connection: &Connection,
    path: &str,
    cancellation: &CancellationToken,
) -> Result<Vec<aardvark_plugin_sdk::typed::LocationEntry>, PluginError> {
    let mut ftp = connection.connect(cancellation)?;
    cancellation.check()?;
    let supports_mlsd = ftp
        .feat()
        .map(|features| {
            features
                .keys()
                .any(|feature| matches!(feature.to_ascii_uppercase().as_str(), "MLST" | "MLSD"))
        })
        .unwrap_or(false);
    let command = if supports_mlsd {
        if path.is_empty() {
            "MLSD".to_owned()
        } else {
            format!("MLSD {path}")
        }
    } else if path.is_empty() {
        "LIST".to_owned()
    } else {
        format!("LIST {path}")
    };
    let lines = read_listing_lines(connection, &mut ftp, command, cancellation)?;
    let entries = parse_directory_entries(
        &lines,
        if supports_mlsd {
            ListingFormat::Mlsd
        } else {
            ListingFormat::List
        },
    )?;
    let _ = ftp.quit();
    Ok(entries)
}

#[derive(Clone, Copy)]
enum ListingFormat {
    Mlsd,
    List,
}

fn parse_directory_entries(
    lines: &[String],
    format: ListingFormat,
) -> Result<Vec<aardvark_plugin_sdk::typed::LocationEntry>, PluginError> {
    lines
        .iter()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let file = match format {
                ListingFormat::Mlsd => {
                    validate_mlsd_line(line)?;
                    ListParser::parse_mlsd(line).map_err(|error| {
                        PluginError::with_source(
                            Status::CORRUPT_DATA,
                            "FTP directory entry is malformed",
                            error,
                        )
                    })?
                }
                ListingFormat::List => ListParser::parse_posix(line)
                    .or_else(|_| ListParser::parse_dos(line))
                    .map_err(|error| {
                        PluginError::with_source(
                            Status::CORRUPT_DATA,
                            "FTP directory entry is malformed",
                            error,
                        )
                    })?,
            };
            Ok(file)
        })
        .filter_map(|result| match result {
            Ok(file) if matches!(file.name(), "." | "..") => None,
            other => Some(other),
        })
        .map(|result| {
            let file = result?;
            let kind = if file.is_file() {
                aardvark_plugin_sdk::typed::LocationEntryKind::File
            } else if file.is_directory() {
                aardvark_plugin_sdk::typed::LocationEntryKind::Directory
            } else if file.is_symlink() {
                aardvark_plugin_sdk::typed::LocationEntryKind::Symlink
            } else {
                aardvark_plugin_sdk::typed::LocationEntryKind::Other
            };
            Ok(aardvark_plugin_sdk::typed::LocationEntry {
                name: file.name().to_owned(),
                kind,
                size: u64::try_from(file.size()).map_err(|_| {
                    PluginError::new(Status::RESOURCE_LIMIT, "FTP entry size exceeds u64")
                })?,
            })
        })
        .collect()
}

fn validate_mlsd_line(line: &str) -> Result<(), PluginError> {
    let (facts, name) = line.split_once(' ').ok_or_else(malformed_listing)?;
    if facts.is_empty() || name.is_empty() || !facts.ends_with(';') {
        return Err(malformed_listing());
    }
    let mut has_type = false;
    for fact in facts.trim_end_matches(';').split(';') {
        let (key, value) = fact.split_once('=').ok_or_else(malformed_listing)?;
        if key.is_empty() || value.is_empty() {
            return Err(malformed_listing());
        }
        has_type |= key.eq_ignore_ascii_case("type");
    }
    if !has_type {
        return Err(malformed_listing());
    }
    Ok(())
}

fn malformed_listing() -> PluginError {
    PluginError::new(Status::CORRUPT_DATA, "FTP directory entry is malformed")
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
        return Err(cleanup_after_upload_failure(connection, &temporary, error));
    }
    if let Err(error) = ftp.finalize_put_stream(stream) {
        drop(ftp);
        return Err(cleanup_after_upload_failure(
            connection,
            &temporary,
            operation_error("finish upload", error, cancellation),
        ));
    }
    if let Err(error) = ftp.rename(temporary.as_str(), remote) {
        drop(ftp);
        return Err(cleanup_after_upload_failure(
            connection,
            &temporary,
            operation_error("publish upload", error, cancellation),
        ));
    }
    let _ = ftp.quit();
    Ok(())
}

fn cleanup_after_upload_failure(
    connection: &Connection,
    temporary: &str,
    failure: PluginError,
) -> PluginError {
    match cleanup_remote_partial(connection, temporary) {
        Ok(()) => failure,
        Err(cleanup) => PluginError::new(
            failure.status(),
            format!("{failure}; remote staging cleanup failed: {cleanup}"),
        ),
    }
}

fn cleanup_remote_partial(connection: &Connection, temporary: &str) -> Result<(), PluginError> {
    // An aborted data command can leave the control channel out of sync on
    // some servers. Cleanup therefore reconnects and authenticates afresh.
    let cancellation = CancellationToken::default();
    let mut cleanup = connection.connect(&cancellation)?;
    cleanup
        .rm(temporary)
        .map_err(|error| ftp_error("delete remote upload staging file", error))?;
    let _ = cleanup.quit();
    Ok(())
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
        *API.get_or_init(|| {
            AbiAdapter::export_typed_location(PLUGIN_ID, CAPABILITIES, FtpPlugin) as usize
        }) as *const PluginApi
    })
    .unwrap_or(std::ptr::null())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aardvark_plugin_sdk::typed::LocationEntryKind;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        thread,
    };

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

    #[test]
    fn typed_listing_parses_mlsd_names_with_spaces_and_metadata() {
        let entries = parse_directory_entries(
            &[
                "type=file;size=8192;modify=20181105163248; quarterly report.txt".into(),
                "type=dir;size=0;modify=20181105163248; nested folder".into(),
            ],
            ListingFormat::Mlsd,
        )
        .unwrap();

        assert_eq!(entries[0].name, "quarterly report.txt");
        assert_eq!(entries[0].kind, LocationEntryKind::File);
        assert_eq!(entries[0].size, 8192);
        assert_eq!(entries[1].name, "nested folder");
        assert_eq!(entries[1].kind, LocationEntryKind::Directory);
    }

    #[test]
    fn typed_listing_accepts_representative_posix_and_dos_variants() {
        let posix = parse_directory_entries(
            &["-rw-r--r-- 1 user group 1234 Nov 5 13:46 posix name.txt".into()],
            ListingFormat::List,
        )
        .unwrap();
        let dos = parse_directory_entries(
            &["11-05-18  01:46PM       <DIR>          DOS Folder".into()],
            ListingFormat::List,
        )
        .unwrap();

        assert_eq!(posix[0].name, "posix name.txt");
        assert_eq!(posix[0].size, 1234);
        assert_eq!(dos[0].name, "DOS Folder");
        assert_eq!(dos[0].kind, LocationEntryKind::Directory);
    }

    #[test]
    fn malformed_listing_is_not_silently_skipped() {
        let error =
            parse_directory_entries(&["definitely not a listing".into()], ListingFormat::List)
                .unwrap_err();

        assert_eq!(error.status(), Status::CORRUPT_DATA);
        assert_eq!(error.to_string(), "FTP directory entry is malformed");
    }

    #[test]
    fn listing_bytes_must_be_strict_utf8() {
        let error = decode_listing_lines(vec![b'f', b'i', 0xff, b'e']).unwrap_err();

        assert_eq!(error.status(), Status::CORRUPT_DATA);
        assert_eq!(
            error.to_string(),
            "FTP directory listing is not valid UTF-8"
        );
    }

    #[test]
    fn mlsd_requires_well_formed_facts_including_type() {
        for malformed in [
            "factless.txt",
            " factless.txt",
            "size=12; missing type.txt",
            "type=file missing terminator.txt",
            "type=; empty value.txt",
            "type=file;broken; malformed fact.txt",
        ] {
            let error =
                parse_directory_entries(&[malformed.into()], ListingFormat::Mlsd).unwrap_err();
            assert_eq!(error.status(), Status::CORRUPT_DATA, "{malformed}");
            assert_eq!(
                error.to_string(),
                "FTP directory entry is malformed",
                "{malformed}"
            );
        }
    }

    #[test]
    fn feature_negotiation_selects_mlsd_and_falls_back_to_list() {
        let (mlsd_entries, mlsd_commands) = browse_from_scripted_server(true);
        assert_eq!(mlsd_entries[0].name, "typed report.txt");
        assert!(mlsd_commands.iter().any(|command| command == "MLSD"));
        assert!(!mlsd_commands.iter().any(|command| command == "LIST"));

        let (list_entries, list_commands) = browse_from_scripted_server(false);
        assert_eq!(list_entries[0].name, "legacy report.txt");
        assert!(list_commands.iter().any(|command| command == "LIST"));
        assert!(!list_commands.iter().any(|command| command == "MLSD"));
    }

    fn browse_from_scripted_server(
        advertise_mlst: bool,
    ) -> (Vec<aardvark_plugin_sdk::typed::LocationEntry>, Vec<String>) {
        let control = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = control.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = control.accept().unwrap();
            stream.write_all(b"220 scripted FTP ready\r\n").unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut commands = Vec::new();
            let mut data_listener = None;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                let command = line.trim_end_matches(['\r', '\n']).to_owned();
                let verb = command
                    .split_once(' ')
                    .map_or(command.as_str(), |(verb, _)| verb);
                commands.push(command.clone());
                match verb {
                    "USER" => stream.write_all(b"331 password required\r\n").unwrap(),
                    "PASS" => stream.write_all(b"230 logged in\r\n").unwrap(),
                    "FEAT" if advertise_mlst => stream
                        .write_all(b"211-Features\r\n MLST type*;size*;\r\n211 End\r\n")
                        .unwrap(),
                    "FEAT" => stream.write_all(b"211 no features\r\n").unwrap(),
                    "EPSV" => {
                        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                        let port = listener.local_addr().unwrap().port();
                        stream
                            .write_all(
                                format!("229 Entering Extended Passive Mode (|||{port}|)\r\n")
                                    .as_bytes(),
                            )
                            .unwrap();
                        data_listener = Some(listener);
                    }
                    "MLSD" | "LIST" => {
                        stream.write_all(b"150 opening data\r\n").unwrap();
                        let (mut data, _) = data_listener.take().unwrap().accept().unwrap();
                        let listing = if verb == "MLSD" {
                            b"type=file;size=7; typed report.txt\r\n".as_slice()
                        } else {
                            b"-rw-r--r-- 1 user group 6 Jul 31 12:00 legacy report.txt\r\n"
                                .as_slice()
                        };
                        data.write_all(listing).unwrap();
                        drop(data);
                        stream.write_all(b"226 transfer complete\r\n").unwrap();
                    }
                    "QUIT" => {
                        stream.write_all(b"221 goodbye\r\n").unwrap();
                        break;
                    }
                    unexpected => panic!("unexpected FTP command: {unexpected}: {command}"),
                }
            }
            commands
        });
        let connection = Connection {
            host: address.ip().to_string(),
            port: address.port(),
            secure: false,
            mode: DataMode::Passive,
            additional_root: Vec::new(),
            credentials: Credentials {
                username: "user".into(),
                password: "password".into(),
            },
            policy: Policy {
                connect_timeout: Duration::from_secs(2),
                io_timeout: Duration::from_secs(2),
                max_list_bytes: 4096,
            },
        };

        let entries = browse_entries(&connection, "", &CancellationToken::default()).unwrap();
        (entries, server.join().unwrap())
    }
}
