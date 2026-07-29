//! Sandboxed, cooperatively scheduled Lua automation.
//!
//! Lua code cannot touch application state. It sees immutable panel snapshots and
//! emits typed [`HostRequest`] values for the composition root to validate and run.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    error::Error,
    fmt,
    rc::Rc,
    time::{Duration, Instant},
};

use mlua::{
    Error as LuaError, Function, HookTriggers, Lua, LuaOptions, RegistryKey, StdLib,
    String as LuaString, Table, Thread, ThreadStatus, Value, VmState,
};

const API_NAME: &str = "aardvark";

#[derive(Clone, Debug)]
pub struct Limits {
    pub memory_bytes: usize,
    pub instructions_per_callback: u32,
    pub callback_time: Duration,
    pub max_pending_callbacks: usize,
    pub max_requests_per_callback: usize,
    pub max_registered_commands: usize,
    pub max_event_handlers: usize,
    pub max_modules: usize,
    pub max_module_source_bytes: usize,
    pub max_total_module_source_bytes: usize,
    pub max_script_source_bytes: usize,
    pub max_snapshot_entries: usize,
    pub max_snapshot_bytes: usize,
    pub max_operation_entries: usize,
    pub max_prompt_bytes: usize,
    pub max_progress_label_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_bytes: 8 * 1024 * 1024,
            instructions_per_callback: 250_000,
            callback_time: Duration::from_millis(25),
            max_pending_callbacks: 32,
            max_requests_per_callback: 64,
            max_registered_commands: 128,
            max_event_handlers: 128,
            max_modules: 32,
            max_module_source_bytes: 256 * 1024,
            max_total_module_source_bytes: 512 * 1024,
            max_script_source_bytes: 512 * 1024,
            max_snapshot_entries: 10_000,
            max_snapshot_bytes: 2 * 1024 * 1024,
            max_operation_entries: 10_000,
            max_prompt_bytes: 4096,
            max_progress_label_bytes: 256,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Panel {
    Left,
    Right,
}

impl Panel {
    fn parse(value: &str) -> mlua::Result<Self> {
        match value {
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            _ => Err(LuaError::runtime("panel must be 'left' or 'right'")),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Copy,
    Move,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EntrySnapshot {
    pub name: String,
    pub kind: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PanelSnapshot {
    /// Host-issued version. The host rejects requests whose version is stale.
    pub generation: u64,
    pub location: String,
    pub entries: Vec<EntrySnapshot>,
    /// One-based index, matching the Lua interface.
    pub cursor: Option<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApplicationSnapshot {
    pub active: Panel,
    pub left: PanelSnapshot,
    pub right: PanelSnapshot,
}

impl ApplicationSnapshot {
    fn panel(&self, panel: Panel) -> &PanelSnapshot {
        match panel {
            Panel::Left => &self.left,
            Panel::Right => &self.right,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostRequest {
    FileOperation {
        operation: Operation,
        source: Panel,
        destination: Panel,
        /// Snapshot generation that the host must compare before dispatch.
        source_generation: u64,
        destination_generation: u64,
        /// One-based snapshot indices. Scripts never manufacture provider IDs.
        entries: Vec<usize>,
    },
    Prompt {
        id: RequestId,
        task: TaskId,
        script: String,
        message: String,
    },
    Progress {
        label: String,
        completed: u64,
        total: u64,
    },
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RequestId(u64);

impl RequestId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TaskId(u64);

impl TaskId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptResponse {
    Confirmed(bool),
    Text(String),
    Cancelled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeEvent {
    Named(String),
    OperationProgress { completed: u64, total: u64 },
    OperationCompleted,
    OperationFailed(String),
}

impl RuntimeEvent {
    fn name(&self) -> &str {
        match self {
            Self::Named(name) => name,
            Self::OperationProgress { .. } => "operation.progress",
            Self::OperationCompleted => "operation.completed",
            Self::OperationFailed(_) => "operation.failed",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiagnosticKind {
    Load,
    Runtime,
    ResourceLimit,
    Cancelled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub script: String,
    pub kind: DiagnosticKind,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LoadError {
    InvalidName,
    DuplicateScript(String),
    DuplicateCommand(String),
    DuplicateModule(String),
    ModulesLocked,
    Lua(String),
    ResourceLimit(String),
}

impl fmt::Display for LoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName => formatter.write_str("script name must not be empty"),
            Self::DuplicateScript(name) => write!(formatter, "script '{name}' is already loaded"),
            Self::DuplicateCommand(name) => {
                write!(formatter, "command '{name}' is already registered")
            }
            Self::DuplicateModule(name) => {
                write!(formatter, "module '{name}' is already registered")
            }
            Self::ModulesLocked => {
                formatter.write_str("host modules must be registered before scripts are loaded")
            }
            Self::Lua(error) => formatter.write_str(error),
            Self::ResourceLimit(error) => formatter.write_str(error),
        }
    }
}

impl Error for LoadError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InvokeError {
    UnknownCommand(String),
    ScriptDisabled(String),
    QueueFull(String),
    Lua(String),
}

impl fmt::Display for InvokeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCommand(name) => write!(formatter, "unknown script command '{name}'"),
            Self::ScriptDisabled(name) => write!(formatter, "script '{name}' is disabled"),
            Self::QueueFull(name) => write!(formatter, "script '{name}' callback queue is full"),
            Self::Lua(error) => formatter.write_str(error),
        }
    }
}

impl Error for InvokeError {}

#[derive(Default)]
struct Bridge {
    snapshot: RefCell<Option<Rc<ApplicationSnapshot>>>,
    requests: RefCell<Vec<HostRequest>>,
    current_task: Cell<Option<TaskId>>,
    waiting_prompt: Cell<Option<RequestId>>,
    next_request: Rc<Cell<u64>>,
    script_name: String,
    max_requests: usize,
}

struct Script {
    lua: Lua,
    registrations: Rc<RefCell<Registrations>>,
    tasks: VecDeque<Task>,
    disabled: bool,
}

struct Task {
    id: TaskId,
    thread: RegistryKey,
    snapshot: Rc<ApplicationSnapshot>,
    waiting_prompt: Option<RequestId>,
    response: Option<PromptResponse>,
}

/// Owns isolated Lua states and runs at most one coroutine step per [`tick`](Self::tick).
pub struct Runtime {
    limits: Limits,
    scripts: BTreeMap<String, Script>,
    commands: BTreeMap<String, String>,
    modules: BTreeMap<String, String>,
    next_task: u64,
    next_request: Rc<Cell<u64>>,
    last_script: Option<String>,
    diagnostics: Vec<Diagnostic>,
}

impl Runtime {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            scripts: BTreeMap::new(),
            commands: BTreeMap::new(),
            modules: BTreeMap::new(),
            next_task: 1,
            next_request: Rc::new(Cell::new(1)),
            last_script: None,
            diagnostics: Vec::new(),
        }
    }

    /// Adds a host-reviewed Lua module available as `aardvark.module(name)`.
    ///
    /// Modules must be installed before scripts so every isolated state sees
    /// the same deterministic module set.
    pub fn add_module(
        &mut self,
        name: impl Into<String>,
        source: impl Into<String>,
    ) -> Result<(), LoadError> {
        if !self.scripts.is_empty() {
            return Err(LoadError::ModulesLocked);
        }
        let name = name.into();
        validate_identifier(&name).map_err(map_load_error)?;
        if self.modules.len() >= self.limits.max_modules {
            return Err(LoadError::ResourceLimit(
                "host module count limit exceeded".to_owned(),
            ));
        }
        let source = source.into();
        if source.len() > self.limits.max_module_source_bytes {
            return Err(LoadError::ResourceLimit(format!(
                "host module '{name}' source limit exceeded"
            )));
        }
        if self.modules.contains_key(&name) {
            return Err(LoadError::DuplicateModule(name));
        }
        let total = self
            .modules
            .values()
            .try_fold(source.len(), |total, module| {
                total.checked_add(module.len())
            })
            .ok_or_else(|| LoadError::ResourceLimit("host module source limit exceeded".into()))?;
        if total > self.limits.max_total_module_source_bytes {
            return Err(LoadError::ResourceLimit(
                "host module source limit exceeded".to_owned(),
            ));
        }
        self.modules.insert(name, source);
        Ok(())
    }

    pub fn load(&mut self, name: impl Into<String>, source: &str) -> Result<(), LoadError> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err(LoadError::InvalidName);
        }
        if self.scripts.contains_key(&name) {
            return Err(LoadError::DuplicateScript(name));
        }
        if source.len() > self.limits.max_script_source_bytes {
            return Err(LoadError::ResourceLimit(format!(
                "script '{name}' source limit exceeded"
            )));
        }

        let (lua, bridge, safe_yield) =
            make_lua(&name, Rc::clone(&self.next_request), &self.limits).map_err(map_load_error)?;
        let registrations = Rc::new(RefCell::new(Registrations::default()));
        install_api(
            &lua,
            Rc::clone(&bridge),
            Rc::clone(&registrations),
            &self.modules,
            &self.limits,
            safe_yield,
        )
        .map_err(map_load_error)?;
        run_limited(&lua, &self.limits, || {
            lua.load(source).set_name(&name).exec()
        })
        .map_err(map_load_error)?;

        for command in registrations.borrow().commands.keys() {
            if self.commands.contains_key(command) {
                return Err(LoadError::DuplicateCommand(command.clone()));
            }
        }
        for command in registrations.borrow().commands.keys() {
            self.commands.insert(command.clone(), name.clone());
        }
        self.scripts.insert(
            name,
            Script {
                lua,
                registrations,
                tasks: VecDeque::new(),
                disabled: false,
            },
        );
        Ok(())
    }

    pub fn commands(&self) -> impl Iterator<Item = &str> {
        self.commands.keys().map(String::as_str)
    }

    pub fn unload(&mut self, name: &str) -> usize {
        let Some(mut script) = self.scripts.remove(name) else {
            return 0;
        };
        self.commands.retain(|_, owner| owner != name);
        let cancelled = script.tasks.len();
        for task in script.tasks.drain(..) {
            self.diagnostics.push(Diagnostic {
                script: name.to_owned(),
                kind: DiagnosticKind::Cancelled,
                message: format!("task {} cancelled by script reload", task.id.get()),
            });
        }
        cancelled
    }

    pub fn is_enabled(&self, script: &str) -> bool {
        self.scripts
            .get(script)
            .is_some_and(|script| !script.disabled)
    }

    pub fn invoke(
        &mut self,
        command: &str,
        snapshot: ApplicationSnapshot,
    ) -> Result<TaskId, InvokeError> {
        let script_name = self
            .commands
            .get(command)
            .ok_or_else(|| InvokeError::UnknownCommand(command.to_owned()))?
            .clone();
        let script = self
            .scripts
            .get_mut(&script_name)
            .expect("command owner always exists");
        if script.disabled {
            return Err(InvokeError::ScriptDisabled(script_name));
        }
        let registrations = script.registrations.borrow();
        let function = script
            .lua
            .registry_value::<Function>(
                registrations
                    .commands
                    .get(command)
                    .expect("registered command always has a callback"),
            )
            .map_err(|error| InvokeError::Lua(error.to_string()))?;
        drop(registrations);
        validate_snapshot(&snapshot, &self.limits)
            .map_err(|error| InvokeError::Lua(error.to_string()))?;
        queue_task(
            script,
            function,
            Rc::new(snapshot),
            &mut self.next_task,
            self.limits.max_pending_callbacks,
        )
        .map_err(|error| match error {
            QueueError::Full => InvokeError::QueueFull(script_name),
            QueueError::Lua(error) => InvokeError::Lua(error),
        })
    }

    pub fn emit(&mut self, event: RuntimeEvent, snapshot: ApplicationSnapshot) {
        if let Err(error) = validate_snapshot(&snapshot, &self.limits) {
            self.diagnostics.push(Diagnostic {
                script: "<event>".to_owned(),
                kind: DiagnosticKind::ResourceLimit,
                message: error.to_string(),
            });
            return;
        }
        let snapshot = Rc::new(snapshot);
        for (name, script) in &mut self.scripts {
            if script.disabled {
                continue;
            }
            let registrations = script.registrations.borrow();
            let callbacks = registrations
                .events
                .get(event.name())
                .map_or_else(Vec::new, |keys| {
                    keys.iter()
                        .filter_map(|key| script.lua.registry_value::<Function>(key).ok())
                        .collect()
                });
            drop(registrations);
            for callback in callbacks {
                if queue_task(
                    script,
                    callback,
                    Rc::clone(&snapshot),
                    &mut self.next_task,
                    self.limits.max_pending_callbacks,
                )
                .is_err()
                {
                    disable(
                        name,
                        script,
                        &mut self.diagnostics,
                        DiagnosticKind::ResourceLimit,
                        "callback queue limit exceeded".to_owned(),
                    );
                    break;
                }
            }
        }
    }

    /// Resumes one pending coroutine step and returns the host requests it emitted.
    pub fn tick(&mut self) -> Vec<HostRequest> {
        let ready = |script: &&Script| {
            !script.disabled
                && script
                    .tasks
                    .iter()
                    .any(|task| task.waiting_prompt.is_none() || task.response.is_some())
        };
        let name = self
            .last_script
            .as_ref()
            .and_then(|last| {
                self.scripts
                    .iter()
                    .filter(|(name, _)| *name > last)
                    .find(|(_, script)| ready(script))
                    .map(|(name, _)| name.clone())
            })
            .or_else(|| {
                self.scripts
                    .iter()
                    .find(|(_, script)| ready(script))
                    .map(|(name, _)| name.clone())
            });
        let Some(name) = name else {
            return Vec::new();
        };
        self.last_script = Some(name.clone());
        let script = self.scripts.get_mut(&name).expect("script exists");
        let Some(position) = script
            .tasks
            .iter()
            .position(|task| task.waiting_prompt.is_none() || task.response.is_some())
        else {
            return Vec::new();
        };
        let Some(task) = script.tasks.remove(position) else {
            return Vec::new();
        };
        let thread = match script.lua.registry_value::<Thread>(&task.thread) {
            Ok(thread) => thread,
            Err(error) => {
                disable(
                    &name,
                    script,
                    &mut self.diagnostics,
                    DiagnosticKind::Runtime,
                    error.to_string(),
                );
                return Vec::new();
            }
        };
        match bridge(&script.lua) {
            Ok(bridge) => {
                bridge.snapshot.replace(Some(Rc::clone(&task.snapshot)));
                bridge.current_task.set(Some(task.id));
                bridge.waiting_prompt.set(None);
            }
            Err(error) => {
                disable(
                    &name,
                    script,
                    &mut self.diagnostics,
                    DiagnosticKind::Runtime,
                    error.to_string(),
                );
                return Vec::new();
            }
        };
        let result = run_thread_limited(&thread, &self.limits, task.response.as_ref());
        let requests = match bridge(&script.lua) {
            Ok(bridge) => {
                let mut pending = bridge.requests.borrow_mut();
                pending.drain(..).collect()
            }
            Err(error) => {
                disable(
                    &name,
                    script,
                    &mut self.diagnostics,
                    DiagnosticKind::Runtime,
                    error.to_string(),
                );
                return Vec::new();
            }
        };
        match result {
            Ok(_) if thread.status() == ThreadStatus::Resumable => {
                let mut task = task;
                task.response = None;
                task.waiting_prompt = bridge(&script.lua)
                    .ok()
                    .and_then(|bridge| bridge.waiting_prompt.get());
                script.tasks.push_back(task);
            }
            Ok(_) => {}
            Err(error) => {
                let kind = classify_error(&error);
                disable(
                    &name,
                    script,
                    &mut self.diagnostics,
                    kind,
                    error.to_string(),
                );
                return Vec::new();
            }
        }
        requests
    }

    pub fn cancel(&mut self, id: TaskId) -> bool {
        for (name, script) in &mut self.scripts {
            if let Some(position) = script.tasks.iter().position(|task| task.id == id) {
                script.tasks.remove(position);
                self.diagnostics.push(Diagnostic {
                    script: name.clone(),
                    kind: DiagnosticKind::Cancelled,
                    message: format!("task {} cancelled", id.get()),
                });
                return true;
            }
        }
        false
    }

    pub fn respond_prompt(&mut self, id: RequestId, response: PromptResponse) -> bool {
        for (name, script) in &mut self.scripts {
            if let Some(position) = script
                .tasks
                .iter()
                .position(|task| task.waiting_prompt == Some(id) && task.response.is_none())
            {
                if response == PromptResponse::Cancelled {
                    let task = script
                        .tasks
                        .remove(position)
                        .expect("prompt task position is valid");
                    self.diagnostics.push(Diagnostic {
                        script: name.clone(),
                        kind: DiagnosticKind::Cancelled,
                        message: format!("task {} prompt cancelled", task.id.get()),
                    });
                } else if let Some(task) = script.tasks.get_mut(position) {
                    task.response = Some(response);
                }
                return true;
            }
        }
        false
    }

    pub fn cancel_all(&mut self) -> usize {
        let mut cancelled = 0;
        for (name, script) in &mut self.scripts {
            for task in script.tasks.drain(..) {
                self.diagnostics.push(Diagnostic {
                    script: name.clone(),
                    kind: DiagnosticKind::Cancelled,
                    message: format!("task {} cancelled", task.id.get()),
                });
                cancelled += 1;
            }
        }
        cancelled
    }

    pub fn contains_task(&self, id: TaskId) -> bool {
        self.scripts
            .values()
            .any(|script| script.tasks.iter().any(|task| task.id == id))
    }

    pub fn has_pending_work(&self) -> bool {
        self.scripts
            .values()
            .any(|script| !script.disabled && !script.tasks.is_empty())
    }

    pub fn take_diagnostics(&mut self) -> Vec<Diagnostic> {
        std::mem::take(&mut self.diagnostics)
    }
}

#[derive(Default)]
struct Registrations {
    commands: BTreeMap<String, RegistryKey>,
    events: BTreeMap<String, Vec<RegistryKey>>,
}

enum QueueError {
    Full,
    Lua(String),
}

fn queue_task(
    script: &mut Script,
    function: Function,
    snapshot: Rc<ApplicationSnapshot>,
    next_task: &mut u64,
    limit: usize,
) -> Result<TaskId, QueueError> {
    if script.tasks.len() >= limit {
        return Err(QueueError::Full);
    }
    let thread = script
        .lua
        .create_thread(function)
        .and_then(|thread| script.lua.create_registry_value(thread))
        .map_err(|error| QueueError::Lua(error.to_string()))?;
    let id = TaskId(*next_task);
    *next_task = next_task
        .checked_add(1)
        .ok_or_else(|| QueueError::Lua("task identifier space exhausted".to_owned()))?;
    script.tasks.push_back(Task {
        id,
        thread,
        snapshot,
        waiting_prompt: None,
        response: None,
    });
    Ok(id)
}

fn make_lua(
    script_name: &str,
    next_request: Rc<Cell<u64>>,
    limits: &Limits,
) -> mlua::Result<(Lua, Rc<Bridge>, RegistryKey)> {
    // Load coroutine only long enough to retain its yield primitive. Scripts
    // cannot create or resume nested threads, which ensures every runnable
    // thread is owned and hooked by the host scheduler.
    let libraries = StdLib::COROUTINE;
    let lua = Lua::new_with(libraries, LuaOptions::default())?;
    lua.set_memory_limit(limits.memory_bytes)?;
    let safe_yield = lua
        .globals()
        .get::<Table>("coroutine")?
        .get::<Function>("yield")
        .and_then(|function| lua.create_registry_value(function))?;
    lua.globals().set("coroutine", Value::Nil)?;
    // These file-reading helpers belong to Lua's base library, not `io`.
    lua.globals().set("dofile", Value::Nil)?;
    lua.globals().set("loadfile", Value::Nil)?;
    lua.globals().set("load", Value::Nil)?;
    lua.globals().set("collectgarbage", Value::Nil)?;
    // Hook failures must not be catchable and retried forever by user code.
    lua.globals().set("pcall", Value::Nil)?;
    lua.globals().set("xpcall", Value::Nil)?;
    // Numeric parsing is a variable-time C operation over user-controlled
    // strings. Host-reviewed modules can provide bounded alternatives.
    lua.globals().set("tonumber", Value::Nil)?;
    lua.globals().set("require", Value::Nil)?;
    // Scripts report through host-owned diagnostics/progress, never the TUI's
    // stdout/stderr streams.
    lua.globals().set("print", Value::Nil)?;
    lua.globals().set("warn", Value::Nil)?;
    let bridge = Rc::new(Bridge {
        snapshot: RefCell::new(None),
        requests: RefCell::new(Vec::new()),
        current_task: Cell::new(None),
        waiting_prompt: Cell::new(None),
        next_request,
        script_name: script_name.to_owned(),
        max_requests: limits.max_requests_per_callback,
    });
    lua.set_app_data(Rc::clone(&bridge));
    Ok((lua, bridge, safe_yield))
}

fn bridge(lua: &Lua) -> mlua::Result<Rc<Bridge>> {
    lua.app_data_ref::<Rc<Bridge>>()
        .map(|bridge| Rc::clone(&bridge))
        .ok_or_else(|| LuaError::runtime("host bridge is unavailable"))
}

fn install_api(
    lua: &Lua,
    host_bridge: Rc<Bridge>,
    registrations: Rc<RefCell<Registrations>>,
    modules: &BTreeMap<String, String>,
    limits: &Limits,
    safe_yield: RegistryKey,
) -> mlua::Result<()> {
    let api = lua.create_table()?;

    let module_loaders = lua.create_table()?;
    let module_cache = lua.create_table()?;
    for (name, source) in modules {
        let loader = lua
            .load(source)
            .set_name(format!("@aardvark-module:{name}"))
            .into_function()?;
        module_loaders.set(name.as_str(), loader)?;
    }
    api.set(
        "module",
        lua.create_function(move |_, name: String| {
            let cached: Value = module_cache.get(name.as_str())?;
            if !matches!(cached, Value::Nil) {
                return Ok(cached);
            }
            let loader: Option<Function> = module_loaders.get(name.as_str())?;
            let loader =
                loader.ok_or_else(|| LuaError::runtime(format!("unknown host module '{name}'")))?;
            let value: Value = loader.call(())?;
            if matches!(value, Value::Nil) {
                return Err(LuaError::runtime(format!(
                    "host module '{name}' returned nil"
                )));
            }
            module_cache.set(name, value.clone())?;
            Ok(value)
        })?,
    )?;

    let command_registrations = Rc::clone(&registrations);
    let command_limit = limits.max_registered_commands;
    api.set(
        "register_command",
        lua.create_function(move |lua, (name, callback): (String, Function)| {
            validate_command(&name)?;
            let mut registrations = command_registrations.borrow_mut();
            if registrations.commands.len() >= command_limit {
                return Err(LuaError::runtime("command registration limit exceeded"));
            }
            if registrations.commands.contains_key(&name) {
                return Err(LuaError::runtime("duplicate command in script"));
            }
            let callback = lua.create_registry_value(callback)?;
            registrations.commands.insert(name, callback);
            Ok(())
        })?,
    )?;

    let event_registrations = registrations;
    let event_limit = limits.max_event_handlers;
    api.set(
        "on",
        lua.create_function(move |lua, (name, callback): (String, Function)| {
            validate_identifier(&name)?;
            let mut registrations = event_registrations.borrow_mut();
            let registered = registrations.events.values().map(Vec::len).sum::<usize>();
            if registered >= event_limit {
                return Err(LuaError::runtime(
                    "event handler registration limit exceeded",
                ));
            }
            let callback = lua.create_registry_value(callback)?;
            registrations.events.entry(name).or_default().push(callback);
            Ok(())
        })?,
    )?;

    api.set(
        "panel",
        lua.create_function(move |lua, panel: String| {
            let panel = Panel::parse(&panel)?;
            let snapshot = host_bridge.snapshot.borrow().clone().ok_or_else(|| {
                LuaError::runtime("panel snapshots are only available in callbacks")
            })?;
            panel_table(lua, snapshot.panel(panel))
        })?,
    )?;

    let operation_bridge = bridge(lua)?;
    let operation_entry_limit = limits.max_operation_entries;
    api.set(
        "start_operation",
        lua.create_function(
            move |_,
                  (operation, source, destination, entries): (
                LuaString,
                LuaString,
                LuaString,
                Table,
            )| {
                let operation = match operation.to_str()?.as_ref() {
                    "copy" => Operation::Copy,
                    "move" => Operation::Move,
                    _ => return Err(LuaError::runtime("operation must be 'copy' or 'move'")),
                };
                let source = Panel::parse(source.to_str()?.as_ref())?;
                let destination = Panel::parse(destination.to_str()?.as_ref())?;
                if source == destination {
                    return Err(LuaError::runtime(
                        "source and destination panels must differ",
                    ));
                }
                let snapshot = operation_bridge.snapshot.borrow().clone().ok_or_else(|| {
                    LuaError::runtime("operations are only available in callbacks")
                })?;
                let source_snapshot = snapshot.panel(source);
                let destination_snapshot = snapshot.panel(destination);
                let entry_count = entries.raw_len();
                if entry_count == 0 || entry_count > operation_entry_limit {
                    return Err(LuaError::runtime("operation entry count limit exceeded"));
                }
                let entries: Vec<usize> = entries
                    .sequence_values()
                    .collect::<mlua::Result<Vec<_>>>()?;
                if entries.len() != entry_count
                    || entries
                        .iter()
                        .any(|index| *index == 0 || *index > source_snapshot.entries.len())
                {
                    return Err(LuaError::runtime(
                        "entry index is outside the panel snapshot",
                    ));
                }
                push_request(
                    &operation_bridge,
                    HostRequest::FileOperation {
                        operation,
                        source,
                        destination,
                        source_generation: source_snapshot.generation,
                        destination_generation: destination_snapshot.generation,
                        entries,
                    },
                )?;
                Ok(())
            },
        )?,
    )?;

    let prompt_bridge = bridge(lua)?;
    let prompt_limit = limits.max_prompt_bytes;
    let request_prompt = lua.create_function(move |_, message: LuaString| {
        if message.as_bytes().len() > prompt_limit {
            return Err(LuaError::runtime("prompt is too long"));
        }
        let message = message.to_str()?.to_owned();
        if prompt_bridge.waiting_prompt.get().is_some() {
            return Err(LuaError::runtime("task already has a pending prompt"));
        }
        let task = prompt_bridge
            .current_task
            .get()
            .ok_or_else(|| LuaError::runtime("prompts are only available in callbacks"))?;
        let raw = prompt_bridge.next_request.get();
        let next = raw
            .checked_add(1)
            .ok_or_else(|| LuaError::runtime("prompt identifier space exhausted"))?;
        let id = RequestId(raw);
        prompt_bridge.next_request.set(next);
        prompt_bridge.waiting_prompt.set(Some(id));
        push_request(
            &prompt_bridge,
            HostRequest::Prompt {
                id,
                task,
                script: prompt_bridge.script_name.clone(),
                message,
            },
        )?;
        Ok(id.get())
    })?;
    let yield_function = lua.registry_value::<Function>(&safe_yield)?;
    let prompt_wrapper = lua
        .load(
            "local request, yield = ...; return function(message) \
             local id = request(message); return yield(id) end",
        )
        .call::<Function>((request_prompt, yield_function))?;
    api.set("prompt", prompt_wrapper)?;

    let progress_bridge = bridge(lua)?;
    let progress_limit = limits.max_progress_label_bytes;
    api.set(
        "progress",
        lua.create_function(move |_, (label, completed, total): (LuaString, u64, u64)| {
            if completed > total || label.as_bytes().len() > progress_limit {
                return Err(LuaError::runtime("invalid progress report"));
            }
            let label = label.to_str()?.to_owned();
            push_request(
                &progress_bridge,
                HostRequest::Progress {
                    label,
                    completed,
                    total,
                },
            )?;
            Ok(())
        })?,
    )?;

    api.set("yield", lua.registry_value::<Function>(&safe_yield)?)?;
    lua.globals().set(API_NAME, api)?;
    Ok(())
}

fn panel_table(lua: &Lua, snapshot: &PanelSnapshot) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    table.set("generation", snapshot.generation)?;
    table.set("location", snapshot.location.clone())?;
    table.set("cursor", snapshot.cursor)?;
    let entries = lua.create_table_with_capacity(snapshot.entries.len(), 0)?;
    for (index, entry) in snapshot.entries.iter().enumerate() {
        let value = lua.create_table()?;
        value.set("name", entry.name.clone())?;
        value.set("kind", entry.kind.clone())?;
        value.set("selected", entry.selected)?;
        entries.set(index + 1, value)?;
    }
    table.set("entries", entries)?;
    Ok(table)
}

fn validate_identifier(name: &str) -> mlua::Result<()> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(LuaError::runtime("invalid command or event name"));
    }
    Ok(())
}

fn validate_command(name: &str) -> mlua::Result<()> {
    validate_identifier(name)?;
    if !name.starts_with("script.") || name.len() == "script.".len() {
        return Err(LuaError::runtime(
            "script command names must start with 'script.'",
        ));
    }
    Ok(())
}

fn run_limited<T>(
    lua: &Lua,
    limits: &Limits,
    callback: impl FnOnce() -> mlua::Result<T>,
) -> mlua::Result<T> {
    let deadline = Instant::now() + limits.callback_time;
    let remaining = Rc::new(Cell::new(limits.instructions_per_callback));
    let hook_remaining = Rc::clone(&remaining);
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(1_000),
        move |_, _| {
            let current = hook_remaining.get();
            if current < 1_000 || Instant::now() >= deadline {
                Err(LuaError::runtime("script resource limit exceeded"))
            } else {
                hook_remaining.set(current - 1_000);
                Ok(VmState::Continue)
            }
        },
    )?;
    let result = callback();
    lua.remove_hook();
    result
}

fn run_thread_limited(
    thread: &Thread,
    limits: &Limits,
    response: Option<&PromptResponse>,
) -> mlua::Result<Value> {
    let deadline = Instant::now() + limits.callback_time;
    let remaining = Rc::new(Cell::new(limits.instructions_per_callback));
    let hook_remaining = Rc::clone(&remaining);
    thread.set_hook(
        HookTriggers::new().every_nth_instruction(1_000),
        move |_, _| {
            let current = hook_remaining.get();
            if current < 1_000 || Instant::now() >= deadline {
                Err(LuaError::runtime("script resource limit exceeded"))
            } else {
                hook_remaining.set(current - 1_000);
                Ok(VmState::Continue)
            }
        },
    )?;
    let result = match response {
        None => thread.resume::<Value>(Value::Nil),
        Some(PromptResponse::Confirmed(value)) => thread.resume::<Value>(*value),
        Some(PromptResponse::Text(value)) => thread.resume::<Value>(value.clone()),
        Some(PromptResponse::Cancelled) => thread.resume::<Value>(Value::Nil),
    };
    thread.remove_hook();
    result
}

fn push_request(bridge: &Bridge, request: HostRequest) -> mlua::Result<()> {
    let mut requests = bridge.requests.borrow_mut();
    if requests.len() >= bridge.max_requests {
        return Err(LuaError::runtime("host request limit exceeded"));
    }
    requests.push(request);
    Ok(())
}

fn validate_snapshot(snapshot: &ApplicationSnapshot, limits: &Limits) -> mlua::Result<()> {
    let entry_count = snapshot
        .left
        .entries
        .len()
        .checked_add(snapshot.right.entries.len())
        .ok_or_else(|| LuaError::runtime("snapshot entry limit exceeded"))?;
    if entry_count > limits.max_snapshot_entries {
        return Err(LuaError::runtime("snapshot entry limit exceeded"));
    }
    let mut bytes = snapshot
        .left
        .location
        .len()
        .checked_add(snapshot.right.location.len())
        .ok_or_else(|| LuaError::runtime("snapshot byte limit exceeded"))?;
    for entry in snapshot.left.entries.iter().chain(&snapshot.right.entries) {
        bytes = bytes
            .checked_add(entry.name.len())
            .and_then(|value| value.checked_add(entry.kind.len()))
            .ok_or_else(|| LuaError::runtime("snapshot byte limit exceeded"))?;
    }
    if bytes > limits.max_snapshot_bytes {
        return Err(LuaError::runtime("snapshot byte limit exceeded"));
    }
    Ok(())
}

fn classify_error(error: &LuaError) -> DiagnosticKind {
    let message = error.to_string();
    if message.contains("memory")
        || message.contains("resource limit")
        || message.contains("request limit")
    {
        DiagnosticKind::ResourceLimit
    } else {
        DiagnosticKind::Runtime
    }
}

fn map_load_error(error: LuaError) -> LoadError {
    let message = error.to_string();
    if classify_error(&error) == DiagnosticKind::ResourceLimit {
        LoadError::ResourceLimit(message)
    } else {
        LoadError::Lua(message)
    }
}

fn disable(
    name: &str,
    script: &mut Script,
    diagnostics: &mut Vec<Diagnostic>,
    kind: DiagnosticKind,
    message: String,
) {
    script.disabled = true;
    script.tasks.clear();
    diagnostics.push(Diagnostic {
        script: name.to_owned(),
        kind,
        message,
    });
}
