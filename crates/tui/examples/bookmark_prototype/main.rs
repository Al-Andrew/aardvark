//! PROTOTYPE ONLY — run with:
//! cargo run -p aardvark-tui --example bookmark_prototype

mod model;

use std::io::{self, Write};

use model::{FormStep, PanelContent, PanelId, Screen, State, reduce};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";

fn main() -> io::Result<()> {
    let mut state = State::initial();
    loop {
        render(&state)?;
        let mut input = String::new();
        if io::stdin().read_line(&mut input)? == 0 || input.trim() == "q" {
            break;
        }
        state = reduce(state, &input);
    }
    print!("\x1b[2J\x1b[H{RESET}");
    io::stdout().flush()
}

fn render(state: &State) -> io::Result<()> {
    print!("\x1b[2J\x1b[H");
    println!("{BOLD}AAR-38 — panel-local Bookmark state prototype{RESET}");
    println!(
        "{DIM}PROTOTYPE ONLY · in memory · use fake credentials · q quits from anywhere{RESET}\n"
    );

    println!("{BOLD}Panels{RESET}");
    render_panel(PanelId::Left, state);
    render_panel(PanelId::Right, state);
    println!("{BOLD}target Panel:{RESET} {}", state.target);
    println!("{BOLD}screen:{RESET} {}", screen_name(&state.screen));
    println!("{BOLD}last transition:{RESET} {}\n", state.last_transition);

    match &state.screen {
        Screen::Closed => println!("{DIM}Bookmarks is closed; both Panels show locations.{RESET}"),
        Screen::Picker | Screen::Manage | Screen::DeleteConfirm(_) => render_bookmarks(state),
        Screen::Form(step) => render_form(state, *step),
        Screen::Progress(attempt) => {
            let bookmark = state
                .bookmarks
                .iter()
                .find(|bookmark| bookmark.id == attempt.bookmark_id);
            println!("{BOLD}Open request{RESET}");
            println!(
                "bookmark: {}",
                bookmark.map_or("<missing>", |item| item.name.as_str())
            );
            println!("locked target: {}", attempt.target);
            println!("progress: {}%", attempt.progress);
            println!("Panel location is unchanged until success.");
        }
        Screen::Failure(attempt, reason) => {
            let bookmark = state
                .bookmarks
                .iter()
                .find(|bookmark| bookmark.id == attempt.bookmark_id);
            println!("{BOLD}Open failure{RESET}");
            println!(
                "bookmark: {}",
                bookmark.map_or("<missing>", |item| item.name.as_str())
            );
            println!("target: {}", attempt.target);
            println!("reason: {reason}");
            println!(
                "Panel location remains: {}",
                state.panel(attempt.target).location
            );
        }
    }

    println!();
    render_credentials(state);
    println!();
    println!("{BOLD}Keyboard / input{RESET}");
    println!("{}", shortcuts(&state.screen));
    print!("> ");
    io::stdout().flush()
}

fn render_panel(id: PanelId, state: &State) {
    let panel = state.panel(id);
    let content = match panel.content {
        PanelContent::Location => format!("Location({})", panel.location),
        PanelContent::Bookmarks => format!("Bookmarks(return={})", panel.location),
    };
    println!("{id}: {content}");
}

fn render_bookmarks(state: &State) {
    println!("{BOLD}Grouped Bookmarks{RESET}");
    let mut prior_group = "";
    for (index, bookmark) in state.bookmarks.iter().enumerate() {
        if bookmark.group != prior_group {
            println!("  {DIM}{}{RESET}", bookmark.group);
            prior_group = &bookmark.group;
        }
        let marker = if index == state.cursor { ">" } else { " " };
        let credential = bookmark
            .credential_id
            .map_or_else(|| "none".into(), |id| format!("profile #{id}"));
        println!(
            "  {marker} {} · {} · {} · credentials={credential}",
            bookmark.name, bookmark.provider, bookmark.address
        );
    }
    if state.bookmarks.is_empty() {
        println!("  {DIM}<empty>{RESET}");
    }
}

fn render_credentials(state: &State) {
    println!("{BOLD}Credential Profiles{RESET}");
    for profile in &state.credentials {
        println!(
            "#{} {} · username={} · secret={}",
            profile.id,
            profile.name,
            profile.username,
            "•".repeat(profile.secret.chars().count().min(8))
        );
    }
    if state.credentials.is_empty() {
        println!("{DIM}<none>{RESET}");
    }
}

fn render_form(state: &State, step: FormStep) {
    let Some(draft) = state.draft.as_ref() else {
        return;
    };
    println!("{BOLD}Provider Form — {:?}{RESET}", step);
    println!("editing id: {:?}", draft.editing_id);
    println!("name: {:?}", draft.name);
    println!("provider: {}", draft.provider);
    println!("{}: {:?}", draft.provider.address_label(), draft.address);
    println!("credential id: {:?}", draft.credential_id);
    println!("new Credential Profile: {:?}", draft.credential_name);
    println!("new username: {:?}", draft.username);
    match step {
        FormStep::Name => println!("Enter Bookmark name (blank keeps current while editing)."),
        FormStep::Provider => println!("Choose [1] Local [2] FTP [3] SMB [4] Archive."),
        FormStep::Address => println!("Enter {}.", draft.provider.address_label()),
        FormStep::Credential => {
            println!("Choose numbered existing profile, [n] new, or blank to keep current.")
        }
        FormStep::CredentialName => println!("Enter reusable Credential Profile name."),
        FormStep::Username => println!("Enter username."),
        FormStep::Secret => println!("Enter secret (shown only as masked state afterward)."),
    }
}

fn screen_name(screen: &Screen) -> &'static str {
    match screen {
        Screen::Closed => "closed",
        Screen::Picker => "fast picker",
        Screen::Manage => "management",
        Screen::Form(_) => "provider form",
        Screen::DeleteConfirm(_) => "delete confirmation",
        Screen::Progress(_) => "opening",
        Screen::Failure(_, _) => "failure/recovery",
    }
}

fn shortcuts(screen: &Screen) -> &'static str {
    match screen {
        Screen::Closed => "[o] open Bookmarks  [t] other target  [q] quit",
        Screen::Picker => {
            "[j/k] select  [enter] open  [t] other target  [m] manage  [esc] close  [q] quit"
        }
        Screen::Manage => {
            "[j/k] select  [c] create  [e] edit  [d] delete  [b] picker  [t] target  [esc] close"
        }
        Screen::DeleteConfirm(_) => "[y] delete  [n/esc] keep  [q] quit",
        Screen::Form(_) => "type requested value + Enter  [esc] discard  [q] quit",
        Screen::Progress(_) => "[p] advance 25%  [f] simulate failure  [esc] cancel  [q] quit",
        Screen::Failure(_, _) => "[r] retry  [e] edit Bookmark  [b/esc] picker  [q] quit",
    }
}
