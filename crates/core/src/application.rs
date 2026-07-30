use std::{
    cmp::Ordering,
    collections::HashSet,
    error::Error,
    ffi::{OsStr, OsString},
    fmt,
    str::FromStr,
    sync::Arc,
};

use crate::location::{Entry, EntryId, EntryKind, LocationId};
use crate::operation::{
    FileOperationDecision, FileOperationEntry, FileOperationFailure,
    FileOperationPrompt as LifecyclePrompt, FileOperationUpdate, LocationRefresh, Progress,
};
pub use crate::operation::{FileOperationFailureKind as OperationFailureKind, FileOperationKind};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PanelId {
    Left,
    Right,
}

impl PanelId {
    fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
        }
    }
}

macro_rules! command_names {
    ($( $variant:ident => $stable_name:literal ),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum CommandName {
            $( $variant ),+
        }

        impl CommandName {
            pub const ALL: [Self; command_names!(@count $( $variant )+)] = [
                $( Self::$variant ),+
            ];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $stable_name ),+
                }
            }
        }

        impl FromStr for CommandName {
            type Err = UnknownCommandName;

            fn from_str(name: &str) -> Result<Self, Self::Err> {
                match name {
                    $( $stable_name => Ok(Self::$variant), )+
                    _ => Err(UnknownCommandName(name.to_owned())),
                }
            }
        }
    };
    (@count $( $variant:ident )+) => {
        <[()]>::len(&[$(command_names!(@unit $variant)),+])
    };
    (@unit $variant:ident) => { () };
}

command_names! {
    Quit => "app.quit",
    FocusOtherPanel => "panel.focus-other",
    CursorUp => "panel.cursor-up",
    CursorDown => "panel.cursor-down",
    ToggleSelection => "panel.toggle-selection",
    ClearSelection => "panel.clear-selection",
    Navigate => "panel.navigate",
    HistoryBack => "panel.history-back",
    HistoryForward => "panel.history-forward",
    SortByName => "panel.sort-by-name",
    SortByKind => "panel.sort-by-kind",
    ReverseSort => "panel.reverse-sort",
    SetFilter => "panel.set-filter",
    ClearFilter => "panel.clear-filter",
    FocusShell => "shell.focus",
    ToggleShellCollapsed => "shell.toggle-collapsed",
    ToggleShellMaximized => "shell.toggle-maximized",
    GrowShell => "shell.grow",
    ShrinkShell => "shell.shrink",
    SyncShellToPanel => "shell.sync-to-panel",
    CopySelected => "operation.copy",
    MoveSelected => "operation.move",
    ConfirmOperation => "operation.confirm",
    SkipConflicts => "operation.skip-conflicts",
    CancelOperation => "operation.cancel",
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownCommandName(String);

impl fmt::Display for UnknownCommandName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "unknown command name: {}", self.0)
    }
}

impl Error for UnknownCommandName {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    Quit,
    FocusOtherPanel,
    CursorUp,
    CursorDown,
    ToggleSelection,
    ClearSelection,
    Navigate,
    HistoryBack,
    HistoryForward,
    SortByName,
    SortByKind,
    ReverseSort,
    SetFilter(String),
    ClearFilter,
    FocusShell,
    ToggleShellCollapsed,
    ToggleShellMaximized,
    GrowShell,
    ShrinkShell,
    SyncShellToPanel,
    CopySelected,
    MoveSelected,
    ConfirmOperation,
    SkipConflicts,
    CancelOperation,
}

impl Command {
    pub const fn name(&self) -> CommandName {
        match self {
            Self::Quit => CommandName::Quit,
            Self::FocusOtherPanel => CommandName::FocusOtherPanel,
            Self::CursorUp => CommandName::CursorUp,
            Self::CursorDown => CommandName::CursorDown,
            Self::ToggleSelection => CommandName::ToggleSelection,
            Self::ClearSelection => CommandName::ClearSelection,
            Self::Navigate => CommandName::Navigate,
            Self::HistoryBack => CommandName::HistoryBack,
            Self::HistoryForward => CommandName::HistoryForward,
            Self::SortByName => CommandName::SortByName,
            Self::SortByKind => CommandName::SortByKind,
            Self::ReverseSort => CommandName::ReverseSort,
            Self::SetFilter(_) => CommandName::SetFilter,
            Self::ClearFilter => CommandName::ClearFilter,
            Self::FocusShell => CommandName::FocusShell,
            Self::ToggleShellCollapsed => CommandName::ToggleShellCollapsed,
            Self::ToggleShellMaximized => CommandName::ToggleShellMaximized,
            Self::GrowShell => CommandName::GrowShell,
            Self::ShrinkShell => CommandName::ShrinkShell,
            Self::SyncShellToPanel => CommandName::SyncShellToPanel,
            Self::CopySelected => CommandName::CopySelected,
            Self::MoveSelected => CommandName::MoveSelected,
            Self::ConfirmOperation => CommandName::ConfirmOperation,
            Self::SkipConflicts => CommandName::SkipConflicts,
            Self::CancelOperation => CommandName::CancelOperation,
        }
    }

