//! PROTOTYPE ONLY: pure, in-memory state machine for AAR-38.

use std::fmt;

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
}

impl fmt::Display for PanelId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Left => "left",
            Self::Right => "right",
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PanelContent {
    Location,
    Bookmarks,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Panel {
    pub location: String,
    pub content: PanelContent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provider {
    Local,
    Ftp,
    Smb,
    Archive,
}

impl Provider {
    pub fn needs_credentials(self) -> bool {
        matches!(self, Self::Ftp | Self::Smb)
    }

    pub fn address_label(self) -> &'static str {
        match self {
            Self::Local => "directory",
            Self::Ftp => "FTP URL",
            Self::Smb => "SMB share",
            Self::Archive => "archive path",
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Local => "Local",
            Self::Ftp => "FTP",
            Self::Smb => "SMB",
            Self::Archive => "Archive",
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CredentialProfile {
    pub id: u32,
    pub name: String,
    pub username: String,
    pub secret: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Bookmark {
    pub id: u32,
    pub group: String,
    pub name: String,
    pub provider: Provider,
    pub address: String,
    pub credential_id: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Draft {
    pub editing_id: Option<u32>,
    pub name: String,
    pub provider: Provider,
    pub address: String,
    pub credential_id: Option<u32>,
    pub credential_name: String,
    pub username: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenAttempt {
    pub bookmark_id: u32,
    pub target: PanelId,
    pub progress: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FormStep {
    Name,
    Provider,
    Address,
    Credential,
    CredentialName,
    Username,
    Secret,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Screen {
    Closed,
    Picker,
    Manage,
    Form(FormStep),
    DeleteConfirm(u32),
    Progress(OpenAttempt),
    Failure(OpenAttempt, String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct State {
    pub left: Panel,
    pub right: Panel,
    pub target: PanelId,
    pub screen: Screen,
    pub bookmarks: Vec<Bookmark>,
    pub credentials: Vec<CredentialProfile>,
    pub cursor: usize,
    pub draft: Option<Draft>,
    pub next_bookmark_id: u32,
    pub next_credential_id: u32,
    pub last_transition: String,
}

impl State {
    pub fn initial() -> Self {
        Self {
            left: Panel {
                location: "/home/al/projects".into(),
                content: PanelContent::Bookmarks,
            },
            right: Panel {
                location: "smb://nas/media".into(),
                content: PanelContent::Location,
            },
            target: PanelId::Left,
            screen: Screen::Picker,
            bookmarks: vec![
                Bookmark {
                    id: 1,
                    group: "Local".into(),
                    name: "Home".into(),
                    provider: Provider::Local,
                    address: "/home/al".into(),
                    credential_id: None,
                },
                Bookmark {
                    id: 2,
                    group: "Local".into(),
                    name: "Projects".into(),
                    provider: Provider::Local,
                    address: "/home/al/projects".into(),
                    credential_id: None,
                },
                Bookmark {
                    id: 3,
                    group: "Remote".into(),
                    name: "Team FTP".into(),
                    provider: Provider::Ftp,
                    address: "ftp://files.example.test".into(),
                    credential_id: Some(1),
                },
                Bookmark {
                    id: 4,
                    group: "Remote".into(),
                    name: "Lab SMB (needs credentials)".into(),
                    provider: Provider::Smb,
                    address: "smb://lab/share".into(),
                    credential_id: None,
                },
                Bookmark {
                    id: 5,
                    group: "Archives".into(),
                    name: "Release bundle".into(),
                    provider: Provider::Archive,
                    address: "/tmp/release.zip".into(),
                    credential_id: None,
                },
            ],
            credentials: vec![CredentialProfile {
                id: 1,
                name: "Work FTP".into(),
                username: "al".into(),
                secret: "prototype-secret".into(),
            }],
            cursor: 0,
            draft: None,
            next_bookmark_id: 6,
            next_credential_id: 2,
            last_transition: "opened Bookmarks, replacing the left Panel".into(),
        }
    }

    pub fn selected(&self) -> Option<&Bookmark> {
        self.bookmarks.get(self.cursor)
    }

    pub fn panel(&self, id: PanelId) -> &Panel {
        match id {
            PanelId::Left => &self.left,
            PanelId::Right => &self.right,
        }
    }

    fn panel_mut(&mut self, id: PanelId) -> &mut Panel {
        match id {
            PanelId::Left => &mut self.left,
            PanelId::Right => &mut self.right,
        }
    }

    fn switch_target(&mut self) {
        self.panel_mut(self.target).content = PanelContent::Location;
        self.target = self.target.other();
        self.panel_mut(self.target).content = PanelContent::Bookmarks;
        self.last_transition = format!(
            "restored the other Panel and moved Bookmarks to the {} Panel",
            self.target
        );
    }

    fn close(&mut self) {
        self.panel_mut(self.target).content = PanelContent::Location;
        self.screen = Screen::Closed;
        self.last_transition = format!(
            "closed Bookmarks; restored the {} Panel's prior location",
            self.target
        );
    }

    fn open_picker(&mut self) {
        self.panel_mut(self.target).content = PanelContent::Bookmarks;
        self.screen = Screen::Picker;
        self.last_transition = format!("opened Bookmarks on the {} Panel", self.target);
    }

    fn move_cursor(&mut self, delta: isize) {
        if self.bookmarks.is_empty() {
            return;
        }
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.bookmarks.len() - 1);
        self.last_transition = "moved grouped Bookmark selection".into();
    }

    fn begin_edit(&mut self, bookmark_id: Option<u32>) {
        let draft = bookmark_id
            .and_then(|id| self.bookmarks.iter().find(|bookmark| bookmark.id == id))
            .map(|bookmark| Draft {
                editing_id: Some(bookmark.id),
                name: bookmark.name.clone(),
                provider: bookmark.provider,
                address: bookmark.address.clone(),
                credential_id: bookmark.credential_id,
                credential_name: String::new(),
                username: String::new(),
            })
            .unwrap_or(Draft {
                editing_id: None,
                name: String::new(),
                provider: Provider::Local,
                address: String::new(),
                credential_id: None,
                credential_name: String::new(),
                username: String::new(),
            });
        self.draft = Some(draft);
        self.screen = Screen::Form(FormStep::Name);
        self.last_transition = if bookmark_id.is_some() {
            "entered edit flow; blank input keeps the current value".into()
        } else {
            "entered create flow".into()
        };
    }

    fn save_draft(&mut self) {
        let Some(draft) = self.draft.take() else {
            return;
        };
        let selected_id;
        if let Some(id) = draft.editing_id {
            if let Some(bookmark) = self.bookmarks.iter_mut().find(|item| item.id == id) {
                bookmark.name = draft.name;
                bookmark.provider = draft.provider;
                bookmark.address = draft.address;
                bookmark.credential_id = draft.credential_id;
                bookmark.group = group_for(draft.provider).into();
            }
            selected_id = id;
            self.last_transition = "saved the edited Bookmark in memory".into();
        } else {
            selected_id = self.next_bookmark_id;
            self.bookmarks.push(Bookmark {
                id: selected_id,
                group: group_for(draft.provider).into(),
                name: draft.name,
                provider: draft.provider,
                address: draft.address,
                credential_id: draft.credential_id,
            });
            self.next_bookmark_id += 1;
            self.last_transition = "created a Bookmark in memory and selected it".into();
        }
        self.bookmarks.sort_by_key(|bookmark| {
            (
                group_rank(&bookmark.group),
                bookmark.name.to_ascii_lowercase(),
            )
        });
        self.cursor = self
            .bookmarks
            .iter()
            .position(|bookmark| bookmark.id == selected_id)
            .unwrap_or(0);
        self.screen = Screen::Manage;
    }

    fn start_open(&mut self) {
        let Some(bookmark) = self.selected() else {
            self.last_transition = "no Bookmark is available to open".into();
            return;
        };
        let attempt = OpenAttempt {
            bookmark_id: bookmark.id,
            target: self.target,
            progress: 0,
        };
        self.preflight_open(
            attempt,
            "started opening selected Bookmark; target is now locked".into(),
        );
    }

    fn preflight_open(&mut self, attempt: OpenAttempt, ready_transition: String) {
        let credential_missing = self
            .bookmarks
            .iter()
            .find(|bookmark| bookmark.id == attempt.bookmark_id)
            .is_some_and(|bookmark| {
                bookmark.provider.needs_credentials() && bookmark.credential_id.is_none()
            });
        if credential_missing {
            self.screen = Screen::Failure(attempt, "credential profile required".into());
            self.last_transition = "open failed before connecting; choose edit to recover".into();
        } else {
            self.screen = Screen::Progress(attempt);
            self.last_transition = ready_transition;
        }
    }

    fn tick_progress(&mut self, mut attempt: OpenAttempt) {
        attempt.progress = attempt.progress.saturating_add(25).min(100);
        if attempt.progress < 100 {
            self.last_transition = format!("provider reported {}% progress", attempt.progress);
            self.screen = Screen::Progress(attempt);
            return;
        }
        let address = self
            .bookmarks
            .iter()
            .find(|bookmark| bookmark.id == attempt.bookmark_id)
            .map(|bookmark| bookmark.address.clone())
            .unwrap_or_else(|| "<deleted>".into());
        self.panel_mut(attempt.target).location = address;
        self.panel_mut(attempt.target).content = PanelContent::Location;
        self.target = attempt.target;
        self.screen = Screen::Closed;
        self.last_transition = format!(
            "open succeeded; replaced the {} Panel location and closed Bookmarks",
            attempt.target
        );
    }
}

fn group_for(provider: Provider) -> &'static str {
    match provider {
        Provider::Local => "Local",
        Provider::Ftp | Provider::Smb => "Remote",
        Provider::Archive => "Archives",
    }
}

fn group_rank(group: &str) -> u8 {
    match group {
        "Local" => 0,
        "Remote" => 1,
        "Archives" => 2,
        _ => 3,
    }
}

/// Pure reducer: every input line produces a complete new state and performs no I/O.
pub fn reduce(mut state: State, input: &str) -> State {
    let input = input.trim();
    match state.screen.clone() {
        Screen::Closed => match input {
            "o" => state.open_picker(),
            "t" => {
                state.target = state.target.other();
                state.last_transition =
                    format!("changed active target to the {} Panel", state.target);
            }
            _ => state.last_transition = "closed view: use o, t, or q".into(),
        },
        Screen::Picker => match input {
            "j" => state.move_cursor(1),
            "k" => state.move_cursor(-1),
            "t" => state.switch_target(),
            "m" => {
                state.screen = Screen::Manage;
                state.last_transition = "opened Bookmark management in the target Panel".into();
            }
            "" | "enter" => state.start_open(),
            "esc" => state.close(),
            _ => state.last_transition = "picker: unknown key".into(),
        },
        Screen::Manage => match input {
            "j" => state.move_cursor(1),
            "k" => state.move_cursor(-1),
            "t" => state.switch_target(),
            "c" => state.begin_edit(None),
            "e" => state.begin_edit(state.selected().map(|bookmark| bookmark.id)),
            "d" => {
                if let Some(id) = state.selected().map(|bookmark| bookmark.id) {
                    state.screen = Screen::DeleteConfirm(id);
                    state.last_transition = "delete requires confirmation".into();
                }
            }
            "b" => {
                state.screen = Screen::Picker;
                state.last_transition = "returned to fast picker".into();
            }
            "esc" => state.close(),
            _ => state.last_transition = "management: unknown key".into(),
        },
        Screen::DeleteConfirm(id) => match input {
            "y" => {
                state.bookmarks.retain(|bookmark| bookmark.id != id);
                state.cursor = state.cursor.min(state.bookmarks.len().saturating_sub(1));
                state.screen = Screen::Manage;
                state.last_transition = "deleted the Bookmark from in-memory state".into();
            }
            "n" | "esc" => {
                state.screen = Screen::Manage;
                state.last_transition = "kept the Bookmark".into();
            }
            _ => state.last_transition = "confirm deletion with y or n".into(),
        },
        Screen::Form(step) => reduce_form(&mut state, step, input),
        Screen::Progress(attempt) => match input {
            "p" => state.tick_progress(attempt),
            "f" => {
                state.screen = Screen::Failure(attempt, "simulated provider timeout".into());
                state.last_transition = "provider failed; target Panel remains unchanged".into();
            }
            "esc" => {
                state.screen = Screen::Picker;
                state.last_transition = "cancelled open and returned to picker".into();
            }
            _ => state.last_transition = "opening: use p, f, or esc".into(),
        },
        Screen::Failure(attempt, reason) => match input {
            "r" => {
                state.preflight_open(
                    OpenAttempt {
                        progress: 0,
                        ..attempt
                    },
                    format!("retrying after: {reason}"),
                );
            }
            "e" => {
                state.begin_edit(Some(attempt.bookmark_id));
                state.last_transition = format!("editing failed Bookmark after: {reason}");
            }
            "b" | "esc" => {
                state.screen = Screen::Picker;
                state.last_transition = "dismissed failure and returned to picker".into();
            }
            _ => state.last_transition = "failure: use r, e, or b".into(),
        },
    }
    state
}

fn reduce_form(state: &mut State, step: FormStep, input: &str) {
    if input == "esc" {
        state.draft = None;
        state.screen = Screen::Manage;
        state.last_transition = "discarded form changes".into();
        return;
    }
    let Some(draft) = state.draft.as_mut() else {
        state.screen = Screen::Manage;
        state.last_transition = "missing draft; returned to management".into();
        return;
    };
    match step {
        FormStep::Name => {
            if !input.is_empty() {
                draft.name = input.into();
            }
            if draft.name.is_empty() {
                state.last_transition = "name is required".into();
            } else {
                state.screen = Screen::Form(FormStep::Provider);
                state.last_transition = "captured Bookmark name".into();
            }
        }
        FormStep::Provider => {
            draft.provider = match input {
                "1" => Provider::Local,
                "2" => Provider::Ftp,
                "3" => Provider::Smb,
                "4" => Provider::Archive,
                "" if draft.editing_id.is_some() => draft.provider,
                _ => {
                    state.last_transition = "choose provider 1, 2, 3, or 4".into();
                    return;
                }
            };
            if !draft.provider.needs_credentials() {
                draft.credential_id = None;
            }
            state.screen = Screen::Form(FormStep::Address);
            state.last_transition = format!("selected the {} Provider Form", draft.provider);
        }
        FormStep::Address => {
            if !input.is_empty() {
                draft.address = input.into();
            }
            if draft.address.is_empty() {
                state.last_transition = format!("{} is required", draft.provider.address_label());
            } else if draft.provider.needs_credentials() {
                state.screen = Screen::Form(FormStep::Credential);
                state.last_transition = "provider settings captured; choose credentials".into();
            } else {
                state.save_draft();
            }
        }
        FormStep::Credential => match input {
            "n" => {
                draft.credential_id = None;
                state.screen = Screen::Form(FormStep::CredentialName);
                state.last_transition = "creating a reusable Credential Profile".into();
            }
            "" if draft.credential_id.is_some() => state.save_draft(),
            _ => {
                let selected = input
                    .parse::<usize>()
                    .ok()
                    .and_then(|number| number.checked_sub(1))
                    .and_then(|index| state.credentials.get(index))
                    .map(|profile| profile.id);
                if let Some(id) = selected {
                    draft.credential_id = Some(id);
                    state.save_draft();
                } else {
                    state.last_transition = "choose a numbered Credential Profile or n".into();
                }
            }
        },
        FormStep::CredentialName => {
            if input.is_empty() {
                state.last_transition = "Credential Profile name is required".into();
            } else {
                draft.credential_name = input.into();
                state.screen = Screen::Form(FormStep::Username);
                state.last_transition = "captured Credential Profile name".into();
            }
        }
        FormStep::Username => {
            if input.is_empty() {
                state.last_transition = "username is required".into();
            } else {
                draft.username = input.into();
                state.screen = Screen::Form(FormStep::Secret);
                state.last_transition =
                    "captured username; secret will be masked after entry".into();
            }
        }
        FormStep::Secret => {
            if input.is_empty() {
                state.last_transition = "secret is required".into();
            } else {
                let credential_id = state.next_credential_id;
                state.next_credential_id += 1;
                state.credentials.push(CredentialProfile {
                    id: credential_id,
                    name: draft.credential_name.clone(),
                    username: draft.username.clone(),
                    secret: input.into(),
                });
                draft.credential_id = Some(credential_id);
                state.save_draft();
                state.last_transition =
                    "created a Credential Profile and saved the Bookmark in memory".into();
            }
        }
    }
}
