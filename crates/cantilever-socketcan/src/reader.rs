//! Reading an interface in the background: a thread that takes frames off
//! the socket, writes them to the recording and hands them on.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cantilever_core::capture::FrameBatch;

/// News from an interface that is being read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveEvent {
    /// The bus was listened to until `until_us` (microseconds since the
    /// epoch), and these frames were heard: none, on a quiet bus.
    Heard { frames: FrameBatch, until_us: u64 },
    /// How many frames were lost so far because they arrived faster than
    /// they were read.
    Dropped(u64),
    /// The interface was taken down. Reading goes on: it may come back.
    Down,
    /// The interface is up again.
    Up,
    /// The recording could not be written any further; why. Reading goes on.
    RecordFailed(String),
    /// Reading has stopped for a reason of its own, which is given. Nothing
    /// follows.
    Ended(String),
}

/// Why nothing could be read from an interface.
pub(crate) enum RxError {
    /// It is down; it may come back.
    Down,
    /// It will not come back; why.
    Gone(String),
}

/// Where frames come from.
pub(crate) trait FrameRx {
    /// Wait up to `wait` for frames and add those that arrived to `batch`.
    /// Frames added before an error still count.
    fn receive(&mut self, wait: Duration, batch: &mut FrameBatch) -> Result<(), RxError>;

    /// Frames lost so far because they were not read in time.
    fn dropped(&self) -> u64 {
        0
    }

    /// Whether the interface is up, for telling when one that was down is back.
    fn is_up(&self) -> bool {
        false
    }
}

/// How long the reader waits for frames before it reports a quiet bus (and
/// notices that it was asked to stop).
const WAIT: Duration = Duration::from_millis(50);
/// The recording on disk is never further behind than this.
const FLUSH_EVERY: Duration = Duration::from_millis(250);

/// A candump log being written as frames arrive.
pub(crate) struct Recorder {
    out: BufWriter<File>,
    iface: String,
    line: String,
    flushed: Instant,
}

impl Recorder {
    /// Start a recording at `path`, which must not exist yet: a recording
    /// never replaces a file.
    pub(crate) fn create(path: &Path, iface: &str) -> io::Result<Recorder> {
        let file = File::options().write(true).create_new(true).open(path)?;
        Ok(Recorder {
            out: BufWriter::with_capacity(1 << 16, file),
            iface: iface.to_string(),
            line: String::new(),
            flushed: Instant::now(),
        })
    }

    /// Write `batch`, and see to it that what is written reaches the file soon.
    fn write(&mut self, batch: &FrameBatch) -> io::Result<()> {
        for frame in batch.iter() {
            self.line.clear();
            frame.write_log_line(&self.iface, &mut self.line);
            self.out.write_all(self.line.as_bytes())?;
        }
        if self.flushed.elapsed() >= FLUSH_EVERY {
            self.out.flush()?;
            self.flushed = Instant::now();
        }
        Ok(())
    }

    /// Everything is in the file, and the file is on the disk.
    fn finish(mut self) -> io::Result<()> {
        self.out.flush()?;
        self.out.get_ref().sync_all()
    }
}

/// Read `rx` until told to stop or until it is gone, recording and
/// reporting what is heard. `now` is the clock (microseconds since the epoch).
pub(crate) fn pump(
    mut rx: impl FrameRx,
    events: &Sender<LiveEvent>,
    stop: &AtomicBool,
    mut record: Option<Recorder>,
    now: impl Fn() -> u64,
) {
    let mut dropped = 0;
    let mut down = false;
    let mut batch = FrameBatch::new();
    let said = |event: LiveEvent| events.send(event).is_ok();
    while !stop.load(Ordering::Relaxed) {
        let result = rx.receive(WAIT, &mut batch);
        let until_us = now();
        // Whatever arrived is recorded first: the file is what survives a crash.
        if let Some(recorder) = &mut record
            && let Err(e) = recorder.write(&batch)
        {
            record = None;
            said(LiveEvent::RecordFailed(e.to_string()));
        }
        let ended = match result {
            Ok(()) => {
                if down && (!batch.is_empty() || rx.is_up()) {
                    down = false;
                    said(LiveEvent::Up);
                }
                None
            }
            Err(RxError::Down) => {
                if !down {
                    down = true;
                    said(LiveEvent::Down);
                }
                // Not a tight loop while it stays down.
                std::thread::sleep(WAIT.min(Duration::from_millis(20)));
                None
            }
            Err(RxError::Gone(why)) => Some(why),
        };
        if rx.dropped() > dropped {
            dropped = rx.dropped();
            said(LiveEvent::Dropped(dropped));
        }
        // Nobody is listening any more: stop as if told to.
        if !said(LiveEvent::Heard { frames: std::mem::take(&mut batch), until_us }) {
            break;
        }
        if let Some(why) = ended {
            said(LiveEvent::Ended(why));
            break;
        }
    }
    if let Some(recorder) = record
        && let Err(e) = recorder.finish()
    {
        said(LiveEvent::RecordFailed(e.to_string()));
    }
}

