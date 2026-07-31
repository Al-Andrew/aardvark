use std::{
    collections::HashMap,
    error::Error,
    io::{self, IsTerminal, Write},
    time::Duration,
};

use aardvark::{
    execute_file_operation, execute_navigation, load_local_snapshot,
    native_locations::{
        production_location_runtime_with_attribution, verify_native_plugin_package_with_attribution,
    },
    scripting::{ScriptEffect, ScriptHost},
    shell::{DisabledClipboard, ShellComposition},
};
use aardvark_core::{
    application::{ApplicationState, Effect, Event, NavigationToken, OperationToken},
    location::local::{LocalLocation, LocalLocationError},
    location::{LocationId, LocationRuntime},
    operation::{CancellationToken, FileOperationDecision, FileOperationUpdate},
};
use aardvark_scripting::{Limits as ScriptLimits, PromptResponse, RuntimeEvent as ScriptEvent};
use aardvark_terminal::{
    PtyTerminalSession, ShellConfig, ShutdownStatus, TerminalSession, TerminalSize,
    state::{GridSize, TerminalState, TerminalStateEngine},
};
use aardvark_tui::{
    config::{Config, ConfigPathProvider, PlatformConfigPaths},
    input::{InputContext, InputDispatch, ScriptPromptResponse, ShellViewport},
    render,
};
use crossterm::{
    cursor::{Hide, SetCursorStyle, Show},
    event::{
        self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use tokio::{sync::mpsc, task::JoinHandle, time};

type AppResult<T> = Result<T, Box<dyn Error + Send + Sync>>;
const INPUT_EVENTS_PER_FRAME: usize = 32;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("aardvark: {error}");
        std::process::exit(1);
    }
}

async fn run() -> AppResult<()> {
    let attribution = start_crash_attribution();
    let mut arguments = std::env::args_os();
    let _program = arguments.next();
    let argument = arguments.next();
    if arguments.next().is_some() {
        return Err(
            "usage: aardvark [--smoke-test|--package-smoke-test|--upgrade-smoke-test]".into(),
        );
    }
    match argument.as_deref() {
        Some(argument) if argument == "--smoke-test" => return smoke_test(),
        Some(argument) if argument == "--package-smoke-test" => {
            return package_smoke_test(attribution.as_ref());
        }
        Some(argument) if argument == "--upgrade-smoke-test" => {
            Config::load_platform(&PlatformConfigPaths)?;
            return package_smoke_test(attribution.as_ref());
        }
        Some(_) => {
            return Err(
                "usage: aardvark [--smoke-test|--package-smoke-test|--upgrade-smoke-test]".into(),
            );
        }
        None => {}
    }

    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return smoke_test();
    }

    run_interactive(attribution.as_ref()).await
}

fn start_crash_attribution() -> Option<aardvark_plugin_host::CrashAttribution> {
    let root = std::env::var_os("AARDVARK_CRASH_STATE_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            PlatformConfigPaths
                .config_dir()
                .ok()
                .map(|directory| directory.join("native-plugin-crashes"))
        })?;
    match aardvark_plugin_host::CrashAttribution::start(&root) {
        Ok((attribution, reports)) => {
            let stderr = io::stderr();
            let mut diagnostic = stderr.lock();
            for report in reports {
                if writeln!(
                    diagnostic,
                    "aardvark: previous host terminated with native plugin {:?} context active: {}",
                    report.plugin_id, report.boundary,
                )
                .is_ok()
                    && let Err(error) = attribution.acknowledge(&report)
                {
                    let _ = writeln!(
                        diagnostic,
                        "aardvark: could not acknowledge native plugin diagnostic: {error}"
                    );
                }
            }
            drop(diagnostic);
            Some(attribution)
        }
        Err(error) => {
            eprintln!("aardvark: native plugin crash attribution unavailable: {error}");
            None
        }
    }
}

fn smoke_test() -> AppResult<()> {
    let mut output = io::stdout().lock();
    writeln!(output, "Aardvark")?;
    writeln!(output, "Mode: non-interactive smoke test")?;
    writeln!(output, "Location: Local")?;
    Ok(())
}

