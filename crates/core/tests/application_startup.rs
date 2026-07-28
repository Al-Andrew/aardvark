use std::{cell::RefCell, convert::Infallible, rc::Rc};

use aardvark_core::{Application, Location, StartupOutput, TerminalSession};

struct FakeLocation;

impl Location for FakeLocation {
    fn display_name(&self) -> &str {
        "Test location"
    }
}

struct FakeTerminalSession {
    started: Rc<RefCell<bool>>,
}

impl TerminalSession for FakeTerminalSession {
    type Error = Infallible;

    fn start(&mut self) -> Result<(), Self::Error> {
        self.started.replace(true);
        Ok(())
    }
}

struct FakeStartupOutput {
    startup_location: Rc<RefCell<Option<String>>>,
}

impl StartupOutput for FakeStartupOutput {
    type Error = Infallible;

    fn show_startup(&mut self, location_name: &str) -> Result<(), Self::Error> {
        self.startup_location
            .replace(Some(location_name.to_owned()));
        Ok(())
    }
}

#[test]
fn application_starts_with_injected_location_and_terminal_session_adapters() {
    let session_started = Rc::new(RefCell::new(false));
    let startup_location = Rc::new(RefCell::new(None));
    let terminal_session = FakeTerminalSession {
        started: Rc::clone(&session_started),
    };
    let startup_output = FakeStartupOutput {
        startup_location: Rc::clone(&startup_location),
    };
    let mut application = Application::new(FakeLocation, terminal_session, startup_output);

    application.run().unwrap();

    assert!(*session_started.borrow());
    assert_eq!(startup_location.borrow().as_deref(), Some("Test location"));
}
