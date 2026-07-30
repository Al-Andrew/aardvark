use std::{
    collections::HashMap,
    error::Error,
    ffi::{OsStr, OsString},
    fmt, io,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use aardvark_core::location::{
    AdapterFailureKind, Capabilities, Entry, EntryId, EntryKind, EntryMetadata, EntryReader,
    ExistingEntryPolicy, IdentityFactory, LocationAdapter, LocationId, LocationSession, Mutation,
    PendingWrite, ProviderId, PublishOutcome, RuntimeError, RuntimeSession, SessionFuture,
    TransferContext, TransferProgress,
};
use aardvark_plugin_api::{ProgressUnit, Status, capability};
use aardvark_plugin_host::{HostError, LoadedPlugin};
use aardvark_plugin_sdk::{
    PluginError, client,
    typed::{
        DeleteKind, LocationConnection, LocationRequest, LocationResult, OperationResult, Request,
    },
};
use tokio::{
    fs,
    io::{AsyncWrite, AsyncWriteExt},
};

use super::NativeLocationError;

const REQUIRED_CAPABILITIES: &[(u64, &str)] = &[
    (capability::LOCATION_BROWSE, "location.browse"),
    (capability::LOCATION_DOWNLOAD, "location.download"),
    (capability::LOCATION_UPLOAD, "location.upload"),
    (capability::LOCATION_RENAME, "location.rename"),
    (capability::LOCATION_DELETE, "location.delete"),
];

#[derive(Clone, Debug)]
pub struct NativeFtpLocation {
    identity: LocationId,
}

impl NativeFtpLocation {
    pub fn identity(&self) -> &LocationId {
        &self.identity
    }
}

#[derive(Clone)]
pub(super) struct NativeFtpAdapter {
    inner: Arc<FtpInner>,
}

struct FtpInner {
    plugin: LoadedPlugin,
    identities: IdentityFactory,
    connection: LocationConnection,
    root: LocationId,
    display_name: OsString,
    entries: Mutex<HashMap<EntryId, FtpEntry>>,
}

#[derive(Clone)]
struct FtpEntry {
    path: String,
    kind: EntryKind,
    len: u64,
}

impl NativeFtpAdapter {
    pub(super) fn new(
        plugin: LoadedPlugin,
        connection: LocationConnection,
    ) -> Result<(Self, NativeFtpLocation), NativeLocationError> {
        for (capability, name) in REQUIRED_CAPABILITIES {
            if plugin.capabilities() & capability == 0 {
                return Err(NativeLocationError::MissingCapability {
                    plugin: plugin.id().to_owned(),
                    capability: name,
                });
            }
        }
        let identities =
            IdentityFactory::new(plugin.id()).map_err(NativeLocationError::Identity)?;
        let root = identities.location_from_bytes(b"root");
        let display_name = connect(&plugin, connection.clone())?;
        let location = NativeFtpLocation {
            identity: root.clone(),
        };
        Ok((
            Self {
                inner: Arc::new(FtpInner {
                    plugin,
                    identities,
                    connection,
                    root,
                    display_name: display_name.into(),
                    entries: Mutex::new(HashMap::new()),
                }),
            },
            location,
        ))
    }

    fn session(
        &self,
        identity: LocationId,
        path: String,
        display_name: OsString,
    ) -> RuntimeSession {
        RuntimeSession::from_runtime(FtpSession {
            adapter: self.clone(),
            identity,
            path,
            display_name,
        })
    }

    async fn request(&self, request: Request) -> Result<OperationResult, RuntimeError> {
        self.request_with_context(request, None).await
    }

    async fn request_controlled(
        &self,
        request: Request,
        context: TransferContext,
    ) -> Result<OperationResult, RuntimeError> {
        self.request_with_context(request, Some(context)).await
    }

    async fn request_with_context(
        &self,
        request: Request,
        context: Option<TransferContext>,
    ) -> Result<OperationResult, RuntimeError> {
        let adapter = self.clone();
        tokio::task::spawn_blocking(move || adapter.request_blocking(request, context))
            .await
            .map_err(|error| {
                Self::runtime_error(
                    "wait for native FTP worker",
                    FtpError::Worker(error.to_string()),
                )
            })?
    }

    fn request_blocking(
        &self,
        request: Request,
        context: Option<TransferContext>,
    ) -> Result<OperationResult, RuntimeError> {
        invoke(&self.inner.plugin, request, context.as_ref())
    }

    fn entry(&self, entry: &EntryId) -> Result<FtpEntry, RuntimeError> {
        self.inner
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(entry)
            .cloned()
            .ok_or_else(|| Self::runtime_error("resolve entry", FtpError::UnknownEntry))
    }

    fn runtime_error(operation: &'static str, source: FtpError) -> RuntimeError {
        match source.classification() {
            Some(classification) => RuntimeError::classified_adapter(
                "org.aardvark.ftp",
                operation,
                classification,
                source,
            ),
            None => RuntimeError::adapter("org.aardvark.ftp", operation, source),
        }
    }
}

impl LocationAdapter for NativeFtpAdapter {
    fn provider(&self) -> &ProviderId {
        self.inner.identities.provider()
    }

    fn resolve(&self, location: &LocationId) -> Result<RuntimeSession, RuntimeError> {
        if location == &self.inner.root {
            return Ok(self.session(
                location.clone(),
                String::new(),
                self.inner.display_name.clone(),
            ));
        }
        let entry = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find_map(|(entry_id, entry)| {
                (entry_id.location() == location && entry.kind == EntryKind::Directory)
                    .then(|| entry.clone())
            });
        match entry {
            Some(entry) => Ok(self.session(
                location.clone(),
                entry.path.clone(),
                remote_name(&entry.path).into(),
            )),
            None => Err(Self::runtime_error(
                "resolve location",
                FtpError::UnknownEntry,
            )),
        }
    }

    fn open_entry(
        &self,
        location: &LocationId,
        entry: &EntryId,
    ) -> Result<RuntimeSession, RuntimeError> {
        let node = self.entry(entry)?;
        if node.kind != EntryKind::Directory || entry.location() != location {
            return Err(RuntimeError::UnsupportedEntry);
        }
        let identity = self
            .inner
            .identities
            .location_from_bytes(node.path.as_bytes().to_vec());
        Ok(self.session(identity, node.path.clone(), remote_name(&node.path).into()))
    }
}

struct FtpSession {
    adapter: NativeFtpAdapter,
    identity: LocationId,
    path: String,
    display_name: OsString,
}

impl FtpSession {
    fn child(&self, name: &OsStr) -> Result<String, RuntimeError> {
        let name = name.to_str().ok_or_else(|| {
            NativeFtpAdapter::runtime_error("form remote path", FtpError::NonUnicodeName)
        })?;
        if name.is_empty() || name.contains('/') || name.contains(['\0', '\r', '\n']) {
            return Err(NativeFtpAdapter::runtime_error(
                "form remote path",
                FtpError::InvalidName,
            ));
        }
        Ok(if self.path.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{name}", self.path)
        })
    }

    async fn listed(&self) -> Result<Vec<Entry>, RuntimeError> {
        let request = Request::Location(LocationRequest::Browse {
            connection: self.adapter.inner.connection.clone(),
            path: self.path.clone(),
        });
        let result = self.adapter.request(request).await?;
        let OperationResult::Location(LocationResult::Browse { entries }) = result else {
            return Err(NativeFtpAdapter::runtime_error(
                "list location",
                FtpError::UnexpectedResult,
            ));
        };
        let mut registry = self
            .adapter
            .inner
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut visible = Vec::new();
        for line in entries {
            let Some(parsed) = parse_listing(&line) else {
                continue;
            };
            let path = if self.path.is_empty() {
                parsed.name.clone()
            } else {
                format!("{}/{}", self.path, parsed.name)
            };
            let entry = self
                .adapter
                .inner
                .identities
                .entry_from_bytes(
                    &self.identity,
                    path.as_bytes().to_vec(),
                    parsed.name.into(),
                    parsed.kind,
                )
                .map_err(|_| {
                    NativeFtpAdapter::runtime_error("list location", FtpError::InvalidName)
                })?;
            registry.insert(
                entry.id().clone(),
                FtpEntry {
                    path,
                    kind: parsed.kind,
                    len: parsed.len,
                },
            );
            visible.push(entry);
        }
        Ok(visible)
    }
}

