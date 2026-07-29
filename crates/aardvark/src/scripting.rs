use std::{
    collections::{HashMap, VecDeque},
    error::Error,
    fmt,
    fs::File,
    io::{self, Read},
    path::Path,
};

use aardvark_core::{
    application::{ApplicationState, Effect, FileOperationKind, PanelId},
    location::{EntryId, EntryKind},
};
use aardvark_scripting::{
    ApplicationSnapshot, Diagnostic, EntrySnapshot, HostRequest, InvokeError, Limits, Operation,
    Panel, PanelSnapshot, PromptResponse, RequestId, Runtime, RuntimeEvent, TaskId,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ScriptEffect {
    Application(Vec<Effect>),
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

#[derive(Debug)]
pub enum ScriptLoadError {
    Read {
        path: String,
        source: std::io::Error,
    },
    Load {
        path: String,
        source: aardvark_scripting::LoadError,
    },
    SourceTooLarge {
        path: String,
        limit: usize,
    },
}

impl fmt::Display for ScriptLoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => {
                write!(formatter, "could not read script {path}: {source}")
            }
            Self::Load { path, source } => {
                write!(formatter, "could not load script {path}: {source}")
            }
            Self::SourceTooLarge { path, limit } => {
                write!(
                    formatter,
                    "script {path} exceeds the {limit}-byte source limit"
                )
            }
        }
    }
}

impl Error for ScriptLoadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Load { source, .. } => Some(source),
            Self::SourceTooLarge { .. } => None,
        }
    }
}

struct CapturedPanel {
    panel: PanelId,
    location: String,
    entries: Vec<EntryId>,
    selected: Vec<bool>,
    cursor: Option<usize>,
}

/// Composition adapter between application-owned state and the isolated Lua runtime.
pub struct ScriptHost {
    runtime: Runtime,
    limits: Limits,
    next_generation: u64,
    snapshots: HashMap<u64, CapturedPanel>,
    current_generation: [Option<u64>; 2],
    pending_prompts: VecDeque<(RequestId, TaskId)>,
    startup_diagnostics: Vec<Diagnostic>,
}

impl ScriptHost {
    pub fn new(limits: Limits) -> Self {
        Self {
            runtime: Runtime::new(limits.clone()),
            limits,
            next_generation: 1,
            snapshots: HashMap::new(),
            current_generation: [None, None],
            pending_prompts: VecDeque::new(),
            startup_diagnostics: Vec::new(),
        }
    }

    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<(), ScriptLoadError> {
        let path = path.as_ref();
        let source = read_bounded(path, self.limits.max_script_source_bytes)?;
        self.runtime
            .load(path.display().to_string(), &source)
            .map_err(|source| ScriptLoadError::Load {
                path: path.display().to_string(),
                source,
            })
    }

    /// Loads one configured script without allowing its failure to abort startup.
    pub fn load_configured(&mut self, path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        match self.load(path) {
            Ok(()) => true,
            Err(error) => {
                self.startup_diagnostics.push(Diagnostic {
                    script: path.display().to_string(),
                    kind: aardvark_scripting::DiagnosticKind::Load,
                    message: error.to_string(),
                });
                false
            }
        }
    }

    pub fn reload(&mut self, path: impl AsRef<Path>) -> Result<(), ScriptLoadError> {
        let path = path.as_ref();
        self.runtime.unload(&path.display().to_string());
        self.pending_prompts
            .retain(|(_, task)| self.runtime.contains_task(*task));
        self.load(path)
    }

    pub fn commands(&self) -> impl Iterator<Item = &str> {
        self.runtime.commands()
    }

    pub fn invoke(
        &mut self,
        command: &str,
        application: &ApplicationState,
    ) -> Result<TaskId, InvokeError> {
        let snapshot = self.capture(application).map_err(InvokeError::Lua)?;
        self.runtime.invoke(command, snapshot)
    }

    pub fn emit(&mut self, event: RuntimeEvent, application: &ApplicationState) {
        match self.capture(application) {
            Ok(snapshot) => self.runtime.emit(event, snapshot),
            Err(message) => self.startup_diagnostics.push(Diagnostic {
                script: "<runtime>".to_owned(),
                kind: aardvark_scripting::DiagnosticKind::ResourceLimit,
                message,
            }),
        }
    }

