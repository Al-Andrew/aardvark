use aardvark_core::{
    application::{
        ApplicationState, FileOperationKind, FocusTarget, OperationPrompt, OperationStatus,
        PanelId, PanelModel,
    },
    location::{Entry, EntryKind},
};
use aardvark_terminal::state::{GridSnapshot, TerminalColor};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph},
};

use crate::config::{Behavior, Theme};

const MINIMUM_WIDTH: u16 = 20;
const MINIMUM_HEIGHT: u16 = 3;

pub fn render(
    frame: &mut Frame<'_>,
    application: &ApplicationState,
    theme: &Theme,
    behavior: &Behavior,
) {
    render_with_shell_status(frame, application, None, None, theme, behavior);
}

pub fn render_with_shell(
    frame: &mut Frame<'_>,
    application: &ApplicationState,
    terminal: Option<&GridSnapshot>,
    theme: &Theme,
    behavior: &Behavior,
) {
    render_with_shell_status(frame, application, terminal, None, theme, behavior);
}

pub fn render_with_shell_status(
    frame: &mut Frame<'_>,
    application: &ApplicationState,
    terminal: Option<&GridSnapshot>,
    status: Option<&str>,
    theme: &Theme,
    behavior: &Behavior,
) {
    let layout = view_layout(frame.area(), application);
    if let Some(message) = layout.message {
        frame.render_widget(Clear, frame.area());
        frame.render_widget(
            Paragraph::new(message)
                .style(Style::default().fg(theme.foreground).bg(theme.background)),
            frame.area(),
        );
        return;
    }
    if let Some(panels) = layout.panels {
        render_panel(
            frame,
            panels[0],
            application.panel(PanelId::Left),
            application.focus() == FocusTarget::Panel
                && application.active_panel() == PanelId::Left,
            theme,
            behavior,
        );
        render_panel(
            frame,
            panels[1],
            application.panel(PanelId::Right),
            application.focus() == FocusTarget::Panel
                && application.active_panel() == PanelId::Right,
            theme,
            behavior,
        );
    }
    if let Some(shell) = layout.shell {
        render_shell(
            frame,
            shell,
            terminal,
            status,
            application.focus() == FocusTarget::Shell,
            theme,
        );
    }
    if let Some(operation) = application.operation() {
        render_operation(frame, operation, theme);
    }
}

fn render_operation(frame: &mut Frame<'_>, operation: &OperationStatus, theme: &Theme) {
    let area = frame.area();
    let height = area.height.min(3);
    let area = Rect::new(
        area.x,
        area.y.saturating_add(area.height.saturating_sub(height)),
        area.width,
        height,
    );
    let text = match operation {
        OperationStatus::Prompt(OperationPrompt::ConfirmMove { entries }) => {
            format!("Move {entries} selected entries? [y] confirm  [esc] cancel")
        }
        OperationStatus::Prompt(OperationPrompt::ResolveConflicts { names }) => {
            let first = names
                .first()
                .map(|name| name.to_string_lossy())
                .unwrap_or_default();
            format!(
                "{} conflict(s), including '{first}': [y] replace  [s] skip  [esc] cancel",
                names.len()
            )
        }
        OperationStatus::Running {
            kind,
            source_name,
            destination_name,
            current_name,
            completed_entries,
            total_entries,
            progress,
        } => {
            let percent = if progress.total_bytes == 0 {
                0
            } else {
                progress
                    .bytes_transferred
                    .saturating_mul(100)
                    .checked_div(progress.total_bytes)
                    .unwrap_or(0)
            };
            format!(
                "{} '{}' {} → {} ({}/{}, {percent}%)  [esc] cancel",
                operation_verb(*kind),
                current_name.to_string_lossy(),
                source_name.to_string_lossy(),
                destination_name.to_string_lossy(),
                completed_entries + 1,
                total_entries,
            )
        }
        OperationStatus::Completed {
            kind,
            source_name,
            destination_name,
            skipped,
        } => format!(
            "{} completed: {} → {}{}",
            operation_verb(*kind),
            source_name.to_string_lossy(),
            destination_name.to_string_lossy(),
            if *skipped == 0 {
                String::new()
            } else {
                format!(" ({skipped} skipped)")
            }
        ),
        OperationStatus::Failed(failure) => format!(
            "Failed '{}' → '{}': {}",
            failure.source_location_name().to_string_lossy(),
            failure.destination_location_name().to_string_lossy(),
            failure.summary()
        ),
        OperationStatus::Cancelled => "File operation cancelled".to_owned(),
    };
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(text).block(
            Block::default()
                .borders(Borders::ALL)
                .title("File operation")
                .border_style(Style::default().fg(theme.active_border))
                .style(Style::default().fg(theme.foreground).bg(theme.background)),
        ),
        area,
    );
}

