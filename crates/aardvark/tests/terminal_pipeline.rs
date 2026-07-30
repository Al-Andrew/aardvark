#[cfg(unix)]
mod unix_pipeline {
    use std::{
        ffi::OsString,
        time::{Duration, Instant},
    };

    use aardvark::shell::{DisabledClipboard, ShellComposition};
    use aardvark_core::{
        application::{ApplicationState, Command, Event, FocusTarget, LocationSnapshot, PanelId},
        location::IdentityFactory,
    };
    use aardvark_terminal::{
        PtyTerminalSession, ShellConfig, TerminalSession, TerminalSize,
        state::{
            CursorShape, GridSize, MouseProtocol, TerminalColor, TerminalState, TerminalStateEngine,
        },
    };
    use aardvark_tui::{
        config::Config,
        input::{InputDispatch, Keymap, ShellViewport},
        render,
    };
    use crossterm::event::{
        Event as TerminalEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    };
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    fn location(name: &str) -> LocationSnapshot {
        let identities = IdentityFactory::new(format!("pipeline-{name}")).unwrap();
        let id = identities.location_from_bytes(name.as_bytes());
        LocationSnapshot::new(id, name.into(), Vec::new()).unwrap()
    }

    fn tick_until(
        shell: &mut ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
        predicate: impl Fn(&aardvark_terminal::state::GridSnapshot) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            shell.tick().unwrap();
            if predicate(&shell.snapshot()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let snapshot = shell.snapshot();
        panic!(
            "terminal layer did not reach its expected state before the deadline; \
             shell_status={:?}, size={:?}, alternate_screen={}, cursor={:?}, visible_text={:?}",
            shell.status(),
            snapshot.size,
            snapshot.alternate_screen,
            snapshot.cursor,
            visible_text(&snapshot),
        );
    }

    fn visible_text(snapshot: &aardvark_terminal::state::GridSnapshot) -> String {
        snapshot
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect()
    }

    fn route_shell_line(
        shell: &mut ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
        keymap: &mut Keymap,
        application: &mut ApplicationState,
        line: &str,
    ) {
        for code in line
            .chars()
            .map(KeyCode::Char)
            .chain(std::iter::once(KeyCode::Enter))
        {
            let snapshot = shell.snapshot();
            let dispatch = keymap.route(
                application,
                TerminalEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)),
                &snapshot,
                None,
            );
            let InputDispatch::ShellInput(bytes) = dispatch else {
                panic!(
                    "application input boundary did not route shell line {line:?}; \
                     code={code:?}, dispatch={dispatch:?}, focus={:?}, shell_status={:?}, \
                     size={:?}, visible_text={:?}",
                    application.focus(),
                    shell.status(),
                    snapshot.size,
                    visible_text(&snapshot),
                );
            };
            assert!(
                shell.queue_input(&bytes),
                "application shell boundary rejected routed input for line {line:?}; \
                 code={code:?}, shell_status={:?}, size={:?}, visible_text={:?}",
                shell.status(),
                snapshot.size,
                visible_text(&snapshot),
            );
            shell.tick().unwrap_or_else(|error| {
                panic!(
                    "PTY/application shell boundary failed while routing line {line:?}; \
                     code={code:?}, shell_status={:?}, size={:?}, \
                     visible_text={:?}, error={error}",
                    shell.status(),
                    snapshot.size,
                    visible_text(&snapshot),
                )
            });
        }
    }

    fn route_command(
        shell: &ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
        keymap: &mut Keymap,
        application: &mut ApplicationState,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> InputDispatch {
        let snapshot = shell.snapshot();
        keymap.route(
            application,
            TerminalEvent::Key(KeyEvent::new(code, modifiers)),
            &snapshot,
            None,
        )
    }

    fn marker_value(text: &str, marker: &str) -> String {
        text.split(marker)
            .nth(1)
            .and_then(|suffix| suffix.split_whitespace().next())
            .unwrap_or_else(|| {
                panic!(
                    "terminal/application boundary did not expose marker {marker:?}; \
                     visible_text={text:?}"
                )
            })
            .to_owned()
    }

    fn tick_until_status(
        shell: &mut ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
        expected: &str,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            shell.tick().unwrap();
            if shell.status() == Some(expected) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!(
            "PTY layer did not report the expected lifecycle status before the deadline; \
             expected={expected:?}, actual={:?}, visible_text={:?}",
            shell.status(),
            visible_text(&shell.snapshot()),
        );
    }

    #[test]
    fn child_pty_emulator_input_and_ratatui_form_one_deterministic_pipeline() {
        let script = r#"
printf 'old-0\r\nold-1\r\nold-2\r\nold-3\r\nold-4\r\nold-5\r\nabcdefghijklmnopqrstuvwxyz'
IFS= read -r phase
printf '\033[?1049h\033[2J\033[H'
printf '\033]4;1;rgb:12/34/56\a\033]10;rgb:65/43/21\a\033]11;rgb:ab/cd/ef\a'
printf '\033[?25h\033[6 q\033[?1000;1006;2004h'
printf '\033[31m界\033[39;49m default\033[6;1H'
IFS= read -r routed
printf '\r\nACK:%s' "$routed"
"#;
        let config = ShellConfig {
            executable: OsString::from("/bin/sh"),
            args: vec![OsString::from("-c"), OsString::from(script)],
            ..ShellConfig::default()
        };
        let session = PtyTerminalSession::spawn(config, TerminalSize::new(10, 4)).unwrap();
        let terminal = TerminalStateEngine::new(GridSize::new(10, 4));
        let mut shell = ShellComposition::new(session, terminal, DisabledClipboard);

        tick_until(&mut shell, |snapshot| visible_text(snapshot).contains("yz"));
        assert!(!visible_text(&shell.snapshot()).contains("old-0"));
        shell.session().resize(TerminalSize::new(24, 8)).unwrap();
        shell.terminal_mut().resize(GridSize::new(24, 8));
        assert!(visible_text(&shell.snapshot()).contains("abcdefghijklmnop"));
        shell.queue_input(b"\n");

        tick_until(&mut shell, |snapshot| {
            snapshot.alternate_screen && snapshot.bracketed_paste
        });
        let snapshot = shell.snapshot();
        assert_eq!(snapshot.size, GridSize::new(24, 8));
        assert_eq!(snapshot.mouse_protocol, MouseProtocol::Normal);
        assert!(snapshot.sgr_mouse);
        assert!(snapshot.bracketed_paste);
        assert!(snapshot.cursor.visible);
        assert_eq!(snapshot.cursor.shape, CursorShape::Bar);
        let wide = snapshot
            .cells
            .iter()
            .find(|cell| cell.text == "界")
            .unwrap();
        assert!(wide.attributes.wide);
        assert_eq!(wide.foreground, TerminalColor::Rgb(0x12, 0x34, 0x56));
        assert!(
            snapshot
                .cells
                .iter()
                .any(|cell| cell.attributes.wide_spacer)
        );

        let mut application = ApplicationState::new(location("left"), location("right"));
        application.handle_event(Event::Command(Command::FocusShell));
        let mut keymap = Keymap::from_bindings([("ctrl+o", "shell.focus")]).unwrap();
        let viewport = ShellViewport {
            x: 1,
            y: 1,
            width: 24,
            height: 8,
        };
        let down = keymap.route(
            &mut application,
            TerminalEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 3,
                row: 4,
                modifiers: KeyModifiers::SHIFT | KeyModifiers::CONTROL,
            }),
            &snapshot,
            Some(viewport),
        );
        assert_eq!(down, InputDispatch::ShellInput(b"\x1b[<20;3;4M".to_vec()));
        let up = keymap.route(
            &mut application,
            TerminalEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 3,
                row: 4,
                modifiers: KeyModifiers::NONE,
            }),
            &snapshot,
            Some(viewport),
        );
        assert_eq!(up, InputDispatch::ShellInput(b"\x1b[<0;3;4m".to_vec()));
        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 40,
                    row: 40,
                    modifiers: KeyModifiers::NONE,
                }),
                &snapshot,
                Some(viewport),
            ),
            InputDispatch::Ignored
        );
        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Paste("pasted".to_owned()),
                &snapshot,
                Some(viewport),
            ),
            InputDispatch::ShellInput(b"\x1b[200~pasted\x1b[201~".to_vec())
        );

        for character in "routed-through-production".chars() {
            let InputDispatch::ShellInput(bytes) = keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE)),
                &snapshot,
                Some(viewport),
            ) else {
                panic!("focused shell key was not routed");
            };
            assert!(shell.queue_input(&bytes));
            shell.tick().unwrap();
        }
        let InputDispatch::ShellInput(enter) = keymap.route(
            &mut application,
            TerminalEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            &snapshot,
            Some(viewport),
        ) else {
            panic!("enter was not routed");
        };
        shell.queue_input(&enter);
        tick_until(&mut shell, |snapshot| {
            visible_text(snapshot).contains("ACK:routed-through")
        });
        tick_until_status(&mut shell, "Shell session exited with status 0");

        application.handle_event(Event::Command(Command::ToggleShellMaximized));
        let config = Config::default();
        let mut rendered = Terminal::new(TestBackend::new(26, 10)).unwrap();
        rendered
            .draw(|frame| {
                render::render_with_shell(
                    frame,
                    &application,
                    Some(&snapshot),
                    &config.theme,
                    &config.behavior,
                );
            })
            .unwrap();
        assert_eq!(rendered.backend().buffer()[(1, 1)].symbol(), "界");
        assert_eq!(
            rendered.backend().buffer()[(1, 1)].fg,
            Color::Rgb(0x12, 0x34, 0x56)
        );
    }

    #[test]
    fn failed_child_then_follow_up_remains_usable_through_the_application_pipeline() {
        let config = ShellConfig {
            executable: OsString::from("/bin/sh"),
            environment: [(OsString::from("LC_ALL"), OsString::from("C"))]
                .into_iter()
                .collect(),
            ..ShellConfig::default()
        };
        let session = PtyTerminalSession::spawn(config, TerminalSize::new(120, 30))
            .expect("PTY/application boundary failed to spawn the configured shell");
        let terminal = TerminalStateEngine::new(GridSize::new(120, 30));
        let mut shell = ShellComposition::new(session, terminal, DisabledClipboard);
        let mut application = ApplicationState::new(location("left"), location("right"));
        let mut keymap = Keymap::from_bindings([
            ("alt+s", "shell.focus"),
            ("tab", "panel.focus-other"),
            ("alt+m", "shell.toggle-maximized"),
            ("alt+q", "app.quit"),
        ])
        .unwrap();

        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Char('s'),
                    KeyModifiers::ALT,
                ),
                InputDispatch::Effects(_)
            ),
            "application command boundary did not dispatch shell focus before the PTY scenario; \
         focus={:?}, shell_status={:?}, size={:?}, visible_text={:?}",
            application.focus(),
            shell.status(),
            shell.snapshot().size,
            visible_text(&shell.snapshot())
        );
        assert_eq!(
            application.focus(),
            FocusTarget::Shell,
            "application command boundary did not focus the shell before the PTY scenario; \
             shell_status={:?}, size={:?}, visible_text={:?}",
            shell.status(),
            shell.snapshot().size,
            visible_text(&shell.snapshot())
        );

        route_shell_line(
            &mut shell,
            &mut keymap,
            &mut application,
            "printf '%s%s:%s\\n' shell -before \"$$\"",
        );
        tick_until(&mut shell, |snapshot| {
            visible_text(snapshot).contains("shell-before:")
        });
        let before = visible_text(&shell.snapshot());
        let before_pid = marker_value(&before, "shell-before:");

        route_shell_line(
            &mut shell,
            &mut keymap,
            &mut application,
            "git tatu; printf '%s%s:%s\\n' child -status \"$?\"",
        );
        tick_until(&mut shell, |snapshot| {
            visible_text(snapshot).contains("child-status:")
        });
        let failure = visible_text(&shell.snapshot());
        assert!(
            failure.contains("git: 'tatu' is not a git command"),
            "PTY/application boundary did not render Git's child failure; \
             shell_status={:?}, size={:?}, before_pid={before_pid:?}, visible_text={failure:?}",
            shell.status(),
            shell.snapshot().size,
        );
        let child_status = marker_value(&failure, "child-status:");
        assert_ne!(
            child_status,
            "0",
            "PTY/application boundary rendered an unexpected successful Git child status; \
             shell_status={:?}, size={:?}, before_pid={before_pid:?}, visible_text={failure:?}",
            shell.status(),
            shell.snapshot().size,
        );
        let config = Config::default();
        let failure_snapshot = shell.snapshot();
        let mut failure_render = Terminal::new(TestBackend::new(122, 40)).unwrap();
        failure_render
            .draw(|frame| {
                render::render_with_shell_status(
                    frame,
                    &application,
                    Some(&failure_snapshot),
                    shell.status(),
                    &config.theme,
                    &config.behavior,
                );
            })
            .unwrap();
        let failure_rendered_text: String = failure_render
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            failure_rendered_text.contains("git: 'tatu' is not a git command"),
            "application renderer did not display Git's child failure; \
             focus={:?}, active_panel={:?}, shell_status={:?}, size={:?}, \
             before_pid={before_pid:?}, visible_text={failure:?}, \
             rendered_text={failure_rendered_text:?}",
            application.focus(),
            application.active_panel(),
            shell.status(),
            failure_snapshot.size,
        );

        route_shell_line(
            &mut shell,
            &mut keymap,
            &mut application,
            "printf '\\033[2J\\033[H%s%s:%s\\n' shell -after \"$$\"",
        );
        tick_until(&mut shell, |snapshot| {
            visible_text(snapshot).contains("shell-after:")
        });
        let after = visible_text(&shell.snapshot());
        let after_pid = marker_value(&after, "shell-after:");
        assert_eq!(
            after_pid,
            before_pid,
            "PTY/application boundary replaced the configured shell after a failed child; \
             shell_status={:?}, size={:?}, visible_text={after:?}",
            shell.status(),
            shell.snapshot().size,
        );

        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Char('s'),
                    KeyModifiers::ALT,
                ),
                InputDispatch::Effects(_)
            ),
            "application command boundary did not dispatch panel focus after the failed child; \
         focus={:?}, shell_status={:?}, size={:?}, visible_text={after:?}",
            application.focus(),
            shell.status(),
            shell.snapshot().size
        );
        assert_eq!(
            application.focus(),
            FocusTarget::Panel,
            "application command boundary did not return focus to the panels after the failed \
             child; shell_status={:?}, size={:?}, visible_text={after:?}",
            shell.status(),
            shell.snapshot().size
        );
        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Tab,
                    KeyModifiers::NONE,
                ),
                InputDispatch::Effects(_)
            ),
            "application command boundary did not dispatch panel switching after the failed child; \
         focus={:?}, active_panel={:?}, shell_status={:?}, visible_text={after:?}",
            application.focus(),
            application.active_panel(),
            shell.status()
        );
        assert_eq!(
            application.active_panel(),
            PanelId::Right,
            "application command boundary did not switch panels after the failed child; \
             focus={:?}, shell_status={:?}, size={:?}, visible_text={after:?}",
            application.focus(),
            shell.status(),
            shell.snapshot().size
        );
        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Char('m'),
                    KeyModifiers::ALT,
                ),
                InputDispatch::Effects(_)
            ),
            "application command boundary did not dispatch shell maximize after the failed child; \
         focus={:?}, active_panel={:?}, shell_status={:?}, visible_text={after:?}",
            application.focus(),
            application.active_panel(),
            shell.status()
        );
        assert!(
            application.shell().maximized(),
            "application command boundary did not maximize the shell after child failure; \
             focus={:?}, active_panel={:?}, shell_status={:?}, visible_text={after:?}",
            application.focus(),
            application.active_panel(),
            shell.status(),
        );
        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Char('m'),
                    KeyModifiers::ALT,
                ),
                InputDispatch::Effects(_)
            ),
            "application command boundary did not restore the split panel/shell layout after the \
         failed child; focus={:?}, active_panel={:?}, shell_status={:?}, \
         visible_text={after:?}",
            application.focus(),
            application.active_panel(),
            shell.status()
        );

        let snapshot = shell.snapshot();
        let mut rendered = Terminal::new(TestBackend::new(122, 40)).unwrap();
        rendered
            .draw(|frame| {
                render::render_with_shell_status(
                    frame,
                    &application,
                    Some(&snapshot),
                    shell.status(),
                    &config.theme,
                    &config.behavior,
                );
            })
            .unwrap();
        let rendered_text: String = rendered
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            rendered_text.contains("left")
                && rendered_text.contains("right")
                && rendered_text.contains("shell-after:"),
            "application renderer lost panels or successful follow-up output after child failure; \
             focus={:?}, active_panel={:?}, shell_status={:?}, size={:?}, \
             visible_text={after:?}, rendered_text={rendered_text:?}",
            application.focus(),
            application.active_panel(),
            shell.status(),
            snapshot.size,
        );
        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Char('q'),
                    KeyModifiers::ALT,
                ),
                InputDispatch::Quit
            ),
            "application command boundary did not preserve global quit routing after the failed \
         child; focus={:?}, active_panel={:?}, shell_status={:?}, size={:?}, \
         visible_text={after:?}",
            application.focus(),
            application.active_panel(),
            shell.status(),
            snapshot.size
        );
    }

    #[test]
    fn configured_shell_exit_reaches_composition_and_renderer_as_a_lifecycle_event() {
        let config = ShellConfig {
            executable: OsString::from("/bin/sh"),
            environment: [(OsString::from("LC_ALL"), OsString::from("C"))]
                .into_iter()
                .collect(),
            ..ShellConfig::default()
        };
        let session = PtyTerminalSession::spawn(config, TerminalSize::new(80, 16))
            .expect("PTY/application boundary failed to spawn configured exit fixture");
        let terminal = TerminalStateEngine::new(GridSize::new(80, 16));
        let mut shell = ShellComposition::new(session, terminal, DisabledClipboard);
        let mut application = ApplicationState::new(location("left-exit"), location("right-exit"));
        let mut keymap = Keymap::from_bindings([("alt+s", "shell.focus")]).unwrap();

        application.handle_event(Event::Command(Command::FocusShell));
        route_shell_line(&mut shell, &mut keymap, &mut application, "exit 23");
        tick_until_status(&mut shell, "Shell session exited with status 23");
        shell.tick().unwrap_or_else(|error| {
            panic!(
                "PTY/application composition panicked after configured-shell exit; \
                 shell_status={:?}, size={:?}, visible_text={:?}, error={error}",
                shell.status(),
                shell.snapshot().size,
                visible_text(&shell.snapshot()),
            )
        });

        let snapshot = shell.snapshot();
        let config = Config::default();
        let mut rendered = Terminal::new(TestBackend::new(100, 30)).unwrap();
        rendered
            .draw(|frame| {
                render::render_with_shell_status(
                    frame,
                    &application,
                    Some(&snapshot),
                    shell.status(),
                    &config.theme,
                    &config.behavior,
                );
            })
            .unwrap();
        let rendered_text: String = rendered
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            rendered_text.contains("Shell session exited with status 23"),
            "application renderer did not expose configured-shell exit as a lifecycle event; \
             shell_status={:?}, size={:?}, visible_text={:?}, rendered_text={rendered_text:?}",
            shell.status(),
            snapshot.size,
            visible_text(&snapshot),
        );
    }
}

