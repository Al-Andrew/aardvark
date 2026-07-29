use std::{
    collections::BTreeMap,
    error::Error,
    ffi::OsString,
    fmt, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError, bounded, select, tick};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, PtySystem};

pub mod input;
pub mod state;

pub const MAX_INPUT_CHUNK_BYTES: usize = 16 * 1024;
pub const MAX_QUEUED_INPUT_BYTES: usize = 256 * 1024;
const INPUT_QUEUE_CHUNKS: usize = 64;
const CONTROL_QUEUE_CAPACITY: usize = 16;
const EVENT_QUEUE_CAPACITY: usize = 64;
const MAX_CONPTY_DIMENSION: u16 = i16::MAX as u16;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShellConfig {
    pub executable: OsString,
    pub args: Vec<OsString>,
    pub environment: BTreeMap<OsString, OsString>,
    pub initial_directory: Option<PathBuf>,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            executable: default_shell_executable(),
            args: Vec::new(),
            environment: BTreeMap::new(),
            initial_directory: None,
        }
    }
}

impl ShellConfig {
    /// Return a fresh shell configuration which starts directly in `directory`.
    ///
    /// This is the safe synchronization operation: callers restart/open a shell
    /// from this configuration instead of injecting a `cd` command into an
    /// unknown foreground process. The native path is retained without text
    /// conversion and is validated by [`PtyTerminalSession::spawn`].
    pub fn for_initial_directory(&self, directory: impl Into<PathBuf>) -> Self {
        let mut synchronized = self.clone();
        synchronized.initial_directory = Some(directory.into());
        synchronized
    }
}

#[cfg(windows)]
fn default_shell_executable() -> OsString {
    OsString::from("powershell.exe")
}