fn package_smoke_test(
    attribution: Option<&aardvark_plugin_host::CrashAttribution>,
) -> AppResult<()> {
    let root = match std::env::var_os("AARDVARK_PLUGIN_DIR") {
        Some(root) => std::path::PathBuf::from(root),
        None => std::env::current_exe()?
            .parent()
            .ok_or("packaged executable has no parent directory")?
            .join("plugins"),
    };
    let plugins = verify_native_plugin_package_with_attribution(&root, attribution)?;
    let mut output = io::stdout().lock();
    writeln!(output, "Aardvark package: compatible")?;
    for plugin in plugins {
        writeln!(output, "Plugin: {plugin}")?;
    }
    Ok(())
}

async fn run_interactive(
    attribution: Option<&aardvark_plugin_host::CrashAttribution>,
) -> AppResult<()> {
    let mut config = Config::load_platform(&PlatformConfigPaths)?;
    let current_directory = std::env::current_dir()?;
    let runtime = production_location_runtime_with_attribution(attribution)?;
    let initial = load_local_snapshot(&runtime, &current_directory).await?;
    let mut application = ApplicationState::new(initial.clone(), initial);
    let mut scripts = ScriptHost::new(ScriptLimits::default());
    for path in &config.scripts {
        scripts.load_configured(path);
    }
    let (_terminal_guard, mut terminal) = enter_terminal()?;
    let area = terminal.size()?;
    let (columns, rows) = render::shell_grid_size(area.into(), &application).unwrap_or((80, 24));
    let mut shell_config = config.shell.clone();
    if shell_config.initial_directory.is_none() {
        shell_config.initial_directory = Some(current_directory);
    }
    let shell_session =
        PtyTerminalSession::spawn(shell_config.clone(), TerminalSize::new(columns, rows))?;
    let shell_state = TerminalStateEngine::new(GridSize::new(columns, rows));
    let mut shell = ShellComposition::new(shell_session, shell_state, DisabledClipboard);
    let mut shell_size = (columns, rows);
    let (completion_sender, mut completion_receiver) = mpsc::unbounded_channel();
    let mut navigation_tasks = HashMap::new();
    let mut operation_executions = HashMap::new();
    let mut frame_tick = time::interval(Duration::from_millis(33));
    frame_tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    loop {
        shell.tick()?;
        run_script_tick(
            &runtime,
            &mut scripts,
            &mut application,
            &completion_sender,
            &mut navigation_tasks,
            &mut operation_executions,
            &mut shell,
            &shell_config,
            shell_size,
        )?;
        resize_shell(&terminal, &application, &mut shell, &mut shell_size)?;
        let shell_snapshot = shell.snapshot();
        terminal.draw(|frame| {
            render::render_with_shell_status(
                frame,
                &application,
                Some(&shell_snapshot),
                shell.status(),
                &config.theme,
                &config.behavior,
            );
        })?;
        apply_cursor_style(&shell_snapshot)?;

        for input_event in drain_ready_events(|| event::poll(Duration::ZERO), event::read)? {
            let area = terminal.size()?;
            let viewport = render::shell_area(area.into(), &application).and_then(|area| {
                let width = area.width.saturating_sub(2);
                let height = area.height.saturating_sub(2);
                (width > 0 && height > 0).then_some(ShellViewport {
                    x: area.x.saturating_add(1),
                    y: area.y.saturating_add(1),
                    width,
                    height,
                })
            });
            let script_prompt = scripts.next_prompt();
            let input_context = script_prompt
                .map(|_| InputContext::script_prompt())
                .unwrap_or_default();
            match config.keymap.route_with_context(
                &mut application,
                input_event,
                &shell_snapshot,
                viewport,
                input_context,
            ) {
                InputDispatch::Ignored => {}
                InputDispatch::Quit => {
                    scripts.cancel_all();
                    abort_all(&mut navigation_tasks);
                    cancel_all_operations(&mut operation_executions);
                    if shell
                        .session_mut()
                        .shutdown_timeout(Duration::from_millis(500))?
                        == ShutdownStatus::TimedOut
                    {
                        eprintln!(
                            "aardvark: shell cleanup exceeded 500 ms and continues in the lifecycle worker"
                        );
                    }
                    return Ok(());
                }
                InputDispatch::Effects(effects) => {
                    if effects
                        .iter()
                        .any(|effect| matches!(effect, Effect::CancelOperation { .. }))
                    {
                        scripts.cancel_all();
                    }
                    start_effects(
                        &runtime,
                        effects,
                        &completion_sender,
                        &mut navigation_tasks,
                        &mut operation_executions,
                        &mut shell,
                        &shell_config,
                        shell_size,
                    )?;
                }
                InputDispatch::EffectsAndShellInput(effects, bytes) => {
                    if effects
                        .iter()
                        .any(|effect| matches!(effect, Effect::CancelOperation { .. }))
                    {
                        scripts.cancel_all();
                    }
                    shell.queue_input(&bytes);
                    start_effects(
                        &runtime,
                        effects,
                        &completion_sender,
                        &mut navigation_tasks,
                        &mut operation_executions,
                        &mut shell,
                        &shell_config,
                        shell_size,
                    )?;
                }
                InputDispatch::ShellInput(bytes) => {
                    shell.queue_input(&bytes);
                }
                InputDispatch::ScriptCommand(command) => {
                    if let Err(error) = scripts.invoke(&command, &application) {
                        shell.set_status(format!("Could not invoke {command}: {error}"));
                    }
                }
                InputDispatch::ScriptPrompt(response) => {
                    let Some(prompt) = script_prompt else {
                        continue;
                    };
                    let response = match response {
                        ScriptPromptResponse::Confirmed(value) => PromptResponse::Confirmed(value),
                        ScriptPromptResponse::Cancelled => PromptResponse::Cancelled,
                    };
                    scripts.respond_prompt(prompt, response);
                }
            }
        }

        tokio::select! {
            completion = completion_receiver.recv() => {
                let Some(completion) = completion else {
                    return Err("local navigation completion channel closed".into());
                };
                match &completion {
                    Event::NavigationCompleted { token, .. } => {
                        navigation_tasks.remove(token);
                    }
                    Event::OperationUpdate {
                        token,
                        update:
                            FileOperationUpdate::Completed { .. }
                            | FileOperationUpdate::Failed(_)
                            | FileOperationUpdate::Cancelled,
                    } => {
                        operation_executions.remove(token);
                    }
                    Event::OperationUpdate { .. } | Event::Command(_) => {}
                }
                let script_event = match &completion {
                    Event::NavigationCompleted { .. } => {
                        Some(ScriptEvent::Named("panel.changed".to_owned()))
                    }
                    Event::OperationUpdate {
                        update: FileOperationUpdate::Progress { progress, .. },
                        ..
                    } => {
                        Some(ScriptEvent::OperationProgress {
                            completed: progress.bytes_transferred,
                            total: progress.total_bytes,
                        })
                    }
                    Event::OperationUpdate {
                        update: FileOperationUpdate::Completed { .. },
                        ..
                    } => Some(ScriptEvent::OperationCompleted),
                    Event::OperationUpdate {
                        update: FileOperationUpdate::Failed(failure),
                        ..
                    } => {
                        Some(ScriptEvent::OperationFailed(failure.summary().to_owned()))
                    }
                    Event::OperationUpdate {
                        update: FileOperationUpdate::Cancelled,
                        ..
                    } => {
                        Some(ScriptEvent::Named("operation.cancelled".to_owned()))
                    }
                    Event::OperationUpdate { .. } | Event::Command(_) => None,
                };
                application.handle_event(completion);
                if let Some(event) = script_event {
                    scripts.emit(event, &application);
                }
            }
            _ = frame_tick.tick() => {}
        }
    }
}

