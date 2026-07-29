use std::{collections::VecDeque, error::Error};

use aardvark_terminal::{
    InputError, MAX_INPUT_CHUNK_BYTES, SessionEvent, TerminalSession,
    state::{Clipboard, GridSnapshot, StateEvent, TerminalState},
};

pub const MAX_PENDING_INPUT_BYTES: usize = 512 * 1024;
pub const OUTPUT_BYTES_PER_TICK: usize = 64 * 1024;
pub const EMULATOR_EVENTS_PER_TICK: usize = 32;

pub trait ClipboardHost {
    type Error: Error;

    fn load(&mut self, clipboard: Clipboard) -> Result<String, Self::Error>;
    fn store(&mut self, clipboard: Clipboard, text: &str) -> Result<(), Self::Error>;
}

#[derive(Default)]
pub struct DisabledClipboard;

#[derive(Debug)]
pub struct ClipboardDisabled;

impl std::fmt::Display for ClipboardDisabled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("host clipboard access is disabled")
    }
}

impl Error for ClipboardDisabled {}

impl ClipboardHost for DisabledClipboard {
    type Error = ClipboardDisabled;

    fn load(&mut self, _clipboard: Clipboard) -> Result<String, Self::Error> {
        Err(ClipboardDisabled)
    }

    fn store(&mut self, _clipboard: Clipboard, _text: &str) -> Result<(), Self::Error> {
        Err(ClipboardDisabled)
    }
}

