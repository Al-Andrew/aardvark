pub mod application;
pub mod location;

pub trait Location {
    fn display_name(&self) -> &str;
}

pub trait TerminalSession {
    type Error;

    fn start(&mut self) -> Result<(), Self::Error>;
}

pub trait StartupOutput {
    type Error;

    fn show_startup(&mut self, location_name: &str) -> Result<(), Self::Error>;
}

pub struct Application<L, T, O> {
    location: L,
    terminal_session: T,
    startup_output: O,
}

impl<L, T, O> Application<L, T, O>
where
    L: Location,
    T: TerminalSession,
    O: StartupOutput,
{
    pub fn new(location: L, terminal_session: T, startup_output: O) -> Self {
        Self {
            location,
            terminal_session,
            startup_output,
        }
    }

    pub fn run<E>(&mut self) -> Result<(), E>
    where
        T: TerminalSession<Error = E>,
        O: StartupOutput<Error = E>,
    {
        self.terminal_session.start()?;
        self.startup_output
            .show_startup(self.location.display_name())
    }
}