impl LocationSession for FtpSession {
    type Error = RuntimeError;

    fn identity(&self) -> &LocationId {
        &self.identity
    }

    fn display_name(&self) -> &OsStr {
        &self.display_name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::none()
            .with(Mutation::WriteFile)
            .with(Mutation::Rename)
            .with(Mutation::Delete)
    }

    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error> {
        Box::pin(self.listed())
    }

    fn inspect<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error> {
        Box::pin(async move {
            let node = self.adapter.entry(entry)?;
            let current = self
                .listed()
                .await?
                .into_iter()
                .find(|current| current.id() == entry)
                .ok_or_else(|| {
                    NativeFtpAdapter::runtime_error("inspect entry", FtpError::UnknownEntry)
                })?;
            let current = self.adapter.entry(current.id())?;
            debug_assert_eq!(current.path, node.path);
            Ok(EntryMetadata::new(current.kind, current.len))
        })
    }

    fn open_read<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryReader, Self::Error> {
        self.open_read_inner(entry, None)
    }

    fn open_read_controlled<'a>(
        &'a self,
        entry: &'a EntryId,
        context: TransferContext,
    ) -> SessionFuture<'a, EntryReader, Self::Error> {
        self.open_read_inner(entry, Some(context))
    }

    fn reports_read_progress(&self) -> bool {
        true
    }

    fn reports_write_progress(&self) -> bool {
        true
    }

    fn begin_write<'a>(
        &'a self,
        name: &'a OsStr,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        self.begin_write_inner(name, None)
    }

    fn begin_write_controlled<'a>(
        &'a self,
        name: &'a OsStr,
        context: TransferContext,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        self.begin_write_inner(name, Some(context))
    }

    fn create_directory<'a>(&'a self, _name: &'a OsStr) -> SessionFuture<'a, Entry, Self::Error> {
        rejected("create FTP directory")
    }

    fn rename<'a>(
        &'a self,
        entry: &'a EntryId,
        new_name: &'a OsStr,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'a, Entry, Self::Error> {
        Box::pin(async move {
            let node = self.adapter.entry(entry)?;
            let destination = self.child(new_name)?;
            let entries = self.listed().await?;
            if let Some(conflict) = entries.iter().find(|entry| entry.name() == new_name)
                && (existing == ExistingEntryPolicy::Fail || conflict.kind() != node.kind)
            {
                return Err(NativeFtpAdapter::runtime_error(
                    "rename entry",
                    FtpError::Conflict,
                ));
            }
            let request = Request::Location(LocationRequest::Rename {
                connection: self.adapter.inner.connection.clone(),
                from: node.path,
                to: destination.clone(),
            });
            self.adapter.request(request).await?;
            make_entry(
                &self.adapter,
                &self.identity,
                destination,
                new_name.to_owned(),
                node.kind,
                node.len,
            )
        })
    }

    fn delete<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, (), Self::Error> {
        Box::pin(async move {
            let node = self.adapter.entry(entry)?;
            let request = Request::Location(LocationRequest::Delete {
                connection: self.adapter.inner.connection.clone(),
                path: node.path,
                kind: delete_kind(node.kind),
            });
            self.adapter.request(request).await?;
            Ok(())
        })
    }
}