fn operation_verb(kind: FileOperationKind) -> &'static str {
    match kind {
        FileOperationKind::Copy => "Copy",
        FileOperationKind::Move => "Move",
    }
}

pub fn shell_grid_size(area: Rect, application: &ApplicationState) -> Option<(u16, u16)> {
    let shell = shell_area(area, application)?;
    Some((
        shell.width.saturating_sub(2),
        shell.height.saturating_sub(2),
    ))
    .filter(|(columns, rows)| *columns > 0 && *rows > 0)
}

pub fn shell_area(area: Rect, application: &ApplicationState) -> Option<Rect> {
    view_layout(area, application).shell
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ViewLayout {
    panels: Option<[Rect; 2]>,
    shell: Option<Rect>,
    message: Option<String>,
}

fn view_layout(area: Rect, application: &ApplicationState) -> ViewLayout {
    if area.width == 0 || area.height == 0 {
        return ViewLayout {
            panels: None,
            shell: None,
            message: None,
        };
    }
    let required_height = if application.shell().collapsed() || application.shell().maximized() {
        MINIMUM_HEIGHT
    } else {
        MINIMUM_HEIGHT * 2
    };
    if area.width < MINIMUM_WIDTH || area.height < required_height {
        return ViewLayout {
            panels: None,
            shell: None,
            message: Some(format!(
                "Resize terminal: need at least {MINIMUM_WIDTH}x{required_height}"
            )),
        };
    }
    if application.shell().collapsed() {
        return ViewLayout {
            panels: Some(split_panels(area)),
            shell: None,
            message: None,
        };
    }
    if application.shell().maximized() {
        return ViewLayout {
            panels: None,
            shell: Some(area),
            message: None,
        };
    }
    let shell_rows = application
        .shell()
        .preferred_rows()
        .min(area.height.saturating_sub(MINIMUM_HEIGHT))
        .max(MINIMUM_HEIGHT);
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(MINIMUM_HEIGHT),
            Constraint::Length(shell_rows),
        ])
        .split(area);
    ViewLayout {
        panels: Some(split_panels(vertical[0])),
        shell: Some(vertical[1]),
        message: None,
    }
}

fn split_panels(area: Rect) -> [Rect; 2] {
    let panels = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    [panels[0], panels[1]]
}

