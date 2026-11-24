//! A machine with CAN interfaces that exist only in a test: they can be
//! looked at, set up (through a `sudo` that is made up as well, and asks
//! what a real one asks) and read, without an adapter and without root.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use cantilever_core::capture::FrameBatch;
use cantilever_core::frame::{FrameKind, MessageKey};
use cantilever_socketcan::{ApplyError, Asker, CanHost, CanInterface, LiveEvent, LiveFeed, Step};

/// When the made-up bus begins: frames are timed in microseconds from here.
pub const T0: u64 = 1_700_000_000_000_000;

/// What `ip -details -json link show` prints on a machine with several
/// adapters: `can0` (down, 250 kbit/s, listen-only), `can1` (CAN FD, up),
/// `can2` (never set up), `can3` (fixed bitrates, bus-off), `vcan0` (up),
/// `vxcan1` (down) and `slcan0`.
pub const LINKS: &str = include_str!("../../../cantilever-socketcan/tests/data/links.json");

#[derive(Default)]
pub struct State {
    pub interfaces: Vec<CanInterface>,
    /// What looking for interfaces fails with, when it is to fail.
    pub broken: Option<String>,
    /// Setting an interface up takes this password; none when it takes none (as for root).
    pub password: Option<String>,
    /// `sudo` remembers who we are: it asks nothing.
    pub remembered: bool,
    /// Before it asks for the password, `sudo` waits for a finger on a reader.
    pub finger: bool,
    /// What became of that: a finger was put on the reader, or the reader gave up.
    touched: Option<bool>,
    /// There is no `sudo` to ask.
    pub no_sudo: bool,
    /// A word that makes the command it occurs in fail, and what the command then says.
    pub fail: Option<(String, String)>,
    /// The commands that were run, in order.
    pub ran: Vec<String>,
    /// How often a password was given.
    pub passwords_given: usize,
    /// The interfaces being read: name, recording, and the way to say what they hear.
    feeds: Vec<(String, PathBuf, Sender<LiveEvent>)>,
}

#[derive(Default)]
pub struct Bench {
    state: Mutex<State>,
}

impl Bench {
    /// The interfaces of [`LINKS`] named in `names`, in that order; setting them up takes no password.
    pub fn with(names: &[&str]) -> Bench {
        let all = cantilever_socketcan::iface::parse(LINKS).unwrap();
        let interfaces = names
            .iter()
            .map(|name| all.iter().find(|i| i.name == *name).unwrap_or_else(|| panic!("no {name}")).clone())
            .collect();
        Bench { state: Mutex::new(State { interfaces, ..Default::default() }) }
    }

