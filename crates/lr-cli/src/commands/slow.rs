//! A sign of life for a command that runs longer than a second. A [`Step`] names what the command
//! does now; its line goes to stderr from an OS thread of its own, so a blocking call does not
//! freeze it. On a terminal one line is rewritten every second and erased at the end; elsewhere (a
//! pipe, an ssh command without a terminal) a line is printed after the first second and then every
//! few seconds. stdout (the answer, `--json`) is left alone. Everything this crate prints goes
//! through [`between`] or [`Aside`], which take the line away first; a question holds [`pause`].

use super::progress::{erase, rewrite, WIDTH};
use std::io::{IsTerminal, Write};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// How long a step works before its first line.
pub const FIRST_AFTER: Duration = Duration::from_secs(1);

/// The pause between the lines on a terminal.
pub const REWRITE_EVERY: Duration = Duration::from_secs(1);

/// The pause between the lines that follow the first without a terminal.
pub const EVERY: Duration = Duration::from_secs(5);

const LOOK_EVERY: Duration = Duration::from_millis(100);

/// The line of the step `name` that has lasted `elapsed`.
pub fn progress_line(name: &str, elapsed: Duration) -> String {
    format!("{name} ({} s)", elapsed.as_secs())
}

fn period(terminal: bool) -> Duration {
    match terminal {
        true => REWRITE_EVERY,
        false => EVERY,
    }
}

/// Decides when a step prints a line and which.
#[derive(Debug, Clone)]
pub struct Ticker {
    name: String,
    next: Duration,
}

impl Ticker {
    /// The lines of a step `name`: without a terminal every [`EVERY`].
    pub fn new(name: impl Into<String>) -> Ticker {
        Ticker {
            name: name.into(),
            next: FIRST_AFTER,
        }
    }

    /// What the step does.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The line due `elapsed` after the step began, if any. On a terminal a long name is cut so
    /// that the seconds stay on the line.
    pub fn at(&mut self, elapsed: Duration, terminal: bool) -> Option<String> {
        if elapsed < self.next {
            return None;
        }
        while self.next <= elapsed {
            self.next += period(terminal);
        }
        let line = progress_line(&self.name, elapsed);
        let over = line.chars().count().saturating_sub(WIDTH);
        if !terminal || over == 0 {
            return Some(line);
        }
        let keep = self.name.chars().count().saturating_sub(over + 3);
        let cut: String = self.name.chars().take(keep).collect();
        Some(progress_line(&format!("{cut}..."), elapsed))
    }

    fn defer(&mut self, elapsed: Duration, by: Duration) {
        self.next = self.next.max(elapsed + by);
    }
}

/// The time the steps are measured with.
pub trait Ticks: Send + Sync {
    /// The time since some fixed moment.
    fn now(&self) -> Duration;

    /// Blocks until it is worth looking again; `false` ends the lines for good.
    fn wait(&self) -> bool;
}

struct RealTicks(Instant);

impl Ticks for RealTicks {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    fn wait(&self) -> bool {
        std::thread::sleep(LOOK_EVERY);
        true
    }
}

struct Open {
    id: u64,
    began: Duration,
    ticker: Ticker,
}

struct State {
    open: Vec<Open>,
    next_id: u64,
    paused: usize,
    drawn: bool,
    mid_line: bool,
    ticking: bool,
    out: Box<dyn Write + Send>,
}

impl State {
    fn draw(&mut self, line: &str, terminal: bool) {
        let text = match terminal {
            true => rewrite(line),
            false => format!("{line}\n"),
        };
        let _ = self.out.write_all(text.as_bytes());
        let _ = self.out.flush();
        self.drawn = terminal;
    }

    fn clear(&mut self) {
        if std::mem::take(&mut self.drawn) {
            let _ = self.out.write_all(erase().as_bytes());
            let _ = self.out.flush();
        }
    }

    fn defer(&mut self, now: Duration, by: Duration) {
        for step in &mut self.open {
            step.ticker.defer(now.saturating_sub(step.began), by);
        }
    }
}

struct Inner {
    terminal: bool,
    ticks: Box<dyn Ticks>,
    state: Mutex<State>,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn look(&self) -> bool {
        let mut state = self.state();
        if state.open.is_empty() {
            state.ticking = false;
            return false;
        }
        if state.paused > 0 || state.mid_line {
            return true;
        }
        let now = self.ticks.now();
        let mut line = None;
        for step in state.open.iter_mut().rev() {
            let elapsed = now.saturating_sub(step.began);
            line = step.ticker.at(elapsed, self.terminal);
            if line.is_some() || elapsed >= FIRST_AFTER {
                break;
            }
        }
        if let Some(line) = line {
            state.draw(&line, self.terminal);
        }
        true
    }
}

/// The open steps of a command and the one line they share. A step opened inside another takes
/// the line once it has worked for a second.
#[derive(Clone)]
pub struct Steps(Arc<Inner>);

impl Steps {
    /// Steps whose lines go to `out`, rewritten in place when it is a `terminal`.
    pub fn new(terminal: bool, out: Box<dyn Write + Send>, ticks: Box<dyn Ticks>) -> Steps {
        Steps(Arc::new(Inner {
            terminal,
            ticks,
            state: Mutex::new(State {
                open: Vec::new(),
                next_id: 0,
                paused: 0,
                drawn: false,
                mid_line: false,
                ticking: false,
                out,
            }),
        }))
    }