fn render_shell(
    frame: &mut Frame<'_>,
    area: Rect,
    terminal: Option<&GridSnapshot>,
    status: Option<&str>,
    focused: bool,
    theme: &Theme,
) {
    let border = if focused {
        theme.active_border
    } else {
        theme.inactive_border
    };
    let title = status
        .map(|status| format!("Shell — {status}"))
        .unwrap_or_else(|| "Shell".to_owned());
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(Style::default().fg(border))
        .style(Style::default().fg(theme.foreground).bg(theme.background));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some(terminal) = terminal else {
        return;
    };
    let buffer = frame.buffer_mut();
    for cell in &terminal.cells {
        if cell.column >= inner.width || cell.row >= inner.height || cell.attributes.wide_spacer {
            continue;
        }
        let mut foreground = terminal_color(cell.foreground, theme.foreground);
        let mut background = terminal_color(cell.background, theme.background);
        if cell.attributes.inverse {
            std::mem::swap(&mut foreground, &mut background);
        }
        let mut style = Style::default().fg(foreground).bg(background);
        if cell.attributes.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        if cell.attributes.italic {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if cell.attributes.underline {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        if cell.attributes.dim {
            style = style.add_modifier(Modifier::DIM);
        }
        if cell.attributes.hidden {
            style = style.add_modifier(Modifier::HIDDEN);
        }
        if cell.attributes.strikeout {
            style = style.add_modifier(Modifier::CROSSED_OUT);
        }
        buffer[(inner.x + cell.column, inner.y + cell.row)]
            .set_symbol(&cell.text)
            .set_style(style);
    }
    if focused
        && terminal.cursor.visible
        && terminal.cursor.column < inner.width
        && terminal.cursor.row < inner.height
    {
        buffer[(
            inner.x + terminal.cursor.column,
            inner.y + terminal.cursor.row,
        )]
            .set_bg(terminal_color(
                terminal.cursor.color,
                theme.cursor_background,
            ));
        frame.set_cursor_position((
            inner.x + terminal.cursor.column,
            inner.y + terminal.cursor.row,
        ));
    }
}

fn terminal_color(color: TerminalColor, default: Color) -> Color {
    match color {
        TerminalColor::DefaultForeground
        | TerminalColor::DefaultBackground
        | TerminalColor::DefaultCursor => default,
        TerminalColor::Indexed(index) => Color::Indexed(index),
        TerminalColor::Rgb(red, green, blue) => Color::Rgb(red, green, blue),
    }
}

fn render_panel(
    frame: &mut Frame<'_>,
    area: Rect,
    panel: &PanelModel,
    active: bool,
    theme: &Theme,
    behavior: &Behavior,
) {
    let items: Vec<_> = panel
        .visible_entries()
        .map(|entry| {
            let style = if panel.is_selected(entry.id()) {
                Style::default()
                    .fg(theme.selection)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.foreground)
            };
            ListItem::new(entry_label(entry, behavior.show_entry_kind)).style(style)
        })
        .collect();
    let border = if active {
        theme.active_border
    } else {
        theme.inactive_border
    };
    let title = panel.location().display_name().to_string_lossy();
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(Style::default().fg(border))
        .style(Style::default().fg(theme.foreground).bg(theme.background));
    let list = List::new(items)
        .block(block)
        .highlight_symbol("> ")
        .highlight_style(
            Style::default()
                .fg(theme.cursor_foreground)
                .bg(theme.cursor_background)
                .add_modifier(Modifier::BOLD),
        );
    let mut state = ListState::default().with_selected(panel.cursor_index());
    frame.render_stateful_widget(list, area, &mut state);
}

fn entry_label(entry: &Entry, show_kind: bool) -> String {
    let name = entry.name().to_string_lossy();
    if !show_kind {
        return name.into_owned();
    }
    let marker = match entry.kind() {
        EntryKind::Directory => "[D]",
        EntryKind::File => "[F]",
        EntryKind::Symlink => "[L]",
        EntryKind::Other => "[?]",
    };
    format!("{marker} {name}")
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use aardvark_core::{
        application::{
            Command, Effect, Event, LocationSnapshot, OperationFailure, OperationFailureKind,
        },
        location::{EntryKind, IdentityFactory},
    };
    use aardvark_terminal::state::{GridSize, TerminalState, TerminalStateEngine};
    use ratatui::{Terminal, backend::TestBackend};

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

    fn line(terminal: &Terminal<TestBackend>, row: u16) -> String {
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .skip(usize::from(row) * usize::from(terminal.size().unwrap().width))
            .take(usize::from(terminal.size().unwrap().width))
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn two_panels_split_the_available_width_and_resize() {
        let application = ApplicationState::new(
            snapshot("LEFT", &[("documents", EntryKind::Directory)]),
            snapshot("RIGHT", &[("notes", EntryKind::File)]),
        );
        let config = crate::config::Config::default();
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();

        terminal
            .draw(|frame| render(frame, &application, &config.theme, &config.behavior))
            .unwrap();
        assert!(line(&terminal, 0).contains("LEFT"));
        assert!(line(&terminal, 0).contains("RIGHT"));
        assert_eq!(terminal.backend().buffer()[(19, 0)].symbol(), "┐");
        assert_eq!(terminal.backend().buffer()[(20, 0)].symbol(), "┌");

        terminal.backend_mut().resize(60, 8);
        terminal.resize(Rect::new(0, 0, 60, 8)).unwrap();
        terminal
            .draw(|frame| render(frame, &application, &config.theme, &config.behavior))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(29, 0)].symbol(), "┐");
        assert_eq!(terminal.backend().buffer()[(30, 0)].symbol(), "┌");
    }

    #[test]
    fn focus_cursor_selection_and_sorting_are_rendered_from_application_state() {
        let mut application = ApplicationState::new(
            snapshot(
                "left",
                &[("zebra", EntryKind::File), ("alpha", EntryKind::Directory)],
            ),
            snapshot("right", &[]),
        );
        application.handle_event(Event::Command(Command::ToggleSelection));
        application.handle_event(Event::Command(Command::ReverseSort));
        application.handle_event(Event::Command(Command::FocusOtherPanel));
        let config = crate::config::Config::default();
        let mut terminal = Terminal::new(TestBackend::new(50, 6)).unwrap();

        terminal
            .draw(|frame| render(frame, &application, &config.theme, &config.behavior))
            .unwrap();

        assert_eq!(
            application
                .panel(PanelId::Left)
                .visible_entries()
                .next()
                .unwrap()
                .name(),
            OsStr::new("zebra")
        );
        assert_eq!(
            terminal.backend().buffer()[(0, 0)].fg,
            config.theme.inactive_border
        );
        assert_eq!(
            terminal.backend().buffer()[(25, 0)].fg,
            config.theme.active_border
        );
    }

    #[test]
    fn tiny_terminal_shows_a_minimum_size_indication_without_panicking() {
        let application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        let config = crate::config::Config::default();
        let mut terminal = Terminal::new(TestBackend::new(12, 2)).unwrap();

        terminal
            .draw(|frame| render(frame, &application, &config.theme, &config.behavior))
            .unwrap();

        assert!(line(&terminal, 0).starts_with("Resize"));
    }

    #[test]
    fn zero_and_odd_terminal_sizes_have_deterministic_layout_policies() {
        let application = ApplicationState::new(snapshot("left", &[]), snapshot("right", &[]));
        assert_eq!(
            view_layout(Rect::new(0, 0, 0, 0), &application).panels,
            None
        );
        assert!(
            view_layout(
                Rect::new(0, 0, MINIMUM_WIDTH - 1, MINIMUM_HEIGHT),
                &application
            )
            .message
            .is_some()
        );
        let [left, right] = split_panels(Rect::new(0, 0, 21, MINIMUM_HEIGHT));
        assert_eq!(left.width + right.width, 21);
        assert_eq!(left.width.abs_diff(right.width), 1);
    }

    #[test]
    fn shell_and_panels_render_and_retain_state_across_layout_commands() {
        let mut application = ApplicationState::new(
            snapshot("LEFT", &[("selected", EntryKind::File)]),
            snapshot("RIGHT", &[]),
        );
        let mut shell = TerminalStateEngine::new(GridSize::new(38, 4));
        shell.feed(b"shell-state");
        let config = crate::config::Config::default();
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();

        terminal
            .draw(|frame| {
                render_with_shell(
                    frame,
                    &application,
                    Some(&shell.snapshot()),
                    &config.theme,
                    &config.behavior,
                )
            })
            .unwrap();
        assert!(line(&terminal, 0).contains("LEFT"));
        assert!(line(&terminal, 3).contains("Shell"));
        assert!(line(&terminal, 4).contains("shell-state"));

        application.handle_event(Event::Command(Command::ToggleShellCollapsed));
        terminal
            .draw(|frame| {
                render_with_shell(
                    frame,
                    &application,
                    Some(&shell.snapshot()),
                    &config.theme,
                    &config.behavior,
                )
            })
            .unwrap();
        assert!(!line(&terminal, 3).contains("Shell"));
        assert_eq!(
            shell.snapshot().cells[0].text,
            "s",
            "layout changes must not recreate terminal state"
        );

        application.handle_event(Event::Command(Command::ToggleShellCollapsed));
        application.handle_event(Event::Command(Command::ToggleShellMaximized));
        terminal
            .draw(|frame| {
                render_with_shell(
                    frame,
                    &application,
                    Some(&shell.snapshot()),
                    &config.theme,
                    &config.behavior,
                )
            })
            .unwrap();
        assert!(line(&terminal, 0).contains("Shell"));
        assert!(!line(&terminal, 0).contains("LEFT"));
    }

    #[test]
    fn shell_renders_unicode_width_colors_and_attributes_from_terminal_cells() {
        let mut application = ApplicationState::new(snapshot("LEFT", &[]), snapshot("RIGHT", &[]));
        application.handle_event(Event::Command(Command::ToggleShellMaximized));
        let mut shell = TerminalStateEngine::new(GridSize::new(20, 3));
        shell.feed("\x1b[1;3;4;7;31;44m界".as_bytes());
        let config = crate::config::Config::default();
        let mut terminal = Terminal::new(TestBackend::new(22, 5)).unwrap();

        terminal
            .draw(|frame| {
                render_with_shell(
                    frame,
                    &application,
                    Some(&shell.snapshot()),
                    &config.theme,
                    &config.behavior,
                )
            })
            .unwrap();

        let rendered = &terminal.backend().buffer()[(1, 1)];
        assert_eq!(rendered.symbol(), "界");
        assert_eq!(rendered.fg, Color::Indexed(4));
        assert_eq!(rendered.bg, Color::Indexed(1));
        assert!(rendered.modifier.contains(Modifier::BOLD));
        assert!(rendered.modifier.contains(Modifier::ITALIC));
        assert!(rendered.modifier.contains(Modifier::UNDERLINED));
        assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), " ");
    }

    #[test]
    fn shell_renders_runtime_palette_mutations_from_terminal_snapshot() {
        let mut application = ApplicationState::new(snapshot("LEFT", &[]), snapshot("RIGHT", &[]));
        application.handle_event(Event::Command(Command::ToggleShellMaximized));
        let mut shell = TerminalStateEngine::new(GridSize::new(20, 3));
        shell.feed(
            b"\x1b]4;1;rgb:12/34/56\x07\
              \x1b]10;rgb:65/43/21\x07\
              \x1b]11;rgb:ab/cd/ef\x07\
              \x1b]12;rgb:fe/dc/ba\x07\
              \x1b[31mI\x1b[39;49mD",
        );
        let config = crate::config::Config::default();
        let mut terminal = Terminal::new(TestBackend::new(22, 5)).unwrap();

        terminal
            .draw(|frame| {
                render_with_shell(
                    frame,
                    &application,
                    Some(&shell.snapshot()),
                    &config.theme,
                    &config.behavior,
                )
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, 1)].fg, Color::Rgb(0x12, 0x34, 0x56));
        assert_eq!(buffer[(2, 1)].fg, Color::Rgb(0x65, 0x43, 0x21));
        assert_eq!(buffer[(2, 1)].bg, Color::Rgb(0xab, 0xcd, 0xef));
        assert_eq!(buffer[(3, 1)].bg, Color::Rgb(0xfe, 0xdc, 0xba));
    }

    #[test]
    fn file_operation_prompts_are_rendered_over_the_live_layout() {
        let mut application = ApplicationState::new(
            snapshot("LEFT", &[("same", EntryKind::File)]),
            snapshot("RIGHT", &[("same", EntryKind::File)]),
        );
        application.handle_event(Event::Command(Command::ToggleSelection));
        application.handle_event(Event::Command(Command::CopySelected));
        let config = crate::config::Config::default();
        let mut terminal = Terminal::new(TestBackend::new(70, 10)).unwrap();

        terminal
            .draw(|frame| render(frame, &application, &config.theme, &config.behavior))
            .unwrap();

        assert!(line(&terminal, 7).contains("File operation"));
        assert!(line(&terminal, 8).contains("conflict"));
        assert!(line(&terminal, 8).contains("[y] replace"));
    }

    #[test]
    fn file_operation_failures_render_both_location_display_names() {
        let left = snapshot("SOURCE DISPLAY", &[("broken", EntryKind::File)]);
        let right = snapshot("DESTINATION DISPLAY", &[]);
        let source = left.entries()[0].id().clone();
        let destination = right.id().clone();
        let mut application = ApplicationState::new(left, right);
        application.handle_event(Event::Command(Command::ToggleSelection));
        let effects = application.handle_event(Event::Command(Command::CopySelected));
        let [Effect::RunOperation(request)] = effects.as_slice() else {
            panic!("copy did not start");
        };
        application.handle_event(Event::OperationFailed {
            token: request.token(),
            failure: OperationFailure::new(
                OperationFailureKind::Io,
                "refresh failed",
                source,
                destination,
                "SOURCE DISPLAY".into(),
                "DESTINATION DISPLAY".into(),
                "broken".into(),
            ),
        });
        let config = crate::config::Config::default();
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();

        terminal
            .draw(|frame| render(frame, &application, &config.theme, &config.behavior))
            .unwrap();

        assert!(line(&terminal, 8).contains("SOURCE DISPLAY"));
        assert!(line(&terminal, 8).contains("DESTINATION DISPLAY"));
        assert!(line(&terminal, 8).contains("refresh failed"));
    }
}