    pub fn tick(&mut self, application: &mut ApplicationState) -> Vec<ScriptEffect> {
        if let Err(message) = self.refresh_current(application) {
            self.runtime.cancel_all();
            self.startup_diagnostics.push(Diagnostic {
                script: "<runtime>".to_owned(),
                kind: aardvark_scripting::DiagnosticKind::ResourceLimit,
                message,
            });
            return Vec::new();
        }
        self.runtime
            .tick()
            .into_iter()
            .filter_map(|request| self.resolve(request, application))
            .collect()
    }

    pub fn cancel(&mut self, task: TaskId) -> bool {
        let cancelled = self.runtime.cancel(task);
        if cancelled {
            self.pending_prompts
                .retain(|(_, pending_task)| *pending_task != task);
        }
        cancelled
    }

    pub fn cancel_all(&mut self) -> usize {
        self.pending_prompts.clear();
        self.runtime.cancel_all()
    }

    pub fn respond_prompt(&mut self, id: RequestId, response: PromptResponse) -> bool {
        let Some(position) = self
            .pending_prompts
            .iter()
            .position(|(pending, _)| *pending == id)
        else {
            return false;
        };
        if !self.runtime.respond_prompt(id, response) {
            self.pending_prompts.remove(position);
            return false;
        }
        self.pending_prompts.remove(position);
        true
    }

    pub fn next_prompt(&self) -> Option<RequestId> {
        self.pending_prompts.front().map(|(id, _)| *id)
    }

    pub fn take_diagnostics(&mut self) -> Vec<Diagnostic> {
        let mut diagnostics = std::mem::take(&mut self.startup_diagnostics);
        diagnostics.extend(self.runtime.take_diagnostics());
        diagnostics
    }

    fn capture(&mut self, application: &ApplicationState) -> Result<ApplicationSnapshot, String> {
        Ok(ApplicationSnapshot {
            active: panel(application.active_panel()),
            left: self.capture_panel(application, PanelId::Left)?,
            right: self.capture_panel(application, PanelId::Right)?,
        })
    }

    fn capture_panel(
        &mut self,
        application: &ApplicationState,
        panel_id: PanelId,
    ) -> Result<PanelSnapshot, String> {
        let model = application.panel(panel_id);
        let visible: Vec<_> = model.visible_entries().collect();
        let location = model
            .location()
            .display_name()
            .to_string_lossy()
            .into_owned();
        let entry_ids: Vec<_> = visible.iter().map(|entry| entry.id().clone()).collect();
        let selected: Vec<_> = visible
            .iter()
            .map(|entry| model.is_selected(entry.id()))
            .collect();
        let cursor = model.cursor_index().map(|index| index + 1);
        let generation = self.current_generation[panel_index(panel_id)]
            .filter(|generation| {
                self.snapshots.get(generation).is_some_and(|captured| {
                    captured.location == location
                        && captured.entries == entry_ids
                        && captured.selected == selected
                        && captured.cursor == cursor
                })
            })
            .unwrap_or(0);
        let generation = if generation == 0 {
            let generation = self.next_generation;
            self.next_generation = self
                .next_generation
                .checked_add(1)
                .ok_or_else(|| "snapshot generation space exhausted".to_owned())?;
            if let Some(previous) =
                self.current_generation[panel_index(panel_id)].replace(generation)
            {
                self.snapshots.remove(&previous);
            }
            self.snapshots.insert(
                generation,
                CapturedPanel {
                    panel: panel_id,
                    location: location.clone(),
                    entries: entry_ids,
                    selected: selected.clone(),
                    cursor,
                },
            );
            generation
        } else {
            generation
        };
        let entries = visible
            .iter()
            .zip(selected)
            .map(|(entry, selected)| EntrySnapshot {
                name: entry.name().to_string_lossy().into_owned(),
                kind: entry_kind(entry.kind()).to_owned(),
                selected,
            })
            .collect();
        Ok(PanelSnapshot {
            generation,
            location,
            entries,
            cursor,
        })
    }

    fn refresh_current(&mut self, application: &ApplicationState) -> Result<(), String> {
        self.capture_panel(application, PanelId::Left)?;
        self.capture_panel(application, PanelId::Right)?;
        Ok(())
    }