#[cfg(not(windows))]
fn default_shell_executable() -> OsString {
    std::env::var_os("SHELL").unwrap_or_else(|| OsString::from("/bin/bash"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalSize {
    pub columns: u16,
    pub rows: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

impl TerminalSize {
    pub const fn new(columns: u16, rows: u16) -> Self {
        Self {
            columns,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        }
    }

    pub fn validate(self) -> Result<Self, TerminalSizeError> {
        if self.columns == 0 {
            return Err(TerminalSizeError::ZeroColumns);
        }
        if self.rows == 0 {
            return Err(TerminalSizeError::ZeroRows);
        }
        if self.columns > MAX_CONPTY_DIMENSION {
            return Err(TerminalSizeError::ColumnsOutOfRange {
                columns: self.columns,
                maximum: MAX_CONPTY_DIMENSION,
            });
        }
        if self.rows > MAX_CONPTY_DIMENSION {
            return Err(TerminalSizeError::RowsOutOfRange {
                rows: self.rows,
                maximum: MAX_CONPTY_DIMENSION,
            });
        }
        Ok(self)
    }

    const fn as_pty_size(self) -> PtySize {
        PtySize {
            rows: self.rows,
            cols: self.columns,
            pixel_width: self.pixel_width,
            pixel_height: self.pixel_height,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalSizeError {
    ZeroColumns,
    ZeroRows,
    ColumnsOutOfRange { columns: u16, maximum: u16 },
    RowsOutOfRange { rows: u16, maximum: u16 },
}

impl fmt::Display for TerminalSizeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroColumns => formatter.write_str("terminal columns must be nonzero"),
            Self::ZeroRows => formatter.write_str("terminal rows must be nonzero"),
            Self::ColumnsOutOfRange { columns, maximum } => write!(
                formatter,
                "terminal columns ({columns}) exceed the portable ConPTY limit ({maximum})"
            ),
            Self::RowsOutOfRange { rows, maximum } => write!(
                formatter,
                "terminal rows ({rows}) exceed the portable ConPTY limit ({maximum})"
            ),
        }
    }
}

impl Error for TerminalSizeError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExitStatus {
    exit_code: u32,
    signal: Option<String>,
}

impl ExitStatus {
    pub const fn exit_code(&self) -> u32 {
        self.exit_code
    }

    pub fn signal(&self) -> Option<&str> {
        self.signal.as_deref()
    }

    pub const fn success(&self) -> bool {
        self.exit_code == 0
    }
}

impl From<portable_pty::ExitStatus> for ExitStatus {
    fn from(status: portable_pty::ExitStatus) -> Self {
        Self {
            exit_code: status.exit_code(),
            signal: status.signal().map(ToOwned::to_owned),
        }
    }
}

#[derive(Debug)]
pub enum SessionEvent {
    Output(Vec<u8>),
    Exited(ExitStatus),
}

pub trait TerminalSession {
    type Error: Error + Send + Sync + 'static;

    fn try_send_input(&self, input: &[u8]) -> Result<(), InputError>;
    fn poll_event(&mut self) -> Result<Option<SessionEvent>, Self::Error>;
    fn resize(&self, size: TerminalSize) -> Result<(), Self::Error>;
    fn shutdown(&mut self) -> Result<(), Self::Error>;
    fn shutdown_timeout(&mut self, _timeout: Duration) -> Result<ShutdownStatus, Self::Error> {
        self.shutdown()?;
        Ok(ShutdownStatus::Complete)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShutdownStatus {
    Complete,
    TimedOut,
}

pub struct PtyTerminalSession {
    input_sender: Option<Sender<InputChunk>>,
    control_sender: Option<Sender<Control>>,
    event_receiver: Receiver<LifecycleEvent>,
    input_budget: Arc<InputBudget>,
    draining: Arc<AtomicBool>,
    completion: Receiver<()>,
}

impl PtyTerminalSession {
    pub fn spawn(config: ShellConfig, size: TerminalSize) -> Result<Self, SessionError> {
        Self::spawn_with_backend(config, size, NativeBackend)
    }

    fn spawn_with_backend(
        config: ShellConfig,
        size: TerminalSize,
        backend: impl SessionBackend,
    ) -> Result<Self, SessionError> {
        let size = size
            .validate()
            .map_err(|source| SessionError::startup("validate terminal size", &config, source))?;
        validate_initial_directory(&config)?;

        let (input_sender, input_receiver) = bounded(INPUT_QUEUE_CHUNKS);
        let (control_sender, control_receiver) = bounded(CONTROL_QUEUE_CAPACITY);
        let (event_sender, event_receiver) = bounded(EVENT_QUEUE_CAPACITY);
        let (startup_sender, startup_receiver) = bounded(1);
        let (completion_sender, completion) = bounded(1);
        let input_budget = Arc::new(InputBudget::default());
        let draining = Arc::new(AtomicBool::new(false));
        let lifecycle_config = config.clone();
        let lifecycle_draining = Arc::clone(&draining);
        thread::Builder::new()
            .name("aardvark-pty-lifecycle".to_owned())
            .spawn(move || {
                lifecycle_main(
                    backend,
                    lifecycle_config,
                    size,
                    input_receiver,
                    control_receiver,
                    event_sender,
                    startup_sender,
                    lifecycle_draining,
                );
                let _ = completion_sender.send(());
            })
            .map_err(|source| {
                SessionError::startup("start shell lifecycle worker", &config, source)
            })?;

        startup_receiver.recv().map_err(|source| {
            SessionError::startup("await shell lifecycle startup", &config, source)
        })??;

        Ok(Self {
            input_sender: Some(input_sender),
            control_sender: Some(control_sender),
            event_receiver,
            input_budget,
            draining,
            completion,
        })
    }
}

impl TerminalSession for PtyTerminalSession {
    type Error = SessionError;

    fn try_send_input(&self, input: &[u8]) -> Result<(), InputError> {
        if input.len() > MAX_INPUT_CHUNK_BYTES {
            return Err(InputError::ChunkTooLarge {
                bytes: input.len(),
                maximum: MAX_INPUT_CHUNK_BYTES,
            });
        }
        let Some(sender) = &self.input_sender else {
            return Err(InputError::Closed);
        };
        self.input_budget.reserve(input.len())?;
        let chunk = InputChunk {
            bytes: input.to_vec(),
            budget: Arc::clone(&self.input_budget),
        };
        match sender.try_send(chunk) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(InputError::ChunkQueueFull {
                maximum: INPUT_QUEUE_CHUNKS,
            }),
            Err(TrySendError::Disconnected(_)) => Err(InputError::Closed),
        }
    }

    fn poll_event(&mut self) -> Result<Option<SessionEvent>, SessionError> {
        match self.event_receiver.try_recv() {
            Ok(LifecycleEvent::Output(output)) => Ok(Some(SessionEvent::Output(output))),
            Ok(LifecycleEvent::Exited(status)) => Ok(Some(SessionEvent::Exited(status))),
            Ok(LifecycleEvent::Failed(error)) => Err(error),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => Ok(None),
        }
    }

    fn resize(&self, size: TerminalSize) -> Result<(), SessionError> {
        let size = size
            .validate()
            .map_err(|source| SessionError::operation("validate terminal resize", source))?;
        let Some(sender) = &self.control_sender else {
            return Err(SessionError::closed("resize pseudo-terminal"));
        };
        match sender.try_send(Control::Resize(size)) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(SessionError::busy(
                "queue terminal resize",
                CONTROL_QUEUE_CAPACITY,
            )),
            Err(TrySendError::Disconnected(_)) => {
                Err(SessionError::closed("resize pseudo-terminal"))
            }
        }
    }

    fn shutdown(&mut self) -> Result<(), SessionError> {
        self.draining.store(true, Ordering::Release);
        self.input_sender.take();
        self.control_sender.take();
        Ok(())
    }

    fn shutdown_timeout(&mut self, timeout: Duration) -> Result<ShutdownStatus, SessionError> {
        self.shutdown()?;
        let deadline = Instant::now() + timeout;
        loop {
            match self.completion.try_recv() {
                Ok(()) | Err(TryRecvError::Disconnected) => return Ok(ShutdownStatus::Complete),
                Err(TryRecvError::Empty) if Instant::now() >= deadline => {
                    return Ok(ShutdownStatus::TimedOut);
                }
                Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(1)),
            }
        }
    }
}

impl Drop for PtyTerminalSession {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn validate_initial_directory(config: &ShellConfig) -> Result<(), SessionError> {
    let Some(directory) = &config.initial_directory else {
        return Ok(());
    };
    let metadata = fs::metadata(directory).map_err(|source| {
        SessionError::startup("validate shell initial directory", config, source)
    })?;
    if !metadata.is_dir() {
        return Err(SessionError::startup(
            "validate shell initial directory",
            config,
            io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("'{}' is not a directory", directory.display()),
            ),
        ));
    }
    Ok(())
}

trait SessionBackend: Send + 'static {
    fn start(self, config: &ShellConfig, size: TerminalSize) -> Result<RuntimeParts, SessionError>;
}

struct NativeBackend;

impl SessionBackend for NativeBackend {
    fn start(self, config: &ShellConfig, size: TerminalSize) -> Result<RuntimeParts, SessionError> {
        let pty_system = platform_pty_system();
        let pair = pty_system
            .openpty(size.as_pty_size())
            .map_err(|source| SessionError::startup_pty("open pseudo-terminal", config, source))?;
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|source| SessionError::startup_pty("open shell output", config, source))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|source| SessionError::startup_pty("open shell input", config, source))?;
        let mut command = CommandBuilder::new(&config.executable);
        command.args(&config.args);
        for (name, value) in &config.environment {
            command.env(name, value);
        }
        if let Some(directory) = &config.initial_directory {
            command.cwd(directory);
        }
        let child = pair.slave.spawn_command(command).map_err(|source| {
            SessionError::startup_pty("spawn configured shell", config, source)
        })?;
        drop(pair.slave);
        Ok(RuntimeParts {
            master: pair.master,
            child,
            reader,
            writer,
        })
    }
}

