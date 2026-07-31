use std::{
    collections::HashMap,
    error::Error,
    ffi::{OsStr, OsString},
    fmt,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use aardvark_core::location::{
    AdapterFailureKind, Capabilities, Entry, EntryId, EntryKind, EntryMetadata, EntryReader,
    ExistingEntryPolicy, ExternalEntry, IdentityFactory, LocationAdapter, LocationId,
    LocationRuntime, LocationSession, PendingWrite, ProviderId, RuntimeError, RuntimeSession,
    SessionFuture,
};
use aardvark_plugin_api::capability;
use aardvark_plugin_host::{CrashAttribution, HostError, LoadedPlugin, discover};
use aardvark_plugin_sdk::{
    PluginError, client,
    typed::{
        ArchiveEntry as NativeEntry, ArchiveEntryKind, ArchiveRequest, ArchiveResult,
        LocationConnection, OperationResult, Request,
    },
};

mod ftp;

pub use ftp::NativeFtpLocation;

#[derive(Clone, Debug)]
pub struct NativeSmbLocation {
    identity: LocationId,
}

impl NativeSmbLocation {
    pub fn identity(&self) -> &LocationId {
        &self.identity
    }
}

const ARCHIVE_INTERFACE: &str = "archive.v0";
const FTP_PLUGIN_ID: &str = "org.aardvark.ftp";
const SMB_PLUGIN_ID: &str = "org.aardvark.smb";
const PLUGIN_DIRECTORY_ENV: &str = "AARDVARK_PLUGIN_DIR";

pub fn production_location_runtime() -> Result<LocationRuntime, NativeLocationError> {
    production_location_runtime_with_attribution(None)
}

pub fn production_location_runtime_with_attribution(
    attribution: Option<&CrashAttribution>,
) -> Result<LocationRuntime, NativeLocationError> {
    if let Some(root) = std::env::var_os(PLUGIN_DIRECTORY_ENV) {
        return load_native_location_runtime_inner(Path::new(&root), None, attribution)
            .map(|(runtime, _)| runtime);
    }
    let bundled = std::env::current_exe()
        .map_err(|source| {
            NativeLocationError::Host(HostError::Io {
                operation: "resolve executable path",
                source,
            })
        })?
        .parent()
        .map(|parent| parent.join("plugins"));
    match bundled {
        Some(root) if root.is_dir() => {
            load_native_location_runtime_inner(&root, None, attribution).map(|(runtime, _)| runtime)
        }
        _ => Ok(LocationRuntime::new()),
    }
}

pub fn load_native_location_runtime(root: &Path) -> Result<LocationRuntime, NativeLocationError> {
    load_native_location_runtime_inner(root, None, None).map(|(runtime, _)| runtime)
}

/// Loads and negotiates every native plugin in a packaged plugin directory.
///
/// Release packaging uses this stricter check instead of the normal runtime
/// discovery path, which loads only providers needed by the current session.
/// Successfully returning proves that every manifest, dynamic library, entry
/// point, ABI range, plugin ID, and capability declaration agrees with the
/// packaged host.
pub fn verify_native_plugin_package(root: &Path) -> Result<Vec<String>, NativeLocationError> {
    verify_native_plugin_package_with_attribution(root, None)
}

pub fn verify_native_plugin_package_with_attribution(
    root: &Path,
    attribution: Option<&CrashAttribution>,
) -> Result<Vec<String>, NativeLocationError> {
    let discovered = discover(root).map_err(NativeLocationError::Host)?;
    if discovered.is_empty() {
        return Err(NativeLocationError::EmptyPackage(root.to_owned()));
    }
    let mut loaded = Vec::with_capacity(discovered.len());
    for plugin in discovered {
        let id = plugin.manifest.id.clone();
        load_plugin(&plugin, attribution).map_err(|source| NativeLocationError::PackagePlugin {
            plugin: id.clone(),
            source,
        })?;
        loaded.push(id);
    }
    Ok(loaded)
}

/// Loads the production native adapters and connects one FTP location.
///
/// The returned identity is opaque and can be handed directly to panels,
/// scripts, and [`aardvark_core::operation::FileOperation`].
pub fn load_native_ftp_location_runtime(
    root: &Path,
    connection: LocationConnection,
) -> Result<(LocationRuntime, NativeFtpLocation), NativeLocationError> {
    let (runtime, ftp) =
        load_native_location_runtime_inner(root, Some((FTP_PLUGIN_ID, connection)), None)?;
    Ok((
        runtime,
        ftp.ok_or(NativeLocationError::MissingPlugin(FTP_PLUGIN_ID))?,
    ))
}

/// Loads the production native adapters and connects one SMB location.
///
/// The returned identity is opaque and can be handed directly to panels,
/// scripts, and [`aardvark_core::operation::FileOperation`].
pub fn load_native_smb_location_runtime(
    root: &Path,
    connection: LocationConnection,
) -> Result<(LocationRuntime, NativeSmbLocation), NativeLocationError> {
    let (runtime, remote) =
        load_native_location_runtime_inner(root, Some((SMB_PLUGIN_ID, connection)), None)?;
    let smb = remote.map(|location| NativeSmbLocation {
        identity: location.identity().clone(),
    });
    Ok((
        runtime,
        smb.ok_or(NativeLocationError::MissingPlugin(SMB_PLUGIN_ID))?,
    ))
}

fn load_native_location_runtime_inner(
    root: &Path,
    remote_connection: Option<(&'static str, LocationConnection)>,
    attribution: Option<&CrashAttribution>,
) -> Result<(LocationRuntime, Option<NativeFtpLocation>), NativeLocationError> {
    let mut runtime = LocationRuntime::new();
    let mut ftp_location = None;
    for discovered in discover(root).map_err(NativeLocationError::Host)? {
        let is_archive = discovered
            .manifest
            .interfaces
            .iter()
            .any(|interface| interface == ARCHIVE_INTERFACE);
        let is_remote =
            remote_connection.as_ref().is_some_and(|(id, _)| {
                discovered.manifest.id == *id
                    && discovered.manifest.interfaces.iter().any(|interface| {
                        matches!(interface.as_str(), "location.v0" | "location.v1")
                    })
            });
        if !is_archive && !is_remote {
            continue;
        }
        let plugin_id = discovered.manifest.id.clone();
        let plugin = load_plugin(&discovered, attribution).map_err(|source| {
            NativeLocationError::PackagePlugin {
                plugin: plugin_id,
                source,
            }
        })?;
        if is_remote {
            let connection = remote_connection
                .as_ref()
                .expect("remote discovery is qualified by a connection")
                .1
                .clone();
            let interface = if discovered
                .manifest
                .interfaces
                .iter()
                .any(|interface| interface == "location.v1")
            {
                ftp::LocationInterface::V1
            } else {
                ftp::LocationInterface::V0
            };
            let (adapter, location) = ftp::NativeFtpAdapter::new(plugin, connection, interface)?;
            runtime
                .register(adapter)
                .map_err(NativeLocationError::Runtime)?;
            ftp_location = Some(location);
            continue;
        }
        if is_archive && plugin.capabilities() & capability::ARCHIVE_BROWSE == 0 {
            return Err(NativeLocationError::MissingCapability {
                plugin: plugin.id().to_owned(),
                capability: "archive.browse",
            });
        }
        runtime
            .register(NativeArchiveAdapter::new(plugin)?)
            .map_err(NativeLocationError::Runtime)?;
    }
    Ok((runtime, ftp_location))
}

fn load_plugin(
    plugin: &aardvark_plugin_host::DiscoveredPlugin,
    attribution: Option<&CrashAttribution>,
) -> Result<LoadedPlugin, HostError> {
    match attribution {
        Some(attribution) => LoadedPlugin::load_attributed(plugin, attribution),
        None => LoadedPlugin::load(plugin),
    }
}

#[derive(Debug)]
pub enum NativeLocationError {
    Host(HostError),
    Runtime(RuntimeError),
    Identity(aardvark_core::location::IdentityError),
    MissingCapability {
        plugin: String,
        capability: &'static str,
    },
    MissingPlugin(&'static str),
    EmptyPackage(PathBuf),
    PackagePlugin {
        plugin: String,
        source: HostError,
    },
}

impl fmt::Display for NativeLocationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(source) => write!(formatter, "native plugin host: {source}"),
            Self::Runtime(source) => write!(formatter, "location runtime: {source}"),
            Self::Identity(source) => write!(formatter, "native plugin identity: {source}"),
            Self::MissingCapability { plugin, capability } => {
                write!(formatter, "native plugin {plugin:?} lacks {capability}")
            }
            Self::MissingPlugin(plugin) => {
                write!(formatter, "native plugin {plugin:?} was not discovered")
            }
            Self::EmptyPackage(root) => write!(
                formatter,
                "packaged plugin directory {} contains no plugin manifests",
                root.display()
            ),
            Self::PackagePlugin { plugin, source } => {
                write!(formatter, "packaged native plugin {plugin:?}: {source}")
            }
        }
    }
}