    fn resolve(
        &mut self,
        request: HostRequest,
        application: &mut ApplicationState,
    ) -> Option<ScriptEffect> {
        match request {
            HostRequest::FileOperation {
                operation,
                source,
                destination,
                source_generation,
                destination_generation,
                entries,
            } => {
                let source_panel = panel_id(source);
                let destination_panel = panel_id(destination);
                if destination_panel == source_panel {
                    return None;
                }
                if self.current_generation[panel_index(source_panel)] != Some(source_generation) {
                    return None;
                }
                if self.current_generation[panel_index(destination_panel)]
                    != Some(destination_generation)
                {
                    return None;
                }
                let captured = self.snapshots.get(&source_generation)?;
                if captured.panel != source_panel {
                    return None;
                }
                let entry_ids: Option<Vec<_>> = entries
                    .iter()
                    .map(|index| {
                        index
                            .checked_sub(1)
                            .and_then(|index| captured.entries.get(index))
                            .cloned()
                    })
                    .collect();
                let kind = match operation {
                    Operation::Copy => FileOperationKind::Copy,
                    Operation::Move => FileOperationKind::Move,
                };
                Some(ScriptEffect::Application(
                    application.request_file_operation(kind, source_panel, &entry_ids?),
                ))
            }
            HostRequest::Prompt {
                id,
                task,
                script,
                message,
            } => {
                self.pending_prompts.push_back((id, task));
                Some(ScriptEffect::Prompt {
                    id,
                    task,
                    script,
                    message,
                })
            }
            HostRequest::Progress {
                label,
                completed,
                total,
            } => Some(ScriptEffect::Progress {
                label,
                completed,
                total,
            }),
        }
    }
}

fn read_bounded(path: &Path, limit: usize) -> Result<String, ScriptLoadError> {
    let display = path.display().to_string();
    let file = File::open(path).map_err(|source| ScriptLoadError::Read {
        path: display.clone(),
        source,
    })?;
    if file
        .metadata()
        .map_err(|source| ScriptLoadError::Read {
            path: display.clone(),
            source,
        })?
        .len()
        > u64::try_from(limit).unwrap_or(u64::MAX)
    {
        return Err(ScriptLoadError::SourceTooLarge {
            path: display,
            limit,
        });
    }
    let read_limit = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    let mut bytes = Vec::with_capacity(limit.min(64 * 1024));
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(|source| ScriptLoadError::Read {
            path: display.clone(),
            source,
        })?;
    if bytes.len() > limit {
        return Err(ScriptLoadError::SourceTooLarge {
            path: display,
            limit,
        });
    }
    String::from_utf8(bytes).map_err(|error| ScriptLoadError::Read {
        path: display,
        source: io::Error::new(io::ErrorKind::InvalidData, error),
    })
}

fn panel(panel: PanelId) -> Panel {
    match panel {
        PanelId::Left => Panel::Left,
        PanelId::Right => Panel::Right,
    }
}

const fn panel_index(panel: PanelId) -> usize {
    match panel {
        PanelId::Left => 0,
        PanelId::Right => 1,
    }
}

fn panel_id(panel: Panel) -> PanelId {
    match panel {
        Panel::Left => PanelId::Left,
        Panel::Right => PanelId::Right,
    }
}