pub struct ShellComposition<S, T, C> {
    session: S,
    terminal: T,
    clipboard: C,
    pending_input: VecDeque<Vec<u8>>,
    pending_input_bytes: usize,
    pending_output: VecDeque<u8>,
    status: Option<String>,
    title: Option<String>,
    bell_count: u64,
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        collections::VecDeque,
        convert::Infallible,
        io,
        rc::Rc,
        sync::Arc,
        time::{Duration, Instant},
    };

    use aardvark_terminal::{
        ShutdownStatus, TerminalSize,
        state::{CursorShape, GridCursor, GridSize, MouseProtocol, TerminalState},
    };

    use super::*;

    struct FakeSession {
        events: VecDeque<SessionEvent>,
        sent: RefCell<Vec<u8>>,
        attempts_to_reject: Cell<usize>,
        polls: usize,
    }

    impl FakeSession {
        fn new(events: Vec<SessionEvent>) -> Self {
            Self {
                events: events.into(),
                sent: RefCell::new(Vec::new()),
                attempts_to_reject: Cell::new(0),
                polls: 0,
            }
        }
    }

    impl TerminalSession for FakeSession {
        type Error = io::Error;

        fn try_send_input(&self, input: &[u8]) -> Result<(), InputError> {
            let remaining = self.attempts_to_reject.get();
            if remaining > 0 {
                self.attempts_to_reject.set(remaining - 1);
                return Err(InputError::ChunkQueueFull { maximum: 1 });
            }
            self.sent.borrow_mut().extend_from_slice(input);
            Ok(())
        }

        fn poll_event(&mut self) -> Result<Option<SessionEvent>, Self::Error> {
            self.polls += 1;
            Ok(self.events.pop_front())
        }

        fn resize(&self, _size: TerminalSize) -> Result<(), Self::Error> {
            Ok(())
        }

        fn shutdown(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }

        fn shutdown_timeout(&mut self, _timeout: Duration) -> Result<ShutdownStatus, Self::Error> {
            Ok(ShutdownStatus::Complete)
        }
    }

    struct CountingState {
        fed: usize,
        events: VecDeque<StateEvent>,
    }

    impl TerminalState for CountingState {
        fn feed(&mut self, bytes: &[u8]) {
            self.fed += bytes.len();
        }

        fn resize(&mut self, _size: GridSize) {}

        fn snapshot(&self) -> GridSnapshot {
            GridSnapshot {
                size: GridSize::new(80, 24),
                cells: Vec::new(),
                cursor: GridCursor {
                    column: 0,
                    row: 0,
                    visible: true,
                    shape: CursorShape::Block,
                    blinking: false,
                    color: aardvark_terminal::state::TerminalColor::DefaultCursor,
                },
                alternate_screen: false,
                bracketed_paste: false,
                mouse_protocol: MouseProtocol::None,
                sgr_mouse: false,
                utf8_mouse: false,
                focus_reporting: false,
                application_cursor: false,
                alternate_scroll: false,
            }
        }

        fn drain_events(&mut self, budget: usize) -> Vec<StateEvent> {
            let take = budget.min(self.events.len());
            self.events.drain(..take).collect()
        }
    }

    #[derive(Default)]
    struct FakeClipboard {
        value: String,
        stores: Vec<String>,
    }

    impl ClipboardHost for FakeClipboard {
        type Error = Infallible;

        fn load(&mut self, _clipboard: Clipboard) -> Result<String, Self::Error> {
            Ok(self.value.clone())
        }

        fn store(&mut self, _clipboard: Clipboard, text: &str) -> Result<(), Self::Error> {
            self.stores.push(text.to_owned());
            Ok(())
        }
    }

    #[test]
    fn large_and_backpressured_input_is_chunked_retried_and_ordered() {
        let session = FakeSession::new(Vec::new());
        session.attempts_to_reject.set(2);
        let state = CountingState {
            fed: 0,
            events: VecDeque::new(),
        };
        let mut shell = ShellComposition::new(session, state, FakeClipboard::default());
        let input: Vec<_> = (0..MAX_INPUT_CHUNK_BYTES * 2 + 7)
            .map(|index| (index % 251) as u8)
            .collect();

        assert!(shell.queue_input(&input));
        shell.tick().unwrap();
        assert_eq!(shell.pending_input_bytes(), input.len());
        shell.tick().unwrap();

        assert_eq!(&*shell.session().sent.borrow(), &input);
        assert_eq!(shell.pending_input_bytes(), 0);
    }

    #[test]
    fn one_tick_has_a_bounded_output_budget_under_continuous_output() {
        let events = (0..20)
            .map(|_| SessionEvent::Output(vec![b'x'; 16 * 1024]))
            .collect();
        let state = CountingState {
            fed: 0,
            events: VecDeque::new(),
        };
        let mut shell =
            ShellComposition::new(FakeSession::new(events), state, FakeClipboard::default());

        shell.tick().unwrap();

        assert_eq!(shell.terminal.fed, OUTPUT_BYTES_PER_TICK);
        assert!(shell.session().polls <= 4);
    }

    #[test]
    fn terminal_replies_and_clipboard_requests_share_the_pending_input_path() {
        let formatter: Arc<dyn Fn(&str) -> String + Sync + Send> =
            Arc::new(|text| format!("\x1b]52;c;{text}\x07"));
        let state = CountingState {
            fed: 0,
            events: VecDeque::from([
                StateEvent::WriteToPty(b"reply".to_vec()),
                StateEvent::ClipboardLoad(Clipboard::Clipboard, formatter),
                StateEvent::ClipboardStore(Clipboard::Clipboard, "stored".to_owned()),
            ]),
        };
        let clipboard = FakeClipboard {
            value: "loaded".to_owned(),
            stores: Vec::new(),
        };
        let mut shell = ShellComposition::new(FakeSession::new(Vec::new()), state, clipboard);

        shell.tick().unwrap();

        assert_eq!(
            &*shell.session().sent.borrow(),
            b"reply\x1b]52;c;loaded\x07"
        );
        assert_eq!(shell.clipboard.stores, ["stored"]);
    }

    #[test]
    fn pending_input_overflow_is_nonfatal_and_actionable() {
        let state = CountingState {
            fed: 0,
            events: VecDeque::new(),
        };
        let mut shell = ShellComposition::new(
            FakeSession::new(Vec::new()),
            state,
            FakeClipboard::default(),
        );

        assert!(!shell.queue_input(&vec![0; MAX_PENDING_INPUT_BYTES + 1]));
        assert!(shell.status().unwrap().contains("retry"));
        assert_eq!(shell.pending_input_bytes(), 0);
    }

    #[test]
    fn session_replacement_never_waits_for_previous_lifecycle_cleanup() {
        struct SlowTimeoutSession {
            shutdowns: Rc<Cell<usize>>,
        }

        impl TerminalSession for SlowTimeoutSession {
            type Error = io::Error;

            fn try_send_input(&self, _input: &[u8]) -> Result<(), InputError> {
                Ok(())
            }

            fn poll_event(&mut self) -> Result<Option<SessionEvent>, Self::Error> {
                Ok(None)
            }

            fn resize(&self, _size: TerminalSize) -> Result<(), Self::Error> {
                Ok(())
            }

            fn shutdown(&mut self) -> Result<(), Self::Error> {
                self.shutdowns.set(self.shutdowns.get() + 1);
                Ok(())
            }

            fn shutdown_timeout(
                &mut self,
                _timeout: Duration,
            ) -> Result<ShutdownStatus, Self::Error> {
                std::thread::sleep(Duration::from_millis(250));
                panic!("session replacement must not call shutdown_timeout");
            }
        }

        fn state() -> CountingState {
            CountingState {
                fed: 0,
                events: VecDeque::new(),
            }
        }

        let shutdowns = Rc::new(Cell::new(0));
        let old = SlowTimeoutSession {
            shutdowns: Rc::clone(&shutdowns),
        };
        let replacement = SlowTimeoutSession {
            shutdowns: Rc::new(Cell::new(0)),
        };
        let mut shell = ShellComposition::new(old, state(), FakeClipboard::default());
        let started = Instant::now();

        shell
            .replace_session_nonblocking(replacement, state())
            .unwrap();

        assert_eq!(shutdowns.get(), 1);
        assert!(started.elapsed() < Duration::from_millis(100));
    }
}

