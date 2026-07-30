use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use alacritty_terminal::{
    event::{Event, EventListener, WindowSize},
    grid::Dimensions,
    index::Point,
    term::{ClipboardType, Config, Term, TermMode, cell::Flags, point_to_viewport},
    vte::ansi::{self, Color, CursorShape as VteCursorShape, NamedColor, Rgb},
};

const MAX_PENDING_EVENTS: usize = 256;
const MAX_EVENT_TEXT_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GridSize {
    pub columns: u16,
    pub rows: u16,
}

impl GridSize {
    pub const fn new(columns: u16, rows: u16) -> Self {
        Self { columns, rows }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalColor {
    DefaultForeground,
    DefaultBackground,
    DefaultCursor,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CellAttributes {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub dim: bool,
    pub inverse: bool,
    pub hidden: bool,
    pub strikeout: bool,
    pub wide: bool,
    pub wide_spacer: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GridCell {
    pub column: u16,
    pub row: u16,
    pub text: String,
    pub foreground: TerminalColor,
    pub background: TerminalColor,
    pub attributes: CellAttributes,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GridCursor {
    pub column: u16,
    pub row: u16,
    pub visible: bool,
    pub shape: CursorShape,
    pub blinking: bool,
    pub color: TerminalColor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
    HollowBlock,
    Hidden,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GridSnapshot {
    pub size: GridSize,
    pub cells: Vec<GridCell>,
    pub cursor: GridCursor,
    pub alternate_screen: bool,
    pub bracketed_paste: bool,
    pub mouse_protocol: MouseProtocol,
    pub sgr_mouse: bool,
    pub utf8_mouse: bool,
    pub focus_reporting: bool,
    pub application_cursor: bool,
    pub alternate_scroll: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseProtocol {
    None,
    X10,
    Normal,
    ButtonMotion,
    AnyMotion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Clipboard {
    Clipboard,
    Selection,
}

#[derive(Clone)]
pub enum StateEvent {
    WriteToPty(Vec<u8>),
    Title(String),
    ResetTitle,
    ClipboardStore(Clipboard, String),
    ClipboardLoad(
        Clipboard,
        Arc<dyn Fn(&str) -> String + Sync + Send + 'static>,
    ),
    Bell,
    Overflow {
        dropped: usize,
    },
}

pub trait TerminalState {
    fn feed(&mut self, bytes: &[u8]);
    fn resize(&mut self, size: GridSize);
    fn snapshot(&self) -> GridSnapshot;
    fn drain_events(&mut self, budget: usize) -> Vec<StateEvent>;
}

#[derive(Clone, Default)]
struct Listener(Arc<Mutex<PendingEvents>>);

#[derive(Default)]
struct PendingEvents {
    events: VecDeque<Event>,
    dropped: usize,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        if matches!(
            event,
            Event::PtyWrite(_)
                | Event::Title(_)
                | Event::ResetTitle
                | Event::ClipboardStore(_, _)
                | Event::ClipboardLoad(_, _)
                | Event::ColorRequest(_, _)
                | Event::TextAreaSizeRequest(_)
                | Event::Bell
        ) {
            let mut pending = self.0.lock().expect("terminal event lock poisoned");
            if pending.events.len() == MAX_PENDING_EVENTS {
                pending.dropped = pending.dropped.saturating_add(1);
            } else {
                pending.events.push_back(event);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct TerminalDimensions(GridSize);

impl Dimensions for TerminalDimensions {
    fn total_lines(&self) -> usize {
        usize::from(self.0.rows)
    }

    fn screen_lines(&self) -> usize {
        usize::from(self.0.rows)
    }

    fn columns(&self) -> usize {
        usize::from(self.0.columns)
    }
}

pub struct TerminalStateEngine {
    terminal: Term<Listener>,
    parser: ansi::Processor,
    listener: Listener,
    x10_mouse: bool,
    mode_tail: Vec<u8>,
}

impl TerminalStateEngine {
    pub fn new(size: GridSize) -> Self {
        let listener = Listener::default();
        let dimensions = TerminalDimensions(size);
        let terminal = Term::new(Config::default(), &dimensions, listener.clone());
        Self {
            terminal,
            parser: ansi::Processor::new(),
            listener,
            x10_mouse: false,
            mode_tail: Vec::new(),
        }
    }
}

impl TerminalState for TerminalStateEngine {
    fn feed(&mut self, bytes: &[u8]) {
        self.track_x10_mouse(bytes);
        self.parser.advance(&mut self.terminal, bytes);
    }

    fn resize(&mut self, size: GridSize) {
        self.terminal.resize(TerminalDimensions(size));
    }

    fn snapshot(&self) -> GridSnapshot {
        let content = self.terminal.renderable_content();
        let mode = content.mode;
        let cursor_style = self.terminal.cursor_style();
        let cursor_point = point_to_viewport(content.display_offset, content.cursor.point)
            .unwrap_or(Point::new(0, alacritty_terminal::index::Column(0)));
        let cells = content
            .display_iter
            .filter_map(|indexed| {
                let point = point_to_viewport(content.display_offset, indexed.point)?;
                let cell = indexed.cell;
                let mut text = String::new();
                if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    // Alacritty stores a horizontal tab in the first grid cell
                    // spanned by the tab. A snapshot represents display cells,
                    // so expose that cell as a renderable space rather than
                    // leaking the control character to UI backends.
                    text.push(if cell.c == '\t' { ' ' } else { cell.c });
                    if let Some(zero_width) = cell.zerowidth() {
                        text.extend(zero_width);
                    }
                }
                Some(GridCell {
                    column: u16::try_from(point.column.0).unwrap_or(u16::MAX),
                    row: u16::try_from(point.line).unwrap_or(u16::MAX),
                    text,
                    foreground: map_color(cell.fg, self.terminal.colors()),
                    background: map_color(cell.bg, self.terminal.colors()),
                    attributes: CellAttributes {
                        bold: cell.flags.contains(Flags::BOLD),
                        italic: cell.flags.contains(Flags::ITALIC),
                        underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                        dim: cell.flags.contains(Flags::DIM),
                        inverse: cell.flags.contains(Flags::INVERSE),
                        hidden: cell.flags.contains(Flags::HIDDEN),
                        strikeout: cell.flags.contains(Flags::STRIKEOUT),
                        wide: cell.flags.contains(Flags::WIDE_CHAR),
                        wide_spacer: cell.flags.contains(Flags::WIDE_CHAR_SPACER),
                    },
                })
            })
            .collect();
        GridSnapshot {
            size: GridSize::new(
                u16::try_from(self.terminal.columns()).unwrap_or(u16::MAX),
                u16::try_from(self.terminal.screen_lines()).unwrap_or(u16::MAX),
            ),
            cells,
            cursor: GridCursor {
                column: u16::try_from(cursor_point.column.0).unwrap_or(u16::MAX),
                row: u16::try_from(cursor_point.line).unwrap_or(u16::MAX),
                visible: mode.contains(TermMode::SHOW_CURSOR),
                shape: match cursor_style.shape {
                    VteCursorShape::Block => CursorShape::Block,
                    VteCursorShape::Underline => CursorShape::Underline,
                    VteCursorShape::Beam => CursorShape::Bar,
                    VteCursorShape::HollowBlock => CursorShape::HollowBlock,
                    VteCursorShape::Hidden => CursorShape::Hidden,
                },
                blinking: cursor_style.blinking,
                color: map_color(Color::Named(NamedColor::Cursor), self.terminal.colors()),
            },
            alternate_screen: mode.contains(TermMode::ALT_SCREEN),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            mouse_protocol: if mode.contains(TermMode::MOUSE_MOTION) {
                MouseProtocol::AnyMotion
            } else if mode.contains(TermMode::MOUSE_DRAG) {
                MouseProtocol::ButtonMotion
            } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
                MouseProtocol::Normal
            } else if self.x10_mouse {
                MouseProtocol::X10
            } else {
                MouseProtocol::None
            },
            sgr_mouse: mode.contains(TermMode::SGR_MOUSE),
            utf8_mouse: mode.contains(TermMode::UTF8_MOUSE),
            focus_reporting: mode.contains(TermMode::FOCUS_IN_OUT),
            application_cursor: mode.contains(TermMode::APP_CURSOR),
            alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
        }
    }

    fn drain_events(&mut self, budget: usize) -> Vec<StateEvent> {
        let mut pending = self
            .listener
            .0
            .lock()
            .expect("terminal event lock poisoned");
        let mut output = Vec::with_capacity(budget.min(pending.events.len()) + 1);
        if pending.dropped > 0 && output.len() < budget {
            output.push(StateEvent::Overflow {
                dropped: std::mem::take(&mut pending.dropped),
            });
        }
        while output.len() < budget {
            let Some(event) = pending.events.pop_front() else {
                break;
            };
            let event = match event {
                Event::PtyWrite(text) => StateEvent::WriteToPty(text.into_bytes()),
                Event::Title(title) => StateEvent::Title(bounded_text(title)),
                Event::ResetTitle => StateEvent::ResetTitle,
                Event::ClipboardStore(kind, text) => {
                    StateEvent::ClipboardStore(map_clipboard(kind), bounded_text(text))
                }
                Event::ClipboardLoad(kind, formatter) => {
                    StateEvent::ClipboardLoad(map_clipboard(kind), formatter)
                }
                Event::ColorRequest(index, formatter) => {
                    let color = self.terminal.colors()[index].unwrap_or(Rgb { r: 0, g: 0, b: 0 });
                    StateEvent::WriteToPty(formatter(color).into_bytes())
                }
                Event::TextAreaSizeRequest(formatter) => {
                    let size = self.terminal_size();
                    StateEvent::WriteToPty(formatter(size).into_bytes())
                }
                Event::Bell => StateEvent::Bell,
                _ => continue,
            };
            output.push(event);
        }
        output
    }
}

impl TerminalStateEngine {
    // Alacritty deliberately ignores legacy X10 mode (?9), so retain just that
    // bit outside the emulator. All modern protocols must come from TermMode:
    // unlike byte matching, that handles combined CSI mode sequences correctly.
    fn track_x10_mouse(&mut self, bytes: &[u8]) {
        self.mode_tail.extend_from_slice(bytes);
        let mut consumed = 0;
        while let Some(relative_start) = self.mode_tail[consumed..]
            .windows(3)
            .position(|window| window == b"\x1b[?")
        {
            let start = consumed + relative_start;
            let Some(relative_end) = self.mode_tail[start + 3..]
                .iter()
                .position(|byte| matches!(byte, b'h' | b'l'))
            else {
                self.mode_tail.drain(..start);
                return;
            };
            let end = start + 3 + relative_end;
            let setting = self.mode_tail[end] == b'h';
            if self.mode_tail[start + 3..end]
                .split(|byte| *byte == b';')
                .any(|parameter| parameter == b"9")
            {
                self.x10_mouse = setting;
            }
            consumed = end + 1;
        }
        self.mode_tail.drain(..consumed);
        if self.mode_tail.len() > 2 {
            let keep = usize::from(self.mode_tail.ends_with(b"\x1b"))
                + usize::from(self.mode_tail.ends_with(b"\x1b[")) * 2;
            self.mode_tail.drain(..self.mode_tail.len() - keep);
        }
    }

    fn terminal_size(&self) -> WindowSize {
        WindowSize {
            num_lines: u16::try_from(self.terminal.screen_lines()).unwrap_or(u16::MAX),
            num_cols: u16::try_from(self.terminal.columns()).unwrap_or(u16::MAX),
            cell_width: 0,
            cell_height: 0,
        }
    }
}

fn map_clipboard(kind: ClipboardType) -> Clipboard {
    match kind {
        ClipboardType::Clipboard => Clipboard::Clipboard,
        ClipboardType::Selection => Clipboard::Selection,
    }
}

fn bounded_text(mut text: String) -> String {
    if text.len() > MAX_EVENT_TEXT_BYTES {
        let mut boundary = MAX_EVENT_TEXT_BYTES;
        while !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        text.truncate(boundary);
    }
    text
}

fn map_color(color: Color, colors: &alacritty_terminal::term::color::Colors) -> TerminalColor {
    let dynamic = match color {
        Color::Indexed(index) => colors[usize::from(index)],
        Color::Named(named) => colors[named],
        Color::Spec(_) => None,
    };
    if let Some(rgb) = dynamic {
        return TerminalColor::Rgb(rgb.r, rgb.g, rgb.b);
    }
    match color {
        Color::Spec(rgb) => TerminalColor::Rgb(rgb.r, rgb.g, rgb.b),
        Color::Indexed(index) => TerminalColor::Indexed(index),
        Color::Named(
            NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground,
        ) => TerminalColor::DefaultForeground,
        Color::Named(NamedColor::Background) => TerminalColor::DefaultBackground,
        Color::Named(NamedColor::Cursor) => TerminalColor::DefaultCursor,
        Color::Named(named) => TerminalColor::Indexed(named_color_index(named)),
    }
}

fn named_color_index(color: NamedColor) -> u8 {
    match color {
        NamedColor::Black | NamedColor::DimBlack => 0,
        NamedColor::Red | NamedColor::DimRed => 1,
        NamedColor::Green | NamedColor::DimGreen => 2,
        NamedColor::Yellow | NamedColor::DimYellow => 3,
        NamedColor::Blue | NamedColor::DimBlue => 4,
        NamedColor::Magenta | NamedColor::DimMagenta => 5,
        NamedColor::Cyan | NamedColor::DimCyan => 6,
        NamedColor::White | NamedColor::DimWhite => 7,
        NamedColor::BrightBlack => 8,
        NamedColor::BrightRed => 9,
        NamedColor::BrightGreen => 10,
        NamedColor::BrightYellow => 11,
        NamedColor::BrightBlue => 12,
        NamedColor::BrightMagenta => 13,
        NamedColor::BrightCyan => 14,
        NamedColor::BrightWhite => 15,
        NamedColor::Foreground
        | NamedColor::Background
        | NamedColor::Cursor
        | NamedColor::BrightForeground
        | NamedColor::DimForeground => 7,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_at(snapshot: &GridSnapshot, column: u16, row: u16) -> &str {
        &snapshot
            .cells
            .iter()
            .find(|cell| cell.column == column && cell.row == row)
            .unwrap()
            .text
    }

    #[test]
    fn fixtures_preserve_unicode_width_cursor_and_attributes() {
        let mut state = TerminalStateEngine::new(GridSize::new(12, 3));
        state.feed(b"\x1b[1;31mA\x1b[0m");
        state.feed("界e\u{301}".as_bytes());

        let snapshot = state.snapshot();

        assert_eq!(text_at(&snapshot, 0, 0), "A");
        assert_eq!(text_at(&snapshot, 1, 0), "界");
        assert_eq!(text_at(&snapshot, 2, 0), "");
        assert_eq!(text_at(&snapshot, 3, 0), "e\u{301}");
        assert!(snapshot.cells[0].attributes.bold);
        assert_eq!(snapshot.cells[0].foreground, TerminalColor::Indexed(1));
        assert_eq!(
            snapshot.cursor,
            GridCursor {
                column: 4,
                row: 0,
                visible: true,
                shape: CursorShape::Block,
                blinking: false,
                color: TerminalColor::DefaultCursor,
            }
        );
    }

    #[test]
    fn fixture_switches_alternate_screen_and_restores_primary_state() {
        let mut state = TerminalStateEngine::new(GridSize::new(8, 2));
        state.feed(b"primary");
        state.feed(b"\x1b[?1049h\x1b[Halt");

        let alternate = state.snapshot();
        assert!(alternate.alternate_screen);
        assert_eq!(text_at(&alternate, 0, 0), "a");

        state.feed(b"\x1b[?1049l");
        let primary = state.snapshot();
        assert!(!primary.alternate_screen);
        assert_eq!(text_at(&primary, 0, 0), "p");
    }

    #[test]
    fn fixture_tracks_child_modes_and_terminal_replies() {
        let mut state = TerminalStateEngine::new(GridSize::new(10, 4));
        state.feed(b"\x1b[?25l\x1b[?2004h\x1b[?1000h\x1b[6n");

        let snapshot = state.snapshot();

        assert!(!snapshot.cursor.visible);
        assert!(snapshot.bracketed_paste);
        assert_eq!(snapshot.mouse_protocol, MouseProtocol::Normal);
        assert!(
            state.drain_events(16).iter().any(
                |event| matches!(event, StateEvent::WriteToPty(bytes) if bytes == b"\x1b[1;1R")
            )
        );
    }

    #[test]
    fn fixture_tracks_combined_and_fragmented_mouse_modes() {
        let mut state = TerminalStateEngine::new(GridSize::new(10, 4));

        state.feed(b"\x1b[?9;1006h");
        assert_eq!(state.snapshot().mouse_protocol, MouseProtocol::X10);
        assert!(state.snapshot().sgr_mouse);

        state.feed(b"\x1b[?9;1006l");
        assert_eq!(state.snapshot().mouse_protocol, MouseProtocol::None);
        assert!(!state.snapshot().sgr_mouse);

        state.feed(b"\x1b[?1002;1006;1007h");
        let modern = state.snapshot();
        assert_eq!(modern.mouse_protocol, MouseProtocol::ButtonMotion);
        assert!(modern.sgr_mouse);
        assert!(modern.alternate_scroll);

        state.feed(b"\x1b[?1002l\x1b[?");
        state.feed(b"9h");
        assert_eq!(state.snapshot().mouse_protocol, MouseProtocol::X10);

        state.feed(b"\x1b[?9l");
        assert_eq!(state.snapshot().mouse_protocol, MouseProtocol::None);
    }

    #[test]
    fn osc_palette_mutations_resolve_indexed_and_default_colors_to_rgb() {
        let mut state = TerminalStateEngine::new(GridSize::new(10, 2));
        state.feed(
            b"\x1b]4;1;rgb:11/22/33\x07\
              \x1b]10;rgb:44/55/66\x07\
              \x1b]11;rgb:77/88/99\x07\
              \x1b]12;rgb:aa/bb/cc\x07\
              \x1b[31mI\x1b[39;49mD",
        );

        let snapshot = state.snapshot();
        assert_eq!(
            snapshot.cells[0].foreground,
            TerminalColor::Rgb(0x11, 0x22, 0x33)
        );
        assert_eq!(
            snapshot.cells[1].foreground,
            TerminalColor::Rgb(0x44, 0x55, 0x66)
        );
        assert_eq!(
            snapshot.cells[1].background,
            TerminalColor::Rgb(0x77, 0x88, 0x99)
        );
        assert_eq!(
            map_color(Color::Named(NamedColor::Cursor), state.terminal.colors()),
            TerminalColor::Rgb(0xaa, 0xbb, 0xcc)
        );
        assert_eq!(snapshot.cursor.color, TerminalColor::Rgb(0xaa, 0xbb, 0xcc));
    }

    #[test]
    fn resize_reflows_primary_content_without_resetting_state() {
        let mut state = TerminalStateEngine::new(GridSize::new(5, 3));
        state.feed(b"abcdefgh");
        state.resize(GridSize::new(8, 3));

        let snapshot = state.snapshot();

        assert_eq!(snapshot.size, GridSize::new(8, 3));
        assert_eq!(
            snapshot
                .cells
                .iter()
                .take(8)
                .map(|cell| cell.text.as_str())
                .collect::<String>(),
            "abcdefgh"
        );
    }

    #[test]
    fn resize_preserves_alternate_screen_mode_and_content() {
        let mut state = TerminalStateEngine::new(GridSize::new(5, 3));
        state.feed(b"\x1b[?1049hfull");
        state.resize(GridSize::new(8, 4));

        let snapshot = state.snapshot();

        assert!(snapshot.alternate_screen);
        assert_eq!(snapshot.size, GridSize::new(8, 4));
        assert_eq!(text_at(&snapshot, 0, 0), "f");
        assert_eq!(snapshot.cursor.column, 4);
    }
}