#[cfg(windows)]
fn platform_pty_system() -> Box<dyn PtySystem + Send> {
    Box::new(portable_pty::win::conpty::ConPtySystem::default())
}

#[cfg(not(windows))]
fn platform_pty_system() -> Box<dyn PtySystem + Send> {
    portable_pty::native_pty_system()
}

struct RuntimeParts {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
}

enum Control {
    Resize(TerminalSize),
}

enum LifecycleEvent {
    Output(Vec<u8>),
    Exited(ExitStatus),
    Failed(SessionError),
}

#[allow(clippy::too_many_arguments)]
fn lifecycle_main(
    backend: impl SessionBackend,
    config: ShellConfig,
    size: TerminalSize,
    input: Receiver<InputChunk>,
    controls: Receiver<Control>,
    events: Sender<LifecycleEvent>,
    startup: Sender<Result<(), SessionError>>,
    draining: Arc<AtomicBool>,
) {
    let runtime = match backend.start(&config, size) {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = startup.send(Err(error));
            return;
        }
    };
    let (reader_stop_sender, reader_stop) = bounded(0);
    let (writer_stop_sender, writer_stop) = bounded(0);
    let reader = match spawn_reader(
        runtime.reader,
        events.clone(),
        reader_stop,
        Arc::clone(&draining),
    ) {
        Ok(reader) => reader,
        Err(error) => {
            let error = SessionError::startup("start shell output worker", &config, error);
            let error = clean_up_failed_start(runtime.master, runtime.child, error);
            let _ = startup.send(Err(error));
            return;
        }
    };
    let writer = match spawn_writer(runtime.writer, input, writer_stop) {
        Ok(writer) => writer,
        Err(error) => {
            let error = SessionError::startup("start shell input worker", &config, error);
            draining.store(true, Ordering::Release);
            drop(reader_stop_sender);
            let error =
                clean_up_after_writer_start_failure(runtime.master, runtime.child, reader, error);
            let _ = startup.send(Err(error));
            return;
        }
    };
    if startup.send(Ok(())).is_err() {
        draining.store(true, Ordering::Release);
    }

    run_lifecycle(
        runtime.master,
        runtime.child,
        controls,
        events,
        reader,
        writer,
        reader_stop_sender,
        writer_stop_sender,
        draining,
    );
}