impl<S, T, C> ShellComposition<S, T, C>
where
    S: TerminalSession,
    T: TerminalState,
    C: ClipboardHost,
{
    pub fn new(session: S, terminal: T, clipboard: C) -> Self {
        Self {
            session,
            terminal,
            clipboard,
            pending_input: VecDeque::new(),
            pending_input_bytes: 0,
            pending_output: VecDeque::new(),
            status: None,
            title: None,
            bell_count: 0,
        }
    }

    pub fn queue_input(&mut self, input: &[u8]) -> bool {
        if input.len() > MAX_PENDING_INPUT_BYTES.saturating_sub(self.pending_input_bytes) {
            self.status = Some(format!(
                "Shell input was not queued: pending input reached the {}-byte limit; retry after the shell consumes input",
                MAX_PENDING_INPUT_BYTES
            ));
            return false;
        }
        for chunk in input.chunks(MAX_INPUT_CHUNK_BYTES) {
            self.pending_input.push_back(chunk.to_vec());
            self.pending_input_bytes += chunk.len();
        }
        true
    }

    pub fn tick(&mut self) -> Result<(), S::Error> {
        self.flush_input();
        let mut remaining = OUTPUT_BYTES_PER_TICK;
        while remaining > 0 {
            if self.pending_output.is_empty() {
                match self.session.poll_event()? {
                    Some(SessionEvent::Output(bytes)) => self.pending_output.extend(bytes),
                    Some(SessionEvent::Exited(status)) => {
                        self.status = Some(format!(
                            "Shell session exited with status {}",
                            status.exit_code()
                        ));
                        break;
                    }
                    None => break,
                }
            }
            let take = remaining.min(self.pending_output.len());
            let bytes: Vec<_> = self.pending_output.drain(..take).collect();
            self.terminal.feed(&bytes);
            remaining -= take;
        }
        for event in self.terminal.drain_events(EMULATOR_EVENTS_PER_TICK) {
            self.handle_state_event(event);
        }
        self.flush_input();
        Ok(())
    }

    fn flush_input(&mut self) {
        while let Some(chunk) = self.pending_input.front() {
            match self.session.try_send_input(chunk) {
                Ok(()) => {
                    let chunk = self
                        .pending_input
                        .pop_front()
                        .expect("front input chunk exists");
                    self.pending_input_bytes -= chunk.len();
                }
                Err(InputError::ByteQueueFull { .. } | InputError::ChunkQueueFull { .. }) => {
                    self.status = Some(
                        "Shell input is waiting for the child process to consume pending data"
                            .to_owned(),
                    );
                    break;
                }
                Err(InputError::Closed) => {
                    self.status =
                        Some("Shell input is closed; restart the shell session".to_owned());
                    break;
                }
                Err(InputError::ChunkTooLarge { .. }) => {
                    self.status = Some(
                        "Internal shell input chunk exceeded the terminal session limit".to_owned(),
                    );
                    break;
                }
            }
        }
    }

    fn handle_state_event(&mut self, event: StateEvent) {
        match event {
            StateEvent::WriteToPty(bytes) => {
                self.queue_input(&bytes);
            }
            StateEvent::Title(title) => self.title = Some(title),
            StateEvent::ResetTitle => self.title = None,
            StateEvent::ClipboardStore(kind, text) => {
                if let Err(error) = self.clipboard.store(kind, &text) {
                    self.status = Some(format!("Shell clipboard store was denied: {error}"));
                }
            }
            StateEvent::ClipboardLoad(kind, formatter) => match self.clipboard.load(kind) {
                Ok(text) => {
                    self.queue_input(formatter(&text).as_bytes());
                }
                Err(error) => {
                    self.status = Some(format!("Shell clipboard load was denied: {error}"));
                }
            },
            StateEvent::Bell => self.bell_count = self.bell_count.saturating_add(1),
            StateEvent::Overflow { dropped } => {
                self.status = Some(format!(
                    "Terminal event limit reached; {dropped} child requests were dropped"
                ));
            }
        }
    }

    pub fn snapshot(&self) -> GridSnapshot {
        self.terminal.snapshot()
    }

    pub fn session(&self) -> &S {
        &self.session
    }

    pub fn session_mut(&mut self) -> &mut S {
        &mut self.session
    }

    pub fn replace_session(&mut self, session: S, terminal: T) {
        self.session = session;
        self.terminal = terminal;
        self.pending_input.clear();
        self.pending_input_bytes = 0;
        self.pending_output.clear();
        self.title = None;
    }

    pub fn replace_session_nonblocking(&mut self, session: S, terminal: T) -> Result<(), S::Error> {
        self.session.shutdown()?;
        self.replace_session(session, terminal);
        Ok(())
    }

    pub fn terminal_mut(&mut self) -> &mut T {
        &mut self.terminal
    }

    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = Some(status.into());
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub const fn bell_count(&self) -> u64 {
        self.bell_count
    }

    pub const fn pending_input_bytes(&self) -> usize {
        self.pending_input_bytes
    }
}