#[cfg(target_os = "windows")]
mod windows_pipeline {
    use std::{
        ffi::OsString,
        time::{Duration, Instant},
    };

    use aardvark::shell::{DisabledClipboard, ShellComposition};
    use aardvark_core::{
        application::{ApplicationState, Command, Event, FocusTarget, LocationSnapshot, PanelId},
        location::IdentityFactory,
    };
    use aardvark_terminal::{
        PtyTerminalSession, ShellConfig, TerminalSession, TerminalSize,
        state::{CursorShape, GridSize, TerminalState, TerminalStateEngine},
    };
    use aardvark_tui::{
        config::Config,
        input::{InputDispatch, Keymap, ShellViewport},
        render,
    };
    use crossterm::event::{Event as TerminalEvent, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};

    fn location(name: &str) -> LocationSnapshot {
        let identities = IdentityFactory::new(format!("windows-pipeline-{name}")).unwrap();
        let id = identities.location_from_bytes(name.as_bytes());
        LocationSnapshot::new(id, name.into(), Vec::new()).unwrap()
    }

    fn visible_text(snapshot: &aardvark_terminal::state::GridSnapshot) -> String {
        snapshot
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect()
    }

    fn tick_until(
        shell: &mut ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
        expected: &str,
        predicate: impl Fn(
            &ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
        ) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            shell.tick().expect("PTY layer failed while polling ConPTY");
            if predicate(shell) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let snapshot = shell.snapshot();
        panic!(
            "terminal layer did not observe {expected} before the deadline; \
             shell_status={:?}, size={:?}, alternate_screen={}, cursor={:?}, visible_text={:?}",
            shell.status(),
            snapshot.size,
            snapshot.alternate_screen,
            snapshot.cursor,
            visible_text(&snapshot),
        );
    }