#[allow(clippy::too_many_arguments)]
fn run_lifecycle(
    master: Box<dyn MasterPty + Send>,
    mut child: Box<dyn Child + Send + Sync>,
    controls: Receiver<Control>,
    events: Sender<LifecycleEvent>,
    reader: JoinHandle<Result<(), SessionError>>,
    writer: JoinHandle<Result<(), SessionError>>,
    reader_stop: Sender<()>,
    writer_stop: Sender<()>,
    draining: Arc<AtomicBool>,
) {
    let heartbeat = tick(Duration::from_millis(5));
    let mut first_failure = None;
    let mut exit_status = None;
    let mut caller_shutdown = false;

    loop {
        select! {
            recv(controls) -> control => match control {
                Ok(Control::Resize(size)) => {
                    if let Err(source) = master.resize(size.as_pty_size()) {
                        record_first(
                            &mut first_failure,
                            SessionError::pty_operation("resize pseudo-terminal", source),
                        );
                        break;
                    }
                }
                Err(_) => {
                    caller_shutdown = true;
                    break;
                }
            },
            recv(heartbeat) -> _ => {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        exit_status = Some(status.into());
                        break;
                    }
                    Ok(None) => {}
                    Err(source) => {
                        record_first(
                            &mut first_failure,
                            SessionError::operation("poll configured shell", source),
                        );
                        break;
                    }
                }
                if reader.is_finished() || writer.is_finished() {
                    break;
                }
            }
        }
    }

    if caller_shutdown || first_failure.is_some() {
        draining.store(true, Ordering::Release);
    }
    drop(writer_stop);

    if exit_status.is_none() {
        match child.try_wait() {
            Ok(Some(status)) => exit_status = Some(status.into()),
            Ok(None) => {
                if let Err(source) = child.kill() {
                    record_first(
                        &mut first_failure,
                        SessionError::operation("terminate configured shell", source),
                    );
                }
                match child.wait() {
                    Ok(status) => exit_status = Some(status.into()),
                    Err(source) => record_first(
                        &mut first_failure,
                        SessionError::operation("wait for configured shell", source),
                    ),
                }
            }
            Err(source) => {
                record_first(
                    &mut first_failure,
                    SessionError::operation("poll shell during cleanup", source),
                );
                if let Err(source) = child.kill() {
                    record_first(
                        &mut first_failure,
                        SessionError::operation("terminate configured shell", source),
                    );
                }
                if let Err(source) = child.wait() {
                    record_first(
                        &mut first_failure,
                        SessionError::operation("wait for configured shell", source),
                    );
                }
            }
        }
    }

    drop(master);
    drop(reader_stop);
    join_worker(&mut first_failure, reader, "shell output worker");
    join_worker(&mut first_failure, writer, "shell input worker");

    let event = if let Some(error) = first_failure {
        LifecycleEvent::Failed(error)
    } else {
        LifecycleEvent::Exited(exit_status.unwrap_or(ExitStatus {
            exit_code: 1,
            signal: None,
        }))
    };
    let _ = events.try_send(event);
}

fn clean_up_failed_start(
    master: Box<dyn MasterPty + Send>,
    mut child: Box<dyn Child + Send + Sync>,
    first: SessionError,
) -> SessionError {
    let mut failure = Some(first);
    if let Err(source) = child.kill() {
        record_first(
            &mut failure,
            SessionError::operation("terminate shell after startup failure", source),
        );
    }
    if let Err(source) = child.wait() {
        record_first(
            &mut failure,
            SessionError::operation("wait for shell after startup failure", source),
        );
    }
    drop(master);
    failure.expect("startup failure is present")
}

fn clean_up_after_writer_start_failure(
    master: Box<dyn MasterPty + Send>,
    mut child: Box<dyn Child + Send + Sync>,
    reader: JoinHandle<Result<(), SessionError>>,
    first: SessionError,
) -> SessionError {
    let mut failure = Some(first);
    if let Err(source) = child.kill() {
        record_first(
            &mut failure,
            SessionError::operation("terminate shell after startup failure", source),
        );
    }
    if let Err(source) = child.wait() {
        record_first(
            &mut failure,
            SessionError::operation("wait for shell after startup failure", source),
        );
    }
    drop(master);
    join_worker(&mut failure, reader, "shell output worker");
    failure.expect("startup failure is present")
}

fn record_first(first: &mut Option<SessionError>, error: SessionError) {
    if first.is_none() {
        *first = Some(error);
    }
}

fn join_worker(
    first: &mut Option<SessionError>,
    worker: JoinHandle<Result<(), SessionError>>,
    name: &'static str,
) {
    match worker.join() {
        Ok(Ok(())) => {}
        Ok(Err(error)) => record_first(first, error),
        Err(_) => record_first(first, SessionError::worker_panicked(name)),
    }
}