impl Error for NativeLocationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Host(source) => Some(source),
            Self::Runtime(source) => Some(source),
            Self::Identity(source) => Some(source),
            Self::PackagePlugin { source, .. } => Some(source),
            Self::MissingCapability { .. } | Self::MissingPlugin(_) | Self::EmptyPackage(_) => None,
        }
    }
}

#[derive(Clone)]
struct NativeArchiveAdapter {
    inner: Arc<ArchiveInner>,
}

struct ArchiveInner {
    plugin: LoadedPlugin,
    identities: IdentityFactory,
    next_identity: AtomicU64,
    locations: Mutex<HashMap<LocationId, ArchiveLocation>>,
    location_ids: Mutex<HashMap<ArchiveLocation, LocationId>>,
    entries: Mutex<HashMap<EntryId, ArchiveNode>>,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct ArchiveLocation {
    archive: PathBuf,
    prefix: PathBuf,
}

#[derive(Clone)]
struct ArchiveNode {
    path: PathBuf,
    kind: EntryKind,
    len: u64,
}

impl NativeArchiveAdapter {
    fn new(plugin: LoadedPlugin) -> Result<Self, NativeLocationError> {
        let identities =
            IdentityFactory::new(plugin.id()).map_err(NativeLocationError::Identity)?;
        Ok(Self {
            inner: Arc::new(ArchiveInner {
                plugin,
                identities,
                next_identity: AtomicU64::new(1),
                locations: Mutex::new(HashMap::new()),
                location_ids: Mutex::new(HashMap::new()),
                entries: Mutex::new(HashMap::new()),
            }),
        })
    }

