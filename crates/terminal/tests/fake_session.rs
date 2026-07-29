use std::convert::Infallible;

use aardvark_terminal::{InputError, SessionEvent, TerminalSession, TerminalSize};

#[derive(Default)]
struct FakeTerminalSession {
    output: Option<Vec<u8>>,
    shutdown: bool,
}

impl TerminalSession for FakeTerminalSession {
    type Error = Infallible;

    fn try_send_input(&self, _input: &[u8]) -> Result<(), InputError> {
        Ok(())
    }

    fn poll_event(&mut self) -> Result<Option<SessionEvent>, Self::Error> {
        Ok(self.output.take().map(SessionEvent::Output))
    }

    fn resize(&self, _size: TerminalSize) -> Result<(), Self::Error> {
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), Self::Error> {
        self.shutdown = true;
        Ok(())
    }
}

fn drive_session<T: TerminalSession>(session: &mut T) -> Result<(), T::Error> {
    session
        .try_send_input(b"input")
        .expect("fake accepts bounded input");
    session.resize(TerminalSize::new(100, 40))?;
    let _ = session.poll_event()?;
    session.shutdown()
}

#[test]
fn production_terminal_contract_accepts_a_deterministic_fake() {
    let mut session = FakeTerminalSession {
        output: Some(b"output".to_vec()),
        ..FakeTerminalSession::default()
    };

    drive_session(&mut session).unwrap();

    assert!(session.shutdown);
}