    /// Opens a step; its lines end when the result is dropped.
    pub fn step(&self, ticker: Ticker) -> Step {
        let began = self.0.ticks.now();
        let mut state = self.0.state();
        let id = state.next_id;
        state.next_id += 1;
        state.open.push(Open { id, began, ticker });
        if !state.ticking {
            let inner = self.0.clone();
            state.ticking = std::thread::Builder::new()
                .name("sign-of-life".into())
                .spawn(move || while inner.ticks.wait() && inner.look() {})
                .is_ok();
        }
        Step(Some((self.clone(), id)))
    }

    /// Prints nothing until the result is dropped, and takes the line away now.
    pub fn pause(&self) -> Pause {
        let mut state = self.0.state();
        state.paused += 1;
        state.clear();
        Pause(self.clone())
    }

    /// Runs `print`, which puts `text` on the terminal, with the line taken away. After a text
    /// that ends inside a line no step prints until that line is over.
    pub fn between<T>(&self, text: &[u8], print: impl FnOnce() -> T) -> T {
        let mut state = self.0.state();
        state.clear();
        let printed = print();
        if let Some(last) = text.last() {
            state.mid_line = !matches!(last, b'\n' | b'\r');
        }
        printed
    }

    /// Shows `line` in place of the line of the step on a terminal, and counts as a sign of life
    /// anywhere.
    pub fn show(&self, line: &str) {
        let now = self.0.ticks.now();
        let mut state = self.0.state();
        if state.paused > 0 || state.mid_line {
            return;
        }
        if self.0.terminal {
            state.draw(line, true);
        }
        let terminal = self.0.terminal;
        state.defer(now, period(terminal));
    }

    /// Takes the line away.
    pub fn clear(&self) {
        self.0.state().clear();
    }
}

/// What a command does now; see [`Steps::step`]. The default is a step that never prints.
#[derive(Default)]
#[must_use = "the lines of a step end when it is dropped"]
pub struct Step(Option<(Steps, u64)>);

impl Drop for Step {
    fn drop(&mut self) {
        if let Some((steps, id)) = &self.0 {
            let mut state = steps.0.state();
            state.open.retain(|s| s.id != *id);
            state.clear();
        }
    }
}

/// A time without lines; see [`Steps::pause`].
#[must_use = "the lines go on when it is dropped"]
pub struct Pause(Steps);

impl Drop for Pause {
    fn drop(&mut self) {
        let now = self.0 .0.ticks.now();
        let mut state = self.0 .0.state();
        state.paused -= 1;
        state.mid_line = false;
        state.defer(now, FIRST_AFTER);
    }
}

static PROCESS: LazyLock<Steps> = LazyLock::new(|| {
    Steps::new(
        std::io::stderr().is_terminal(),
        Box::new(std::io::stderr()),
        Box::new(RealTicks(Instant::now())),
    )
});

/// Opens a step of this process, named on stderr.
pub fn step(name: impl Into<String>) -> Step {
    open(Ticker::new(name))
}

/// [`step`] with the lines of `ticker`.
pub fn open(ticker: Ticker) -> Step {
    PROCESS.step(ticker)
}

/// [`Steps::pause`] for the steps of this process: for a question, a password prompt of another
/// program, or a child that prints its own steps on this terminal.
pub fn pause() -> Pause {
    PROCESS.pause()
}

/// [`Steps::between`] for the steps of this process.
pub fn between<T>(text: &[u8], print: impl FnOnce() -> T) -> T {
    PROCESS.between(text, print)
}

/// [`Steps::show`] for the steps of this process.
pub fn show(line: &str) {
    PROCESS.show(line);
}

/// [`Steps::clear`] for the steps of this process.
pub fn clear() {
    PROCESS.clear();
}

/// Whether the line of a step is rewritten in place: stderr is a terminal.
pub fn is_live() -> bool {
    PROCESS.0.terminal
}

static UNWRITTEN: OnceLock<String> = OnceLock::new();

pub(crate) fn unread<T>(written: std::io::Result<T>, taken: T) -> std::io::Result<T> {
    match written {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(taken),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::Interrupted {
                UNWRITTEN.get_or_init(|| e.to_string());
            }
            Err(e)
        }
        written => written,
    }
}

/// The exit code of a command that ended with `code`, after its standard output is flushed: a
/// command that succeeded but could not write all of its output, for any reason other than a
/// closed pipe, fails and says so on standard error.
pub fn output_code(code: i32) -> i32 {
    let _ = unread(std::io::stdout().flush(), ());
    let Some(why) = UNWRITTEN.get() else {
        return code;
    };
    let _ = writeln!(std::io::stderr(), "error: cannot write the output: {why}");
    match code {
        0 => 1,
        code => code,
    }
}

/// A standard stream of this process that takes the line of a step away before it writes.
pub struct Aside<W: Write>(W);

/// Standard output that respects the steps.
pub fn stdout() -> Aside<std::io::Stdout> {
    Aside(std::io::stdout())
}

/// Standard error that respects the steps.
pub fn stderr() -> Aside<std::io::Stderr> {
    Aside(std::io::stderr())
}

impl<W: Write> Write for Aside<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        unread(between(buf, || self.0.write(buf)), buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        unread(self.0.flush(), ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    struct Failing(ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(self.0.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn only_a_closed_pipe_leaves_a_command_successful() {
        assert!(Aside(Failing(ErrorKind::BrokenPipe))
            .write_all(b"x")
            .is_ok());
        assert_eq!(output_code(0), 0);
        assert!(Aside(Failing(ErrorKind::StorageFull))
            .write_all(b"x")
            .is_err());
        assert_eq!(output_code(0), 1);
        assert_eq!(output_code(2), 2);
    }
}