    fn session(&self, location: ArchiveLocation) -> ArchiveSession {
        let identity = {
            let mut location_ids = self
                .inner
                .location_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            location_ids
                .entry(location.clone())
                .or_insert_with(|| {
                    let serial = self.inner.next_identity.fetch_add(1, Ordering::Relaxed);
                    self.inner
                        .identities
                        .location_from_bytes(serial.to_le_bytes())
                })
                .clone()
        };
        self.inner
            .locations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(identity.clone())
            .or_insert_with(|| location.clone());
        ArchiveSession {
            adapter: self.clone(),
            identity,
            location,
        }
    }

    fn browse(&self, archive: &Path) -> Result<Vec<NativeEntry>, ArchiveAdapterError> {
        let request = Request::Archive(ArchiveRequest::Browse {
            archive: archive.to_owned(),
        });
        let encoded = client::encode_request(&request).map_err(ArchiveAdapterError::Translation)?;
        let completion = self
            .inner
            .plugin
            .start(encoded.kind, encoded.payload_version, &encoded.payload)
            .map_err(ArchiveAdapterError::Host)?
            .wait();
        if !completion.status.is_ok() {
            return Err(ArchiveAdapterError::Plugin {
                status: completion.status.0,
                message: completion.error,
            });
        }
        match client::decode_result(&request, completion.payload)
            .map_err(ArchiveAdapterError::Translation)?
        {
            OperationResult::Archive(ArchiveResult::Browse { entries }) => Ok(entries),
            _ => Err(ArchiveAdapterError::UnexpectedResult),
        }
    }

