use std::{
    fmt, fs,
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

const SESSION_PREFIX: &str = "session-";
const CALL_PREFIX: &str = "call-";

/// A native boundary or asynchronous operation that was active when a previous
/// host process died.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CrashReport {
    pub plugin_id: String,
    pub boundary: NativeBoundary,
    marker: PathBuf,
}

/// Closed vocabulary persisted at the native-plugin trust boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeBoundary {
    LibraryLoad,
    EntryPoint,
    OperationActive,
    CancelOperation,
    Shutdown,
}

impl NativeBoundary {
    fn persisted(self) -> &'static str {
        match self {
            Self::LibraryLoad => "library-load",
            Self::EntryPoint => "entry-point",
            Self::OperationActive => "operation-active",
            Self::CancelOperation => "cancel-operation",
            Self::Shutdown => "shutdown",
        }
    }

    fn from_persisted(value: &str) -> Option<Self> {
        match value {
            "library-load" => Some(Self::LibraryLoad),
            "entry-point" => Some(Self::EntryPoint),
            "operation-active" => Some(Self::OperationActive),
            "cancel-operation" => Some(Self::CancelOperation),
            "shutdown" => Some(Self::Shutdown),
            _ => None,
        }
    }
}

impl fmt::Display for NativeBoundary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.persisted())
    }
}

/// Process-lifetime native-call attribution.
///
/// Each host session holds an operating-system file lock. A subsequent host
/// consumes only unlocked sessions, so two concurrently running hosts cannot
/// diagnose one another as crashed. Call markers are durably published before
/// crossing an unsafe plugin boundary and removed after a normal return.
#[derive(Clone)]
pub struct CrashAttribution {
    inner: Arc<Inner>,
}

struct Inner {
    root: PathBuf,
    session: PathBuf,
    lock: Option<File>,
    next_call: AtomicU64,
}

pub struct NativeCallGuard {
    marker: Option<PathBuf>,
}

impl CrashAttribution {
    pub fn start(root: &Path) -> Result<(Self, Vec<CrashReport>), AttributionError> {
        ensure_private_root(root)?;
        let scan_lock_path = root.join("scan.lock");
        let scan_lock = open_private_file(&scan_lock_path)?;
        scan_lock.lock().map_err(|source| AttributionError::Io {
            operation: "lock crash-attribution registry",
            source,
        })?;

        // Discovery is deliberately non-destructive. The caller acknowledges a
        // report only after it has successfully emitted the diagnostic, so a
        // crash between discovery and emission causes a retry, not data loss.
        let reports = discover_stale_sessions(root)?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let session = root.join(format!("{SESSION_PREFIX}{}-{nonce}", std::process::id()));
        create_private_session(&session)?;
        let lock = open_private_file(&session.join("session.lock"))?;
        lock.lock().map_err(|source| AttributionError::Io {
            operation: "lock crash-attribution session",
            source,
        })?;
        drop(scan_lock);

        Ok((
            Self {
                inner: Arc::new(Inner {
                    root: root.to_owned(),
                    session,
                    lock: Some(lock),
                    next_call: AtomicU64::new(0),
                }),
            },
            reports,
        ))
    }

    pub fn enter(
        &self,
        plugin_id: &str,
        boundary: NativeBoundary,
    ) -> Result<NativeCallGuard, AttributionError> {
        let call = self.inner.next_call.fetch_add(1, Ordering::Relaxed);
        let marker = self.inner.session.join(format!("{CALL_PREFIX}{call}"));
        let temporary = self.inner.session.join(format!(".{CALL_PREFIX}{call}.tmp"));
        let mut file = open_new_private_file(&temporary)?;
        writeln!(file, "plugin={plugin_id}").map_err(|source| AttributionError::Io {
            operation: "write native-call attribution",
            source,
        })?;
        writeln!(file, "boundary={}", boundary.persisted()).map_err(|source| {
            AttributionError::Io {
                operation: "write native-call attribution",
                source,
            }
        })?;
        file.sync_all().map_err(|source| AttributionError::Io {
            operation: "flush native-call attribution",
            source,
        })?;
        fs::rename(&temporary, &marker).map_err(|source| AttributionError::Io {
            operation: "publish native-call attribution",
            source,
        })?;
        sync_directory(&self.inner.session)?;
        Ok(NativeCallGuard {
            marker: Some(marker),
        })
    }