impl FtpSession {
    fn open_read_inner<'a>(
        &'a self,
        entry: &'a EntryId,
        context: Option<TransferContext>,
    ) -> SessionFuture<'a, EntryReader, RuntimeError> {
        Box::pin(async move {
            let node = self.adapter.entry(entry)?;
            if node.kind != EntryKind::File {
                return Err(RuntimeSessionError::unsupported("read non-file FTP entry"));
            }
            let temporary = temporary_path("aardvark-ftp-read");
            let request = Request::Location(LocationRequest::Download {
                connection: self.adapter.inner.connection.clone(),
                remote: node.path,
                local: temporary.clone(),
            });
            match context {
                Some(context) => self.adapter.request_controlled(request, context).await?,
                None => self.adapter.request(request).await?,
            };
            let file = fs::File::open(&temporary).await.map_err(|error| {
                NativeFtpAdapter::runtime_error("open downloaded entry", FtpError::Io(error))
            })?;
            Ok(Box::pin(TemporaryReader {
                file: Some(file),
                path: temporary,
            }) as EntryReader)
        })
    }

    fn begin_write_inner<'a>(
        &'a self,
        name: &'a OsStr,
        context: Option<TransferContext>,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = RuntimeError>>, RuntimeError> {
        Box::pin(async move {
            let remote = self.child(name)?;
            let temporary = temporary_path("aardvark-ftp-write");
            let file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .await
                .map_err(|error| {
                    NativeFtpAdapter::runtime_error(
                        "create upload staging file",
                        FtpError::Io(error),
                    )
                })?;
            Ok(Box::new(FtpPendingWrite {
                adapter: self.adapter.clone(),
                location: self.identity.clone(),
                remote,
                name: name.to_owned(),
                temporary,
                file: Some(file),
                context,
            })
                as Box<dyn PendingWrite<Error = RuntimeError>>)
        })
    }
}