    fn runtime_error(operation: &'static str, source: ArchiveAdapterError) -> RuntimeError {
        match source.classification() {
            Some(classification) => {
                RuntimeError::classified_adapter("archive", operation, classification, source)
            }
            None => RuntimeError::adapter("archive", operation, source),
        }
    }
}

impl LocationAdapter for NativeArchiveAdapter {
    fn provider(&self) -> &ProviderId {
        self.inner.identities.provider()
    }

    fn resolve(&self, location: &LocationId) -> Result<RuntimeSession, RuntimeError> {
        let state = self
            .inner
            .locations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(location)
            .cloned()
            .ok_or_else(|| Self::runtime_error("resolve location", ArchiveAdapterError::Unknown))?;
        Ok(RuntimeSession::from_runtime(ArchiveSession {
            adapter: self.clone(),
            identity: location.clone(),
            location: state,
        }))
    }

    fn open_entry(
        &self,
        location: &LocationId,
        entry: &EntryId,
    ) -> Result<RuntimeSession, RuntimeError> {
        let node = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(entry)
            .cloned()
            .ok_or_else(|| Self::runtime_error("open entry", ArchiveAdapterError::Unknown))?;
        if node.kind != EntryKind::Directory {
            return Err(RuntimeError::UnsupportedEntry);
        }
        let parent = self
            .inner
            .locations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(location)
            .cloned()
            .ok_or_else(|| Self::runtime_error("open entry", ArchiveAdapterError::Unknown))?;
        Ok(RuntimeSession::from_runtime(self.session(
            ArchiveLocation {
                archive: parent.archive,
                prefix: node.path,
            },
        )))
    }

    fn supports_external_entry(&self, entry: &ExternalEntry) -> bool {
        entry.local_path().is_some_and(supported_archive_path)
    }

    fn open_external_entry(&self, entry: ExternalEntry) -> Result<RuntimeSession, RuntimeError> {
        let archive = entry
            .local_path()
            .ok_or(RuntimeError::UnsupportedEntry)?
            .to_owned();
        Ok(RuntimeSession::from_runtime(self.session(
            ArchiveLocation {
                archive,
                prefix: PathBuf::new(),
            },
        )))
    }
}

fn supported_archive_path(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    name.ends_with(".zip")
        || name.ends_with(".tar")
        || name.ends_with(".tar.gz")
        || name.ends_with(".tgz")
        || name.ends_with(".7z")
}

struct ArchiveSession {
    adapter: NativeArchiveAdapter,
    identity: LocationId,
    location: ArchiveLocation,
}

impl LocationSession for ArchiveSession {
    type Error = RuntimeError;

    fn identity(&self) -> &LocationId {
        &self.identity
    }

    fn display_name(&self) -> &OsStr {
        self.location
            .prefix
            .file_name()
            .or_else(|| self.location.archive.file_name())
            .unwrap_or_else(|| self.location.archive.as_os_str())
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::READ_ONLY
    }

    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error> {
        Box::pin(async move {
            let adapter = self.adapter.clone();
            let archive = self.location.archive.clone();
            let native_entries = tokio::task::spawn_blocking(move || adapter.browse(&archive))
                .await
                .map_err(|source| ArchiveAdapterError::Worker(source.to_string()))
                .and_then(|result| result)
                .map_err(|source| NativeArchiveAdapter::runtime_error("list location", source))?;
            let mut visible: HashMap<OsString, ArchiveNode> = HashMap::new();
            for native in native_entries {
                let Ok(relative) = native.path.strip_prefix(&self.location.prefix) else {
                    continue;
                };
                let relative = relative.to_owned();
                let mut components = relative.components();
                let Some(Component::Normal(name)) = components.next() else {
                    continue;
                };
                let has_more = components.next().is_some();
                let kind = if has_more {
                    EntryKind::Directory
                } else {
                    match native.kind {
                        ArchiveEntryKind::File => EntryKind::File,
                        ArchiveEntryKind::Directory => EntryKind::Directory,
                    }
                };
                let path = self.location.prefix.join(name);
                visible
                    .entry(name.to_owned())
                    .and_modify(|node| {
                        if kind == EntryKind::Directory {
                            node.kind = EntryKind::Directory;
                            node.len = 0;
                        }
                    })
                    .or_insert(ArchiveNode {
                        path,
                        kind,
                        len: if has_more { 0 } else { native.size },
                    });
            }
            let mut entries = Vec::with_capacity(visible.len());
            let mut registry = self
                .adapter
                .inner
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (name, node) in visible {
                let entry = self
                    .adapter
                    .inner
                    .identities
                    .entry_from_native(&self.identity, node.path.as_os_str(), name, node.kind)
                    .map_err(|_| {
                        NativeArchiveAdapter::runtime_error(
                            "list location",
                            ArchiveAdapterError::InvalidEntry,
                        )
                    })?;
                registry.insert(entry.id().clone(), node);
                entries.push(entry);
            }
            Ok(entries)
        })
    }

