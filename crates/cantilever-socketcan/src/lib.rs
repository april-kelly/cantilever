//! SocketCAN for cantilever: which CAN interfaces this machine has and how
//! they are set ([`iface`]), the `ip` commands that set one up for a capture
//! ([`setup`]) and running them with the rights that takes ([`privilege`]),
//! and reading frames from an interface as they arrive ([`LiveFeed`]).
//!
//! Interfaces are looked at and changed with `ip`, the tool people use for
//! it by hand, so what happens here can be followed and repeated there.
//! Reading needs no rights; setting an interface up needs root, which is
//! asked of `sudo` only when it turns out to be needed. `sudo` then talks
//! to an [`Asker`] the way it would talk to a terminal.
//!
//! SocketCAN is part of Linux. Elsewhere this crate builds, and says that
//! there is nothing to capture from.

pub mod iface;
pub mod privilege;
mod reader;
pub mod setup;
#[cfg(target_os = "linux")]
mod socket;

use std::path::Path;
use std::sync::atomic::AtomicBool;

pub use iface::{CanInterface, fmt_bitrate, fmt_sample_point};
pub use privilege::{ApplyError, Asker, Runner, Secret};
pub use reader::{LiveEvent, LiveFeed};
pub use setup::{Setting, Settings, Step};

/// The CAN side of a machine, as far as capturing needs it. The real one is
/// [`System`]; anything else can stand in for it where there is no bus.
pub trait CanHost: Send + Sync {
    /// The CAN interfaces there are, with their settings as they are now.
    fn interfaces(&self) -> Result<Vec<CanInterface>, String>;

    /// Carry out `steps` (see [`setup::plan`]) in order. Where that takes
    /// root, `sudo` is asked for it, and `asker` is who it talks to: it
    /// hears what `sudo` says and answers what it asks. `cancel` stops the
    /// attempt, also while an answer is waited for.
    fn apply(&self, steps: &[Step], asker: &mut dyn Asker, cancel: &AtomicBool) -> Result<(), ApplyError>;

    /// Start reading `iface`, writing what is heard to a new candump log at
    /// `record`. The error is for people.
    fn open(&self, iface: &str, record: &Path) -> Result<LiveFeed, String>;
}

/// This machine.
#[derive(Clone, Copy, Debug, Default)]
pub struct System;

impl CanHost for System {
    fn interfaces(&self) -> Result<Vec<CanInterface>, String> {
        if !cfg!(target_os = "linux") {
            return Err("live capture reads SocketCAN interfaces, which only Linux has".into());
        }
        iface::parse(&Runner::locate()?.query()?)
    }

    fn apply(&self, steps: &[Step], asker: &mut dyn Asker, cancel: &AtomicBool) -> Result<(), ApplyError> {
        let runner = Runner::locate().map_err(|message| ApplyError::Failed { step: "ip".into(), message })?;
        runner.apply(steps, asker, cancel)
    }

    #[cfg(target_os = "linux")]
    fn open(&self, iface: &str, record: &Path) -> Result<LiveFeed, String> {
        // The socket first: a recording is only begun for an interface that can be read.
        let socket = socket::CanSocket::open(iface).map_err(|e| format!("cannot read {iface}: {e}"))?;
        let recorder = reader::Recorder::create(record, iface).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => {
                format!("{} already exists: a recording never replaces a file", record.display())
            }
            _ => format!("cannot record to {}: {e}", record.display()),
        })?;
        LiveFeed::spawn(socket, Some(recorder)).map_err(|e| format!("cannot start reading {iface}: {e}"))
    }

    #[cfg(not(target_os = "linux"))]
    fn open(&self, iface: &str, _record: &Path) -> Result<LiveFeed, String> {
        Err(format!("cannot read {iface}: live capture reads SocketCAN interfaces, which only Linux has"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nobody: there is nothing to hear and nothing to answer.
    struct Nobody;

    impl Asker for Nobody {
        fn said(&mut self, _line: &str) {}
        fn asked(&mut self, _question: &str, _again: bool) {}
        fn answer(&mut self) -> Option<Secret> {
            None
        }
    }

    #[test]
    fn this_machine_answers() {
        // Whatever is plugged in: the list is read without rights and without failing.
        if cfg!(target_os = "linux") && Runner::locate().is_ok() {
            let listed = System.interfaces();
            assert!(listed.is_ok(), "{listed:?}");
        }
        // Nothing to do is done, whoever asks.
        assert_eq!(System.apply(&[], &mut Nobody, &AtomicBool::new(false)).ok(), Runner::locate().ok().map(|_| ()));
        // An interface that does not exist cannot be read, and leaves no file behind.
        let record = std::env::temp_dir().join(format!("cantilever-socketcan-none-{}.log", std::process::id()));
        let error = System.open("no-such-can9", &record).err().expect("there is no such interface");
        assert!(error.starts_with("cannot read no-such-can9: "), "{error}");
        assert!(!record.exists());
    }
}
