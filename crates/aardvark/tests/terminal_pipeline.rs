#[cfg(unix)]
mod unix_pipeline {
    use std::{
        ffi::OsString,
        time::{Duration, Instant},
    };

    use aardvark::shell::{DisabledClipboard, ShellComposition};
    use aardvark_core::{
        application::{ApplicationState, Command, Event, LocationSnapshot},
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
        panic!("PTY fixture did not reach its expected terminal state");
    }

    fn visible_text(snapshot: &aardvark_terminal::state::GridSnapshot) -> String {
        snapshot
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect()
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
}

#[cfg(target_os = "windows")]
#[test]
fn windows_pipeline_uses_the_same_platform_neutral_contract_types() {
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
