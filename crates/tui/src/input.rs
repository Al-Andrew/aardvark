use std::{collections::HashMap, error::Error, fmt, str::FromStr};

use aardvark_core::application::{ApplicationState, Command, CommandName, Effect, Event};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InputAction {
    Command(Command),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InputDispatch {
    Ignored,
    Quit,
    Effects(Vec<Effect>),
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
            let name =
                command_name
                    .parse::<CommandName>()
                    .map_err(|_| KeymapError::InvalidCommand {
                        setting: setting.clone(),
                        command: command_name.to_owned(),
                    })?;
            let command =
                Command::from_name(name).map_err(|_| KeymapError::CommandRequiresText {
                    setting: setting.clone(),
                    command: command_name.to_owned(),
                })?;
            let action = InputAction::Command(command);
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
            None => InputDispatch::Ignored,
        }
    }

    pub fn with_overrides(mut self, overrides: Self) -> Self {
        self.bindings.extend(overrides.bindings);
        self
    }
}

fn action_name(action: &InputAction) -> String {
    match action {
        InputAction::Command(command) => command.name().as_str().to_owned(),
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
        application::{LocationSnapshot, PanelId},
        location::{EntryKind, IdentityFactory},
    };

    use super::*;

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
}
