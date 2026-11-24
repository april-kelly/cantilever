//! Running `ip`, with the rights it takes to change an interface: as
//! ourselves when that is enough, through `sudo` when it is not.
//!
//! `sudo` decides who may be root and how they prove who they are: with a
//! password, a finger on a reader, a code from a phone, or nothing at all
//! when it was told not to ask or still remembers. So it is not second
//! guessed here. It is run as it would be in a terminal, except that what
//! it says goes to an [`Asker`] and what it asks is answered by one. Nothing
//! reads what it says to decide what happened: its wording differs between
//! implementations, set-ups and languages, and its exit status does not.

use std::collections::VecDeque;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use zeroize::{Zeroize, Zeroizing};

use crate::setup::Step;

/// A password on its way to `sudo`. It is wiped from memory when dropped,
/// stays where it is while it is typed, and is never printed.
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// As long a password as is taken; PAM stops at this too.
    pub const MAX_BYTES: usize = 512;

    pub fn new() -> Secret {
        // Room for all of it from the start: growing would leave copies behind.
        Secret(Zeroizing::new(String::with_capacity(Self::MAX_BYTES + 4)))
    }

    /// Add a character; false when the password is as long as it can be.
    pub fn push(&mut self, c: char) -> bool {
        if self.0.len() + c.len_utf8() > Self::MAX_BYTES {
            return false;
        }
        self.0.push(c);
        true
    }

    pub fn pop(&mut self) {
        self.0.pop();
    }

    /// Forget what was typed.
    pub fn clear(&mut self) {
        self.0.zeroize();
    }

    /// Number of characters.
    pub fn chars(&self) -> usize {
        self.0.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether this is `text`. For whoever stands in for `sudo` where there
    /// is none to ask: a test has to be able to tell a right password from a
    /// wrong one.
    pub fn is(&self, text: &str) -> bool {
        self.0.as_str() == text
    }

    fn bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl Default for Secret {
    fn default() -> Self {
        Self::new()
    }
}

impl From<&str> for Secret {
    fn from(text: &str) -> Secret {
        let mut secret = Secret::new();
        for c in text.chars() {
            secret.push(c);
        }
        secret
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// Stands in for the terminal `sudo` would talk to. What it says while it
/// makes sure who is asking is passed on, and what it asks is answered, by
/// whoever implements this: nothing here knows what a fingerprint reader, a
/// password or a one-time code is.
pub trait Asker {
    /// `sudo` said this, a line of it.
    fn said(&mut self, line: &str);

    /// `sudo` waits for an answer to `question`, which is in its own words.
    /// `again` when it asks the same once more, not having taken the answer
    /// it got.
    fn asked(&mut self, question: &str, again: bool);

    /// The answer, once there is one: this is asked again and again while
    /// `sudo` waits.
    fn answer(&mut self) -> Option<Secret>;
}

/// Why an interface could not be set up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyError {
    /// It takes root, and there is no `sudo` to ask.
    NoSudo,
    /// A command was run and failed: which one, and what was said last. That
    /// is `sudo` speaking when it did not let the command run.
    Failed { step: String, message: String },
    /// Stopped on request.
    Cancelled,
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApplyError::NoSudo => f.write_str("this needs root, and there is no sudo here to ask for it"),
            ApplyError::Failed { step, message } if message.is_empty() => write!(f, "`{step}` failed"),
            ApplyError::Failed { step, message } => write!(f, "`{step}` failed: {message}"),
            ApplyError::Cancelled => f.write_str("cancelled"),
        }
    }
}

