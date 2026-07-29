use aardvark_core::{
    application::{ApplicationState, PanelId, PanelModel},
    location::{Entry, EntryKind},
};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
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
    let panels = match layout_policy(frame.area()) {
        LayoutPolicy::Empty => return,
        LayoutPolicy::TooSmall => {
            frame.render_widget(Clear, frame.area());
            frame.render_widget(
                Paragraph::new(format!(
                    "Resize terminal: need at least {MINIMUM_WIDTH}x{MINIMUM_HEIGHT}"
                ))
                .style(Style::default().fg(theme.foreground).bg(theme.background)),
                frame.area(),
            );
            return;
        }
        LayoutPolicy::Panels(panels) => panels,
    };
    render_panel(
        frame,
        panels[0],
        application.panel(PanelId::Left),
        application.active_panel() == PanelId::Left,
        theme,
        behavior,
    );
    render_panel(
        frame,
        panels[1],
        application.panel(PanelId::Right),
        application.active_panel() == PanelId::Right,
        theme,
        behavior,
    );
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LayoutPolicy {
    Empty,
    TooSmall,
    Panels([Rect; 2]),
}

fn layout_policy(area: Rect) -> LayoutPolicy {
    if area.width == 0 || area.height == 0 {
        return LayoutPolicy::Empty;
    }
    if area.width < MINIMUM_WIDTH || area.height < MINIMUM_HEIGHT {
        return LayoutPolicy::TooSmall;
    }
    let panels = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    LayoutPolicy::Panels([panels[0], panels[1]])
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
        application::{Command, Event, LocationSnapshot},
        location::{EntryKind, IdentityFactory},
    };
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
        assert_eq!(layout_policy(Rect::new(0, 0, 0, 0)), LayoutPolicy::Empty);
        assert_eq!(
            layout_policy(Rect::new(0, 0, MINIMUM_WIDTH - 1, MINIMUM_HEIGHT)),
            LayoutPolicy::TooSmall
        );
        let LayoutPolicy::Panels([left, right]) =
            layout_policy(Rect::new(0, 0, 21, MINIMUM_HEIGHT))
        else {
            panic!("odd usable width should render panels");
        };
        assert_eq!(left.width + right.width, 21);
        assert_eq!(left.width.abs_diff(right.width), 1);
    }
}