struct FtpPendingWrite {
    adapter: NativeFtpAdapter,
    location: LocationId,
    remote: String,
    name: OsString,
    temporary: PathBuf,
    file: Option<fs::File>,
    context: Option<TransferContext>,
}

impl PendingWrite for FtpPendingWrite {
    type Error = RuntimeError;

    fn writer(&mut self) -> Pin<&mut (dyn AsyncWrite + Send)> {
        let pinned: Pin<&mut fs::File> = Pin::new(
            self.file
                .as_mut()
                .expect("pending FTP write has not been finalized"),
        );
        pinned
    }

    fn commit(
        mut self: Box<Self>,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'static, PublishOutcome<Self::Error>, Self::Error> {
        Box::pin(async move {
            if let Some(mut file) = self.file.take() {
                file.flush().await.map_err(|error| {
                    NativeFtpAdapter::runtime_error(
                        "flush upload staging file",
                        FtpError::Io(error),
                    )
                })?;
                file.sync_all().await.map_err(|error| {
                    NativeFtpAdapter::runtime_error("sync upload staging file", FtpError::Io(error))
                })?;
            }
            let len = fs::metadata(&self.temporary)
                .await
                .map_err(|error| {
                    NativeFtpAdapter::runtime_error(
                        "inspect upload staging file",
                        FtpError::Io(error),
                    )
                })?
                .len();
            let session = FtpSession {
                adapter: self.adapter.clone(),
                identity: self.location.clone(),
                path: remote_parent(&self.remote).to_owned(),
                display_name: OsString::new(),
            };
            if let Some(conflict) = session
                .listed()
                .await?
                .into_iter()
                .find(|entry| entry.name() == self.name)
                && (existing == ExistingEntryPolicy::Fail || conflict.kind() != EntryKind::File)
            {
                return Ok(PublishOutcome::Conflict {
                    existing: conflict,
                    pending: self,
                });
            }
            let publish_remote = if existing == ExistingEntryPolicy::Fail {
                remote_staging(&self.remote)
            } else {
                self.remote.clone()
            };
            let upload = Request::Location(LocationRequest::Upload {
                connection: self.adapter.inner.connection.clone(),
                local: self.temporary.clone(),
                remote: publish_remote.clone(),
            });
            let result = self.controlled_request(upload).await;
            if result.is_ok() && existing == ExistingEntryPolicy::Fail {
                let current_entries = match session.listed().await {
                    Ok(entries) => entries,
                    Err(error) => {
                        return match self.remove_remote_staging(&publish_remote).await {
                            Ok(()) => Err(error),
                            Err(cleanup) => Err(cleanup),
                        };
                    }
                };
                let current_conflict = current_entries
                    .into_iter()
                    .find(|entry| entry.name() == self.name);
                if let Some(conflict) = current_conflict {
                    self.remove_remote_staging(&publish_remote).await?;
                    return Ok(PublishOutcome::Conflict {
                        existing: conflict,
                        pending: self,
                    });
                }
                if self
                    .context
                    .as_ref()
                    .is_some_and(TransferContext::is_cancelled)
                {
                    self.remove_remote_staging(&publish_remote).await?;
                    return Err(NativeFtpAdapter::runtime_error(
                        "publish upload",
                        FtpError::Cancelled,
                    ));
                }
                let rename = Request::Location(LocationRequest::Rename {
                    connection: self.adapter.inner.connection.clone(),
                    from: publish_remote.clone(),
                    to: self.remote.clone(),
                });
                if let Err(error) = self.controlled_request(rename).await {
                    return match self.remove_remote_staging(&publish_remote).await {
                        Ok(()) => Err(error),
                        Err(cleanup) => Err(cleanup),
                    };
                }
            }
            let cleanup = fs::remove_file(&self.temporary).await;
            result?;
            if let Err(error) = cleanup {
                return Err(NativeFtpAdapter::runtime_error(
                    "remove upload staging file",
                    FtpError::Io(error),
                ));
            }
            let entry = make_entry(
                &self.adapter,
                &self.location,
                self.remote.clone(),
                self.name.clone(),
                EntryKind::File,
                len,
            )?;
            Ok(PublishOutcome::Published(entry))
        })
    }