    pub fn from_name(name: CommandName) -> Result<Self, CommandPayloadError> {
        match name {
            CommandName::Quit => Ok(Self::Quit),
            CommandName::FocusOtherPanel => Ok(Self::FocusOtherPanel),
            CommandName::CursorUp => Ok(Self::CursorUp),
            CommandName::CursorDown => Ok(Self::CursorDown),
            CommandName::ToggleSelection => Ok(Self::ToggleSelection),
            CommandName::ClearSelection => Ok(Self::ClearSelection),
            CommandName::Navigate => Ok(Self::Navigate),
            CommandName::HistoryBack => Ok(Self::HistoryBack),
            CommandName::HistoryForward => Ok(Self::HistoryForward),
            CommandName::SortByName => Ok(Self::SortByName),
            CommandName::SortByKind => Ok(Self::SortByKind),
            CommandName::ReverseSort => Ok(Self::ReverseSort),
            CommandName::SetFilter => Err(CommandPayloadError::TextRequired(name)),
            CommandName::ClearFilter => Ok(Self::ClearFilter),
            CommandName::FocusShell => Ok(Self::FocusShell),
            CommandName::ToggleShellCollapsed => Ok(Self::ToggleShellCollapsed),
            CommandName::ToggleShellMaximized => Ok(Self::ToggleShellMaximized),
            CommandName::GrowShell => Ok(Self::GrowShell),
            CommandName::ShrinkShell => Ok(Self::ShrinkShell),
            CommandName::SyncShellToPanel => Ok(Self::SyncShellToPanel),
            CommandName::CopySelected => Ok(Self::CopySelected),
            CommandName::MoveSelected => Ok(Self::MoveSelected),
            CommandName::ConfirmOperation => Ok(Self::ConfirmOperation),
            CommandName::SkipConflicts => Ok(Self::SkipConflicts),
            CommandName::CancelOperation => Ok(Self::CancelOperation),
        }
    }

    pub fn with_text(
        name: CommandName,
        text: impl Into<String>,
    ) -> Result<Self, CommandPayloadError> {
        match name {
            CommandName::SetFilter => Ok(Self::SetFilter(text.into())),
            _ => Err(CommandPayloadError::UnexpectedText(name)),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandPayloadError {
    TextRequired(CommandName),
    UnexpectedText(CommandName),
}

impl fmt::Display for CommandPayloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TextRequired(name) => {
                write!(formatter, "command {} requires text", name.as_str())
            }
            Self::UnexpectedText(name) => {
                write!(formatter, "command {} does not accept text", name.as_str())
            }
        }
    }
}

impl Error for CommandPayloadError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocationSnapshot {
    id: LocationId,
    display_name: OsString,
    entries: Vec<Entry>,
}

impl LocationSnapshot {
    pub fn new(
        id: LocationId,
        display_name: OsString,
        entries: Vec<Entry>,
    ) -> Result<Self, SnapshotIdentityError> {
        if entries.iter().any(|entry| entry.id().location() != &id) {
            return Err(SnapshotIdentityError);
        }
        Ok(Self {
            id,
            display_name,
            entries,
        })
    }

    pub fn id(&self) -> &LocationId {
        &self.id
    }

    pub fn display_name(&self) -> &OsStr {
        &self.display_name
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapshotIdentityError;

impl fmt::Display for SnapshotIdentityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("snapshot contains an entry from a different location")
    }
}

impl Error for SnapshotIdentityError {}

#[derive(Clone, Debug)]
pub struct NavigationFailure {
    kind: NavigationFailureKind,
    summary: String,
    source: Option<Arc<dyn Error + Send + Sync>>,
}

impl NavigationFailure {
    pub fn new(summary: impl Into<String>) -> Self {
        Self {
            kind: NavigationFailureKind::RequestFailed,
            summary: summary.into(),
            source: None,
        }
    }

