//! Stopping between two steps instead of in the middle of one.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

#[derive(Debug, Clone, Default)]
pub(crate) struct Signal(Arc<AtomicUsize>);

impl Signal {
    /// Takes note of the signals that ask a program to end.
    pub(crate) fn listen() -> std::io::Result<Self> {
        let signal = Self::default();
        for number in [SIGINT, SIGTERM, SIGHUP] {
            let value = usize::try_from(number).unwrap_or_default();
            signal_hook::flag::register_usize(number, Arc::clone(&signal.0), value)?;
        }
        Ok(signal)
    }

    /// The exit code that belongs to the signal that came in.
    pub(crate) fn exit_code(&self) -> Option<u8> {
        const KILLED_BY_SIGNAL: u8 = 128;
        match self.0.load(Ordering::SeqCst) {
            0 => None,
            number => Some(KILLED_BY_SIGNAL + u8::try_from(number).unwrap_or_default()),
        }
    }

    pub(crate) fn check(&self) -> crate::error::Result<()> {
        match self.exit_code() {
            Some(_) => Err(crate::error::Error::Stopped),
            None => Ok(()),
        }
    }
}