    fn abort(mut self: Box<Self>) -> SessionFuture<'static, (), Self::Error> {
        Box::pin(async move {
            drop(self.file.take());
            match fs::remove_file(&self.temporary).await {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(NativeFtpAdapter::runtime_error(
                    "remove upload staging file",
                    FtpError::Io(error),
                )),
            }
        })
    }
}

impl FtpPendingWrite {
    async fn controlled_request(&self, request: Request) -> Result<OperationResult, RuntimeError> {
        match self.context.clone() {
            Some(context) => self.adapter.request_controlled(request, context).await,
            None => self.adapter.request(request).await,
        }
    }

    async fn remove_remote_staging(&self, remote: &str) -> Result<(), RuntimeError> {
        self.controlled_request(Request::Location(LocationRequest::Delete {
            connection: self.adapter.inner.connection.clone(),
            path: remote.to_owned(),
            kind: DeleteKind::File,
        }))
        .await
        .map(|_| ())
    }
}

impl Drop for FtpPendingWrite {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.temporary);
    }
}

struct TemporaryReader {
    file: Option<fs::File>,
    path: PathBuf,
}

impl tokio::io::AsyncRead for TemporaryReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        Pin::new(
            self.file
                .as_mut()
                .expect("temporary FTP reader has not been closed"),
        )
        .poll_read(context, buffer)
    }
}