    /// Acknowledges a recovered report after its diagnostic was emitted.
    ///
    /// Until this succeeds, subsequent starts rediscover the report. This may
    /// produce a duplicate after a crash at the acknowledgement edge, but it
    /// cannot silently lose the diagnostic.
    pub fn acknowledge(&self, report: &CrashReport) -> Result<(), AttributionError> {
        if !report.marker.starts_with(&self.inner.root) {
            return Err(AttributionError::InvalidReport);
        }
        let scan_lock = open_private_file(&self.inner.root.join("scan.lock"))?;
        scan_lock.lock().map_err(|source| AttributionError::Io {
            operation: "lock crash-attribution registry",
            source,
        })?;

        match fs::remove_file(&report.marker) {
            Ok(()) => {}
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(source) => {
                return Err(AttributionError::Io {
                    operation: "acknowledge native-call attribution",
                    source,
                });
            }
        }
        let Some(session) = report.marker.parent() else {
            return Err(AttributionError::InvalidReport);
        };
        sync_directory(session)?;
        if !session_has_call_markers(session)? {
            let session_lock = open_private_file(&session.join("session.lock"))?;
            if session_lock.try_lock().is_ok() {
                let _ = session_lock.unlock();
                drop(session_lock);
                fs::remove_dir_all(session).map_err(|source| AttributionError::Io {
                    operation: "remove acknowledged crash-attribution session",
                    source,
                })?;
                sync_directory(&self.inner.root)?;
            }
        }
        Ok(())
    }
}

impl NativeCallGuard {
    /// Records that foreign code returned before performing host-side cleanup.
    pub fn returned(mut self) -> Result<(), AttributionError> {
        let marker = self.marker.take().expect("native call marker is present");
        let file_name = marker
            .file_name()
            .expect("native call marker has a file name")
            .to_string_lossy();
        let returned = marker.with_file_name(format!(".returned-{file_name}"));
        fs::rename(&marker, &returned).map_err(|source| AttributionError::Io {
            operation: "complete native-call attribution",
            source,
        })?;
        if let Some(directory) = marker.parent() {
            sync_directory(directory)?;
        }
        fs::remove_file(returned).map_err(|source| AttributionError::Io {
            operation: "remove completed native-call attribution",
            source,
        })?;
        if let Some(directory) = marker.parent() {
            sync_directory(directory)?;
        }
        Ok(())
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(lock) = self.lock.take() {
            let _ = lock.unlock();
            drop(lock);
        }
        let _ = fs::remove_dir_all(&self.session);
    }
}

impl Drop for NativeCallGuard {
    fn drop(&mut self) {
        // An armed marker deliberately survives unwinding. Only `returned`
        // proves that the foreign boundary was crossed back into the host.
    }
}

fn discover_stale_sessions(root: &Path) -> Result<Vec<CrashReport>, AttributionError> {
    let mut reports = Vec::new();
    for entry in fs::read_dir(root).map_err(|source| AttributionError::Io {
        operation: "read crash-attribution registry",
        source,
    })? {
        let entry = entry.map_err(|source| AttributionError::Io {
            operation: "read crash-attribution entry",
            source,
        })?;
        let session = entry.path();
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(SESSION_PREFIX)
            || !session.is_dir()
        {
            continue;
        }
        let lock = match open_private_file(&session.join("session.lock")) {
            Ok(lock) => lock,
            Err(_) => continue,
        };
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => continue,
            Err(fs::TryLockError::Error(source)) => {
                return Err(AttributionError::Io {
                    operation: "inspect crash-attribution session",
                    source,
                });
            }
        }
        for marker in fs::read_dir(&session).map_err(|source| AttributionError::Io {
            operation: "read stale native-call markers",
            source,
        })? {
            let marker = marker.map_err(|source| AttributionError::Io {
                operation: "read stale native-call marker",
                source,
            })?;
            if !marker
                .file_name()
                .to_string_lossy()
                .starts_with(CALL_PREFIX)
            {
                continue;
            }
            let marker = marker.path();
            if let Ok(text) = fs::read_to_string(&marker)
                && let Some(report) = parse_report(&text, marker)
            {
                reports.push(report);
            }
        }
        drop(lock);
    }
    Ok(reports)
}

