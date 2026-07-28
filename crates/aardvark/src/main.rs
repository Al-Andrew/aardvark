use std::io::{self, Write};

use aardvark_core::{Application, Location, StartupOutput, TerminalSession};

struct LocalLocation;

impl Location for LocalLocation {
    fn display_name(&self) -> &str {
        "Local"
    }
}

struct NoopTerminalSession;

impl TerminalSession for NoopTerminalSession {
    type Error = io::Error;

    fn start(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

struct StdoutStartupOutput;

impl StartupOutput for StdoutStartupOutput {
    type Error = io::Error;

    fn show_startup(&mut self, location_name: &str) -> Result<(), Self::Error> {
        let mut output = io::stdout().lock();
        writeln!(output, "Aardvark")?;
        writeln!(output, "Location: {location_name}")
    }
}

fn main() -> io::Result<()> {
    let mut application = Application::new(LocalLocation, NoopTerminalSession, StdoutStartupOutput);
    application.run()
}
