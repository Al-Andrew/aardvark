use std::{
    collections::BTreeMap,
    error::Error,
    ffi::OsString,
    fmt, fs, io,
    path::{Path, PathBuf},
};

use aardvark_terminal::ShellConfig;
use ratatui::style::Color;
use serde::Deserialize;

use crate::input::{Keymap, KeymapError};

#[derive(Clone, Debug)]
pub struct Config {
    pub keymap: Keymap,
    pub theme: Theme,
    pub behavior: Behavior,
    pub shell: ShellConfig,
    pub scripts: Vec<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self::parse("", Path::new("<defaults>")).expect("built-in configuration must remain valid")
    }
}

impl Config {
    pub fn parse(source: &str, path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref().to_owned();
        let raw: RawConfig = toml::from_str(source).map_err(|source| ConfigError::Parse {
            path: path.clone(),
            source,
        })?;
        let defaults = Keymap::from_bindings(DEFAULT_BINDINGS)
            .expect("built-in key bindings must remain valid");
        let overrides = Keymap::from_bindings(
            raw.keymap
                .bindings
                .into_iter()
                .map(|binding| (binding.key, binding.command)),
        )
        .map_err(|source| ConfigError::Keymap {
            path: path.clone(),
            source,
        })?;
        let keymap = defaults.with_overrides(overrides);
        let theme = Theme::from_raw(raw.theme).map_err(|(setting, message)| {
            ConfigError::InvalidSetting {
                path: path.clone(),
                setting,
                message,
            }
        })?;
        let shell = shell_config_from_raw(raw.shell).map_err(|(setting, message)| {
            ConfigError::InvalidSetting {
                path: path.clone(),
                setting,
                message,
            }
        })?;
        Ok(Self {
            keymap,
            theme,
            behavior: raw.behavior,
            shell,
            scripts: raw.scripts,
        })
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        match fs::read_to_string(path) {
            Ok(source) => Self::parse(&source, path),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::Read {
                path: path.to_owned(),
                source,
            }),
        }
    }

    pub fn load_platform(provider: &impl ConfigPathProvider) -> Result<Self, ConfigError> {
        Self::load(config_path(provider)?)
    }
}