    fn inspect<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error> {
        Box::pin(async move {
            self.adapter
                .inner
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(entry)
                .map(|node| EntryMetadata::new(node.kind, node.len))
                .ok_or_else(|| {
                    NativeArchiveAdapter::runtime_error(
                        "inspect entry",
                        ArchiveAdapterError::Unknown,
                    )
                })
        })
    }

    fn open_read<'a>(&'a self, _entry: &'a EntryId) -> SessionFuture<'a, EntryReader, Self::Error> {
        rejected("open archive entry for reading")
    }

    fn begin_write<'a>(
        &'a self,
        _name: &'a OsStr,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        rejected("write inside archive")
    }

    fn create_directory<'a>(&'a self, _name: &'a OsStr) -> SessionFuture<'a, Entry, Self::Error> {
        rejected("create directory inside archive")
    }

    fn rename<'a>(
        &'a self,
        _entry: &'a EntryId,
        _new_name: &'a OsStr,
        _existing: ExistingEntryPolicy,
    ) -> SessionFuture<'a, Entry, Self::Error> {
        rejected("rename archive entry")
    }

    fn delete<'a>(&'a self, _entry: &'a EntryId) -> SessionFuture<'a, (), Self::Error> {
        rejected("delete archive entry")
    }
}

fn rejected<'a, T>(operation: &'static str) -> SessionFuture<'a, T, RuntimeError> {
    Box::pin(async move {
        Err(NativeArchiveAdapter::runtime_error(
            operation,
            ArchiveAdapterError::ReadOnly(operation),
        ))
    })
}

#[derive(Debug)]
enum ArchiveAdapterError {
    Host(HostError),
    Translation(PluginError),
    Plugin { status: i32, message: String },
    ReadOnly(&'static str),
    Unknown,
    InvalidEntry,
    UnexpectedResult,
    Worker(String),
}

impl fmt::Display for ArchiveAdapterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(source) => write!(formatter, "native plugin host: {source}"),
            Self::Translation(source) => write!(formatter, "native archive contract: {source}"),
            Self::Plugin { status, message } => {
                write!(
                    formatter,
                    "native archive failed with status {status}: {message}"
                )
            }
            Self::ReadOnly(operation) => {
                write!(
                    formatter,
                    "archive location is read-only and cannot {operation}"
                )
            }
            Self::Unknown => formatter.write_str("unknown archive location or entry identity"),
            Self::InvalidEntry => formatter.write_str("archive returned an invalid entry path"),
            Self::UnexpectedResult => formatter.write_str("archive returned an unexpected result"),
            Self::Worker(message) => write!(formatter, "archive worker failed: {message}"),
        }
    }
}

impl ArchiveAdapterError {
    fn classification(&self) -> Option<AdapterFailureKind> {
        let Self::Plugin { status, .. } = self else {
            return None;
        };
        let status = aardvark_plugin_api::Status(*status);
        if status == aardvark_plugin_api::Status::CORRUPT_DATA {
            Some(AdapterFailureKind::CorruptData)
        } else if status == aardvark_plugin_api::Status::RESOURCE_LIMIT {
            Some(AdapterFailureKind::ResourceLimit)
        } else if status == aardvark_plugin_api::Status::UNSUPPORTED {
            Some(AdapterFailureKind::UnsupportedFormat)
        } else if status == aardvark_plugin_api::Status::IO {
            Some(AdapterFailureKind::Io)
        } else {
            None
        }
    }
}

impl Error for ArchiveAdapterError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Host(source) => Some(source),
            Self::Translation(source) => Some(source),
            _ => None,
        }
    }
}