/// Text as it can be shown: on one line, without anything a terminal would
/// act on.
fn tidy(bytes: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(bytes).chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What a command did.
struct Ran {
    ok: bool,
    stderr: Vec<u8>,
}

impl Ran {
    /// The last thing the command said, on one line.
    fn message(&self) -> String {
        self.stderr.split(|b| *b == b'\n').rev().map(tidy).find(|l| !l.is_empty()).unwrap_or_default()
    }

    /// Whether `ip` was refused for want of rights. It is run with
    /// `LC_ALL=C` when this is asked, so the system's own words for that are
    /// these.
    fn not_permitted(&self) -> bool {
        let said = String::from_utf8_lossy(&self.stderr).to_ascii_lowercase();
        said.contains("not permitted") || said.contains("permission denied")
    }
}

/// How long `ip` may take: it answers at once.
const IP_LIMIT: Duration = Duration::from_secs(20);
/// How long `sudo` may say nothing while nobody is asked anything: whatever
/// checks who we are may take its time.
const SUDO_LIMIT: Duration = Duration::from_secs(120);
/// How long an unfinished line stands before it is taken for a question:
/// what is asked ends where the answer is to go, not with a new line.
const QUESTION_AFTER: Duration = Duration::from_millis(250);
/// How long a line is kept back before it is passed on. What a command says
/// as it fails is not part of a conversation: it ends within this time.
const SAID_AFTER: Duration = Duration::from_millis(150);
/// How long what a command said last is waited for once it has ended.
const LAST_WORDS: Duration = Duration::from_millis(250);
/// How often a running command is looked at.
const LOOK_EVERY: Duration = Duration::from_millis(5);

/// Run `command` to its end, as ourselves and with nothing to say to it. It
/// gets no terminal: nothing it prints reaches the screen.
fn run(command: &mut Command, cancel: &AtomicBool, limit: Duration) -> Result<Ran, ApplyError> {
    let name = command.get_program().to_string_lossy().into_owned();
    let failed = |e: std::io::Error| ApplyError::Failed { step: name.clone(), message: e.to_string() };
    // It answers on its error output, and briefly; nothing else is listened to.
    command.env("LC_ALL", "C").env("LANG", "C").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(failed)?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            break status;
        }
        let timed_out = started.elapsed() > limit;
        if timed_out || cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(if timed_out {
                ApplyError::Failed { step: name, message: "gave no answer".into() }
            } else {
                ApplyError::Cancelled
            });
        }
        std::thread::sleep(LOOK_EVERY);
    };
    let mut stderr = Vec::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_end(&mut stderr);
    }
    Ok(Ran { ok: status.success(), stderr })
}

/// Stop waiting for a `sudo` that is still there. It may not let itself be
/// killed by whom it does not run as; the end of its input stops it then,
/// once it gets to reading it.
fn abandon(mut child: Child, input: Option<ChildStdin>) {
    let _ = child.kill();
    drop(input);
    // Wherever it ends, it is not left behind as a dead process.
    let _ = std::thread::Builder::new().name("cantilever-sudo-wait".into()).spawn(move || {
        let _ = child.wait();
    });
}

/// The answer `sudo` took, and the question it was the answer to.
type Known = Option<(String, Secret)>;