fn session_has_call_markers(session: &Path) -> Result<bool, AttributionError> {
    for entry in fs::read_dir(session).map_err(|source| AttributionError::Io {
        operation: "read acknowledged crash-attribution session",
        source,
    })? {
        let entry = entry.map_err(|source| AttributionError::Io {
            operation: "read acknowledged crash-attribution entry",
            source,
        })?;
        if entry.file_name().to_string_lossy().starts_with(CALL_PREFIX) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn parse_report(text: &str, marker: PathBuf) -> Option<CrashReport> {
    let mut plugin_id = None;
    let mut boundary = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("plugin=") {
            plugin_id = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("boundary=") {
            boundary = NativeBoundary::from_persisted(value);
        }
    }
    Some(CrashReport {
        plugin_id: plugin_id?,
        boundary: boundary?,
        marker,
    })
}

fn ensure_private_root(path: &Path) -> Result<(), AttributionError> {
    if path.exists() {
        let metadata = fs::symlink_metadata(path).map_err(|source| AttributionError::Io {
            operation: "inspect crash-attribution directory",
            source,
        })?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(AttributionError::UnsafeRoot(path.to_owned()));
        }
    }
    create_private_root(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|source| {
            AttributionError::Io {
                operation: "secure crash-attribution directory",
                source,
            }
        })?;
    }
    Ok(())
}

#[cfg(unix)]
fn create_private_root(path: &Path) -> Result<(), AttributionError> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|source| AttributionError::Io {
            operation: "create crash-attribution directory",
            source,
        })
}

#[cfg(not(unix))]
fn create_private_root(path: &Path) -> Result<(), AttributionError> {
    fs::create_dir_all(path).map_err(|source| AttributionError::Io {
        operation: "create crash-attribution directory",
        source,
    })
}

#[cfg(unix)]
fn create_private_session(path: &Path) -> Result<(), AttributionError> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .map_err(|source| AttributionError::Io {
            operation: "create crash-attribution session",
            source,
        })
}

#[cfg(not(unix))]
fn create_private_session(path: &Path) -> Result<(), AttributionError> {
    fs::create_dir(path).map_err(|source| AttributionError::Io {
        operation: "create crash-attribution session",
        source,
    })
}

#[cfg(unix)]
fn private_options() -> OpenOptions {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).mode(0o600);
    options
}

#[cfg(not(unix))]
fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    options
}

fn open_private_file(path: &Path) -> Result<File, AttributionError> {
    private_options()
        .open(path)
        .map_err(|source| AttributionError::Io {
            operation: "open crash-attribution file",
            source,
        })
}

fn open_new_private_file(path: &Path) -> Result<File, AttributionError> {
    private_options()
        .create_new(true)
        .open(path)
        .map_err(|source| AttributionError::Io {
            operation: "create native-call attribution",
            source,
        })
}

fn sync_directory(path: &Path) -> Result<(), AttributionError> {
    #[cfg(unix)]
    {
        File::open(path)
            .and_then(|directory| directory.sync_all())
            .map_err(|source| AttributionError::Io {
                operation: "flush crash-attribution directory",
                source,
            })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[derive(Debug)]
pub enum AttributionError {
    UnsafeRoot(PathBuf),
    InvalidReport,
    Io {
        operation: &'static str,
        source: io::Error,
    },
}

impl fmt::Display for AttributionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsafeRoot(path) => write!(
                formatter,
                "crash-attribution root is not a private directory: {}",
                path.display()
            ),
            Self::InvalidReport => {
                formatter.write_str("crash report does not belong to this registry")
            }
            Self::Io { operation, source } => write!(formatter, "{operation}: {source}"),
        }
    }
}

impl std::error::Error for AttributionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UnsafeRoot(_) => None,
            Self::InvalidReport => None,
            Self::Io { source, .. } => Some(source),
        }
    }
}