pub trait ConfigPathProvider {
    fn config_dir(&self) -> Result<PathBuf, ConfigDirectoryError>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PlatformConfigPaths;

impl ConfigPathProvider for PlatformConfigPaths {
    fn config_dir(&self) -> Result<PathBuf, ConfigDirectoryError> {
        #[cfg(windows)]
        let platform = ConfigPlatform::Windows;
        #[cfg(not(windows))]
        let platform = ConfigPlatform::Unix;
        platform_config_dir_from(platform, |name| std::env::var_os(name))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigPlatform {
    Unix,
    Windows,
}

pub fn platform_config_dir_from(
    platform: ConfigPlatform,
    environment: impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, ConfigDirectoryError> {
    match platform {
        ConfigPlatform::Windows => environment("APPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .map(|directory| directory.join("aardvark")),
        ConfigPlatform::Unix => {
            if let Some(value) = environment("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
                let directory = PathBuf::from(value);
                if !is_unix_absolute(&directory) {
                    return Err(ConfigDirectoryError::RelativeEnvironmentPath {
                        variable: "XDG_CONFIG_HOME",
                        value: directory,
                    });
                }
                return Ok(directory.join("aardvark"));
            }
            if let Some(value) = environment("HOME").filter(|value| !value.is_empty()) {
                let home = PathBuf::from(value);
                if !home.is_absolute() {
                    return Err(ConfigDirectoryError::RelativeEnvironmentPath {
                        variable: "HOME",
                        value: home,
                    });
                }
                return Ok(home.join(".config").join("aardvark"));
            }
            None
        }
    }
    .ok_or(ConfigDirectoryError::Unavailable { platform })
}

#[cfg(not(windows))]
fn is_unix_absolute(path: &Path) -> bool {
    path.is_absolute()
}

#[cfg(windows)]
fn is_unix_absolute(path: &Path) -> bool {
    path.as_os_str().to_string_lossy().starts_with('/')
}

pub fn config_path(provider: &impl ConfigPathProvider) -> Result<PathBuf, ConfigError> {
    provider
        .config_dir()
        .map(|directory| directory.join("config.toml"))
        .map_err(|source| ConfigError::ConfigDirectory { source })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigDirectoryError {
    RelativeEnvironmentPath {
        variable: &'static str,
        value: PathBuf,
    },
    Unavailable {
        platform: ConfigPlatform,
    },
}

impl fmt::Display for ConfigDirectoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativeEnvironmentPath { variable, value } => write!(
                formatter,
                "{variable} must be an absolute path, but is '{}'; set {variable} to an absolute configuration directory or unset it",
                value.display()
            ),
            Self::Unavailable {
                platform: ConfigPlatform::Unix,
            } => formatter.write_str(
                "configuration directory is unavailable; set XDG_CONFIG_HOME to an absolute path or set HOME",
            ),
            Self::Unavailable {
                platform: ConfigPlatform::Windows,
            } => formatter.write_str(
                "configuration directory is unavailable; set APPDATA to the Windows roaming application-data directory",
            ),
        }
    }
}

impl Error for ConfigDirectoryError {}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Behavior {
    pub show_entry_kind: bool,
}

impl Default for Behavior {
    fn default() -> Self {
        Self {
            show_entry_kind: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Theme {
    pub foreground: Color,
    pub background: Color,
    pub active_border: Color,
    pub inactive_border: Color,
    pub cursor_foreground: Color,
    pub cursor_background: Color,
    pub selection: Color,
}

impl Theme {
    fn from_raw(raw: RawTheme) -> Result<Self, (String, String)> {
        Ok(Self {
            foreground: parse_color("theme.foreground", &raw.foreground)?,
            background: parse_color("theme.background", &raw.background)?,
            active_border: parse_color("theme.active_border", &raw.active_border)?,
            inactive_border: parse_color("theme.inactive_border", &raw.inactive_border)?,
            cursor_foreground: parse_color("theme.cursor_foreground", &raw.cursor_foreground)?,
            cursor_background: parse_color("theme.cursor_background", &raw.cursor_background)?,
            selection: parse_color("theme.selection", &raw.selection)?,
        })
    }
}

fn parse_color(setting: &str, value: &str) -> Result<Color, (String, String)> {
    let normalized = value.to_ascii_lowercase();
    let color = match normalized.as_str() {
        "reset" => Color::Reset,
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" | "grey" => Color::Gray,
        "dark-gray" | "dark-grey" => Color::DarkGray,
        "light-red" => Color::LightRed,
        "light-green" => Color::LightGreen,
        "light-yellow" => Color::LightYellow,
        "light-blue" => Color::LightBlue,
        "light-magenta" => Color::LightMagenta,
        "light-cyan" => Color::LightCyan,
        "white" => Color::White,
        _ => {
            let Some(hex) = normalized.strip_prefix('#') else {
                return Err((
                    setting.to_owned(),
                    format!("invalid color '{value}'; use a named color or #RRGGBB"),
                ));
            };
            if hex.len() != 6 {
                return Err((
                    setting.to_owned(),
                    format!("invalid color '{value}'; use a named color or #RRGGBB"),
                ));
            }
            let channel = |range| u8::from_str_radix(&hex[range], 16).ok();
            let Some((red, green, blue)) = channel(0..2)
                .zip(channel(2..4))
                .zip(channel(4..6))
                .map(|((red, green), blue)| (red, green, blue))
            else {
                return Err((
                    setting.to_owned(),
                    format!("invalid color '{value}'; use a named color or #RRGGBB"),
                ));
            };
            Color::Rgb(red, green, blue)
        }
    };
    Ok(color)
}

#[derive(Debug)]
pub enum ConfigError {
    Read {
        path: PathBuf,
        source: io::Error,
    },
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    Keymap {
        path: PathBuf,
        source: KeymapError,
    },
    InvalidSetting {
        path: PathBuf,
        setting: String,
        message: String,
    },
    ConfigDirectory {
        source: ConfigDirectoryError,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => {
                write!(
                    formatter,
                    "{}: could not read configuration file: {source}; check that the path is a readable file",
                    path.display(),
                )
            }
            Self::Parse { path, source } => {
                write!(
                    formatter,
                    "{}: invalid TOML configuration: {source}",
                    path.display()
                )
            }
            Self::Keymap { path, source } => write!(
                formatter,
                "{}: invalid setting {}: {source}",
                path.display(),
                source.setting()
            ),
            Self::InvalidSetting {
                path,
                setting,
                message,
            } => write!(
                formatter,
                "{}: invalid setting {setting}: {message}",
                path.display()
            ),
            Self::ConfigDirectory { source } => {
                write!(
                    formatter,
                    "could not determine configuration path: {source}"
                )
            }
        }
    }
}

impl Error for ConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
            Self::Keymap { source, .. } => Some(source),
            Self::ConfigDirectory { source } => Some(source),
            Self::InvalidSetting { .. } => None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawConfig {
    keymap: RawKeymap,
    theme: RawTheme,
    behavior: Behavior,
    shell: RawShell,
    scripts: Vec<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawKeymap {
    bindings: Vec<RawBinding>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBinding {
    key: String,
    command: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawShell {
    executable: Option<String>,
    args: Vec<String>,
    environment: BTreeMap<String, String>,
    initial_directory: Option<PathBuf>,
}

fn shell_config_from_raw(raw: RawShell) -> Result<ShellConfig, (String, String)> {
    let mut shell = ShellConfig::default();
    if let Some(executable) = raw.executable {
        if executable.is_empty() {
            return Err((
                "shell.executable".to_owned(),
                "shell executable must not be empty".to_owned(),
            ));
        }
        shell.executable = executable.into();
    }
    shell.args = raw.args.into_iter().map(OsString::from).collect();
    shell.environment = raw
        .environment
        .into_iter()
        .map(|(name, value)| (name.into(), value.into()))
        .collect();
    shell.initial_directory = raw.initial_directory;
    Ok(shell)
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawTheme {
    foreground: String,
    background: String,
    active_border: String,
    inactive_border: String,
    cursor_foreground: String,
    cursor_background: String,
    selection: String,
}

impl Default for RawTheme {
    fn default() -> Self {
        Self {
            foreground: "white".to_owned(),
            background: "reset".to_owned(),
            active_border: "cyan".to_owned(),
            inactive_border: "dark-gray".to_owned(),
            cursor_foreground: "black".to_owned(),
            cursor_background: "cyan".to_owned(),
            selection: "yellow".to_owned(),
        }
    }
}

const DEFAULT_BINDINGS: [(&str, &str); 23] = [
    ("tab", "panel.focus-other"),
    ("up", "panel.cursor-up"),
    ("down", "panel.cursor-down"),
    ("space", "panel.toggle-selection"),
    ("esc", "operation.cancel"),
    ("enter", "panel.navigate"),
    ("alt+left", "panel.history-back"),
    ("alt+right", "panel.history-forward"),
    ("n", "panel.sort-by-name"),
    ("k", "panel.sort-by-kind"),
    ("r", "panel.reverse-sort"),
    ("ctrl+f", "panel.clear-filter"),
    ("alt+s", "shell.focus"),
    ("alt+c", "shell.toggle-collapsed"),
    ("alt+m", "shell.toggle-maximized"),
    ("ctrl+shift+up", "shell.grow"),
    ("ctrl+shift+down", "shell.shrink"),
    ("alt+d", "shell.sync-to-panel"),
    ("f5", "operation.copy"),
    ("f6", "operation.move"),
    ("y", "operation.confirm"),
    ("s", "operation.skip-conflicts"),
    ("alt+q", "app.quit"),
];

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedPaths(PathBuf);

    impl ConfigPathProvider for FixedPaths {
        fn config_dir(&self) -> Result<PathBuf, ConfigDirectoryError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn platform_paths_are_injected_and_do_not_read_the_environment() {
        let path = config_path(&FixedPaths(PathBuf::from("/test/config"))).unwrap();
        assert_eq!(path, PathBuf::from("/test/config/config.toml"));
    }

    #[test]
    fn platform_path_rules_use_an_injected_environment() {
        let unix = platform_config_dir_from(ConfigPlatform::Unix, |name| match name {
            "XDG_CONFIG_HOME" => Some("/xdg".into()),
            "HOME" => Some("/ignored".into()),
            _ => None,
        });
        let unix_fallback = platform_config_dir_from(ConfigPlatform::Unix, |name| {
            (name == "HOME").then(|| "/home/test".into())
        });
        let windows = platform_config_dir_from(ConfigPlatform::Windows, |name| {
            (name == "APPDATA").then(|| r"C:\Users\Test\AppData\Roaming".into())
        });

        assert_eq!(unix, Ok(PathBuf::from("/xdg/aardvark")));
        assert_eq!(
            unix_fallback,
            Ok(PathBuf::from("/home/test/.config/aardvark"))
        );
        assert_eq!(
            windows,
            Ok(PathBuf::from(r"C:\Users\Test\AppData\Roaming").join("aardvark"))
        );
    }

    #[test]
    fn relative_xdg_config_home_is_rejected_with_the_rule_and_source() {
        let error = platform_config_dir_from(ConfigPlatform::Unix, |name| {
            (name == "XDG_CONFIG_HOME").then(|| "relative/config".into())
        })
        .unwrap_err();

        assert!(error.to_string().contains("XDG_CONFIG_HOME"));
        assert!(error.to_string().contains("absolute path"));
        assert!(error.to_string().contains("relative/config"));
    }

    #[test]
    fn partial_user_keymap_overrides_defaults_without_removing_other_bindings() {
        use crate::input::InputAction;
        use aardvark_core::application::Command;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let config = Config::parse(
            r#"
                [[keymap.bindings]]
                key = "down"
                command = "panel.navigate"
            "#,
            "custom.toml",
        )
        .unwrap();

        assert_eq!(
            config
                .keymap
                .translate(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Some(InputAction::Command(Command::Navigate))
        );
        assert_eq!(
            config
                .keymap
                .translate(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            Some(InputAction::Command(Command::CursorUp))
        );
    }

    #[test]
    fn script_paths_and_script_command_bindings_are_preserved_for_the_composition_root() {
        use crate::input::InputAction;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let config = Config::parse(
            r#"
                scripts = ["/config/scripts/copy.lua"]

                [[keymap.bindings]]
                key = "ctrl+l"
                command = "script.copy-first"
            "#,
            "custom.toml",
        )
        .unwrap();

        assert_eq!(
            config.scripts,
            vec![PathBuf::from("/config/scripts/copy.lua")]
        );
        assert_eq!(
            config
                .keymap
                .translate(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)),
            Some(InputAction::ScriptCommand("script.copy-first".to_owned()))
        );
    }

    #[test]
    fn default_shell_commands_use_terminal_representable_keys() {
        use crate::input::InputAction;
        use aardvark_core::application::Command;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let config = Config::default();

        for (key, command) in [
            ('s', Command::FocusShell),
            ('c', Command::ToggleShellCollapsed),
            ('m', Command::ToggleShellMaximized),
            ('d', Command::SyncShellToPanel),
            ('q', Command::Quit),
        ] {
            assert_eq!(
                config
                    .keymap
                    .translate(KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT)),
                Some(InputAction::Command(command))
            );
        }
    }

    #[test]
    fn shell_configuration_preserves_platform_defaults_and_accepts_overrides() {
        let defaults = Config::default();
        assert!(!defaults.shell.executable.is_empty());
        assert!(defaults.shell.args.is_empty());
        assert!(defaults.shell.environment.is_empty());
        assert!(defaults.shell.initial_directory.is_none());

        let config = Config::parse(
            r#"
                [shell]
                executable = "/bin/sh"
                args = ["-l"]
                initial_directory = "/tmp"

                [shell.environment]
                TERM = "xterm-256color"
            "#,
            "custom.toml",
        )
        .unwrap();

        assert_eq!(config.shell.executable, OsString::from("/bin/sh"));
        assert_eq!(config.shell.args, vec![OsString::from("-l")]);
        assert_eq!(
            config.shell.environment.get(&OsString::from("TERM")),
            Some(&OsString::from("xterm-256color"))
        );
        assert_eq!(config.shell.initial_directory, Some(PathBuf::from("/tmp")));
    }

    #[test]
    fn duplicate_bindings_name_file_setting_key_and_both_commands() {
        let error = Config::parse(
            r#"
                [[keymap.bindings]]
                key = "down"
                command = "panel.cursor-down"
                [[keymap.bindings]]
                key = "down"
                command = "panel.navigate"
            "#,
            "/tmp/aardvark.toml",
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains("/tmp/aardvark.toml"));
        assert!(error.contains("keymap.bindings[1]"));
        assert!(error.contains("duplicate binding 'down'"));
        assert!(error.contains("panel.cursor-down"));
        assert!(error.contains("panel.navigate"));
    }

    #[test]
    fn invalid_theme_setting_has_an_actionable_diagnostic() {
        let error = Config::parse("[theme]\nactive_border = \"ultraviolet\"", "custom.toml")
            .unwrap_err()
            .to_string();

        assert!(error.contains("custom.toml"));
        assert!(error.contains("theme.active_border"));
        assert!(error.contains("named color or #RRGGBB"));
    }

    #[test]
    fn read_error_names_path_source_and_remediation() {
        let directory =
            std::env::temp_dir().join(format!("aardvark-config-directory-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir(&directory).unwrap();

        let error = Config::load(&directory).unwrap_err().to_string();

        assert!(error.contains(&directory.display().to_string()));
        assert!(error.contains("read configuration file"));
        assert!(error.contains("readable file"));
        let _ = fs::remove_dir(directory);
    }
}
