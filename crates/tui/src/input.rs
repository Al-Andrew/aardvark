use std::{collections::HashMap, error::Error, fmt, str::FromStr};

use aardvark_core::application::{
    ApplicationState, Command, CommandName, Effect, Event, FocusTarget, OperationPrompt,
    OperationStatus,
};
use aardvark_terminal::{
    input::{
        Key as TerminalKey, Modifiers as TerminalModifiers, MouseButton as TerminalMouseButton,
        MouseKind as TerminalMouseKind, encode_key, encode_mouse, encode_paste,
    },
    state::GridSnapshot,
};
use crossterm::event::{
    Event as TerminalEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton,
    MouseEventKind,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InputAction {
    Command(Command),
    ScriptCommand(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InputDispatch {
    Ignored,
    Quit,
    Effects(Vec<Effect>),
    EffectsAndShellInput(Vec<Effect>, Vec<u8>),
    ShellInput(Vec<u8>),
    ScriptCommand(String),
    ScriptPrompt(ScriptPromptResponse),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScriptPromptResponse {
    Confirmed(bool),
    Cancelled,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InputContext {
    script_prompt_active: bool,
}

impl InputContext {
    pub const fn script_prompt() -> Self {
        Self {
            script_prompt_active: true,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct KeyStroke {
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl KeyStroke {
    pub fn from_event(event: KeyEvent) -> Option<Self> {
        if !matches!(event.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return None;
        }
        Some(Self::normalized(event.code, event.modifiers))
    }

    fn normalized(code: KeyCode, mut modifiers: KeyModifiers) -> Self {
        let code = match code {
            KeyCode::Char(character) if character.is_ascii_uppercase() => {
                modifiers.insert(KeyModifiers::SHIFT);
                KeyCode::Char(character.to_ascii_lowercase())
            }
            KeyCode::BackTab => {
                modifiers.insert(KeyModifiers::SHIFT);
                KeyCode::BackTab
            }
            KeyCode::Tab if modifiers.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
            code => code,
        };
        Self { code, modifiers }
    }
}

impl fmt::Display for KeyStroke {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (modifier, name) in [
            (KeyModifiers::CONTROL, "ctrl"),
            (KeyModifiers::ALT, "alt"),
            (KeyModifiers::SHIFT, "shift"),
            (KeyModifiers::SUPER, "super"),
        ] {
            let redundant_back_tab_shift =
                self.code == KeyCode::BackTab && modifier == KeyModifiers::SHIFT;
            if self.modifiers.contains(modifier) && !redundant_back_tab_shift {
                write!(formatter, "{name}+")?;
            }
        }
        match self.code {
            KeyCode::Backspace => formatter.write_str("backspace"),
            KeyCode::Enter => formatter.write_str("enter"),
            KeyCode::Left => formatter.write_str("left"),
            KeyCode::Right => formatter.write_str("right"),
            KeyCode::Up => formatter.write_str("up"),
            KeyCode::Down => formatter.write_str("down"),
            KeyCode::Home => formatter.write_str("home"),
            KeyCode::End => formatter.write_str("end"),
            KeyCode::PageUp => formatter.write_str("page-up"),
            KeyCode::PageDown => formatter.write_str("page-down"),
            KeyCode::Tab => formatter.write_str("tab"),
            KeyCode::BackTab => formatter.write_str("back-tab"),
            KeyCode::Delete => formatter.write_str("delete"),
            KeyCode::Insert => formatter.write_str("insert"),
            KeyCode::Esc => formatter.write_str("esc"),
            KeyCode::F(number) => write!(formatter, "f{number}"),
            KeyCode::Char(character) => write!(formatter, "{character}"),
            _ => formatter.write_str("unsupported"),
        }
    }
}

impl FromStr for KeyStroke {
    type Err = KeyParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        if value.is_empty() {
            return Err(KeyParseError(value.to_owned()));
        }
        let parts: Vec<_> = value.split('+').collect();
        let (key, modifier_names) = parts
            .split_last()
            .expect("a nonempty string has at least one part");
        let mut modifiers = KeyModifiers::NONE;
        for modifier in modifier_names {
            let flag = match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => KeyModifiers::CONTROL,
                "alt" => KeyModifiers::ALT,
                "shift" => KeyModifiers::SHIFT,
                "super" => KeyModifiers::SUPER,
                _ => return Err(KeyParseError(value.to_owned())),
            };
            if modifiers.contains(flag) {
                return Err(KeyParseError(value.to_owned()));
            }
            modifiers.insert(flag);
        }
        let lower = key.to_ascii_lowercase();
        let code = match lower.as_str() {
            "backspace" => KeyCode::Backspace,
            "enter" => KeyCode::Enter,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "page-up" | "pageup" => KeyCode::PageUp,
            "page-down" | "pagedown" => KeyCode::PageDown,
            "tab" => KeyCode::Tab,
            "back-tab" | "backtab" => KeyCode::BackTab,
            "delete" => KeyCode::Delete,
            "insert" => KeyCode::Insert,
            "esc" | "escape" => KeyCode::Esc,
            "space" => KeyCode::Char(' '),
            _ if lower.strip_prefix('f').is_some_and(|number| {
                !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
            }) =>
            {
                let number = lower[1..]
                    .parse::<u8>()
                    .ok()
                    .filter(|number| (1..=24).contains(number))
                    .ok_or_else(|| KeyParseError(value.to_owned()))?;
                KeyCode::F(number)
            }
            _ => {
                let mut characters = key.chars();
                let character = characters
                    .next()
                    .filter(|_| characters.next().is_none())
                    .ok_or_else(|| KeyParseError(value.to_owned()))?;
                if character.is_ascii_uppercase() {
                    modifiers.insert(KeyModifiers::SHIFT);
                    KeyCode::Char(character.to_ascii_lowercase())
                } else {
                    KeyCode::Char(character)
                }
            }
        };
        Ok(Self::normalized(code, modifiers))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyParseError(String);

impl fmt::Display for KeyParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid key '{}'; use forms such as 'up', 'enter', or 'ctrl+x'",
            self.0
        )
    }
}

impl Error for KeyParseError {}

#[derive(Clone, Debug)]
pub struct Keymap {
    bindings: HashMap<KeyStroke, InputAction>,
    pressed_mouse: Option<TerminalMouseButton>,
}

impl Keymap {
    pub fn from_bindings<I, K, C>(bindings: I) -> Result<Self, KeymapError>
    where
        I: IntoIterator<Item = (K, C)>,
        K: AsRef<str>,
        C: AsRef<str>,
    {
        let mut translated = HashMap::new();
        for (index, (key, command)) in bindings.into_iter().enumerate() {
            let setting = format!("keymap.bindings[{index}]");
            let key: KeyStroke =
                key.as_ref()
                    .parse()
                    .map_err(|source| KeymapError::InvalidKey {
                        setting: setting.clone(),
                        source,
                    })?;
            let command_name = command.as_ref();
            let action = match command_name.parse::<CommandName>() {
                Ok(name) => {
                    let command =
                        Command::from_name(name).map_err(|_| KeymapError::CommandRequiresText {
                            setting: setting.clone(),
                            command: command_name.to_owned(),
                        })?;
                    InputAction::Command(command)
                }
                Err(_)
                    if command_name.starts_with("script.")
                        && command_name.len() > "script.".len()
                        && command_name.len() <= 128 =>
                {
                    InputAction::ScriptCommand(command_name.to_owned())
                }
                Err(_) => {
                    return Err(KeymapError::InvalidCommand {
                        setting: setting.clone(),
                        command: command_name.to_owned(),
                    });
                }
            };
            if let Some(previous) = translated.insert(key.clone(), action) {
                let previous = action_name(&previous);
                return Err(KeymapError::Duplicate {
                    setting,
                    key: key.to_string(),
                    previous,
                    command: command_name.to_owned(),
                });
            }
        }
        Ok(Self {
            bindings: translated,
            pressed_mouse: None,
        })
    }

    pub fn translate(&self, event: KeyEvent) -> Option<InputAction> {
        KeyStroke::from_event(event).and_then(|key| self.bindings.get(&key).cloned())
    }

    pub fn dispatch(&self, application: &mut ApplicationState, event: KeyEvent) -> InputDispatch {
        match self.translate(event) {
            Some(InputAction::Command(Command::Quit)) => InputDispatch::Quit,
            Some(InputAction::Command(command)) => {
                InputDispatch::Effects(application.handle_event(Event::Command(command)))
            }
            Some(InputAction::ScriptCommand(command)) => InputDispatch::ScriptCommand(command),
            None => InputDispatch::Ignored,
        }
    }

    pub fn route(
        &mut self,
        application: &mut ApplicationState,
        event: TerminalEvent,
        terminal: &GridSnapshot,
        shell_viewport: Option<ShellViewport>,
    ) -> InputDispatch {
        self.route_with_context(
            application,
            event,
            terminal,
            shell_viewport,
            InputContext::default(),
        )
    }

    pub fn route_with_context(
        &mut self,
        application: &mut ApplicationState,
        event: TerminalEvent,
        terminal: &GridSnapshot,
        shell_viewport: Option<ShellViewport>,
        context: InputContext,
    ) -> InputDispatch {
        if let TerminalEvent::Key(key) = event {
            if let Some(action) = self.translate(key) {
                if let InputAction::Command(command) = &action
                    && is_shell_management_or_quit(command)
                {
                    return dispatch_command(
                        application,
                        command.clone(),
                        terminal.focus_reporting,
                    );
                }
                if context.script_prompt_active
                    && let Some(response) = script_prompt_response(key)
                {
                    return InputDispatch::ScriptPrompt(response);
                }
                match action {
                    InputAction::ScriptCommand(command)
                        if application.focus() == FocusTarget::Panel =>
                    {
                        return InputDispatch::ScriptCommand(command);
                    }
                    InputAction::Command(command)
                        if application.focus() == FocusTarget::Panel
                            || is_global_command(application, &command) =>
                    {
                        return dispatch_command(application, command, terminal.focus_reporting);
                    }
                    InputAction::Command(_) | InputAction::ScriptCommand(_) => {}
                }
            } else if context.script_prompt_active
                && let Some(response) = script_prompt_response(key)
            {
                return InputDispatch::ScriptPrompt(response);
            }
            if application.focus() != FocusTarget::Shell
                || !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
            {
                return InputDispatch::Ignored;
            }
            let Some(key_code) = terminal_key(key.code) else {
                return InputDispatch::Ignored;
            };
            return bytes_dispatch(encode_key(
                key_code,
                TerminalModifiers {
                    shift: key.modifiers.contains(KeyModifiers::SHIFT),
                    alt: key.modifiers.contains(KeyModifiers::ALT),
                    control: key.modifiers.contains(KeyModifiers::CONTROL),
                },
                terminal,
            ));
        }
        if application.focus() != FocusTarget::Shell {
            return InputDispatch::Ignored;
        }
        match event {
            TerminalEvent::Paste(text) => bytes_dispatch(encode_paste(&text, terminal)),
            TerminalEvent::FocusGained if terminal.focus_reporting => {
                InputDispatch::ShellInput(b"\x1b[I".to_vec())
            }
            TerminalEvent::FocusLost if terminal.focus_reporting => {
                InputDispatch::ShellInput(b"\x1b[O".to_vec())
            }
            TerminalEvent::Mouse(mouse) => {
                let Some(viewport) = shell_viewport else {
                    return InputDispatch::Ignored;
                };
                let Some((column, row)) = viewport.relative(mouse.column, mouse.row) else {
                    return InputDispatch::Ignored;
                };
                let Some((kind, button)) = terminal_mouse(mouse.kind, &mut self.pressed_mouse)
                else {
                    return InputDispatch::Ignored;
                };
                bytes_dispatch(encode_mouse(
                    kind,
                    button,
                    TerminalModifiers {
                        shift: mouse.modifiers.contains(KeyModifiers::SHIFT),
                        alt: mouse.modifiers.contains(KeyModifiers::ALT),
                        control: mouse.modifiers.contains(KeyModifiers::CONTROL),
                    },
                    column,
                    row,
                    terminal,
                ))
            }
            _ => InputDispatch::Ignored,
        }
    }

    pub fn with_overrides(mut self, overrides: Self) -> Self {
        self.bindings.extend(overrides.bindings);
        self
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellViewport {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl ShellViewport {
    fn relative(self, column: u16, row: u16) -> Option<(u16, u16)> {
        (column >= self.x
            && row >= self.y
            && column < self.x.saturating_add(self.width)
            && row < self.y.saturating_add(self.height))
        .then(|| (column - self.x, row - self.y))
    }
}

fn dispatch_command(
    application: &mut ApplicationState,
    command: Command,
    focus_reporting: bool,
) -> InputDispatch {
    let previous_focus = application.focus();
    let dispatch = if command == Command::Quit {
        InputDispatch::Quit
    } else {
        InputDispatch::Effects(application.handle_event(Event::Command(command)))
    };
    if focus_reporting && previous_focus != application.focus() {
        let focus = match application.focus() {
            FocusTarget::Panel => b"\x1b[O".to_vec(),
            FocusTarget::Shell => b"\x1b[I".to_vec(),
        };
        if let InputDispatch::Effects(effects) = dispatch {
            return InputDispatch::EffectsAndShellInput(effects, focus);
        }
    }
    dispatch
}

fn is_global_command(application: &ApplicationState, command: &Command) -> bool {
    match command {
        Command::Quit
        | Command::FocusShell
        | Command::ToggleShellCollapsed
        | Command::ToggleShellMaximized
        | Command::GrowShell
        | Command::ShrinkShell
        | Command::SyncShellToPanel => true,
        Command::CancelOperation => application.operation().is_some(),
        Command::ConfirmOperation => matches!(
            application.operation(),
            Some(OperationStatus::Prompt(
                OperationPrompt::ConfirmMove { .. } | OperationPrompt::ResolveConflicts { .. }
            ))
        ),
        Command::SkipConflicts => matches!(
            application.operation(),
            Some(OperationStatus::Prompt(
                OperationPrompt::ResolveConflicts { .. }
            ))
        ),
        _ => false,
    }
}

fn is_shell_management_or_quit(command: &Command) -> bool {
    matches!(
        command,
        Command::Quit
            | Command::FocusShell
            | Command::ToggleShellCollapsed
            | Command::ToggleShellMaximized
            | Command::GrowShell
            | Command::ShrinkShell
            | Command::SyncShellToPanel
    )
}

fn script_prompt_response(key: KeyEvent) -> Option<ScriptPromptResponse> {
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
        || key.modifiers != KeyModifiers::NONE
    {
        return None;
    }
    match key.code {
        KeyCode::Char('y' | 'Y') => Some(ScriptPromptResponse::Confirmed(true)),
        KeyCode::Char('n' | 'N') => Some(ScriptPromptResponse::Confirmed(false)),
        KeyCode::Esc => Some(ScriptPromptResponse::Cancelled),
        _ => None,
    }
}

fn bytes_dispatch(bytes: Vec<u8>) -> InputDispatch {
    if bytes.is_empty() {
        InputDispatch::Ignored
    } else {
        InputDispatch::ShellInput(bytes)
    }
}

fn terminal_key(code: KeyCode) -> Option<TerminalKey> {
    Some(match code {
        KeyCode::Char(character) => TerminalKey::Char(character),
        KeyCode::Enter => TerminalKey::Enter,
        KeyCode::Tab => TerminalKey::Tab,
        KeyCode::BackTab => TerminalKey::BackTab,
        KeyCode::Backspace => TerminalKey::Backspace,
        KeyCode::Esc => TerminalKey::Escape,
        KeyCode::Up => TerminalKey::Up,
        KeyCode::Down => TerminalKey::Down,
        KeyCode::Left => TerminalKey::Left,
        KeyCode::Right => TerminalKey::Right,
        KeyCode::Home => TerminalKey::Home,
        KeyCode::End => TerminalKey::End,
        KeyCode::Insert => TerminalKey::Insert,
        KeyCode::Delete => TerminalKey::Delete,
        KeyCode::PageUp => TerminalKey::PageUp,
        KeyCode::PageDown => TerminalKey::PageDown,
        KeyCode::F(number) => TerminalKey::Function(number),
        _ => return None,
    })
}

fn terminal_mouse(
    kind: MouseEventKind,
    pressed: &mut Option<TerminalMouseButton>,
) -> Option<(TerminalMouseKind, Option<TerminalMouseButton>)> {
    let map_button = |button| match button {
        MouseButton::Left => TerminalMouseButton::Left,
        MouseButton::Middle => TerminalMouseButton::Middle,
        MouseButton::Right => TerminalMouseButton::Right,
    };
    Some(match kind {
        MouseEventKind::Down(button) => {
            let button = map_button(button);
            *pressed = Some(button);
            (TerminalMouseKind::Press, Some(button))
        }
        MouseEventKind::Up(button) => {
            let button = map_button(button);
            *pressed = None;
            (TerminalMouseKind::Release, Some(button))
        }
        MouseEventKind::Drag(button) => {
            let button = map_button(button);
            *pressed = Some(button);
            (TerminalMouseKind::Drag, Some(button))
        }
        MouseEventKind::Moved => (TerminalMouseKind::Move, *pressed),
        MouseEventKind::ScrollUp => (TerminalMouseKind::Press, Some(TerminalMouseButton::WheelUp)),
        MouseEventKind::ScrollDown => (
            TerminalMouseKind::Press,
            Some(TerminalMouseButton::WheelDown),
        ),
        MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => return None,
    })
}

fn action_name(action: &InputAction) -> String {
    match action {
        InputAction::Command(command) => command.name().as_str().to_owned(),
        InputAction::ScriptCommand(command) => command.clone(),
    }
}

#[derive(Debug)]
pub enum KeymapError {
    InvalidKey {
        setting: String,
        source: KeyParseError,
    },
    InvalidCommand {
        setting: String,
        command: String,
    },
    CommandRequiresText {
        setting: String,
        command: String,
    },
    Duplicate {
        setting: String,
        key: String,
        previous: String,
        command: String,
    },
}

impl KeymapError {
    pub fn setting(&self) -> &str {
        match self {
            Self::InvalidKey { setting, .. }
            | Self::InvalidCommand { setting, .. }
            | Self::CommandRequiresText { setting, .. }
            | Self::Duplicate { setting, .. } => setting,
        }
    }
}

impl fmt::Display for KeymapError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey { source, .. } => source.fmt(formatter),
            Self::InvalidCommand { command, .. } => write!(
                formatter,
                "unknown command '{command}'; use a stable application command name"
            ),
            Self::CommandRequiresText { command, .. } => {
                write!(
                    formatter,
                    "command '{command}' cannot be bound without text"
                )
            }
            Self::Duplicate {
                key,
                previous,
                command,
                ..
            } => write!(
                formatter,
                "duplicate binding '{key}' maps to both '{previous}' and '{command}'"
            ),
        }
    }
}

impl Error for KeymapError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidKey { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use aardvark_core::{
        application::{Effect, LocationSnapshot, OperationToken, PanelId},
        location::{EntryKind, IdentityFactory},
        operation::{FileOperationDecision, FileOperationPrompt, FileOperationUpdate},
    };

    use super::*;
    use aardvark_terminal::state::{GridSize, TerminalState, TerminalStateEngine};

    fn snapshot(name: &str, entries: &[(&str, EntryKind)]) -> LocationSnapshot {
        let identities = IdentityFactory::new(format!("fake-{name}")).unwrap();
        let id = identities.location_from_bytes(name.as_bytes());
        LocationSnapshot::new(
            id.clone(),
            name.into(),
            entries
                .iter()
                .map(|(entry, kind)| {
                    identities
                        .entry_from_bytes(&id, entry.as_bytes(), (*entry).into(), *kind)
                        .unwrap()
                })
                .collect(),
        )
        .unwrap()
    }

    fn start_move_prompt(application: &mut ApplicationState) -> OperationToken {
        application.handle_event(Event::Command(Command::ToggleSelection));
        let effects = application.handle_event(Event::Command(Command::MoveSelected));
        let [Effect::RunOperation(request)] = effects.as_slice() else {
            panic!("move did not start");
        };
        let token = request.token();
        application.handle_event(Event::OperationUpdate {
            token,
            update: FileOperationUpdate::Prompt(FileOperationPrompt::ConfirmMove {
                entries: request.request().entries().len(),
            }),
        });
        token
    }

    #[test]
    fn configurable_keys_translate_to_production_commands() {
        let keymap = Keymap::from_bindings([
            ("ctrl+j", "panel.cursor-down"),
            ("tab", "panel.focus-other"),
            ("q", "app.quit"),
        ])
        .unwrap();

        assert_eq!(
            keymap.translate(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)),
            Some(InputAction::Command(Command::CursorDown))
        );
        assert_eq!(
            keymap.translate(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            Some(InputAction::Command(Command::FocusOtherPanel))
        );
        assert_eq!(
            keymap.translate(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            Some(InputAction::Command(Command::Quit))
        );
    }

    #[test]
    fn back_tab_is_normalized_exactly_like_crossterm_events() {
        let keymap = Keymap::from_bindings([("shift+tab", "panel.focus-other")]).unwrap();

        assert_eq!(
            keymap.translate(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
            Some(InputAction::Command(Command::FocusOtherPanel))
        );
        assert_eq!(
            "back-tab".parse::<KeyStroke>(),
            "shift+tab".parse::<KeyStroke>()
        );
    }

    #[test]
    fn equivalent_back_tab_forms_are_duplicate_bindings() {
        let error = Keymap::from_bindings([
            ("back-tab", "panel.focus-other"),
            ("shift+tab", "panel.cursor-down"),
        ])
        .unwrap_err();

        assert!(error.to_string().contains("duplicate binding 'back-tab'"));
    }

    #[test]
    fn releases_are_not_translated() {
        let keymap = Keymap::from_bindings([("down", "panel.cursor-down")]).unwrap();
        let mut event = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        event.kind = KeyEventKind::Release;
        assert_eq!(keymap.translate(event), None);
    }

    #[test]
    fn dispatch_uses_the_application_event_interface() {
        let keymap = Keymap::from_bindings([
            ("j", "panel.cursor-down"),
            ("x", "panel.toggle-selection"),
            ("s", "panel.sort-by-kind"),
            ("tab", "panel.focus-other"),
            ("enter", "panel.navigate"),
        ])
        .unwrap();
        let mut application = ApplicationState::new(
            snapshot(
                "left",
                &[("file", EntryKind::File), ("folder", EntryKind::Directory)],
            ),
            snapshot("right", &[("target", EntryKind::Directory)]),
        );
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);

        keymap.dispatch(&mut application, press(KeyCode::Char('j')));
        keymap.dispatch(&mut application, press(KeyCode::Char('x')));
        keymap.dispatch(&mut application, press(KeyCode::Char('s')));
        keymap.dispatch(&mut application, press(KeyCode::Tab));
        let result = keymap.dispatch(&mut application, press(KeyCode::Enter));

        assert_eq!(application.active_panel(), PanelId::Right);
        assert_eq!(application.panel(PanelId::Left).selected_entries().len(), 1);
        assert!(matches!(result, InputDispatch::Effects(effects) if !effects.is_empty()));
    }

    #[test]
    fn shell_focus_routes_raw_input_while_global_commands_keep_precedence() {
        let mut keymap = Keymap::from_bindings([
            ("ctrl+o", "shell.focus"),
            ("ctrl+m", "shell.toggle-maximized"),
            ("ctrl+q", "app.quit"),
            ("down", "panel.cursor-down"),
        ])
        .unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        assert!(matches!(
            keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)),
                &terminal,
                None,
            ),
            InputDispatch::Effects(_)
        ));
        assert_eq!(application.focus(), FocusTarget::Shell);
        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
                &terminal,
                None,
            ),
            InputDispatch::ShellInput(b"\x1b[B".to_vec())
        );
        assert!(matches!(
            keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL)),
                &terminal,
                None,
            ),
            InputDispatch::Effects(_)
        ));
        assert!(application.shell().maximized());
        assert_eq!(application.focus(), FocusTarget::Shell);
        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL)),
                &terminal,
                None,
            ),
            InputDispatch::Quit
        );
    }

    #[test]
    fn shell_focus_routes_confirm_key_to_shell_without_an_operation_prompt() {
        let mut keymap = Keymap::from_bindings([("y", "operation.confirm")]).unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        application.handle_event(Event::Command(Command::FocusShell));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
                &terminal,
                None,
            ),
            InputDispatch::ShellInput(b"y".to_vec())
        );
    }

    #[test]
    fn shell_focus_routes_confirmation_to_an_active_script_prompt() {
        let mut keymap = Keymap::from_bindings([("y", "operation.confirm")]).unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        application.handle_event(Event::Command(Command::FocusShell));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        assert_eq!(
            keymap.route_with_context(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
                &terminal,
                None,
                InputContext::script_prompt(),
            ),
            InputDispatch::ScriptPrompt(ScriptPromptResponse::Confirmed(true))
        );
    }

    #[test]
    fn shell_focus_routes_rejection_to_an_active_script_prompt() {
        let mut keymap = Keymap::from_bindings([("n", "panel.sort-by-name")]).unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        application.handle_event(Event::Command(Command::FocusShell));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        assert_eq!(
            keymap.route_with_context(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)),
                &terminal,
                None,
                InputContext::script_prompt(),
            ),
            InputDispatch::ScriptPrompt(ScriptPromptResponse::Confirmed(false))
        );
    }

    #[test]
    fn shell_focus_routes_cancellation_to_an_active_script_prompt() {
        let mut keymap = Keymap::from_bindings([("esc", "operation.cancel")]).unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        application.handle_event(Event::Command(Command::FocusShell));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        assert_eq!(
            keymap.route_with_context(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                &terminal,
                None,
                InputContext::script_prompt(),
            ),
            InputDispatch::ScriptPrompt(ScriptPromptResponse::Cancelled)
        );
    }

    #[test]
    fn shell_focus_forwards_modified_answers_while_script_prompt_is_active() {
        let mut keymap =
            Keymap::from_bindings([("y", "operation.confirm"), ("n", "panel.sort-by-name")])
                .unwrap();
        let mut application = ApplicationState::new(
            snapshot("left", &[("file", EntryKind::File)]),
            snapshot("right", &[]),
        );
        start_move_prompt(&mut application);
        application.handle_event(Event::Command(Command::FocusShell));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        for (key, expected) in [
            (
                KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
                b"\x19".as_slice(),
            ),
            (
                KeyEvent::new(KeyCode::Char('n'), KeyModifiers::ALT),
                b"\x1bn".as_slice(),
            ),
        ] {
            assert_eq!(
                keymap.route_with_context(
                    &mut application,
                    TerminalEvent::Key(key),
                    &terminal,
                    None,
                    InputContext::script_prompt(),
                ),
                InputDispatch::ShellInput(expected.to_vec())
            );
            assert!(matches!(
                application.operation(),
                Some(OperationStatus::Prompt(OperationPrompt::ConfirmMove {
                    entries: 1
                }))
            ));
        }
    }

    #[test]
    fn panel_focus_routes_rejection_to_an_active_script_prompt() {
        let mut keymap = Keymap::from_bindings([("n", "panel.sort-by-name")]).unwrap();
        let mut application = ApplicationState::new(
            snapshot(
                "left",
                &[("z", EntryKind::Directory), ("a", EntryKind::File)],
            ),
            snapshot("right", &[]),
        );
        application.handle_event(Event::Command(Command::SortByKind));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        assert_eq!(
            keymap.route_with_context(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)),
                &terminal,
                None,
                InputContext::script_prompt(),
            ),
            InputDispatch::ScriptPrompt(ScriptPromptResponse::Confirmed(false))
        );
        assert_eq!(
            application
                .panel(application.active_panel())
                .visible_entries()
                .next()
                .unwrap()
                .name(),
            std::ffi::OsStr::new("z")
        );
    }

    #[test]
    fn script_prompt_ignores_key_releases() {
        let mut keymap = Keymap::from_bindings([("y", "operation.confirm")]).unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();
        let mut release = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;

        assert_eq!(
            keymap.route_with_context(
                &mut application,
                TerminalEvent::Key(release),
                &terminal,
                None,
                InputContext::script_prompt(),
            ),
            InputDispatch::Ignored
        );
    }

    #[test]
    fn global_shell_commands_keep_precedence_over_an_active_script_prompt() {
        let mut keymap =
            Keymap::from_bindings([("ctrl+m", "shell.toggle-maximized"), ("alt+q", "app.quit")])
                .unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        assert!(matches!(
            keymap.route_with_context(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL)),
                &terminal,
                None,
                InputContext::script_prompt(),
            ),
            InputDispatch::Effects(_)
        ));
        assert!(application.shell().maximized());
        assert_eq!(
            keymap.route_with_context(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT)),
                &terminal,
                None,
                InputContext::script_prompt(),
            ),
            InputDispatch::Quit
        );
    }

    #[test]
    fn shell_focus_forwards_rejection_and_cancellation_without_any_prompt() {
        let mut keymap =
            Keymap::from_bindings([("n", "panel.sort-by-name"), ("esc", "operation.cancel")])
                .unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        application.handle_event(Event::Command(Command::FocusShell));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)),
                &terminal,
                None,
            ),
            InputDispatch::ShellInput(b"n".to_vec())
        );
        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                &terminal,
                None,
            ),
            InputDispatch::ShellInput(b"\x1b".to_vec())
        );
    }

    #[test]
    fn shell_focus_routes_skip_key_to_shell_without_a_conflict_prompt() {
        let mut keymap = Keymap::from_bindings([("s", "operation.skip-conflicts")]).unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        application.handle_event(Event::Command(Command::FocusShell));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE)),
                &terminal,
                None,
            ),
            InputDispatch::ShellInput(b"s".to_vec())
        );
    }

    #[test]
    fn panel_focus_routes_operation_keys_to_host_commands() {
        let mut keymap = Keymap::from_bindings([
            ("y", "operation.confirm"),
            ("s", "operation.skip-conflicts"),
        ])
        .unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        for character in ['y', 's'] {
            assert_eq!(
                keymap.route(
                    &mut application,
                    TerminalEvent::Key(
                        KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE,)
                    ),
                    &terminal,
                    None,
                ),
                InputDispatch::Effects(Vec::new())
            );
        }
        assert_eq!(application.focus(), FocusTarget::Panel);
    }

    #[test]
    fn shell_focus_routes_only_the_command_matching_the_active_operation_prompt() {
        let mut keymap = Keymap::from_bindings([
            ("y", "operation.confirm"),
            ("s", "operation.skip-conflicts"),
        ])
        .unwrap();
        let mut application = ApplicationState::new(
            snapshot("left", &[("same", EntryKind::File)]),
            snapshot("right", &[("same", EntryKind::File)]),
        );
        let token = start_move_prompt(&mut application);
        application.handle_event(Event::Command(Command::FocusShell));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE)),
                &terminal,
                None,
            ),
            InputDispatch::ShellInput(b"s".to_vec())
        );
        assert!(matches!(
            application.operation(),
            Some(OperationStatus::Prompt(OperationPrompt::ConfirmMove {
                entries: 1
            }))
        ));

        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
                &terminal,
                None,
            ),
            InputDispatch::Effects(vec![Effect::RespondToOperation {
                token,
                decision: FileOperationDecision::Confirm,
            }])
        );
        application.handle_event(Event::OperationUpdate {
            token,
            update: FileOperationUpdate::Prompt(FileOperationPrompt::ResolveConflict {
                name: "same".into(),
            }),
        });
        assert!(matches!(
            application.operation(),
            Some(OperationStatus::Prompt(OperationPrompt::ResolveConflicts {
                names
            })) if names == &[std::ffi::OsString::from("same")]
        ));

        let InputDispatch::Effects(effects) = keymap.route(
            &mut application,
            TerminalEvent::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE)),
            &terminal,
            None,
        ) else {
            panic!("active conflict prompt did not handle the skip command");
        };
        assert!(matches!(
            effects.as_slice(),
            [Effect::RespondToOperation {
                token: effect_token,
                decision: FileOperationDecision::Skip,
            }] if *effect_token == token
        ));
    }

    #[test]
    fn script_prompt_takes_precedence_over_a_competing_file_operation_prompt() {
        let mut keymap =
            Keymap::from_bindings([("y", "operation.confirm"), ("esc", "operation.cancel")])
                .unwrap();
        let mut application = ApplicationState::new(
            snapshot("left", &[("file", EntryKind::File)]),
            snapshot("right", &[]),
        );
        start_move_prompt(&mut application);
        application.handle_event(Event::Command(Command::FocusShell));
        let terminal = TerminalStateEngine::new(GridSize::new(20, 4)).snapshot();

        for (key, response) in [
            (KeyCode::Char('y'), ScriptPromptResponse::Confirmed(true)),
            (KeyCode::Esc, ScriptPromptResponse::Cancelled),
        ] {
            assert_eq!(
                keymap.route_with_context(
                    &mut application,
                    TerminalEvent::Key(KeyEvent::new(key, KeyModifiers::NONE)),
                    &terminal,
                    None,
                    InputContext::script_prompt(),
                ),
                InputDispatch::ScriptPrompt(response)
            );
            assert!(matches!(
                application.operation(),
                Some(OperationStatus::Prompt(OperationPrompt::ConfirmMove {
                    entries: 1
                }))
            ));
        }
    }

    #[test]
    fn shell_route_applies_viewport_coordinates_mouse_modes_and_bracketed_paste() {
        let mut keymap = Keymap::from_bindings([("ctrl+o", "shell.focus")]).unwrap();
        let mut application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        application.handle_event(Event::Command(Command::FocusShell));
        let mut state = TerminalStateEngine::new(GridSize::new(10, 4));
        state.feed(b"\x1b[?1000;1006;2004h");
        let terminal = state.snapshot();
        let viewport = ShellViewport {
            x: 5,
            y: 2,
            width: 10,
            height: 4,
        };

        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Mouse(crossterm::event::MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 7,
                    row: 5,
                    modifiers: KeyModifiers::NONE,
                }),
                &terminal,
                Some(viewport),
            ),
            InputDispatch::ShellInput(b"\x1b[<0;3;4M".to_vec())
        );
        assert_eq!(
            keymap.route(
                &mut application,
                TerminalEvent::Paste("one\ntwo".to_owned()),
                &terminal,
                Some(viewport),
            ),
            InputDispatch::ShellInput(b"\x1b[200~one\ntwo\x1b[201~".to_vec())
        );
    }
}