/// Run `sudo` with `command` to its end, letting `asker` hear what it says
/// and answer what it asks.
///
/// `sudo` reads from a pipe and writes to one (`-S`), so nothing of this
/// touches the terminal. What it asks is recognised by where it stops: a
/// question is not followed by a new line, and stands until it is answered.
/// That holds for every `sudo` and whatever it is set up to ask for, which
/// its wording does not.
///
/// `known` is what it took in an earlier run of the same errand. A `sudo`
/// that remembers nothing asks the same again for the next command, and is
/// given the same answer without the user being asked twice.
fn converse(
    command: &mut Command,
    asker: &mut dyn Asker,
    known: &mut Known,
    cancel: &AtomicBool,
) -> Result<Ran, ApplyError> {
    let name = command.get_program().to_string_lossy().into_owned();
    let failed = |e: std::io::Error| ApplyError::Failed { step: name.clone(), message: e.to_string() };
    command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(failed)?;
    let mut input = child.stdin.take();
    let (tell, heard) = channel::<Vec<u8>>();
    if let Some(mut output) = child.stderr.take() {
        let listen = move || {
            let mut buf = [0u8; 1024];
            while let Ok(n @ 1..) = output.read(&mut buf) {
                if tell.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("cantilever-sudo-read".into()).spawn(listen) {
            abandon(child, input);
            return Err(failed(e));
        }
    }
    let give = |input: &mut Option<ChildStdin>, secret: &Secret| {
        // One line, written at once and wiped where it was put together.
        let mut line = Zeroizing::new(Vec::with_capacity(secret.bytes().len() + 1));
        line.extend_from_slice(secret.bytes());
        line.push(b'\n');
        if let Some(pipe) = input {
            let _ = pipe.write_all(&line).and_then(|()| pipe.flush());
        }
    };

    // Everything it said, for what to report should it fail.
    let mut all: Vec<u8> = Vec::new();
    // The line it has not finished, and when the last of it came.
    let mut tail: Vec<u8> = Vec::new();
    let mut tail_at = Instant::now();
    // Finished lines that have not been passed on yet.
    let mut held: VecDeque<(Instant, String)> = VecDeque::new();
    // The question it waits for an answer to.
    let mut waiting: Option<String> = None;
    // The question answered last in this run, with the answer if the user gave it.
    let mut answered: Option<(String, Option<Secret>)> = None;
    let mut questions = 0usize;
    let mut quiet = Instant::now();
    let status = loop {
        let now = Instant::now();
        let mut spoke = false;
        while let Ok(chunk) = heard.try_recv() {
            all.extend_from_slice(&chunk);
            tail.extend_from_slice(&chunk);
            spoke = true;
        }
        if spoke {
            (quiet, tail_at) = (now, now);
            while let Some(end) = tail.iter().position(|b| *b == b'\n') {
                let line = tidy(&tail.drain(..=end).collect::<Vec<u8>>());
                if !line.is_empty() {
                    held.push_back((now, line));
                }
            }
        }
        if waiting.is_none() && !tail.is_empty() && now.duration_since(tail_at) >= QUESTION_AFTER {
            let question = tidy(&tail);
            tail.clear();
            if !question.is_empty() {
                // What it said on the way to the question belongs with it.
                for (_, line) in held.drain(..) {
                    asker.said(&line);
                }
                questions += 1;
                let again = answered.as_ref().is_some_and(|(q, _)| *q == question);
                match known.as_ref().filter(|(q, _)| questions == 1 && *q == question) {
                    Some((_, secret)) => {
                        give(&mut input, secret);
                        answered = Some((question, None));
                        quiet = now;
                    }
                    None => {
                        if again && matches!(answered, Some((_, None))) {
                            // What it took before it does not take now.
                            *known = None;
                        }
                        asker.asked(&question, again);
                        waiting = Some(question);
                    }
                }
            }
        }
        if waiting.is_some()
            && let Some(secret) = asker.answer()
        {
            give(&mut input, &secret);
            answered = waiting.take().map(|question| (question, Some(secret)));
            quiet = now;
        }
        while held.front().is_some_and(|(at, _)| now.duration_since(*at) >= SAID_AFTER) {
            if let Some((_, line)) = held.pop_front() {
                asker.said(&line);
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                abandon(child, input);
                return Err(failed(e));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            abandon(child, input);
            return Err(ApplyError::Cancelled);
        }
        // While somebody is asked, it is theirs to take as long as they like.
        if waiting.is_none() && now.duration_since(quiet) > SUDO_LIMIT {
            abandon(child, input);
            return Err(ApplyError::Failed { step: name, message: "gave no answer".into() });
        }
        std::thread::sleep(LOOK_EVERY);
    };
    drop(input);
    // Its last words may still be on their way.
    let ended = Instant::now();
    while let Ok(chunk) = heard.recv_timeout(LAST_WORDS.saturating_sub(ended.elapsed())) {
        all.extend_from_slice(&chunk);
    }
    if status.success()
        && let Some((question, Some(secret))) = answered
    {
        *known = Some((question, secret));
    }
    Ok(Ran { ok: status.success(), stderr: all })
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Where a program is: on the `PATH`, or where system tools live, which is
/// not on everybody's `PATH`.
fn find(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let system = ["/usr/sbin", "/sbin", "/usr/bin", "/bin"].map(PathBuf::from);
    std::env::split_paths(&path).chain(system).map(|dir| dir.join(name)).find(|p| is_executable(p))
}

/// The programs it takes to look at and change interfaces.
#[derive(Clone, Debug)]
pub struct Runner {
    ip: PathBuf,
    sudo: Option<PathBuf>,
}

impl Runner {
    /// Find `ip` and `sudo` on this machine.
    pub fn locate() -> Result<Runner, String> {
        let ip = find("ip").ok_or("there is no `ip` command here (it comes with iproute2)")?;
        Ok(Runner { ip, sudo: find("sudo") })
    }

    /// Use these programs.
    pub fn new(ip: PathBuf, sudo: Option<PathBuf>) -> Runner {
        Runner { ip, sudo }
    }

    /// What `ip -details -json link show` prints. Anyone may ask.
    pub fn query(&self) -> Result<String, String> {
        let said = |e: &dyn fmt::Display| format!("{}: {e}", self.ip.display());
        let out = Command::new(&self.ip)
            .args(["-details", "-json", "link", "show"])
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| said(&e))?;
        if !out.status.success() {
            return Err(said(&String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Run `steps` in order, stopping at the first that fails.
    ///
    /// Each is tried as ourselves first, which is all root needs, and all a
    /// user needs who was given the right to administer the network. Once
    /// that is refused, this and the steps after it go through `sudo`, which
    /// runs them at once if it wants nothing (or remembers who we are) and
    /// otherwise turns to `asker`: see [`Asker`].
    ///
    /// `sudo` is never run just to find out whether it would ask. To what
    /// counts failed logins, an attempt that cannot be answered is a failed
    /// one, and three of those lock some accounts.
    pub fn apply(&self, steps: &[Step], asker: &mut dyn Asker, cancel: &AtomicBool) -> Result<(), ApplyError> {
        let failed = |step: &Step, ran: &Ran| ApplyError::Failed { step: step.to_string(), message: ran.message() };
        let mut known: Known = None;
        let mut as_root = false;
        for step in steps {
            if !as_root {
                let plain = run(Command::new(&self.ip).args(&step.0), cancel, IP_LIMIT)?;
                if plain.ok {
                    continue;
                }
                if !plain.not_permitted() {
                    return Err(failed(step, &plain));
                }
                as_root = true;
            }
            let sudo = self.sudo.as_deref().ok_or(ApplyError::NoSudo)?;
            // What sudo and the command say is passed on as it is: in the user's language, then.
            let mut command = Command::new(sudo);
            command.args(["-S", "--"]).arg(&self.ip).args(&step.0);
            let ran = converse(&mut command, asker, &mut known, cancel)?;
            if !ran.ok {
                return Err(failed(step, &ran));
            }
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    /// An `ip` that changes nothing: it writes down what it is asked, and
    /// refuses to set anything unless it is "root" (run by the `sudo` below)
    /// or the file `capable` exists. `fail` names a word of a command that
    /// then fails with the text in `fail-message`.
    const IP: &str = r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "-details" ]; then cat "$dir/links"; exit 0; fi
if [ -z "$FAKE_ROOT" ] && [ ! -e "$dir/capable" ]; then
    echo "RTNETLINK answers: Operation not permitted" >&2
    exit 2
fi
if [ -e "$dir/fail" ] && echo " $* " | grep -q " $(cat "$dir/fail") "; then
    cat "$dir/fail-message" >&2
    exit 2
fi
echo "$*" >> "$dir/log"
"#;

    /// A `sudo` that is run as the real one is here (`sudo -S -- command`)
    /// and talks the way real ones do, in words of its own. Files beside it
    /// say how it is set up:
    ///
    /// * `password`: what it takes; it asks with the text in `prompt`, up to
    ///   three times, and writes what it was given to `typed`.
    /// * `cached` exists while it remembers who we are, which `forgetful`
    ///   prevents.
    /// * `finger`: it first waits that many twentieths of a second for the
    ///   file `touched`, as for a finger on a reader.
    /// * `code`: after the password it wants this as well.
    /// * `refuses`: it lets nobody through, and says so without asking.
    const SUDO: &str = r#"#!/bin/sh
dir=$(dirname "$0")
while [ $# -gt 0 ]; do
    case "$1" in
        -S) ;;
        --) shift; break ;;
        *) echo "sudo: what is $1?" >&2; exit 1 ;;
    esac
    shift
done
echo "$*" >> "$dir/sudo-log"
if [ -e "$dir/refuses" ]; then echo "sudo: you are not allowed to do that" >&2; exit 1; fi
if [ ! -e "$dir/cached" ]; then
    known=0
    if [ -e "$dir/finger" ]; then
        echo "[sudo] Place your finger on the fingerprint reader" >&2
        n=0
        while [ $n -lt "$(cat "$dir/finger")" ]; do
            if [ -e "$dir/touched" ]; then known=1; break; fi
            sleep 0.05
            n=$((n + 1))
        done
        [ $known = 1 ] || echo "[sudo] Verification timed out" >&2
    fi
    tries=0
    while [ $known = 0 ]; do
        printf '%s' "$(cat "$dir/prompt")" >&2
        if ! IFS= read -r typed; then
            echo >&2
            echo "sudo: nobody said anything" >&2
            exit 1
        fi
        echo >&2
        echo "$typed" >> "$dir/typed"
        if [ "$typed" = "$(cat "$dir/password")" ]; then break; fi
        tries=$((tries + 1))
        if [ $tries -ge 3 ]; then echo "sudo: that makes three, and that is enough" >&2; exit 1; fi
        echo "That was not it, try again." >&2
    done
    if [ -e "$dir/code" ]; then
        printf 'Code from your phone: ' >&2
        IFS= read -r typed || exit 1
        echo >&2
        if [ "$typed" != "$(cat "$dir/code")" ]; then echo "sudo: that is not the code" >&2; exit 1; fi
    fi
    [ -e "$dir/forgetful" ] || : > "$dir/cached"
fi
FAKE_ROOT=1 exec "$@"
"#;

    /// How the `sudo` above asks for a password unless told otherwise: the
    /// way sudo-rs does. The space at the end is where the answer goes.
    const PROMPT: &str = "[sudo: authenticate] Password: ";
    const ASKED: &str = "[sudo: authenticate] Password:";

    struct Machine {
        dir: PathBuf,
    }

    impl Machine {
        fn new(name: &str) -> Machine {
            let dir = std::env::temp_dir().join(format!("cantilever-privilege-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for (file, text) in [("ip", IP), ("sudo", SUDO)] {
                // Copied into place by another process. A file this one had open for writing may
                // still be open in a child that a test running beside this one has just forked, and
                // cannot be run for as long as it is ("Text file busy").
                let draft = dir.join(format!("{file}.txt"));
                std::fs::write(&draft, text).unwrap();
                assert!(Command::new("cp").arg(&draft).arg(dir.join(file)).status().unwrap().success());
                std::fs::set_permissions(dir.join(file), std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let machine = Machine { dir };
            machine.set("password", "hunter2\n").set("prompt", &format!("{PROMPT}\n"));
            machine
        }

        fn set(&self, file: &str, text: &str) -> &Machine {
            std::fs::write(self.dir.join(file), text).unwrap();
            self
        }

        fn unset(&self, file: &str) -> &Machine {
            let _ = std::fs::remove_file(self.dir.join(file));
            self
        }

        fn runner(&self) -> Runner {
            Runner::new(self.dir.join("ip"), Some(self.dir.join("sudo")))
        }

        /// Set the interface up, with somebody there who answers what is
        /// asked with `answers`, one after the other, and then no more.
        fn apply(&self, answers: &[&str]) -> (Result<(), ApplyError>, Person) {
            let mut person = Person::with(answers);
            let result = self.runner().apply(&steps(), &mut person, &AtomicBool::new(false));
            (result, person)
        }

        fn lines(&self, file: &str) -> Vec<String> {
            let text = std::fs::read_to_string(self.dir.join(file)).unwrap_or_default();
            text.lines().map(str::to_string).collect()
        }

        /// What `ip` did.
        fn log(&self) -> Vec<String> {
            self.lines("log")
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Whoever sits in front of it: hears what `sudo` says, and answers.
    #[derive(Default)]
    struct Person {
        answers: VecDeque<String>,
        said: Vec<String>,
        asked: Vec<(String, bool)>,
        /// Set once something was asked that there is no answer for.
        stuck: Option<Arc<AtomicBool>>,
    }

    impl Person {
        fn with(answers: &[&str]) -> Person {
            Person { answers: answers.iter().map(|a| a.to_string()).collect(), ..Default::default() }
        }
    }

    impl Asker for Person {
        fn said(&mut self, line: &str) {
            self.said.push(line.to_string());
        }

        fn asked(&mut self, question: &str, again: bool) {
            self.asked.push((question.to_string(), again));
            if let (true, Some(stuck)) = (self.answers.is_empty(), &self.stuck) {
                stuck.store(true, Ordering::Relaxed);
            }
        }

        fn answer(&mut self) -> Option<Secret> {
            self.answers.pop_front().map(|a| Secret::from(a.as_str()))
        }
    }

    fn steps() -> Vec<Step> {
        ALL.map(|s| Step(s.split(' ').map(String::from).collect())).to_vec()
    }

    const ALL: [&str; 3] = ["link set can0 down", "link set can0 type can bitrate 500000", "link set can0 up"];

    fn failure(step: &str, message: &str) -> Result<(), ApplyError> {
        Err(ApplyError::Failed { step: step.into(), message: message.into() })
    }

    #[test]
    fn whoever_may_already_needs_no_sudo() {
        let m = Machine::new("capable");
        m.set("capable", "");
        let (result, person) = m.apply(&[]);
        assert_eq!(result, Ok(()));
        assert_eq!(m.log(), ALL);
        assert!(m.lines("sudo-log").is_empty(), "sudo was not run");
        assert!(person.said.is_empty() && person.asked.is_empty());
        // Nothing to do is done without running anything.
        assert_eq!(m.runner().apply(&[], &mut Person::default(), &AtomicBool::new(false)), Ok(()));
        assert_eq!(m.log().len(), 3);
    }

    #[test]
    fn sudo_asks_and_is_answered() {
        let m = Machine::new("password");
        // It wants a password: the question is passed on in its own words, and the answer back.
        let (result, person) = m.apply(&["hunter2"]);
        assert_eq!(result, Ok(()));
        assert_eq!(person.asked, [(ASKED.to_string(), false)]);
        assert!(person.said.is_empty(), "{:?}", person.said);
        assert_eq!(m.log(), ALL, "everything was done, in order");
        assert_eq!(m.lines("typed"), ["hunter2"], "it remembers after the first command");
        // And the next time: nothing is asked, so nobody is.
        let (result, person) = m.apply(&[]);
        assert_eq!(result, Ok(()));
        assert!(person.asked.is_empty());
        assert_eq!((m.log().len(), m.lines("typed").len()), (6, 1));
        assert_eq!(m.lines("sudo-log").len(), 6, "sudo runs each command, and nothing but the commands");
    }

    #[test]
    fn a_wrong_answer_is_asked_for_again() {
        let m = Machine::new("wrong");
        let (result, person) = m.apply(&["hunter3", "", "hunter2"]);
        assert_eq!(result, Ok(()));
        // The same question again means the answer was not taken; what sudo said about it is passed on.
        assert_eq!(person.asked, [(ASKED.to_string(), false), (ASKED.to_string(), true), (ASKED.to_string(), true)]);
        assert_eq!(person.said, ["That was not it, try again.", "That was not it, try again."]);
        assert_eq!(m.lines("typed"), ["hunter3", "", "hunter2"]);
        assert_eq!(m.log(), ALL);
        // sudo decides when it has heard enough: the command was not run, and its last word is the reason.
        m.unset("cached").unset("log");
        let (result, person) = m.apply(&["a", "b", "c", "hunter2"]);
        assert_eq!(result, failure("ip link set can0 down", "sudo: that makes three, and that is enough"));
        assert_eq!(person.asked.len(), 3);
        assert!(m.log().is_empty());
        // One that lets nobody through says so without asking.
        m.set("refuses", "");
        let (result, person) = m.apply(&["hunter2"]);
        assert_eq!(result, failure("ip link set can0 down", "sudo: you are not allowed to do that"));
        assert!(person.asked.is_empty() && person.said.is_empty(), "what a command says as it fails is its message");
    }

    #[test]
    fn a_sudo_that_remembers_nothing_is_answered_each_time_and_the_user_asked_once() {
        let m = Machine::new("forgetful");
        // A password with spaces and other alphabets arrives as it was typed.
        m.set("forgetful", "").set("password", "correct horse  ünïcödé 密码\n");
        let (result, person) = m.apply(&["correct horse  ünïcödé 密码"]);
        assert_eq!(result, Ok(()));
        assert_eq!(person.asked.len(), 1, "what it took for the first command it is given for the others");
        assert_eq!(m.lines("typed"), ["correct horse  ünïcödé 密码"; 3]);
        assert_eq!(m.log(), ALL);
        // Nothing is kept from one errand to the next.
        let (result, person) = m.apply(&["correct horse ünïcödé 密码", "correct horse  ünïcödé 密码"]);
        assert_eq!(result, Ok(()));
        assert_eq!(person.asked.len(), 2, "{:?}", person.asked);
    }

    #[test]
    fn a_finger_on_the_reader_is_as_good_as_a_password() {
        // sudo waits for a finger first: what it says is passed on while it waits.
        let m = Machine::new("finger");
        m.set("finger", "100");
        let touch = {
            let file = m.dir.join("touched");
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                std::fs::write(file, "").unwrap();
            })
        };
        let (result, person) = m.apply(&[]);
        touch.join().unwrap();
        assert_eq!(result, Ok(()));
        assert_eq!(person.said, ["[sudo] Place your finger on the fingerprint reader"]);
        assert!(person.asked.is_empty(), "no password was needed, and none was asked for");
        assert_eq!(m.log(), ALL);

        // No finger: once the reader gives up, sudo asks for the password after all.
        m.unset("cached").unset("touched").set("finger", "4");
        let (result, person) = m.apply(&["hunter2"]);
        assert_eq!(result, Ok(()));
        assert_eq!(
            person.said,
            ["[sudo] Place your finger on the fingerprint reader", "[sudo] Verification timed out"]
        );
        assert_eq!(person.asked, [(ASKED.to_string(), false)]);
    }

    #[test]
    fn whatever_sudo_asks_can_be_answered() {
        // A password as another sudo asks for it, and then a code: neither is known here by name.
        let m = Machine::new("code");
        m.set("prompt", "[sudo] password for somebody: \n").set("code", "271828\n");
        let (result, person) = m.apply(&["hunter2", "271828"]);
        assert_eq!(result, Ok(()));
        assert_eq!(
            person.asked,
            [("[sudo] password for somebody:".to_string(), false), ("Code from your phone:".to_string(), false)]
        );
        assert_eq!(m.log(), ALL);
        m.unset("cached");
        let (result, _) = m.apply(&["hunter2", "314159"]);
        assert_eq!(result, failure("ip link set can0 down", "sudo: that is not the code"));
    }

    #[test]
    fn a_command_that_fails_is_named_with_what_it_said() {
        // sudo lets it through, so the failure is the command's.
        let m = Machine::new("failing");
        m.set("cached", "").set("fail", "bitrate").set("fail-message", "RTNETLINK answers: Invalid argument\n");
        let (result, person) = m.apply(&[]);
        assert_eq!(result, failure("ip link set can0 type can bitrate 500000", "RTNETLINK answers: Invalid argument"));
        assert_eq!(m.log(), ["link set can0 down"], "what came before it was done, what comes after was not");
        assert!(person.said.is_empty() && person.asked.is_empty());
        assert_eq!(
            result.unwrap_err().to_string(),
            "`ip link set can0 type can bitrate 500000` failed: RTNETLINK answers: Invalid argument"
        );
        // Of several lines the last one is the message.
        m.set("fail", "down")
            .set("fail-message", "Error: several lines\n\nRTNETLINK answers: Device or resource busy\n\n");
        assert_eq!(m.apply(&[]).0, failure("ip link set can0 down", "RTNETLINK answers: Device or resource busy"));
        // The same after a password had to be given first.
        m.unset("cached");
        let (result, person) = m.apply(&["hunter2"]);
        assert_eq!(result, failure("ip link set can0 down", "RTNETLINK answers: Device or resource busy"));
        assert_eq!(person.asked.len(), 1);
        // A failure that has nothing to do with rights never reaches sudo.
        let m = Machine::new("failing-plain");
        m.set("capable", "").set("fail", "can0").set("fail-message", "Cannot find device \"can0\"\n");
        assert_eq!(m.apply(&[]).0, failure("ip link set can0 down", "Cannot find device \"can0\""));
        assert!(m.lines("sudo-log").is_empty());
    }

    #[test]
    fn without_sudo_or_when_asked_to_stop() {
        let m = Machine::new("nosudo");
        let nobody = &mut Person::default();
        let alone = Runner::new(m.dir.join("ip"), None);
        assert_eq!(alone.apply(&steps(), nobody, &AtomicBool::new(false)), Err(ApplyError::NoSudo));
        assert_eq!(m.runner().apply(&steps(), nobody, &AtomicBool::new(true)), Err(ApplyError::Cancelled));
        assert!(m.log().is_empty());
        // Giving up while sudo waits for an answer ends the wait at once.
        let stop = Arc::new(AtomicBool::new(false));
        let mut silent = Person { stuck: Some(stop.clone()), ..Default::default() };
        let started = Instant::now();
        assert_eq!(m.runner().apply(&steps(), &mut silent, &stop), Err(ApplyError::Cancelled));
        assert_eq!(silent.asked.len(), 1);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert!(m.log().is_empty() && m.lines("typed").is_empty());

        let gone = Runner::new(m.dir.join("no-such-ip"), None);
        let Err(ApplyError::Failed { step, .. }) = gone.apply(&steps(), nobody, &AtomicBool::new(false)) else {
            panic!("there is no such program")
        };
        assert!(step.ends_with("no-such-ip"), "{step}");
        assert!(gone.query().unwrap_err().contains("no-such-ip"));
        let no_sudo = Runner::new(m.dir.join("ip"), Some(m.dir.join("no-such-sudo")));
        let Err(ApplyError::Failed { step, .. }) = no_sudo.apply(&steps(), nobody, &AtomicBool::new(false)) else {
            panic!("there is no such program")
        };
        assert!(step.ends_with("no-such-sudo"), "{step}");
    }

    #[test]
    fn interfaces_are_asked_of_ip() {
        let m = Machine::new("query");
        m.set("links", "[{\"ifname\":\"can0\",\"link_type\":\"can\"}]");
        assert_eq!(crate::iface::parse(&m.runner().query().unwrap()).unwrap().len(), 1);
        // The real one, where there is one: whatever it lists is well-formed.
        if let Ok(real) = Runner::locate() {
            let listed = real.query().and_then(|json| crate::iface::parse(&json));
            assert!(listed.is_ok(), "{listed:?}");
        }
    }

    #[test]
    fn what_is_said_is_shown_on_one_line() {
        assert_eq!(tidy(b"  two\twords \r\n"), "two words");
        assert_eq!(tidy(b"\x1b[1mbold\x07\n"), "[1mbold");
        assert_eq!(tidy("Passwort für jemand: ".as_bytes()), "Passwort für jemand:");
        assert_eq!(tidy(&[0xFF, b'x']), "\u{FFFD}x");
        let ran = Ran { ok: false, stderr: b"first\n\n  last  one \n\n".to_vec() };
        assert_eq!(ran.message(), "last one");
        assert!(!ran.not_permitted());
        assert!(Ran { ok: false, stderr: b"RTNETLINK answers: Operation not permitted\n".to_vec() }.not_permitted());
        assert_eq!(Ran { ok: true, stderr: Vec::new() }.message(), "");
    }

    #[test]
    fn secrets_keep_to_themselves() {
        let mut secret = Secret::from("hunter2");
        assert_eq!(format!("{secret:?}"), "Secret(…)");
        assert_eq!((secret.chars(), secret.is_empty()), (7, false));
        assert!(secret.is("hunter2") && !secret.is("hunter") && !secret.is(""));
        let at = secret.bytes().as_ptr();
        secret.pop();
        for c in "é密".chars() {
            assert!(secret.push(c));
        }
        assert_eq!((secret.chars(), secret.bytes()), (8, "hunteré密".as_bytes()));
        // It can be as long as PAM takes and no longer, and never moves while it is typed.
        while secret.push('x') {}
        assert_eq!(secret.bytes().len(), Secret::MAX_BYTES);
        assert_eq!(secret.bytes().as_ptr(), at);
        secret.clear();
        assert!(secret.is_empty() && Secret::default().is_empty());
        assert_eq!(secret.bytes().as_ptr(), at);
    }
}