fn entry_kind(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::File => "file",
        EntryKind::Directory => "directory",
        EntryKind::Symlink => "symlink",
        EntryKind::Other => "other",
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use aardvark_core::{
        application::{ApplicationState, Command, Effect, Event, LocationSnapshot},
        location::{EntryKind, IdentityFactory},
    };
    use aardvark_scripting::{DiagnosticKind, Limits, PromptResponse};

    use super::{ScriptEffect, ScriptHost};

    fn snapshot(name: &str, with_entry: bool) -> LocationSnapshot {
        let identities = IdentityFactory::new("script-test").unwrap();
        let id = identities.location_from_bytes(name.as_bytes());
        let entries = with_entry
            .then(|| {
                identities
                    .entry_from_bytes(&id, b"entry", "entry.txt".into(), EntryKind::File)
                    .unwrap()
            })
            .into_iter()
            .collect();
        LocationSnapshot::new(id, name.into(), entries).unwrap()
    }

    #[test]
    fn configured_script_command_reaches_the_application_operation_seam() {
        let mut script = tempfile::NamedTempFile::new().unwrap();
        write!(
            script,
            r#"
            aardvark.register_command("script.copy-first", function()
                aardvark.start_operation("copy", "left", "right", {{1}})
            end)
            "#
        )
        .unwrap();
        let mut application =
            ApplicationState::new(snapshot("left", true), snapshot("right", false));
        let mut host = ScriptHost::new(Limits::default());
        host.load(script.path()).unwrap();

        host.invoke("script.copy-first", &application).unwrap();
        let effects = host.tick(&mut application);

        assert!(matches!(
            effects.as_slice(),
            [ScriptEffect::Application(effects)]
                if matches!(effects.as_slice(), [Effect::RunOperation(_)])
        ));
    }

    #[test]
    fn stale_snapshot_cannot_authorize_after_selection_changes() {
        let mut script = tempfile::NamedTempFile::new().unwrap();
        write!(
            script,
            r#"
            aardvark.register_command("script.delayed-copy", function()
                aardvark.yield()
                aardvark.start_operation("copy", "left", "right", {{1}})
            end)
            "#
        )
        .unwrap();
        let mut application =
            ApplicationState::new(snapshot("left", true), snapshot("right", false));
        let mut host = ScriptHost::new(Limits::default());
        host.load(script.path()).unwrap();

        host.invoke("script.delayed-copy", &application).unwrap();
        assert!(host.tick(&mut application).is_empty());
        application.handle_event(Event::Command(Command::ToggleSelection));

        assert!(host.tick(&mut application).is_empty());
    }

    #[test]
    fn configured_script_failures_are_isolated_and_bounded() {
        let limits = Limits {
            max_script_source_bytes: 128,
            ..Limits::default()
        };
        let mut valid = tempfile::NamedTempFile::new().unwrap();
        write!(
            valid,
            r#"aardvark.register_command("script.healthy", function() aardvark.progress("ok", 1, 1) end)"#
        )
        .unwrap();
        let mut malformed = tempfile::NamedTempFile::new().unwrap();
        write!(malformed, "this is not lua !!!").unwrap();
        let mut huge = tempfile::NamedTempFile::new().unwrap();
        write!(huge, "{}", "x".repeat(129)).unwrap();
        let missing = valid.path().with_extension("missing");
        let mut host = ScriptHost::new(limits);

        assert!(host.load_configured(valid.path()));
        assert!(!host.load_configured(malformed.path()));
        assert!(!host.load_configured(huge.path()));
        assert!(!host.load_configured(&missing));
        let diagnostics = host.take_diagnostics();
        assert_eq!(diagnostics.len(), 3);
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.kind == DiagnosticKind::Load)
        );

        let mut application =
            ApplicationState::new(snapshot("left", true), snapshot("right", false));
        host.invoke("script.healthy", &application).unwrap();
        assert!(matches!(
            host.tick(&mut application).as_slice(),
            [ScriptEffect::Progress { label, .. }] if label == "ok"
        ));
    }

    #[test]
    fn prompt_response_and_cancellation_cross_the_composition_seam() {
        let mut script = tempfile::NamedTempFile::new().unwrap();
        write!(
            script,
            r#"
            aardvark.register_command("script.ask", function()
                local answer = aardvark.prompt("Proceed?")
                aardvark.progress(answer and "yes" or "no", 1, 1)
            end)
            "#
        )
        .unwrap();
        let mut application =
            ApplicationState::new(snapshot("left", true), snapshot("right", false));
        let mut host = ScriptHost::new(Limits::default());
        host.load(script.path()).unwrap();

        let task = host.invoke("script.ask", &application).unwrap();
        let prompt = host.tick(&mut application).pop().unwrap();
        let ScriptEffect::Prompt {
            id,
            task: prompt_task,
            ..
        } = prompt
        else {
            panic!("expected prompt");
        };
        assert_eq!(prompt_task, task);
        assert_eq!(host.next_prompt(), Some(id));
        assert!(host.respond_prompt(id, PromptResponse::Confirmed(true)));
        assert!(!host.respond_prompt(id, PromptResponse::Confirmed(false)));
        assert!(matches!(
            host.tick(&mut application).as_slice(),
            [ScriptEffect::Progress { label, .. }] if label == "yes"
        ));

        let cancelled = host.invoke("script.ask", &application).unwrap();
        host.tick(&mut application);
        assert!(host.cancel(cancelled));
        assert_eq!(host.next_prompt(), None);
        host.tick(&mut application);
        assert!(
            host.take_diagnostics()
                .iter()
                .any(|diagnostic| diagnostic.kind == DiagnosticKind::Cancelled)
        );

        host.invoke("script.ask", &application).unwrap();
        host.tick(&mut application);
        assert!(host.next_prompt().is_some());
        host.reload(script.path()).unwrap();
        assert_eq!(host.next_prompt(), None);
        assert!(
            host.take_diagnostics()
                .iter()
                .any(|diagnostic| diagnostic.kind == DiagnosticKind::Cancelled)
        );
        host.invoke("script.ask", &application).unwrap();
    }
}