    /// The same, where setting an interface up takes root, which `sudo` gives for this password.
    pub fn locked(names: &[&str], password: &str) -> Bench {
        let bench = Bench::with(names);
        bench.state().password = Some(password.to_string());
        bench
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The commands that were run.
    pub fn ran(&self) -> Vec<String> {
        self.state().ran.clone()
    }

    pub fn interface(&self, name: &str) -> CanInterface {
        self.state().interfaces.iter().find(|i| i.name == name).unwrap_or_else(|| panic!("no {name}")).clone()
    }

    /// Whether `name` is being read.
    pub fn is_read(&self, name: &str) -> bool {
        self.state().feeds.iter().any(|f| f.0 == name)
    }

    /// Say what the reader of `name` reports.
    pub fn say(&self, name: &str, event: LiveEvent) {
        let state = self.state();
        let feed = state.feeds.iter().rev().find(|f| f.0 == name).unwrap_or_else(|| panic!("{name} is not being read"));
        // The capture may have been stopped: then nobody listens, as on a real machine.
        let _ = feed.2.send(event);
    }

    /// Frames arrive on `name`: `(microseconds after T0, identifier, payload)`.
    /// Identifiers above 0x7FF are extended ones. They are written to the
    /// recording as a reader would write them.
    pub fn hear(&self, name: &str, frames: &[(u64, u32, &[u8])]) {
        let mut batch = FrameBatch::new();
        for &(at, id, data) in frames {
            let key = if id > 0x7FF { MessageKey::extended(id) } else { MessageKey::standard(id) };
            batch.push(T0 + at, key, FrameKind::Data, 0, data.len() as u8, data);
        }
        self.hear_batch(name, batch);
    }

    /// Frames arrive on `name`, as they are in `batch`.
    pub fn hear_batch(&self, name: &str, batch: FrameBatch) {
        let until_us = batch.iter().map(|f| f.abs_us).max().unwrap_or(0);
        {
            let state = self.state();
            let feed =
                state.feeds.iter().rev().find(|f| f.0 == name).unwrap_or_else(|| panic!("{name} is not being read"));
            let mut text = String::new();
            for frame in batch.iter() {
                frame.write_log_line(name, &mut text);
            }
            let mut file = std::fs::File::options().append(true).open(&feed.1).unwrap();
            file.write_all(text.as_bytes()).unwrap();
        }
        self.say(name, LiveEvent::Heard { frames: batch, until_us });
    }

    /// A finger is put on the reader `sudo` waits for.
    pub fn touch(&self) {
        self.state().touched = Some(true);
    }

    /// The reader `sudo` waits for gives up waiting.
    pub fn reader_gives_up(&self) {
        self.state().touched = Some(false);
    }

    /// What the made-up `sudo` asks for a password with.
    pub const QUESTION: &str = "[sudo] password for whoever runs the tests:";

    /// Be `sudo` making sure who is asking, before it runs `step`: wait for
    /// a finger where there is a reader, then ask for the password, three
    /// times at most.
    fn authenticate(&self, step: &Step, asker: &mut dyn Asker, cancel: &AtomicBool) -> Result<(), ApplyError> {
        let pause = || {
            std::thread::sleep(Duration::from_millis(1));
            if cancel.load(Ordering::Relaxed) { Err(ApplyError::Cancelled) } else { Ok(()) }
        };
        if self.state().finger {
            asker.said("[sudo] Place your finger on the fingerprint reader");
            let touched = loop {
                if let Some(touched) = self.state().touched.take() {
                    break touched;
                }
                pause()?;
            };
            if touched {
                self.state().remembered = true;
                return Ok(());
            }
            asker.said("[sudo] Verification timed out");
        }
        let expected = self.state().password.clone().unwrap_or_default();
        for attempt in 0..3 {
            asker.asked(Self::QUESTION, attempt > 0);
            let given = loop {
                if let Some(given) = asker.answer() {
                    break given;
                }
                pause()?;
            };
            self.state().passwords_given += 1;
            if given.is(&expected) {
                self.state().remembered = true;
                return Ok(());
            }
            if attempt < 2 {
                asker.said("Sorry, try again.");
            }
        }
        Err(ApplyError::Failed { step: step.to_string(), message: "sudo: 3 incorrect password attempts".into() })
    }

    /// Nothing arrives on `name` until `at` microseconds after T0.
    pub fn quiet(&self, name: &str, at: u64) {
        self.say(name, LiveEvent::Heard { frames: FrameBatch::new(), until_us: T0 + at });
    }
}

/// Do to an interface what `ip link set` would.
fn carry_out(interfaces: &mut [CanInterface], step: &Step) -> Result<(), String> {
    let args: Vec<&str> = step.0.iter().map(String::as_str).collect();
    let ["link", "set", name, rest @ ..] = args.as_slice() else { return Err(format!("not understood: {step}")) };
    let iface = interfaces.iter_mut().find(|i| i.name == *name).ok_or(format!("Cannot find device \"{name}\""))?;
    match rest {
        ["up"] => {
            iface.up = true;
            if iface.configurable {
                iface.state = Some("ERROR-ACTIVE".into());
            }
        }
        ["down"] => {
            iface.up = false;
            if iface.configurable {
                iface.state = Some("STOPPED".into());
            }
        }
        ["type", "can", settings @ ..] => {
            if iface.up {
                return Err("RTNETLINK answers: Device or resource busy".into());
            }
            for pair in settings.chunks(2) {
                let [what, value] = pair else { return Err(format!("not understood: {step}")) };
                match *what {
                    "bitrate" => iface.bitrate = value.parse().ok(),
                    "sample-point" => {
                        iface.sample_point = value.parse::<f64>().ok().map(|p| (p * 1000.0).round() as u16)
                    }
                    "dbitrate" => iface.data_bitrate = value.parse().ok(),
                    "fd" => iface.fd = *value == "on",
                    "listen-only" => iface.listen_only = *value == "on",
                    _ => return Err(format!("not understood: {step}")),
                }
            }
        }
        _ => return Err(format!("not understood: {step}")),
    }
    Ok(())
}

impl CanHost for Bench {
    fn interfaces(&self) -> Result<Vec<CanInterface>, String> {
        let state = self.state();
        match &state.broken {
            Some(why) => Err(why.clone()),
            None => Ok(state.interfaces.clone()),
        }
    }

    fn apply(&self, steps: &[Step], asker: &mut dyn Asker, cancel: &AtomicBool) -> Result<(), ApplyError> {
        let Some(first) = steps.first() else { return Ok(()) };
        let (locked, no_sudo) = {
            let state = self.state();
            (state.password.is_some() && !state.remembered, state.no_sudo)
        };
        if locked {
            if no_sudo {
                return Err(ApplyError::NoSudo);
            }
            // The state is not held on to while somebody thinks about an answer.
            self.authenticate(first, asker, cancel)?;
        }
        let mut state = self.state();
        for step in steps {
            let failed = |message: String| ApplyError::Failed { step: step.to_string(), message };
            if let Some((word, said)) = &state.fail
                && step.0.iter().any(|arg| arg == word)
            {
                return Err(failed(said.clone()));
            }
            carry_out(&mut state.interfaces, step).map_err(failed)?;
            state.ran.push(step.to_string());
        }
        Ok(())
    }

    fn open(&self, iface: &str, record: &Path) -> Result<LiveFeed, String> {
        let mut state = self.state();
        if !state.interfaces.iter().any(|i| i.name == iface) {
            return Err(format!("cannot read {iface}: No such device (os error 19)"));
        }
        std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(record)
            .map_err(|e| format!("cannot record to {}: {e}", record.display()))?;
        let (feed, tell) = LiveFeed::manual();
        state.feeds.push((iface.to_string(), record.to_path_buf(), tell));
        Ok(feed)
    }
}