    fn route_shell_line(
        shell: &mut ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
        keymap: &mut Keymap,
        application: &mut ApplicationState,
        line: &str,
    ) {
        for code in line
            .chars()
            .map(KeyCode::Char)
            .chain(std::iter::once(KeyCode::Enter))
        {
            let snapshot = shell.snapshot();
            let dispatch = keymap.route(
                application,
                TerminalEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)),
                &snapshot,
                None,
            );
            let InputDispatch::ShellInput(bytes) = dispatch else {
                panic!(
                    "application input boundary did not route PowerShell line {line:?}; \
                     code={code:?}, dispatch={dispatch:?}, focus={:?}, shell_status={:?}, \
                     size={:?}, visible_text={:?}",
                    application.focus(),
                    shell.status(),
                    snapshot.size,
                    visible_text(&snapshot),
                );
            };
            assert!(
                shell.queue_input(&bytes),
                "PTY/ConPTY application boundary rejected routed input for PowerShell line \
                 {line:?}; code={code:?}, shell_status={:?}, size={:?}, visible_text={:?}",
                shell.status(),
                snapshot.size,
                visible_text(&snapshot),
            );
            shell.tick().unwrap_or_else(|error| {
                panic!(
                    "PTY/ConPTY application boundary failed while routing PowerShell line \
                     {line:?}; code={code:?}, shell_status={:?}, size={:?}, \
                     visible_text={:?}, error={error}",
                    shell.status(),
                    snapshot.size,
                    visible_text(&snapshot),
                )
            });
        }
    }

    fn route_command(
        shell: &ShellComposition<PtyTerminalSession, TerminalStateEngine, DisabledClipboard>,
        keymap: &mut Keymap,
        application: &mut ApplicationState,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> InputDispatch {
        let snapshot = shell.snapshot();
        keymap.route(
            application,
            TerminalEvent::Key(KeyEvent::new(code, modifiers)),
            &snapshot,
            None,
        )
    }

    fn marker_value(text: &str, marker: &str) -> String {
        text.split(marker)
            .nth(1)
            .and_then(|suffix| suffix.split_whitespace().next())
            .unwrap_or_else(|| {
                panic!(
                    "PTY/ConPTY application boundary did not expose marker {marker:?}; \
                     visible_text={text:?}"
                )
            })
            .to_owned()
    }

    #[test]
    fn conpty_emulator_and_production_input_cover_the_embedded_shell_contract() {
        let script = r#"
$escape = [char]27
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::Write("abcdefghijklmnopqrstuvwxyz")
$null = [Console]::ReadLine()
[Console]::Write("$escape[?1049h$escape[2J$escape[H$escape[?25h$escape[6 q$escape[?2004h")
[Console]::Write("界 default")
$routed = [Console]::ReadLine()
[Console]::Write("`r`nACK:$routed")
"#;
        let config = ShellConfig {
            executable: OsString::from("powershell.exe"),
            args: vec![
                OsString::from("-NoLogo"),
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
                OsString::from("-Command"),
                OsString::from(script),
            ],
            ..ShellConfig::default()
        };
        let session = PtyTerminalSession::spawn(config, TerminalSize::new(10, 4))
            .expect("PTY layer failed to create ConPTY");
        let terminal = TerminalStateEngine::new(GridSize::new(10, 4));
        let mut shell = ShellComposition::new(session, terminal, DisabledClipboard);

        tick_until(&mut shell, "initial child output", |shell| {
            visible_text(&shell.snapshot()).contains("yz")
        });
        shell
            .session()
            .resize(TerminalSize::new(24, 8))
            .expect("PTY layer failed to resize ConPTY");
        shell.terminal_mut().resize(GridSize::new(24, 8));
        assert!(
            visible_text(&shell.snapshot()).contains("abcdefghijklmnop"),
            "terminal layer did not reflow primary-screen content after resize"
        );
        shell.queue_input(b"\r\n");

        tick_until(&mut shell, "alternate-screen terminal modes", |shell| {
            let snapshot = shell.snapshot();
            snapshot.alternate_screen && snapshot.bracketed_paste
        });
        let snapshot = shell.snapshot();
        assert_eq!(snapshot.size, GridSize::new(24, 8), "terminal layer size");
        assert!(snapshot.alternate_screen, "terminal layer alternate screen");
        assert!(snapshot.bracketed_paste, "terminal layer paste mode");
        assert!(snapshot.cursor.visible, "terminal layer cursor visibility");
        assert_eq!(
            snapshot.cursor.shape,
            CursorShape::Bar,
            "terminal layer cursor shape"
        );
        let wide = snapshot
            .cells
            .iter()
            .find(|cell| cell.text == "界")
            .expect("terminal layer did not retain the wide Unicode cell");
        assert!(wide.attributes.wide, "terminal layer Unicode width");
        assert!(
            snapshot
                .cells
                .iter()
                .any(|cell| cell.attributes.wide_spacer),
            "terminal layer Unicode spacer"
        );

        let mut application = ApplicationState::new(location("left"), location("right"));
        application.handle_event(Event::Command(Command::FocusShell));
        let mut keymap = Keymap::from_bindings([("ctrl+o", "shell.focus")]).unwrap();
        let dispatch = keymap.route(
            &mut application,
            TerminalEvent::Paste("pasted".to_owned()),
            &snapshot,
            Some(ShellViewport {
                x: 0,
                y: 0,
                width: 24,
                height: 8,
            }),
        );
        assert_eq!(
            dispatch,
            InputDispatch::ShellInput(b"\x1b[200~pasted\x1b[201~".to_vec()),
            "terminal input layer bracketed paste"
        );

        assert!(shell.queue_input(b"routed-through-production\r\n"));
        tick_until(&mut shell, "routed child acknowledgement", |shell| {
            visible_text(&shell.snapshot()).contains("ACK:routed-through")
        });
        tick_until(&mut shell, "clean child exit", |shell| {
            shell.status() == Some("Shell session exited with status 0")
        });
    }

    #[test]
    fn failed_child_then_follow_up_remains_usable_through_the_conpty_application_pipeline() {
        let config = ShellConfig {
            executable: OsString::from("powershell.exe"),
            args: vec![
                OsString::from("-NoLogo"),
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
            ],
            environment: [(OsString::from("LC_ALL"), OsString::from("C"))]
                .into_iter()
                .collect(),
            ..ShellConfig::default()
        };
        let session = PtyTerminalSession::spawn(config, TerminalSize::new(120, 30))
            .expect("PTY/ConPTY application boundary failed to spawn configured PowerShell");
        let terminal = TerminalStateEngine::new(GridSize::new(120, 30));
        let mut shell = ShellComposition::new(session, terminal, DisabledClipboard);
        let mut application =
            ApplicationState::new(location("left-conpty"), location("right-conpty"));
        let mut keymap = Keymap::from_bindings([
            ("alt+s", "shell.focus"),
            ("tab", "panel.focus-other"),
            ("alt+m", "shell.toggle-maximized"),
            ("alt+q", "app.quit"),
        ])
        .unwrap();

        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Char('s'),
                    KeyModifiers::ALT,
                ),
                InputDispatch::Effects(_)
            ),
            "application command boundary did not dispatch shell focus before the ConPTY scenario; \
         focus={:?}, shell_status={:?}, size={:?}, visible_text={:?}",
            application.focus(),
            shell.status(),
            shell.snapshot().size,
            visible_text(&shell.snapshot())
        );
        assert_eq!(
            application.focus(),
            FocusTarget::Shell,
            "application command boundary did not focus PowerShell before the ConPTY scenario; \
             shell_status={:?}, size={:?}, visible_text={:?}",
            shell.status(),
            shell.snapshot().size,
            visible_text(&shell.snapshot())
        );
        route_shell_line(
            &mut shell,
            &mut keymap,
            &mut application,
            "Write-Output (\"shell-\" + \"before:\" + $PID)",
        );
        tick_until(
            &mut shell,
            "configured PowerShell PID before child failure",
            |shell| visible_text(&shell.snapshot()).contains("shell-before:"),
        );
        let before = visible_text(&shell.snapshot());
        let before_pid = marker_value(&before, "shell-before:");

        route_shell_line(
            &mut shell,
            &mut keymap,
            &mut application,
            "git tatu; Write-Output (\"child-\" + \"status:\" + $LASTEXITCODE)",
        );
        tick_until(&mut shell, "Git child failure and exit status", |shell| {
            visible_text(&shell.snapshot()).contains("child-status:")
        });
        let failure = visible_text(&shell.snapshot());
        assert!(
            failure.contains("git: 'tatu' is not a git command"),
            "PTY/ConPTY application boundary did not expose Git's child failure; \
             shell_status={:?}, size={:?}, before_pid={before_pid:?}, visible_text={failure:?}",
            shell.status(),
            shell.snapshot().size,
        );
        let child_status = marker_value(&failure, "child-status:");
        assert_ne!(
            child_status,
            "0",
            "PTY/ConPTY application boundary exposed a successful Git child status; \
             shell_status={:?}, size={:?}, before_pid={before_pid:?}, visible_text={failure:?}",
            shell.status(),
            shell.snapshot().size,
        );

        let config = Config::default();
        let failure_snapshot = shell.snapshot();
        let mut failure_render = Terminal::new(TestBackend::new(122, 40)).unwrap();
        failure_render
            .draw(|frame| {
                render::render_with_shell_status(
                    frame,
                    &application,
                    Some(&failure_snapshot),
                    shell.status(),
                    &config.theme,
                    &config.behavior,
                );
            })
            .unwrap();
        let failure_rendered_text: String = failure_render
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            failure_rendered_text.contains("git: 'tatu' is not a git command"),
            "application renderer did not display the ConPTY Git child failure; \
             focus={:?}, active_panel={:?}, shell_status={:?}, size={:?}, \
             before_pid={before_pid:?}, visible_text={failure:?}, \
             rendered_text={failure_rendered_text:?}",
            application.focus(),
            application.active_panel(),
            shell.status(),
            failure_snapshot.size,
        );

        route_shell_line(
            &mut shell,
            &mut keymap,
            &mut application,
            "$e=[char]27; [Console]::Write(\"$e[2J$e[H\"); Write-Output (\"shell-\" + \"after:\" + $PID)",
        );
        tick_until(&mut shell, "successful follow-up command", |shell| {
            visible_text(&shell.snapshot()).contains("shell-after:")
        });
        let after = visible_text(&shell.snapshot());
        let after_pid = marker_value(&after, "shell-after:");
        assert_eq!(
            after_pid,
            before_pid,
            "PTY/ConPTY application boundary replaced PowerShell after a failed child; \
             shell_status={:?}, size={:?}, visible_text={after:?}",
            shell.status(),
            shell.snapshot().size,
        );

        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Char('s'),
                    KeyModifiers::ALT,
                ),
                InputDispatch::Effects(_)
            ),
            "application command boundary did not dispatch panel focus after the ConPTY child \
         failure; focus={:?}, shell_status={:?}, size={:?}, visible_text={after:?}",
            application.focus(),
            shell.status(),
            shell.snapshot().size
        );
        assert_eq!(
            application.focus(),
            FocusTarget::Panel,
            "application command boundary did not return focus to the panels after the ConPTY \
             child failure; shell_status={:?}, size={:?}, visible_text={after:?}",
            shell.status(),
            shell.snapshot().size
        );
        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Tab,
                    KeyModifiers::NONE,
                ),
                InputDispatch::Effects(_)
            ),
            "application command boundary did not dispatch panel switching after the ConPTY child \
         failure; focus={:?}, active_panel={:?}, shell_status={:?}, visible_text={after:?}",
            application.focus(),
            application.active_panel(),
            shell.status()
        );
        assert_eq!(
            application.active_panel(),
            PanelId::Right,
            "application command boundary did not switch panels after the ConPTY child failure; \
             focus={:?}, shell_status={:?}, size={:?}, visible_text={after:?}",
            application.focus(),
            shell.status(),
            shell.snapshot().size
        );
        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Char('m'),
                    KeyModifiers::ALT,
                ),
                InputDispatch::Effects(_)
            ),
            "application command boundary did not dispatch ConPTY shell maximize after child \
         failure; focus={:?}, active_panel={:?}, shell_status={:?}, visible_text={after:?}",
            application.focus(),
            application.active_panel(),
            shell.status()
        );
        assert!(
            application.shell().maximized(),
            "application command boundary did not maximize the ConPTY shell after child \
             failure; focus={:?}, active_panel={:?}, shell_status={:?}, visible_text={after:?}",
            application.focus(),
            application.active_panel(),
            shell.status(),
        );
        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Char('m'),
                    KeyModifiers::ALT,
                ),
                InputDispatch::Effects(_)
            ),
            "application command boundary did not restore the split panel/ConPTY layout after child \
         failure; focus={:?}, active_panel={:?}, shell_status={:?}, visible_text={after:?}",
            application.focus(),
            application.active_panel(),
            shell.status()
        );

        let snapshot = shell.snapshot();
        let mut rendered = Terminal::new(TestBackend::new(122, 40)).unwrap();
        rendered
            .draw(|frame| {
                render::render_with_shell_status(
                    frame,
                    &application,
                    Some(&snapshot),
                    shell.status(),
                    &config.theme,
                    &config.behavior,
                );
            })
            .unwrap();
        let rendered_text: String = rendered
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            rendered_text.contains("left-conpty")
                && rendered_text.contains("right-conpty")
                && rendered_text.contains("shell-after:"),
            "application renderer lost panels or successful ConPTY follow-up output after child \
             failure; focus={:?}, active_panel={:?}, shell_status={:?}, size={:?}, \
             visible_text={after:?}, rendered_text={rendered_text:?}",
            application.focus(),
            application.active_panel(),
            shell.status(),
            snapshot.size,
        );
        assert!(
            matches!(
                route_command(
                    &shell,
                    &mut keymap,
                    &mut application,
                    KeyCode::Char('q'),
                    KeyModifiers::ALT,
                ),
                InputDispatch::Quit
            ),
            "application command boundary did not preserve global quit routing after the ConPTY \
         child failure; focus={:?}, active_panel={:?}, shell_status={:?}, size={:?}, \
         visible_text={after:?}",
            application.focus(),
            application.active_panel(),
            shell.status(),
            snapshot.size
        );
    }

    #[test]
    fn configured_powershell_exit_reaches_composition_and_renderer_as_a_lifecycle_event() {
        let config = ShellConfig {
            executable: OsString::from("powershell.exe"),
            args: vec![
                OsString::from("-NoLogo"),
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
            ],
            ..ShellConfig::default()
        };
        let session = PtyTerminalSession::spawn(config, TerminalSize::new(80, 16))
            .expect("PTY/ConPTY application boundary failed to spawn configured exit fixture");
        let terminal = TerminalStateEngine::new(GridSize::new(80, 16));
        let mut shell = ShellComposition::new(session, terminal, DisabledClipboard);
        let mut application =
            ApplicationState::new(location("left-conpty-exit"), location("right-conpty-exit"));
        let mut keymap = Keymap::from_bindings([("alt+s", "shell.focus")]).unwrap();

        application.handle_event(Event::Command(Command::FocusShell));
        route_shell_line(&mut shell, &mut keymap, &mut application, "exit 23");
        tick_until(
            &mut shell,
            "configured PowerShell exit status 23",
            |shell| shell.status() == Some("Shell session exited with status 23"),
        );
        shell.tick().unwrap_or_else(|error| {
            panic!(
                "PTY/ConPTY application composition failed after configured PowerShell exit; \
                 shell_status={:?}, size={:?}, visible_text={:?}, error={error}",
                shell.status(),
                shell.snapshot().size,
                visible_text(&shell.snapshot()),
            )
        });

        let snapshot = shell.snapshot();
        let config = Config::default();
        let mut rendered = Terminal::new(TestBackend::new(100, 30)).unwrap();
        rendered
            .draw(|frame| {
                render::render_with_shell_status(
                    frame,
                    &application,
                    Some(&snapshot),
                    shell.status(),
                    &config.theme,
                    &config.behavior,
                );
            })
            .unwrap();
        let rendered_text: String = rendered
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            rendered_text.contains("Shell session exited with status 23"),
            "application renderer did not expose configured PowerShell exit as a lifecycle event; \
             shell_status={:?}, size={:?}, visible_text={:?}, rendered_text={rendered_text:?}",
            shell.status(),
            snapshot.size,
            visible_text(&snapshot),
        );
    }

    #[test]
    fn windows_pipeline_uses_the_platform_neutral_contract_types() {
        fn assert_contract<
            S: aardvark_terminal::TerminalSession,
            T: aardvark_terminal::state::TerminalState,
        >() {
        }
        assert_contract::<
            aardvark_terminal::PtyTerminalSession,
            aardvark_terminal::state::TerminalStateEngine,
        >();
        assert_eq!(
            aardvark_terminal::TerminalSize::new(120, 40)
                .validate()
                .unwrap()
                .columns,
            120
        );
    }
}