fn spawn_reader(
    mut reader: Box<dyn Read + Send>,
    events: Sender<LifecycleEvent>,
    stop: Receiver<()>,
    draining: Arc<AtomicBool>,
) -> Result<JoinHandle<Result<(), SessionError>>, SessionError> {
    thread::Builder::new()
        .name("aardvark-pty-output".to_owned())
        .spawn(move || {
            let mut buffer = vec![0; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        let event = LifecycleEvent::Output(buffer[..read].to_vec());
                        if draining.load(Ordering::Acquire) {
                            let _ = events.try_send(event);
                            continue;
                        }
                        select! {
                            send(events, event) -> result => {
                                if result.is_err() {
                                    break;
                                }
                            }
                            recv(stop) -> _ => break,
                        }
                    }
                    Err(source) if is_pty_eof(&source) => break,
                    Err(source) => {
                        return Err(SessionError::operation("read shell output", source));
                    }
                }
            }
            Ok(())
        })
        .map_err(|source| SessionError::operation("start shell output worker", source))
}

fn spawn_writer(
    mut writer: Box<dyn Write + Send>,
    input: Receiver<InputChunk>,
    stop: Receiver<()>,
) -> Result<JoinHandle<Result<(), SessionError>>, SessionError> {
    thread::Builder::new()
        .name("aardvark-pty-input".to_owned())
        .spawn(move || {
            loop {
                select! {
                    recv(input) -> message => {
                        let Ok(chunk) = message else {
                            break;
                        };
                        if let Err(source) = writer
                            .write_all(&chunk.bytes)
                            .and_then(|()| writer.flush())
                        {
                            return Err(SessionError::operation("write shell input", source));
                        }
                    }
                    recv(stop) -> _ => break,
                }
            }
            Ok(())
        })
        .map_err(|source| SessionError::operation("start shell input worker", source))
}

fn is_pty_eof(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::UnexpectedEof || cfg!(unix) && error.raw_os_error() == Some(5)
}

#[derive(Default)]
struct InputBudget {
    bytes: AtomicUsize,
}

impl InputBudget {
    fn reserve(&self, bytes: usize) -> Result<(), InputError> {
        let result = self
            .bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |queued| {
                queued
                    .checked_add(bytes)
                    .filter(|total| *total <= MAX_QUEUED_INPUT_BYTES)
            });
        result
            .map(|_| ())
            .map_err(|queued| InputError::ByteQueueFull {
                queued,
                requested: bytes,
                maximum: MAX_QUEUED_INPUT_BYTES,
            })
    }
}

struct InputChunk {
    bytes: Vec<u8>,
    budget: Arc<InputBudget>,
}

impl Drop for InputChunk {
    fn drop(&mut self) {
        self.budget
            .bytes
            .fetch_sub(self.bytes.len(), Ordering::AcqRel);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InputError {
    ChunkTooLarge {
        bytes: usize,
        maximum: usize,
    },
    ByteQueueFull {
        queued: usize,
        requested: usize,
        maximum: usize,
    },
    ChunkQueueFull {
        maximum: usize,
    },
    Closed,
}

impl fmt::Display for InputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChunkTooLarge { bytes, maximum } => write!(
                formatter,
                "shell input chunk is {bytes} bytes, exceeding the {maximum}-byte limit"
            ),
            Self::ByteQueueFull {
                queued,
                requested,
                maximum,
            } => write!(
                formatter,
                "shell input byte queue is full ({queued} queued + {requested} requested > {maximum}); retry after pending input is consumed"
            ),
            Self::ChunkQueueFull { maximum } => write!(
                formatter,
                "shell input chunk queue reached its {maximum}-chunk limit; retry after pending input is consumed"
            ),
            Self::Closed => formatter.write_str("shell input is closed"),
        }
    }
}

impl Error for InputError {}

#[derive(Debug)]
pub struct SessionError {
    operation: String,
    executable: Option<OsString>,
    initial_directory: Option<PathBuf>,
    source: Option<Box<dyn Error + Send + Sync>>,
}

impl SessionError {
    fn pty_operation(operation: &'static str, source: anyhow::Error) -> Self {
        Self {
            operation: operation.to_owned(),
            executable: None,
            initial_directory: None,
            source: Some(source.into_boxed_dyn_error()),
        }
    }