    pub fn with_source(
        summary: impl Into<String>,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            kind: NavigationFailureKind::RequestFailed,
            summary: summary.into(),
            source: Some(Arc::new(source)),
        }
    }

    pub fn kind(&self) -> &NavigationFailureKind {
        &self.kind
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    fn unexpected_location(expected: LocationId, actual: LocationId) -> Self {
        Self {
            kind: NavigationFailureKind::UnexpectedLocation { expected, actual },
            summary: "navigation provider returned an unexpected location".to_owned(),
            source: None,
        }
    }
}

impl fmt::Display for NavigationFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.summary)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NavigationFailureKind {
    RequestFailed,
    UnexpectedLocation {
        expected: LocationId,
        actual: LocationId,
    },
}

impl Error for NavigationFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn Error + 'static))
    }
}

#[derive(Clone, Debug)]
pub enum NavigationResult {
    Success(LocationSnapshot),
    Failure(NavigationFailure),
}

#[derive(Clone, Debug)]
pub enum Event {
    Command(Command),
    NavigationCompleted {
        token: NavigationToken,
        result: NavigationResult,
    },
    OperationUpdate {
        token: OperationToken,
        update: FileOperationUpdate,
    },
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct OperationToken(u64);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileOperationExecution {
    token: OperationToken,
    request: crate::operation::FileOperationRequest,
}

impl FileOperationExecution {
    pub fn token(&self) -> OperationToken {
        self.token
    }

