use std::{
    collections::HashMap,
    error::Error,
    io::{self, IsTerminal, Write},
    time::Duration,
};

use aardvark::{execute_local_navigation, load_local_snapshot};
use aardvark_core::application::{ApplicationState, Effect, Event, NavigationToken};
use aardvark_tui::{
    config::{Config, PlatformConfigPaths},
    input::InputDispatch,
    render,
};
use crossterm::{
    cursor::{Hide, Show},
    event, execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use tokio::{sync::mpsc, task::JoinHandle, time};

type AppResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("aardvark: {error}");
        std::process::exit(1);
    }
}

async fn run() -> AppResult<()> {
    let mut arguments = std::env::args_os();
    let _program = arguments.next();
    let argument = arguments.next();
    if arguments.next().is_some() {
        return Err("usage: aardvark [--smoke-test]".into());
    }
    match argument.as_deref() {
        Some(argument) if argument == "--smoke-test" => return smoke_test(),
        Some(_) => return Err("usage: aardvark [--smoke-test]".into()),
        None => {}
    }

    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return smoke_test();
    }

    run_interactive().await
}

fn smoke_test() -> AppResult<()> {
    let mut output = io::stdout().lock();
    writeln!(output, "Aardvark")?;
    writeln!(output, "Mode: non-interactive smoke test")?;
    writeln!(output, "Location: Local")?;
    Ok(())
}

async fn run_interactive() -> AppResult<()> {
    let config = Config::load_platform(&PlatformConfigPaths)?;
    let current_directory = std::env::current_dir()?;
    let initial = load_local_snapshot(&current_directory).await?;
    let mut application = ApplicationState::new(initial.clone(), initial);
    let (_terminal_guard, mut terminal) = enter_terminal()?;
    let (completion_sender, mut completion_receiver) = mpsc::unbounded_channel();
    let mut navigation_tasks = HashMap::new();
    let mut frame_tick = time::interval(Duration::from_millis(33));
    frame_tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    loop {
        terminal.draw(|frame| {
            render::render(frame, &application, &config.theme, &config.behavior);
        })?;

        if event::poll(Duration::ZERO)?
            && let event::Event::Key(key) = event::read()?
        {
            match config.keymap.dispatch(&mut application, key) {
                InputDispatch::Ignored => {}
                InputDispatch::Quit => {
                    abort_all(&mut navigation_tasks);
                    return Ok(());
                }
                InputDispatch::Effects(effects) => {
                    start_effects(effects, &completion_sender, &mut navigation_tasks);
                }
            }
        }

        tokio::select! {
            completion = completion_receiver.recv() => {
                let Some(completion) = completion else {
                    return Err("local navigation completion channel closed".into());
                };
                let Event::NavigationCompleted { token, .. } = &completion else {
                    unreachable!("effect executor only sends navigation completions");
                };
                navigation_tasks.remove(token);
                application.handle_event(completion);
            }
            _ = frame_tick.tick() => {}
        }
    }
}

fn start_effects(
    effects: Vec<Effect>,
    completion_sender: &mpsc::UnboundedSender<Event>,
    navigation_tasks: &mut HashMap<NavigationToken, JoinHandle<()>>,
) {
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
                let task = tokio::spawn(async move {
                    let completion = execute_local_navigation(request).await;
                    let _ = sender.send(completion);
                });
                if let Some(previous) = navigation_tasks.insert(token, task) {
                    previous.abort();
                }
            }
        }
    }
}

fn abort_all(tasks: &mut HashMap<NavigationToken, JoinHandle<()>>) {
    for (_, task) in tasks.drain() {
        task.abort();
    }
}

type CrosstermTerminal = Terminal<CrosstermBackend<io::Stdout>>;

fn enter_terminal() -> io::Result<(TerminalGuard, CrosstermTerminal)> {
    enable_raw_mode()?;
    let mut output = io::stdout();
    if let Err(error) = execute!(output, EnterAlternateScreen, Hide) {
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
        let _ = execute!(io::stdout(), Show, LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}