    fn operation(operation: &'static str, source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            operation: operation.to_owned(),
            executable: None,
            initial_directory: None,
            source: Some(Box::new(source)),
        }
    }

    fn startup(
        operation: &'static str,
        config: &ShellConfig,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            operation: operation.to_owned(),
            executable: Some(config.executable.clone()),
            initial_directory: config.initial_directory.clone(),
            source: Some(Box::new(source)),
        }
    }

    fn startup_pty(operation: &'static str, config: &ShellConfig, source: anyhow::Error) -> Self {
        Self {
            operation: operation.to_owned(),
            executable: Some(config.executable.clone()),
            initial_directory: config.initial_directory.clone(),
            source: Some(source.into_boxed_dyn_error()),
        }
    }

    fn closed(operation: &'static str) -> Self {
        Self {
            operation: format!("{operation} after the session closed"),
            executable: None,
            initial_directory: None,
            source: None,
        }
    }

    fn busy(operation: &'static str, capacity: usize) -> Self {
        Self {
            operation: format!("{operation}: lifecycle queue reached its {capacity}-request limit"),
            executable: None,
            initial_directory: None,
            source: None,
        }
    }

    fn worker_panicked(worker: &'static str) -> Self {
        Self {
            operation: format!("join {worker} after it panicked"),
            executable: None,
            initial_directory: None,
            source: None,
        }
    }

    pub fn terminal_size_error(&self) -> Option<&TerminalSizeError> {
        self.source
            .as_deref()
            .and_then(|source| source.downcast_ref())
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.operation)?;
        if let Some(executable) = &self.executable {
            write!(
                formatter,
                " for executable '{}' in initial directory '{}'",
                executable.to_string_lossy(),
                display_initial_directory(self.initial_directory.as_deref())
            )?;
        }
        if let Some(source) = &self.source {
            write!(formatter, ": {source}")?;
        }
        Ok(())
    }
}

fn display_initial_directory(directory: Option<&Path>) -> String {
    directory
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "<inherited>".to_owned())
}