fn drain_ready_events(
    mut poll: impl FnMut() -> io::Result<bool>,
    mut read: impl FnMut() -> io::Result<crossterm::event::Event>,
) -> io::Result<Vec<crossterm::event::Event>> {
    let mut events = Vec::with_capacity(INPUT_EVENTS_PER_FRAME);
    while events.len() < INPUT_EVENTS_PER_FRAME && poll()? {
        events.push(read()?);
    }
    Ok(events)
}

#[allow(clippy::too_many_arguments)]
fn run_script_tick(
    runtime: &LocationRuntime,
    scripts: &mut ScriptHost,
    application: &mut ApplicationState,
    completion_sender: &mpsc::UnboundedSender<Event>,
    navigation_tasks: &mut HashMap<NavigationToken, JoinHandle<()>>,
    operation_executions: &mut HashMap<OperationToken, OperationExecution>,
    shell: &mut ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
    shell_config: &ShellConfig,
    shell_size: (u16, u16),
) -> AppResult<()> {
    for effect in scripts.tick(application) {
        match effect {
            ScriptEffect::Application(effects) => start_effects(
                runtime,
                effects,
                completion_sender,
                navigation_tasks,
                operation_executions,
                shell,
                shell_config,
                shell_size,
            )?,
            ScriptEffect::Prompt {
                id,
                task,
                script,
                message,
            } => {
                shell.set_status(format!(
                    "Script prompt #{} ({script}, task {}): {message} [y/n/Esc]",
                    id.get(),
                    task.get()
                ));
            }
            ScriptEffect::Progress {
                label,
                completed,
                total,
            } => {
                shell.set_status(format!("{label}: {completed}/{total}"));
            }
        }
    }
    for diagnostic in scripts.take_diagnostics() {
        shell.set_status(format!(
            "Disabled script {} ({:?}): {}",
            diagnostic.script, diagnostic.kind, diagnostic.message
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn start_effects(
    runtime: &LocationRuntime,
    effects: Vec<Effect>,
    completion_sender: &mpsc::UnboundedSender<Event>,
    navigation_tasks: &mut HashMap<NavigationToken, JoinHandle<()>>,
    operation_executions: &mut HashMap<OperationToken, OperationExecution>,
    shell: &mut ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
    shell_config: &ShellConfig,
    shell_size: (u16, u16),
) -> AppResult<()> {
    for effect in effects {
        match effect {
            Effect::CancelNavigation { token, .. } => {
                if let Some(task) = navigation_tasks.remove(&token) {
                    task.abort();
                }
            }
            Effect::Navigate(request) => {
                let token = request.token();
                let sender = completion_sender.clone();
                let runtime = runtime.clone();
                let task = tokio::spawn(async move {
                    let completion = execute_navigation(&runtime, request).await;
                    let _ = sender.send(completion);
                });
                if let Some(previous) = navigation_tasks.insert(token, task) {
                    previous.abort();
                }
            }
            Effect::SyncShellToPanel { location, .. } => {
                let synchronized = match shell_config_for_location(shell_config, &location) {
                    Ok(synchronized) => synchronized,
                    Err(error) => {
                        shell.set_status(format!(
                            "Could not synchronize the shell: the active panel is not a usable local directory ({error})"
                        ));
                        continue;
                    }
                };
                match PtyTerminalSession::spawn(
                    synchronized,
                    TerminalSize::new(shell_size.0, shell_size.1),
                ) {
                    Ok(session) => {
                        shell.replace_session_nonblocking(
                            session,
                            TerminalStateEngine::new(GridSize::new(shell_size.0, shell_size.1)),
                        )?;
                        shell.set_status(
                            "Opened a synchronized shell; previous shell cleanup continues in the lifecycle worker",
                        );
                    }
                    Err(error) => shell.set_status(format!(
                        "Could not open a shell in the active panel directory: {error}"
                    )),
                }
            }
            Effect::RunOperation(request) => {
                let token = request.token();
                let cancellation = CancellationToken::default();
                let task_cancellation = cancellation.clone();
                let sender = completion_sender.clone();
                let runtime = runtime.clone();
                let (decisions, decision_receiver) = mpsc::unbounded_channel();
                let handle = tokio::spawn(async move {
                    execute_file_operation(
                        &runtime,
                        request,
                        task_cancellation,
                        sender,
                        decision_receiver,
                    )
                    .await;
                });
                if let Some(previous) = operation_executions.insert(
                    token,
                    OperationExecution {
                        cancellation,
                        decisions,
                        handle,
                    },
                ) {
                    previous.cancellation.cancel();
                    previous.handle.abort();
                }
            }
            Effect::RespondToOperation { token, decision } => {
                if let Some(execution) = operation_executions.get(&token) {
                    let _ = execution.decisions.send(decision);
                }
            }
            Effect::CancelOperation { token } => {
                if let Some(execution) = operation_executions.get(&token) {
                    execution.cancellation.cancel();
                    let _ = execution.decisions.send(FileOperationDecision::Cancel);
                }
            }
        }
    }
    Ok(())
}

fn shell_config_for_location(
    shell_config: &ShellConfig,
    location: &LocationId,
) -> Result<ShellConfig, LocalLocationError> {
    LocalLocation::from_identity(location)
        .map(|location| shell_config.for_initial_directory(location.root().to_path_buf()))
}

fn resize_shell(
    terminal: &CrosstermTerminal,
    application: &ApplicationState,
    shell: &mut ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
    current: &mut (u16, u16),
) -> AppResult<()> {
    let Some(size) = render::shell_grid_size(terminal.size()?.into(), application) else {
        return Ok(());
    };
    if *current != size {
        shell.session().resize(TerminalSize::new(size.0, size.1))?;
        shell.terminal_mut().resize(GridSize::new(size.0, size.1));
        *current = size;
    }
    Ok(())
}

fn abort_all(tasks: &mut HashMap<NavigationToken, JoinHandle<()>>) {
    for (_, task) in tasks.drain() {
        task.abort();
    }
}

struct OperationExecution {
    cancellation: CancellationToken,
    decisions: mpsc::UnboundedSender<FileOperationDecision>,
    handle: JoinHandle<()>,
}

fn cancel_all_operations(executions: &mut HashMap<OperationToken, OperationExecution>) {
    for (_, execution) in executions.drain() {
        execution.cancellation.cancel();
        execution.handle.abort();
    }
}

type CrosstermTerminal = Terminal<CrosstermBackend<io::Stdout>>;

fn apply_cursor_style(snapshot: &aardvark_terminal::state::GridSnapshot) -> io::Result<()> {
    use aardvark_terminal::state::CursorShape;

    let style = match (snapshot.cursor.shape, snapshot.cursor.blinking) {
        (CursorShape::Underline, true) => SetCursorStyle::BlinkingUnderScore,
        (CursorShape::Underline, false) => SetCursorStyle::SteadyUnderScore,
        (CursorShape::Bar, true) => SetCursorStyle::BlinkingBar,
        (CursorShape::Bar, false) => SetCursorStyle::SteadyBar,
        (CursorShape::Block | CursorShape::HollowBlock, true) => SetCursorStyle::BlinkingBlock,
        (CursorShape::Block | CursorShape::HollowBlock, false) => SetCursorStyle::SteadyBlock,
        (CursorShape::Hidden, _) => return execute!(io::stdout(), Hide),
    };
    execute!(io::stdout(), style)
}

fn enter_terminal() -> io::Result<(TerminalGuard, CrosstermTerminal)> {
    enable_raw_mode()?;
    let mut output = io::stdout();
    if let Err(error) = execute!(
        output,
        EnterAlternateScreen,
        Hide,
        EnableMouseCapture,
        EnableFocusChange,
        EnableBracketedPaste
    ) {
        let _ = disable_raw_mode();
        return Err(error);
    }
    let guard = TerminalGuard;
    let terminal = Terminal::new(CrosstermBackend::new(output))?;
    Ok((guard, terminal))
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            DisableFocusChange,
            DisableMouseCapture,
            Show,
            LeaveAlternateScreen
        );
        let _ = disable_raw_mode();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        collections::VecDeque,
        rc::Rc,
    };

    use aardvark_core::location::{IdentityFactory, LocationSession};
    use crossterm::event::Event as CrosstermEvent;

    use super::*;

    #[test]
    fn shell_sync_rejects_non_local_locations_without_panicking() {
        let remote = IdentityFactory::new("remote-test")
            .unwrap()
            .location_from_bytes(b"/not/a/local/path");

        let error = shell_config_for_location(&ShellConfig::default(), &remote).unwrap_err();

        assert!(error.to_string().contains("local provider"));
    }

    #[test]
    fn shell_sync_uses_the_exact_local_panel_directory() {
        let directory = std::env::temp_dir();
        let location = LocalLocation::new(&directory).unwrap();

        let synchronized =
            shell_config_for_location(&ShellConfig::default(), location.identity()).unwrap();

        assert_eq!(
            synchronized.initial_directory,
            Some(std::path::absolute(directory).unwrap())
        );
    }

    #[test]
    fn input_bursts_are_bounded_so_other_frame_work_keeps_running() {
        let pending = RefCell::new(VecDeque::from(vec![
            CrosstermEvent::FocusGained;
            INPUT_EVENTS_PER_FRAME + 7
        ]));
        let polls = Rc::new(Cell::new(0));
        let poll_count = Rc::clone(&polls);

        let drained = drain_ready_events(
            || {
                poll_count.set(poll_count.get() + 1);
                Ok(!pending.borrow().is_empty())
            },
            || Ok(pending.borrow_mut().pop_front().unwrap()),
        )
        .unwrap();

        assert_eq!(drained.len(), INPUT_EVENTS_PER_FRAME);
        assert_eq!(pending.borrow().len(), 7);
        assert_eq!(polls.get(), INPUT_EVENTS_PER_FRAME);
    }
}