/// An interface that is being read: news from it arrives here until it is
/// [stopped](Self::stop) or dropped.
pub struct LiveFeed {
    events: Receiver<LiveEvent>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl LiveFeed {
    /// Read `rx` on a thread of its own.
    pub(crate) fn spawn(rx: impl FrameRx + Send + 'static, record: Option<Recorder>) -> io::Result<LiveFeed> {
        let (tx, events) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let reader = std::thread::Builder::new().name("cantilever-can".into()).spawn(move || {
            let now = || {
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
            };
            pump(rx, &tx, &flag, record, now);
        })?;
        Ok(LiveFeed { events, stop, reader: Some(reader) })
    }

    /// A feed whose news is made up by whoever holds the sender: for tests
    /// and demonstrations, where there is no bus.
    pub fn manual() -> (LiveFeed, Sender<LiveEvent>) {
        let (tx, events) = channel();
        (LiveFeed { events, stop: Arc::new(AtomicBool::new(false)), reader: None }, tx)
    }

    /// The next piece of news, if there is any yet.
    pub fn next(&self) -> Option<LiveEvent> {
        self.events.try_recv().ok()
    }

    /// Stop reading, and wait until the reader has: the recording is
    /// complete then. News that arrived before can still be read.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl Drop for LiveFeed {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cantilever_core::frame::{FrameKind, MessageKey};
    use std::cell::Cell;
    use std::collections::VecDeque;

    /// What a made-up interface does at each read.
    enum Does {
        Hears(Vec<(u64, u32, Vec<u8>)>),
        Quiet,
        GoesDown,
        /// Hears a frame and then fails for good.
        Dies(&'static str),
        Drops(u64),
    }

    struct Script {
        acts: VecDeque<Does>,
        dropped: u64,
        up: bool,
        /// Set when the script has run out, so that the test can stop the pump.
        done: Arc<AtomicBool>,
    }

    impl FrameRx for Script {
        fn receive(&mut self, _wait: Duration, batch: &mut FrameBatch) -> Result<(), RxError> {
            match self.acts.pop_front() {
                Some(Does::Hears(frames)) => {
                    for (at, id, data) in frames {
                        batch.push(at, MessageKey::standard(id), FrameKind::Data, 0, data.len() as u8, &data);
                    }
                }
                Some(Does::Quiet) => self.up = true,
                Some(Does::GoesDown) => {
                    self.up = false;
                    return Err(RxError::Down);
                }
                Some(Does::Dies(why)) => {
                    batch.push(9_000, MessageKey::standard(0x7FF), FrameKind::Data, 0, 1, &[0xFF]);
                    return Err(RxError::Gone(why.to_string()));
                }
                Some(Does::Drops(n)) => self.dropped += n,
                None => self.done.store(true, Ordering::Relaxed),
            }
            Ok(())
        }

        fn dropped(&self) -> u64 {
            self.dropped
        }

        fn is_up(&self) -> bool {
            self.up
        }
    }

    /// Run a script to its end and return the news it made.
    fn run(acts: Vec<Does>, record: Option<Recorder>) -> Vec<LiveEvent> {
        let (tx, rx) = channel();
        let done = Arc::new(AtomicBool::new(false));
        let script = Script { acts: acts.into(), dropped: 0, up: true, done: done.clone() };
        let clock = Cell::new(1_000_000u64);
        pump(script, &tx, &done, record, || {
            clock.set(clock.get() + 1_000);
            clock.get()
        });
        drop(tx);
        rx.iter().collect()
    }

    fn heard(event: &LiveEvent) -> Option<(usize, u64)> {
        match event {
            LiveEvent::Heard { frames, until_us } => Some((frames.len(), *until_us)),
            _ => None,
        }
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("cantilever-reader-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn what_is_heard_is_recorded_and_reported() {
        let dir = temp("record");
        let path = dir.join("can0.log");
        let acts = vec![
            Does::Hears(vec![(1_700_000_000_000_100, 0x100, vec![1, 2]), (1_700_000_000_000_200, 0x200, vec![])]),
            Does::Quiet,
            Does::Drops(3),
            Does::Hears(vec![(1_700_000_000_500_000, 0x100, vec![3, 4])]),
        ];
        let events = run(acts, Some(Recorder::create(&path, "can0").unwrap()));
        // Every read is reported with the time, frames or none; the last one found the script at its end.
        let reads: Vec<(usize, u64)> = events.iter().filter_map(heard).collect();
        assert_eq!(reads, vec![(2, 1_001_000), (0, 1_002_000), (0, 1_003_000), (1, 1_004_000), (0, 1_005_000)]);
        assert_eq!(events.iter().filter(|e| **e == LiveEvent::Dropped(3)).count(), 1);
        assert!(!events.iter().any(|e| matches!(e, LiveEvent::Ended(_) | LiveEvent::RecordFailed(_))), "{events:?}");
        // The recording is complete once the reader has stopped, and is a log like any other.
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "(1700000000.000100) can0 100#0102\n(1700000000.000200) can0 200#\n(1700000000.500000) can0 100#0304\n"
        );
        let read_back = cantilever_core::Capture::from_text(cantilever_core::CaptureId(1), "can0", &text);
        assert_eq!((read_back.frames.len(), read_back.duration_us), (3, 499_900));
        // A recording never replaces a file.
        assert_eq!(Recorder::create(&path, "can0").err().map(|e| e.kind()), Some(io::ErrorKind::AlreadyExists));
        assert!(Recorder::create(&dir.join("no/such/dir/x.log"), "can0").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_interface_that_goes_down_is_waited_for_and_one_that_is_gone_is_not() {
        // Down and up again while the bus is quiet, then down and back with a frame.
        let acts = vec![
            Does::Hears(vec![(1_000, 0x100, vec![1])]),
            Does::GoesDown,
            Does::GoesDown,
            Does::Quiet,
            Does::GoesDown,
            Does::Hears(vec![(2_000, 0x100, vec![2])]),
        ];
        let events = run(acts, None);
        let states: Vec<&LiveEvent> = events.iter().filter(|e| matches!(e, LiveEvent::Down | LiveEvent::Up)).collect();
        assert_eq!(states, vec![&LiveEvent::Down, &LiveEvent::Up, &LiveEvent::Down, &LiveEvent::Up]);
        assert_eq!(events.iter().filter_map(heard).map(|h| h.0).sum::<usize>(), 2);
        assert!(!events.iter().any(|e| matches!(e, LiveEvent::Ended(_))));

        // Unplugged: what was heard up to then is still handed over, then it is over.
        let events = run(vec![Does::Hears(vec![(1_000, 0x100, vec![1])]), Does::Dies("unplugged"), Does::Quiet], None);
        assert_eq!(events.last(), Some(&LiveEvent::Ended("unplugged".into())));
        let reads: Vec<usize> = events.iter().filter_map(heard).map(|h| h.0).collect();
        assert_eq!(reads, vec![1, 1], "nothing is read after the end");
    }

    #[test]
    fn a_feed_ends_when_stopped_or_dropped() {
        // A reader that hears a frame at every read, until it is stopped.
        struct Chatty(u64);
        impl FrameRx for Chatty {
            fn receive(&mut self, _wait: Duration, batch: &mut FrameBatch) -> Result<(), RxError> {
                self.0 += 1;
                batch.push(self.0, MessageKey::standard(0x123), FrameKind::Data, 0, 1, &[self.0 as u8]);
                std::thread::sleep(Duration::from_millis(1));
                Ok(())
            }
        }
        let dir = temp("feed");
        let path = dir.join("chatty.log");
        let mut feed = LiveFeed::spawn(Chatty(0), Some(Recorder::create(&path, "vcan0").unwrap())).unwrap();
        let mut frames = 0;
        let started = Instant::now();
        while frames < 20 && started.elapsed() < Duration::from_secs(10) {
            match feed.next() {
                Some(LiveEvent::Heard { frames: batch, .. }) => frames += batch.len(),
                Some(other) => panic!("{other:?}"),
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        assert!(frames >= 20);
        feed.stop();
        // What arrived before the stop is still there to be read, and all of it is in the file.
        while let Some(event) = feed.next() {
            if let LiveEvent::Heard { frames: batch, .. } = event {
                frames += batch.len();
            }
        }
        let lines = std::fs::read_to_string(&path).unwrap().lines().count();
        assert_eq!(lines, frames);
        feed.stop();
        // Dropping a feed stops its reader too: the thread ends, the file is closed.
        let other = dir.join("dropped.log");
        drop(LiveFeed::spawn(Chatty(0), Some(Recorder::create(&other, "vcan0").unwrap())).unwrap());
        let written = std::fs::read_to_string(&other).unwrap();
        assert!(written.is_empty() || written.ends_with('\n'));
        // A feed made by hand says what it is told.
        let (manual, tell) = LiveFeed::manual();
        assert_eq!(manual.next(), None);
        tell.send(LiveEvent::Down).unwrap();
        assert_eq!(manual.next(), Some(LiveEvent::Down));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