impl Error for SessionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn Error + 'static))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::Mutex,
        time::{Duration, Instant},
    };

    #[derive(Debug)]
    struct TestKiller {
        killed: Arc<AtomicBool>,
    }

    impl portable_pty::ChildKiller for TestKiller {
        fn kill(&mut self) -> io::Result<()> {
            self.killed.store(true, Ordering::Release);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(Self {
                killed: Arc::clone(&self.killed),
            })
        }
    }

    #[derive(Debug)]
    struct TestChild {
        running: bool,
        killed: Arc<AtomicBool>,
        waited: Arc<AtomicBool>,
    }

    impl portable_pty::ChildKiller for TestChild {
        fn kill(&mut self) -> io::Result<()> {
            self.running = false;
            self.killed.store(true, Ordering::Release);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(TestKiller {
                killed: Arc::clone(&self.killed),
            })
        }
    }

    impl Child for TestChild {
        fn try_wait(&mut self) -> io::Result<Option<portable_pty::ExitStatus>> {
            Ok((!self.running).then(|| portable_pty::ExitStatus::with_exit_code(137)))
        }

        fn wait(&mut self) -> io::Result<portable_pty::ExitStatus> {
            self.running = false;
            self.waited.store(true, Ordering::Release);
            Ok(portable_pty::ExitStatus::with_exit_code(137))
        }

        fn process_id(&self) -> Option<u32> {
            Some(42)
        }

        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    struct TestMaster {
        state: Arc<TestMasterState>,
    }

    struct TestMasterState {
        resized: Mutex<Vec<PtySize>>,
        dropped: AtomicBool,
        reader_release: Sender<()>,
        drop_started: Option<Sender<()>>,
        drop_release: Option<Receiver<()>>,
    }

    impl Drop for TestMaster {
        fn drop(&mut self) {
            self.state.dropped.store(true, Ordering::Release);
            let _ = self.state.reader_release.try_send(());
            if let Some(started) = &self.state.drop_started {
                let _ = started.try_send(());
            }
            if let Some(release) = &self.state.drop_release {
                let _ = release.recv();
            }
        }
    }

    impl MasterPty for TestMaster {
        fn resize(&self, size: PtySize) -> anyhow::Result<()> {
            self.state.resized.lock().unwrap().push(size);
            Ok(())
        }

        fn get_size(&self) -> anyhow::Result<PtySize> {
            Ok(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
        }

        fn try_clone_reader(&self) -> anyhow::Result<Box<dyn Read + Send>> {
            anyhow::bail!("test runtime already supplies its reader")
        }

        fn take_writer(&self) -> anyhow::Result<Box<dyn Write + Send>> {
            anyhow::bail!("test runtime already supplies its writer")
        }

        #[cfg(unix)]
        fn process_group_leader(&self) -> Option<i32> {
            None
        }

        #[cfg(unix)]
        fn as_raw_fd(&self) -> Option<std::os::fd::RawFd> {
            None
        }

        #[cfg(unix)]
        fn tty_name(&self) -> Option<PathBuf> {
            None
        }
    }

    struct BlockingReader(Receiver<()>);

    impl Read for BlockingReader {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            let _ = self.0.recv();
            Ok(0)
        }
    }

    struct PanicReader;

    impl Read for PanicReader {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            panic!("injected output panic");
        }
    }

    struct BlockingWriter {
        started: Sender<()>,
        release: Receiver<()>,
        dropped: Arc<AtomicBool>,
    }

    impl Write for BlockingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let _ = self.started.try_send(());
            let _ = self.release.recv();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for BlockingWriter {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::Release);
        }
    }

    struct TrackingWriter(Arc<AtomicBool>);

    impl Write for TrackingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for TrackingWriter {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    struct FakeBackend(RuntimeParts);

    impl SessionBackend for FakeBackend {
        fn start(
            self,
            _config: &ShellConfig,
            _size: TerminalSize,
        ) -> Result<RuntimeParts, SessionError> {
            Ok(self.0)
        }
    }

    struct FakeRuntime {
        backend: FakeBackend,
        master: Arc<TestMasterState>,
        killed: Arc<AtomicBool>,
        waited: Arc<AtomicBool>,
    }

    fn fake_runtime(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        drop_started: Option<Sender<()>>,
        drop_release: Option<Receiver<()>>,
    ) -> FakeRuntime {
        let (reader_release, _) = bounded(1);
        fake_runtime_with_reader_channel(reader, writer, reader_release, drop_started, drop_release)
    }

    fn blocking_fake_runtime(
        writer: impl Write + Send + 'static,
        drop_started: Option<Sender<()>>,
        drop_release: Option<Receiver<()>>,
    ) -> FakeRuntime {
        let (reader_release, reader_wait) = bounded(1);
        fake_runtime_with_reader_channel(
            BlockingReader(reader_wait),
            writer,
            reader_release,
            drop_started,
            drop_release,
        )
    }

    fn fake_runtime_with_reader_channel(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        reader_release: Sender<()>,
        drop_started: Option<Sender<()>>,
        drop_release: Option<Receiver<()>>,
    ) -> FakeRuntime {
        let master = Arc::new(TestMasterState {
            resized: Mutex::new(Vec::new()),
            dropped: AtomicBool::new(false),
            reader_release,
            drop_started,
            drop_release,
        });
        let killed = Arc::new(AtomicBool::new(false));
        let waited = Arc::new(AtomicBool::new(false));
        let parts = RuntimeParts {
            master: Box::new(TestMaster {
                state: Arc::clone(&master),
            }),
            child: Box::new(TestChild {
                running: true,
                killed: Arc::clone(&killed),
                waited: Arc::clone(&waited),
            }),
            reader: Box::new(reader),
            writer: Box::new(writer),
        };
        FakeRuntime {
            backend: FakeBackend(parts),
            master,
            killed,
            waited,
        }
    }

    fn spawn_fake(runtime: FakeBackend) -> PtyTerminalSession {
        PtyTerminalSession::spawn_with_backend(
            ShellConfig {
                executable: OsString::from("fake-shell"),
                ..ShellConfig::default()
            },
            TerminalSize::new(80, 24),
            runtime,
        )
        .unwrap()
    }

    fn poll_until_error(session: &mut PtyTerminalSession) -> SessionError {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match session.poll_event() {
                Err(error) => return error,
                Ok(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(2)),
                Ok(_) => panic!("lifecycle error was not reported"),
            }
        }
    }

    #[test]
    fn platform_default_names_a_supported_shell() {
        let executable = ShellConfig::default().executable;
        #[cfg(windows)]
        assert_eq!(executable, OsString::from("powershell.exe"));
        #[cfg(not(windows))]
        assert!(!executable.is_empty());
    }

    #[test]
    fn terminal_size_maps_columns_and_rows_to_pty_dimensions() {
        let size = TerminalSize::new(120, 50).validate().unwrap().as_pty_size();
        assert_eq!(size.cols, 120);
        assert_eq!(size.rows, 50);
    }

    #[test]
    fn terminal_size_rejects_zero_and_conpty_overflow_dimensions() {
        assert_eq!(
            TerminalSize::new(0, 24).validate(),
            Err(TerminalSizeError::ZeroColumns)
        );
        assert_eq!(
            TerminalSize::new(80, 0).validate(),
            Err(TerminalSizeError::ZeroRows)
        );
        assert_eq!(
            TerminalSize::new(32_768, 24).validate(),
            Err(TerminalSizeError::ColumnsOutOfRange {
                columns: 32_768,
                maximum: 32_767,
            })
        );
        assert_eq!(
            TerminalSize::new(80, 32_768).validate(),
            Err(TerminalSizeError::RowsOutOfRange {
                rows: 32_768,
                maximum: 32_767,
            })
        );
    }

    #[test]
    fn input_is_bounded_by_chunk_bytes_and_total_bytes_before_copying() {
        let (write_started, wait_for_write) = bounded(1);
        let (release_write, write_release) = bounded(1);
        let writer_dropped = Arc::new(AtomicBool::new(false));
        let runtime = blocking_fake_runtime(
            BlockingWriter {
                started: write_started,
                release: write_release,
                dropped: Arc::clone(&writer_dropped),
            },
            None,
            None,
        );
        let mut session = spawn_fake(runtime.backend);
        let chunk = vec![b'x'; MAX_INPUT_CHUNK_BYTES];

        assert_eq!(
            session.try_send_input(&vec![b'x'; MAX_INPUT_CHUNK_BYTES + 1]),
            Err(InputError::ChunkTooLarge {
                bytes: MAX_INPUT_CHUNK_BYTES + 1,
                maximum: MAX_INPUT_CHUNK_BYTES,
            })
        );
        session.try_send_input(&chunk).unwrap();
        wait_for_write.recv_timeout(Duration::from_secs(1)).unwrap();
        for _ in 1..(MAX_QUEUED_INPUT_BYTES / MAX_INPUT_CHUNK_BYTES) {
            session.try_send_input(&chunk).unwrap();
        }
        assert_eq!(
            session.try_send_input(b"x"),
            Err(InputError::ByteQueueFull {
                queued: MAX_QUEUED_INPUT_BYTES,
                requested: 1,
                maximum: MAX_QUEUED_INPUT_BYTES,
            })
        );

        release_write.send(()).unwrap();
        session.shutdown().unwrap();
    }

    #[test]
    fn input_is_also_bounded_by_chunk_count() {
        let (write_started, wait_for_write) = bounded(1);
        let (release_write, write_release) = bounded(1);
        let runtime = blocking_fake_runtime(
            BlockingWriter {
                started: write_started,
                release: write_release,
                dropped: Arc::new(AtomicBool::new(false)),
            },
            None,
            None,
        );
        let mut session = spawn_fake(runtime.backend);

        session.try_send_input(b"x").unwrap();
        wait_for_write.recv_timeout(Duration::from_secs(1)).unwrap();
        for _ in 0..INPUT_QUEUE_CHUNKS {
            session.try_send_input(b"x").unwrap();
        }
        assert_eq!(
            session.try_send_input(b"x"),
            Err(InputError::ChunkQueueFull {
                maximum: INPUT_QUEUE_CHUNKS,
            })
        );

        release_write.send(()).unwrap();
        session.shutdown().unwrap();
    }

    #[test]
    fn shutdown_and_drop_do_not_wait_for_blocking_lifecycle_cleanup() {
        let (drop_started, wait_for_drop) = bounded(1);
        let (release_drop, drop_release) = bounded(1);
        let runtime = blocking_fake_runtime(
            TrackingWriter(Arc::new(AtomicBool::new(false))),
            Some(drop_started),
            Some(drop_release),
        );
        let killed = Arc::clone(&runtime.killed);
        let waited = Arc::clone(&runtime.waited);
        let mut session = spawn_fake(runtime.backend);

        let started = Instant::now();
        session.shutdown().unwrap();
        assert!(started.elapsed() < Duration::from_millis(100));
        wait_for_drop.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(killed.load(Ordering::Acquire));
        assert!(waited.load(Ordering::Acquire));
        release_drop.send(()).unwrap();

        let drop_started = Instant::now();
        drop(session);
        assert!(drop_started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn lifecycle_joins_every_worker_before_reporting_the_first_panic() {
        let writer_dropped = Arc::new(AtomicBool::new(false));
        let runtime = fake_runtime(
            PanicReader,
            TrackingWriter(Arc::clone(&writer_dropped)),
            None,
            None,
        );
        let master = Arc::clone(&runtime.master);
        let killed = Arc::clone(&runtime.killed);
        let waited = Arc::clone(&runtime.waited);
        let mut session = spawn_fake(runtime.backend);

        let error = poll_until_error(&mut session);

        assert!(error.to_string().contains("shell output worker"));
        assert!(writer_dropped.load(Ordering::Acquire));
        assert!(master.dropped.load(Ordering::Acquire));
        assert!(killed.load(Ordering::Acquire));
        assert!(waited.load(Ordering::Acquire));
    }

    #[test]
    fn resize_validates_synchronously_and_executes_on_lifecycle_worker() {
        let runtime =
            blocking_fake_runtime(TrackingWriter(Arc::new(AtomicBool::new(false))), None, None);
        let master = Arc::clone(&runtime.master);
        let mut session = spawn_fake(runtime.backend);

        let error = session.resize(TerminalSize::new(0, 24)).unwrap_err();
        assert_eq!(
            error.terminal_size_error(),
            Some(&TerminalSizeError::ZeroColumns)
        );
        session.resize(TerminalSize::new(120, 40)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while master.resized.lock().unwrap().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(master.resized.lock().unwrap()[0].cols, 120);

        session.shutdown().unwrap();
    }
}