    pub fn request(&self) -> &crate::operation::FileOperationRequest {
        &self.request
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct NavigationToken(u64);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NavigationTarget {
    Entry(EntryId),
    Location(LocationId),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NavigationRequest {
    token: NavigationToken,
    panel: PanelId,
    from: LocationId,
    target: NavigationTarget,
}

impl NavigationRequest {
    pub fn token(&self) -> NavigationToken {
        self.token
    }

    pub fn panel(&self) -> PanelId {
        self.panel
    }

    pub fn from(&self) -> &LocationId {
        &self.from
    }

    pub fn target(&self) -> &NavigationTarget {
        &self.target
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Effect {
    CancelNavigation {
        panel: PanelId,
        token: NavigationToken,
    },
    Navigate(NavigationRequest),
    SyncShellToPanel {
        panel: PanelId,
        location: LocationId,
    },
    RunOperation(FileOperationExecution),
    RespondToOperation {
        token: OperationToken,
        decision: FileOperationDecision,
    },
    CancelOperation {
        token: OperationToken,
    },
}

impl Effect {
    pub fn navigation_request(&self) -> Option<&NavigationRequest> {
        match self {
            Self::CancelNavigation { .. }
            | Self::SyncShellToPanel { .. }
            | Self::RunOperation(_)
            | Self::RespondToOperation { .. }
            | Self::CancelOperation { .. } => None,
            Self::Navigate(request) => Some(request),
        }
    }

    pub fn cancellation(&self) -> Option<(PanelId, NavigationToken)> {
        match self {
            Self::CancelNavigation { panel, token } => Some((*panel, *token)),
            Self::Navigate(_)
            | Self::SyncShellToPanel { .. }
            | Self::RunOperation(_)
            | Self::RespondToOperation { .. }
            | Self::CancelOperation { .. } => None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum OperationPrompt {
    ConfirmMove { entries: usize },
    ResolveConflicts { names: Vec<OsString> },
}

#[derive(Clone, Debug)]
pub enum OperationStatus {
    Prompt(OperationPrompt),
    Running {
        kind: FileOperationKind,
        source_name: OsString,
        destination_name: OsString,
        current_name: OsString,
        completed_entries: usize,
        total_entries: usize,
        progress: Progress,
    },
    Completed {
        kind: FileOperationKind,
        source_name: OsString,
        destination_name: OsString,
        skipped: usize,
    },
    Failed(FileOperationFailure),
    Cancelled,
}

#[derive(Clone, Debug)]
struct PendingOperation {
    execution: FileOperationExecution,
    presentation: RunningOperationPresentation,
}

#[derive(Clone, Debug)]
struct RunningOperationPresentation {
    kind: FileOperationKind,
    source_name: OsString,
    destination_name: OsString,
    current_name: OsString,
    completed_entries: usize,
    total_entries: usize,
    progress: Progress,
}

impl RunningOperationPresentation {
    fn status(&self) -> OperationStatus {
        OperationStatus::Running {
            kind: self.kind,
            source_name: self.source_name.clone(),
            destination_name: self.destination_name.clone(),
            current_name: self.current_name.clone(),
            completed_entries: self.completed_entries,
            total_entries: self.total_entries,
            progress: self.progress,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FocusTarget {
    Panel,
    Shell,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellPaneState {
    collapsed: bool,
    maximized: bool,
    preferred_rows: u16,
}

impl Default for ShellPaneState {
    fn default() -> Self {
        Self {
            collapsed: false,
            maximized: false,
            preferred_rows: 10,
        }
    }
}

impl ShellPaneState {
    pub const fn collapsed(&self) -> bool {
        self.collapsed
    }

    pub const fn maximized(&self) -> bool {
        self.maximized
    }

    pub const fn preferred_rows(&self) -> u16 {
        self.preferred_rows
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortField {
    Name,
    Kind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

#[derive(Clone, Debug)]
enum NavigationMode {
    Enter,
    Back(LocationId),
    Forward(LocationId),
}

#[derive(Clone, Debug)]
struct PendingNavigation {
    token: NavigationToken,
    mode: NavigationMode,
}

#[derive(Clone, Debug)]
pub struct PanelModel {
    location: LocationSnapshot,
    visible: Vec<usize>,
    cursor: Option<usize>,
    selected: HashSet<EntryId>,
    sort_field: SortField,
    sort_direction: SortDirection,
    filter: Option<String>,
    back_history: Vec<LocationId>,
    forward_history: Vec<LocationId>,
    pending: Option<PendingNavigation>,
    navigation_failure: Option<NavigationFailure>,
}

impl PanelModel {
    fn new(location: LocationSnapshot) -> Self {
        let mut panel = Self {
            location,
            visible: Vec::new(),
            cursor: None,
            selected: HashSet::new(),
            sort_field: SortField::Name,
            sort_direction: SortDirection::Ascending,
            filter: None,
            back_history: Vec::new(),
            forward_history: Vec::new(),
            pending: None,
            navigation_failure: None,
        };
        panel.rebuild_visible(None);
        panel
    }

    pub fn location(&self) -> &LocationSnapshot {
        &self.location
    }

    pub fn cursor_entry(&self) -> Option<&Entry> {
        self.cursor
            .and_then(|cursor| self.visible.get(cursor))
            .and_then(|entry| self.location.entries.get(*entry))
    }

    pub fn cursor_index(&self) -> Option<usize> {
        self.cursor
    }

    pub fn visible_entries(&self) -> impl Iterator<Item = &Entry> {
        self.visible
            .iter()
            .map(|entry| &self.location.entries[*entry])
    }

    pub fn selected_entries(&self) -> Vec<&Entry> {
        self.location
            .entries
            .iter()
            .filter(|entry| self.selected.contains(entry.id()))
            .collect()
    }

    pub fn is_selected(&self, entry: &EntryId) -> bool {
        self.selected.contains(entry)
    }

    pub fn is_navigation_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn navigation_error(&self) -> Option<&str> {
        self.navigation_failure
            .as_ref()
            .map(NavigationFailure::summary)
    }

    pub fn navigation_failure(&self) -> Option<&NavigationFailure> {
        self.navigation_failure.as_ref()
    }

    pub fn sort_field(&self) -> SortField {
        self.sort_field
    }

    pub fn sort_direction(&self) -> SortDirection {
        self.sort_direction
    }

    pub fn filter(&self) -> Option<&str> {
        self.filter.as_deref()
    }

    fn move_cursor(&mut self, offset: isize) {
        if self.visible.is_empty() {
            self.cursor = None;
            return;
        }
        let cursor = self.cursor.unwrap_or(0);
        self.cursor = Some(
            cursor
                .saturating_add_signed(offset)
                .min(self.visible.len() - 1),
        );
    }

    fn toggle_selection(&mut self) {
        let Some(entry) = self.cursor_entry().map(|entry| entry.id().clone()) else {
            return;
        };
        if !self.selected.remove(&entry) {
            self.selected.insert(entry);
        }
    }

    fn set_sort_field(&mut self, sort_field: SortField) {
        let cursor = self.cursor_entry().map(|entry| entry.id().clone());
        self.sort_field = sort_field;
        self.rebuild_visible(cursor.as_ref());
    }

    fn reverse_sort(&mut self) {
        let cursor = self.cursor_entry().map(|entry| entry.id().clone());
        self.sort_direction = match self.sort_direction {
            SortDirection::Ascending => SortDirection::Descending,
            SortDirection::Descending => SortDirection::Ascending,
        };
        self.rebuild_visible(cursor.as_ref());
    }

    fn set_filter(&mut self, filter: Option<String>) {
        let cursor = self.cursor_entry().map(|entry| entry.id().clone());
        self.filter = filter.filter(|filter| !filter.is_empty());
        self.rebuild_visible(cursor.as_ref());
    }

    fn rebuild_visible(&mut self, preferred_cursor: Option<&EntryId>) {
        let previous_cursor = self.cursor.unwrap_or(0);
        let filter = self.filter.as_deref();
        self.visible = self
            .location
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                filter.is_none_or(|filter| entry.name().to_string_lossy().contains(filter))
            })
            .map(|(index, _)| index)
            .collect();
        self.visible.sort_by(|left, right| {
            let ordering = compare_entries(
                &self.location.entries[*left],
                &self.location.entries[*right],
                self.sort_field,
            );
            match self.sort_direction {
                SortDirection::Ascending => ordering,
                SortDirection::Descending => ordering.reverse(),
            }
        });
        self.cursor = if self.visible.is_empty() {
            None
        } else {
            preferred_cursor
                .and_then(|entry| {
                    self.visible
                        .iter()
                        .position(|index| self.location.entries[*index].id() == entry)
                })
                .or_else(|| Some(previous_cursor.min(self.visible.len() - 1)))
        };
    }
}

fn compare_entries(left: &Entry, right: &Entry, field: SortField) -> Ordering {
    match field {
        SortField::Name => left.name().cmp(right.name()),
        SortField::Kind => entry_kind_order(left.kind())
            .cmp(&entry_kind_order(right.kind()))
            .then_with(|| left.name().cmp(right.name())),
    }
}

fn entry_kind_order(kind: EntryKind) -> u8 {
    match kind {
        EntryKind::Directory => 0,
        EntryKind::File => 1,
        EntryKind::Symlink => 2,
        EntryKind::Other => 3,
    }
}

fn snapshot_from_refresh(refresh: LocationRefresh) -> LocationSnapshot {
    LocationSnapshot::new(
        refresh.id().clone(),
        refresh.display_name().to_owned(),
        refresh.entries().to_vec(),
    )
    .expect("a runtime session refresh preserves entry identities")
}

#[derive(Clone, Debug)]
pub struct ApplicationState {
    panels: [PanelModel; 2],
    active_panel: PanelId,
    next_request_id: u64,
    focus: FocusTarget,
    shell: ShellPaneState,
    operation: Option<OperationStatus>,
    pending_operation: Option<PendingOperation>,
}

impl ApplicationState {
    pub fn new(left: LocationSnapshot, right: LocationSnapshot) -> Self {
        Self {
            panels: [PanelModel::new(left), PanelModel::new(right)],
            active_panel: PanelId::Left,
            next_request_id: 1,
            focus: FocusTarget::Panel,
            shell: ShellPaneState::default(),
            operation: None,
            pending_operation: None,
        }
    }

    pub fn active_panel(&self) -> PanelId {
        self.active_panel
    }

    pub fn panel(&self, panel: PanelId) -> &PanelModel {
        &self.panels[panel.index()]
    }

    pub const fn focus(&self) -> FocusTarget {
        self.focus
    }

    pub const fn shell(&self) -> &ShellPaneState {
        &self.shell
    }

    pub fn operation(&self) -> Option<&OperationStatus> {
        self.operation.as_ref()
    }

    pub fn handle_event(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Command(command) => self.handle_command(command),
            Event::NavigationCompleted { token, result } => {
                self.complete_navigation(token, result);
                Vec::new()
            }
            Event::OperationUpdate { token, update } => {
                self.update_operation(token, update);
                Vec::new()
            }
        }
    }

    fn handle_command(&mut self, command: Command) -> Vec<Effect> {
        match command {
            Command::Quit => Vec::new(),
            Command::FocusOtherPanel => {
                self.active_panel = self.active_panel.other();
                Vec::new()
            }
            Command::CursorUp => {
                self.active_panel_mut().move_cursor(-1);
                Vec::new()
            }
            Command::CursorDown => {
                self.active_panel_mut().move_cursor(1);
                Vec::new()
            }
            Command::Navigate => self.navigate(),
            Command::ToggleSelection => {
                self.active_panel_mut().toggle_selection();
                Vec::new()
            }
            Command::ClearSelection => {
                self.active_panel_mut().selected.clear();
                Vec::new()
            }
            Command::HistoryBack => self.navigate_history(true),
            Command::HistoryForward => self.navigate_history(false),
            Command::SortByName => {
                self.active_panel_mut().set_sort_field(SortField::Name);
                Vec::new()
            }
            Command::SortByKind => {
                self.active_panel_mut().set_sort_field(SortField::Kind);
                Vec::new()
            }
            Command::ReverseSort => {
                self.active_panel_mut().reverse_sort();
                Vec::new()
            }
            Command::SetFilter(filter) => {
                self.active_panel_mut().set_filter(Some(filter));
                Vec::new()
            }
            Command::ClearFilter => {
                self.active_panel_mut().set_filter(None);
                Vec::new()
            }
            Command::FocusShell => {
                if self.shell.collapsed {
                    self.shell.collapsed = false;
                }
                self.focus = match self.focus {
                    FocusTarget::Panel => FocusTarget::Shell,
                    FocusTarget::Shell => FocusTarget::Panel,
                };
                Vec::new()
            }
            Command::ToggleShellCollapsed => {
                self.shell.collapsed = !self.shell.collapsed;
                self.shell.maximized = false;
                if self.shell.collapsed {
                    self.focus = FocusTarget::Panel;
                }
                Vec::new()
            }
            Command::ToggleShellMaximized => {
                self.shell.collapsed = false;
                self.shell.maximized = !self.shell.maximized;
                self.focus = FocusTarget::Shell;
                Vec::new()
            }
            Command::GrowShell => {
                self.shell.preferred_rows = self.shell.preferred_rows.saturating_add(2).min(200);
                Vec::new()
            }
            Command::ShrinkShell => {
                self.shell.preferred_rows = self.shell.preferred_rows.saturating_sub(2).max(3);
                Vec::new()
            }
            Command::SyncShellToPanel => {
                let panel = self.active_panel;
                vec![Effect::SyncShellToPanel {
                    panel,
                    location: self.panel(panel).location.id().clone(),
                }]
            }
            Command::CopySelected => self.prepare_operation(FileOperationKind::Copy),
            Command::MoveSelected => self.prepare_operation(FileOperationKind::Move),
            Command::ConfirmOperation => self.respond_to_operation(FileOperationDecision::Confirm),
            Command::SkipConflicts => self.respond_to_operation(FileOperationDecision::Skip),
            Command::CancelOperation => self.cancel_operation(),
        }
    }

    fn prepare_operation(&mut self, kind: FileOperationKind) -> Vec<Effect> {
        let source_panel = self.active_panel;
        let entries: Vec<_> = self
            .panel(source_panel)
            .selected_entries()
            .into_iter()
            .map(|entry| entry.id().clone())
            .collect();
        self.prepare_operation_entries(kind, source_panel, &entries)
    }

    /// Requests a file operation for host-resolved entry identities.
    ///
    /// This is the scripting/plugin seam. Every identity is checked against the
    /// current source panel before application state changes, so stale or
    /// manufactured handles cannot cross into the operation engine.
    pub fn request_file_operation(
        &mut self,
        kind: FileOperationKind,
        source_panel: PanelId,
        entry_ids: &[EntryId],
    ) -> Vec<Effect> {
        self.prepare_operation_entries(kind, source_panel, entry_ids)
    }

    fn prepare_operation_entries(
        &mut self,
        kind: FileOperationKind,
        source_panel: PanelId,
        entry_ids: &[EntryId],
    ) -> Vec<Effect> {
        if self.pending_operation.is_some() {
            return Vec::new();
        }
        let destination_panel = source_panel.other();
        let source = self.panel(source_panel);
        let requested: HashSet<_> = entry_ids.iter().collect();
        if requested.len() != entry_ids.len() {
            return Vec::new();
        }
        let entries: Vec<_> = entry_ids
            .iter()
            .filter_map(|id| {
                source
                    .location
                    .entries
                    .iter()
                    .find(|entry| entry.id() == id)
            })
            .map(|entry| FileOperationEntry::new(entry.id().clone(), entry.name()))
            .collect();
        if entries.is_empty() || entries.len() != entry_ids.len() {
            return Vec::new();
        }
        let source_name = source.location.display_name.clone();
        let destination = self.panel(destination_panel);
        let destination_location = destination.location.id.clone();
        let destination_name = destination.location.display_name.clone();
        let token = OperationToken(self.next_request_id);
        self.next_request_id += 1;
        let request =
            crate::operation::FileOperationRequest::new(kind, entries, destination_location);
        let execution = FileOperationExecution { token, request };
        let total_entries = execution.request.entries().len();
        let current_name = execution
            .request
            .entries()
            .first()
            .map(|entry| entry.name().to_owned())
            .unwrap_or_default();
        let presentation = RunningOperationPresentation {
            kind,
            source_name,
            destination_name,
            current_name,
            completed_entries: 0,
            total_entries,
            progress: Progress {
                bytes_transferred: 0,
                total_bytes: 0,
            },
        };
        let pending = PendingOperation {
            execution: execution.clone(),
            presentation,
        };
        self.operation = Some(pending.presentation.status());
        self.pending_operation = Some(pending);
        vec![Effect::RunOperation(execution)]
    }

    fn respond_to_operation(&mut self, decision: FileOperationDecision) -> Vec<Effect> {
        let Some(pending) = self.pending_operation.as_ref() else {
            return Vec::new();
        };
        if !matches!(self.operation, Some(OperationStatus::Prompt(_))) {
            return Vec::new();
        }
        self.operation = Some(pending.presentation.status());
        vec![Effect::RespondToOperation {
            token: pending.execution.token,
            decision,
        }]
    }

    fn cancel_operation(&mut self) -> Vec<Effect> {
        let Some(pending) = self.pending_operation.take() else {
            self.active_panel_mut().selected.clear();
            return Vec::new();
        };
        self.operation = Some(OperationStatus::Cancelled);
        vec![Effect::CancelOperation {
            token: pending.execution.token,
        }]
    }

    fn update_operation_progress(
        &mut self,
        token: OperationToken,
        entry: &EntryId,
        progress: Progress,
    ) {
        let Some(pending) = self
            .pending_operation
            .as_mut()
            .filter(|pending| pending.execution.token == token)
        else {
            return;
        };
        let Some(index) = pending
            .execution
            .request
            .entries()
            .iter()
            .position(|candidate| candidate.id() == entry)
        else {
            return;
        };
        pending.presentation.current_name =
            pending.execution.request.entries()[index].name().to_owned();
        pending.presentation.completed_entries = index;
        pending.presentation.progress = progress;
        if matches!(self.operation, Some(OperationStatus::Running { .. })) {
            self.operation = Some(pending.presentation.status());
        }
    }

    fn complete_operation(
        &mut self,
        token: OperationToken,
        source: LocationSnapshot,
        destination: LocationSnapshot,
        skipped: usize,
    ) {
        let Some(pending) = self
            .pending_operation
            .take()
            .filter(|pending| pending.execution.token == token)
        else {
            return;
        };
        self.replace_snapshot(source);
        self.replace_snapshot(destination);
        self.operation = Some(OperationStatus::Completed {
            kind: pending.presentation.kind,
            source_name: pending.presentation.source_name,
            destination_name: pending.presentation.destination_name,
            skipped,
        });
    }

    fn fail_operation(&mut self, token: OperationToken, failure: FileOperationFailure) {
        if self
            .pending_operation
            .as_ref()
            .is_some_and(|pending| pending.execution.token == token)
        {
            self.pending_operation = None;
            self.operation = Some(OperationStatus::Failed(failure));
        }
    }

    fn update_operation(&mut self, token: OperationToken, update: FileOperationUpdate) {
        if !self
            .pending_operation
            .as_ref()
            .is_some_and(|pending| pending.execution.token == token)
        {
            return;
        }
        match update {
            FileOperationUpdate::Prompt(LifecyclePrompt::ConfirmMove { entries }) => {
                self.operation = Some(OperationStatus::Prompt(OperationPrompt::ConfirmMove {
                    entries,
                }));
            }
            FileOperationUpdate::Prompt(LifecyclePrompt::ResolveConflict { name }) => {
                if let Some(pending) = self.pending_operation.as_mut()
                    && let Some(index) = pending
                        .execution
                        .request
                        .entries()
                        .iter()
                        .position(|entry| entry.name() == name)
                {
                    pending.presentation.current_name = name.clone();
                    pending.presentation.completed_entries = index;
                }
                self.operation = Some(OperationStatus::Prompt(OperationPrompt::ResolveConflicts {
                    names: vec![name],
                }));
            }
            FileOperationUpdate::Progress { entry, progress } => {
                self.update_operation_progress(token, &entry, progress);
            }
            FileOperationUpdate::Completed {
                source,
                destination,
                skipped,
            } => {
                let source = snapshot_from_refresh(source);
                let destination = snapshot_from_refresh(destination);
                self.complete_operation(token, source, destination, skipped);
            }
            FileOperationUpdate::Failed(failure) => self.fail_operation(token, failure),
            FileOperationUpdate::Cancelled => {
                self.pending_operation = None;
                self.operation = Some(OperationStatus::Cancelled);
            }
        }
    }

    fn replace_snapshot(&mut self, snapshot: LocationSnapshot) {
        if let Some(panel) = self
            .panels
            .iter_mut()
            .find(|panel| panel.location.id == snapshot.id)
        {
            let cursor = panel.cursor_entry().map(|entry| entry.id().clone());
            panel.location = snapshot;
            panel
                .selected
                .retain(|entry| panel.location.entries.iter().any(|item| item.id() == entry));
            panel.rebuild_visible(cursor.as_ref());
        }
    }

    fn active_panel_mut(&mut self) -> &mut PanelModel {
        &mut self.panels[self.active_panel.index()]
    }

    fn navigate(&mut self) -> Vec<Effect> {
        let panel_id = self.active_panel;
        let panel = self.panel(panel_id);
        let Some(entry) = panel
            .cursor_entry()
            .filter(|entry| entry.kind() == EntryKind::Directory)
        else {
            return Vec::new();
        };
        let from = panel.location.id.clone();
        let target = NavigationTarget::Entry(entry.id().clone());
        self.start_navigation(panel_id, from, target, NavigationMode::Enter)
    }

    fn navigate_history(&mut self, backward: bool) -> Vec<Effect> {
        let panel_id = self.active_panel;
        let panel = self.panel(panel_id);
        let target = if backward {
            panel.back_history.last()
        } else {
            panel.forward_history.last()
        };
        let Some(target) = target.cloned() else {
            return Vec::new();
        };
        let from = panel.location.id.clone();
        let request_target = NavigationTarget::Location(target.clone());
        let mode = if backward {
            NavigationMode::Back(target)
        } else {
            NavigationMode::Forward(target)
        };
        self.start_navigation(panel_id, from, request_target, mode)
    }

    fn start_navigation(
        &mut self,
        panel: PanelId,
        from: LocationId,
        target: NavigationTarget,
        mode: NavigationMode,
    ) -> Vec<Effect> {
        let token = NavigationToken(self.next_request_id);
        self.next_request_id += 1;
        let previous = self.panels[panel.index()]
            .pending
            .replace(PendingNavigation { token, mode });
        let request = NavigationRequest {
            token,
            panel,
            from,
            target,
        };
        let mut effects = Vec::with_capacity(usize::from(previous.is_some()) + 1);
        if let Some(previous) = previous {
            effects.push(Effect::CancelNavigation {
                panel,
                token: previous.token,
            });
        }
        effects.push(Effect::Navigate(request));
        effects
    }

    fn complete_navigation(&mut self, token: NavigationToken, result: NavigationResult) {
        let Some(panel) = self.panels.iter_mut().find(|panel| {
            panel
                .pending
                .as_ref()
                .is_some_and(|pending| pending.token == token)
        }) else {
            return;
        };
        let pending = panel.pending.take().expect("matched pending navigation");
        match result {
            NavigationResult::Success(location) => {
                let expected = match &pending.mode {
                    NavigationMode::Enter => None,
                    NavigationMode::Back(target) | NavigationMode::Forward(target) => Some(target),
                };
                if let Some(expected) = expected
                    && expected != location.id()
                {
                    panel.navigation_failure = Some(NavigationFailure::unexpected_location(
                        expected.clone(),
                        location.id().clone(),
                    ));
                    return;
                }
                let previous = panel.location.id.clone();
                match pending.mode {
                    NavigationMode::Enter => {
                        panel.back_history.push(previous);
                        panel.forward_history.clear();
                    }
                    NavigationMode::Back(target) => {
                        if panel.back_history.last() == Some(&target) {
                            panel.back_history.pop();
                        }
                        panel.forward_history.push(previous);
                    }
                    NavigationMode::Forward(target) => {
                        if panel.forward_history.last() == Some(&target) {
                            panel.forward_history.pop();
                        }
                        panel.back_history.push(previous);
                    }
                }
                panel.location = location;
                panel.selected.clear();
                panel.navigation_failure = None;
                panel.cursor = None;
                panel.rebuild_visible(None);
            }
            NavigationResult::Failure(failure) => {
                panel.navigation_failure = Some(failure);
            }
        }
    }
}