impl Drop for TemporaryReader {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

fn connect(
    plugin: &LoadedPlugin,
    connection: LocationConnection,
) -> Result<String, NativeLocationError> {
    let result = invoke(
        plugin,
        Request::Location(LocationRequest::Connect { connection }),
        None,
    )
    .map_err(NativeLocationError::Runtime)?;
    match result {
        OperationResult::Location(LocationResult::Connected { display_name }) => Ok(display_name),
        _ => Err(NativeLocationError::Runtime(
            NativeFtpAdapter::runtime_error("connect location", FtpError::UnexpectedResult),
        )),
    }
}

fn invoke(
    plugin: &LoadedPlugin,
    request: Request,
    context: Option<&TransferContext>,
) -> Result<OperationResult, RuntimeError> {
    let encoded = client::encode_request(&request).map_err(|error| {
        NativeFtpAdapter::runtime_error("encode request", FtpError::Translation(error))
    })?;
    let operation = plugin
        .start(encoded.kind, encoded.payload_version, &encoded.payload)
        .map_err(|error| {
            NativeFtpAdapter::runtime_error("start operation", FtpError::Host(error))
        })?;
    let mut reported = 0;
    let mut cancel_sent = false;
    let completion = loop {
        if let Some(context) = context {
            let progress = operation.progress();
            for update in &progress[reported..] {
                if update.unit == ProgressUnit::BYTES {
                    context.report(TransferProgress {
                        bytes_transferred: update.completed,
                        total_bytes: (update.total != 0).then_some(update.total),
                    });
                }
            }
            reported = progress.len();
        }
        if let Some(completion) = operation.completion() {
            break completion;
        }
        if context.is_some_and(TransferContext::is_cancelled) && !cancel_sent {
            operation.cancel().map_err(|error| {
                NativeFtpAdapter::runtime_error("cancel operation", FtpError::Host(error))
            })?;
            cancel_sent = true;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    if !completion.status.is_ok() {
        return Err(NativeFtpAdapter::runtime_error(
            "run operation",
            FtpError::Plugin {
                status: completion.status,
                message: completion.error,
            },
        ));
    }
    client::decode_result(&request, completion.payload).map_err(|error| {
        NativeFtpAdapter::runtime_error("decode result", FtpError::Translation(error))
    })
}

fn make_entry(
    adapter: &NativeFtpAdapter,
    location: &LocationId,
    path: String,
    name: OsString,
    kind: EntryKind,
    len: u64,
) -> Result<Entry, RuntimeError> {
    let entry = adapter
        .inner
        .identities
        .entry_from_bytes(location, path.as_bytes().to_vec(), name, kind)
        .map_err(|_| NativeFtpAdapter::runtime_error("form entry", FtpError::InvalidName))?;
    adapter
        .inner
        .entries
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(entry.id().clone(), FtpEntry { path, kind, len });
    Ok(entry)
}

struct ParsedListing {
    name: String,
    kind: EntryKind,
    len: u64,
}

fn parse_listing(line: &str) -> Option<ParsedListing> {
    let mut fields = line.split_whitespace();
    let mode = fields.next()?;
    let kind = match mode.as_bytes().first()? {
        b'-' => EntryKind::File,
        b'd' => EntryKind::Directory,
        b'l' => EntryKind::Symlink,
        _ => EntryKind::Other,
    };
    fields.next()?;
    fields.next()?;
    fields.next()?;
    let len = fields.next()?.parse().ok()?;
    fields.next()?;
    fields.next()?;
    fields.next()?;
    let name = fields.collect::<Vec<_>>().join(" ");
    (!name.is_empty() && name != "." && name != "..").then_some(ParsedListing { name, kind, len })
}

fn remote_parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn remote_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn remote_staging(destination: &str) -> String {
    let (parent, name) = destination
        .rsplit_once('/')
        .map_or(("", destination), |(parent, name)| (parent, name));
    let staged = temporary_path("aardvark-ftp-publish")
        .file_name()
        .expect("generated staging path has a file name")
        .to_string_lossy()
        .into_owned();
    let staged = format!(".{name}.{staged}.staged");
    if parent.is_empty() {
        staged
    } else {
        format!("{parent}/{staged}")
    }
}

fn delete_kind(kind: EntryKind) -> DeleteKind {
    if kind == EntryKind::Directory {
        DeleteKind::Directory
    } else {
        DeleteKind::File
    }
}

fn temporary_path(prefix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn rejected<'a, T>(operation: &'static str) -> SessionFuture<'a, T, RuntimeError> {
    Box::pin(async move {
        Err(NativeFtpAdapter::runtime_error(
            operation,
            FtpError::Unsupported(operation),
        ))
    })
}

struct RuntimeSessionError;

impl RuntimeSessionError {
    fn unsupported(operation: &'static str) -> RuntimeError {
        NativeFtpAdapter::runtime_error(operation, FtpError::Unsupported(operation))
    }
}

#[derive(Debug)]
enum FtpError {
    Host(HostError),
    Translation(PluginError),
    Plugin { status: Status, message: String },
    Io(io::Error),
    Worker(String),
    Unsupported(&'static str),
    UnknownEntry,
    NonUnicodeName,
    InvalidName,
    Conflict,
    Cancelled,
    UnexpectedResult,
}

impl FtpError {
    fn classification(&self) -> Option<AdapterFailureKind> {
        match self {
            Self::Plugin { status, .. } if *status == Status::CORRUPT_DATA => {
                Some(AdapterFailureKind::CorruptData)
            }
            Self::Plugin { status, .. } if *status == Status::RESOURCE_LIMIT => {
                Some(AdapterFailureKind::ResourceLimit)
            }
            Self::Plugin { status, .. } if *status == Status::UNSUPPORTED => {
                Some(AdapterFailureKind::UnsupportedFormat)
            }
            Self::Plugin { status, .. } if *status == Status::IO => Some(AdapterFailureKind::Io),
            Self::Io(_) => Some(AdapterFailureKind::Io),
            _ => None,
        }
    }
}

impl fmt::Display for FtpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(error) => write!(formatter, "native plugin host: {error}"),
            Self::Translation(error) => write!(formatter, "native FTP contract: {error}"),
            Self::Plugin { status, message } => {
                write!(
                    formatter,
                    "native FTP failed with status {}: {message}",
                    status.0
                )
            }
            Self::Io(error) => write!(formatter, "local staging I/O: {error}"),
            Self::Worker(message) => write!(formatter, "native FTP worker failed: {message}"),
            Self::Unsupported(operation) => write!(formatter, "FTP cannot {operation}"),
            Self::UnknownEntry => formatter.write_str("unknown FTP entry identity"),
            Self::NonUnicodeName => formatter.write_str("FTP names must be Unicode"),
            Self::InvalidName => formatter.write_str("invalid FTP entry name"),
            Self::Conflict => formatter.write_str("FTP destination already exists"),
            Self::Cancelled => formatter.write_str("FTP operation was cancelled"),
            Self::UnexpectedResult => formatter.write_str("FTP returned an unexpected result"),
        }
    }
}

impl Error for FtpError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Host(error) => Some(error),
            Self::Translation(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}
