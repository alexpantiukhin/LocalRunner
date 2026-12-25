use crate::common::hub_events::HANG;
use clap::Parser;
use lr_cli::commands::bounded::{output_within, within, Pace, RealPace, LIST_WITHIN};
use lr_cli::commands::plugin_update::{parse_claude_list, run_updates, Agents, Step as Program};
use lr_cli::commands::progress::{erase, rewrite};
use lr_cli::commands::slow::{still_working, Steps, Ticker, Ticks};
use lr_cli::commands::{step_name, Cli};
use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HANGING_CHILD: &str = "LR_TEST_HANGING_CHILD";
const DESCENDANT_OF: &str = "LR_TEST_DESCENDANT_OF";
const DESCENDANT: &str = "LR_TEST_DESCENDANT";
#[cfg(unix)]
const CALLER: &str = "LR_TEST_CALLER";

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn lines_of(mut ticker: Ticker, terminal: bool, until: u64) -> Vec<String> {
    (0..=until * 10)
        .filter_map(|tenth| ticker.at(Duration::from_millis(tenth * 100), terminal))
        .collect()
}

#[test]
fn nothing_is_due_in_the_first_second() {
    for terminal in [true, false] {
        let mut ticker = Ticker::new("a");
        assert_eq!(ticker.at(Duration::from_millis(999), terminal), None);
        assert_eq!(
            ticker.at(secs(1), terminal).as_deref(),
            Some("a: still working (1 s)")
        );
    }
}

#[test]
fn a_terminal_gets_a_line_every_second_and_a_pipe_after_one_second_and_then_every_five() {
    let seconds = |list: &[u64]| -> Vec<String> {
        list.iter().map(|n| still_working("a", secs(*n))).collect()
    };
    assert_eq!(lines_of(Ticker::new("a"), true, 4), seconds(&[1, 2, 3, 4]));
    assert_eq!(lines_of(Ticker::new("a"), false, 12), seconds(&[1, 6, 11]));
}

#[test]
fn a_late_look_gives_one_line_and_not_the_missed_ones() {
    let mut ticker = Ticker::new("a");
    assert!(ticker.at(secs(8), false).is_some());
    assert_eq!(ticker.at(secs(10), false), None);
    assert!(ticker.at(secs(11), false).is_some());
}

#[test]
fn a_long_name_is_cut_on_a_terminal_so_that_the_seconds_stay_on_the_line() {
    let name = "x".repeat(120);
    let line = Ticker::new(&name).at(secs(12), true).unwrap();
    assert_eq!(line.chars().count(), 79, "{line}");
    assert!(line.ends_with("x...: still working (12 s)"), "{line}");
    let whole = Ticker::new(&name).at(secs(12), false).unwrap();
    assert!(whole.starts_with(&name), "{whole}");
}

struct HandTicks {
    now: Arc<Mutex<Duration>>,
    go: Mutex<Receiver<()>>,
    waits: Sender<()>,
}

impl Ticks for HandTicks {
    fn now(&self) -> Duration {
        *self.now.lock().unwrap()
    }

    fn wait(&self) -> bool {
        let _ = self.waits.send(());
        self.go.lock().unwrap().recv().is_ok()
    }
}

struct Sink(Sender<String>);

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(String::from_utf8_lossy(buf).into_owned());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Hand {
    steps: Steps,
    now: Arc<Mutex<Duration>>,
    go: Sender<()>,
    waits: Receiver<()>,
    shown: Receiver<String>,
    looking: Cell<bool>,
}

impl Hand {
    fn new(terminal: bool) -> Hand {
        let now = Arc::new(Mutex::new(Duration::ZERO));
        let ((go, gone), (waits, waiting), (out, shown)) = (channel(), channel(), channel());
        let ticks = HandTicks {
            now: now.clone(),
            go: Mutex::new(gone),
            waits,
        };
        Hand {
            steps: Steps::new(terminal, Box::new(Sink(out)), Box::new(ticks)),
            now,
            go,
            waits: waiting,
            shown,
            looking: Cell::new(false),
        }
    }

    fn at(&self, elapsed: Duration) {
        let looks = || {
            self.waits
                .recv_timeout(HANG)
                .expect("the thread of the steps looks")
        };
        if !self.looking.replace(true) {
            looks();
        }
        *self.now.lock().unwrap() = elapsed;
        self.go.send(()).unwrap();
        looks();
    }

    fn shown(&self) -> Vec<String> {
        self.shown.try_iter().collect()
    }

    fn shown_at(&self, elapsed: Duration) -> Vec<String> {
        self.at(elapsed);
        self.shown()
    }
}

fn drawn(name: &str, seconds: u64) -> String {
    rewrite(&still_working(name, secs(seconds)))
}

#[test]
fn on_a_terminal_the_line_is_rewritten_and_erased_at_the_end() {
    let hand = Hand::new(true);
    let step = hand.steps.step(Ticker::new("copying"));
    assert!(hand.shown_at(Duration::from_millis(900)).is_empty());
    assert_eq!(hand.shown_at(secs(1)), [drawn("copying", 1)]);
    assert_eq!(hand.shown_at(secs(2)), [drawn("copying", 2)]);
    drop(step);
    assert_eq!(hand.shown(), [erase()]);
}

#[test]
fn a_short_step_leaves_no_trace() {
    let hand = Hand::new(true);
    let step = hand.steps.step(Ticker::new("copying"));
    assert!(hand.shown_at(Duration::from_millis(900)).is_empty());
    drop(step);
    assert!(hand.shown().is_empty());
}

#[test]
fn without_a_terminal_whole_lines_are_printed_and_each_new_step_is_named() {
    let hand = Hand::new(false);
    let step = hand.steps.step(Ticker::new("copying"));
    assert_eq!(hand.shown_at(secs(1)), ["copying: still working (1 s)\n"]);
    assert!(hand.shown_at(secs(4)).is_empty());
    assert_eq!(hand.shown_at(secs(6)), ["copying: still working (6 s)\n"]);
    drop(step);
    let _next = hand.steps.step(Ticker::new("starting"));
    assert_eq!(hand.shown_at(secs(7)), ["starting: still working (1 s)\n"]);
}

#[test]
fn an_inner_step_takes_the_line_and_short_inner_steps_do_not_silence_the_outer_one() {
    let hand = Hand::new(true);
    let _outer = hand.steps.step(Ticker::new("upgrade"));
    let short = hand.steps.step(Ticker::new("short"));
    assert!(hand.shown_at(Duration::from_millis(800)).is_empty());
    drop(short);
    let _inner = hand.steps.step(Ticker::new("asking claude"));
    assert_eq!(hand.shown_at(secs(1)), [drawn("upgrade", 1)]);
    assert_eq!(hand.shown_at(secs(2)), [drawn("asking claude", 1)]);
    assert_eq!(hand.shown_at(secs(3)), [drawn("asking claude", 2)]);
}

#[test]
fn a_quiet_inner_wait_keeps_the_outer_step_quiet() {
    let hand = Hand::new(false);
    let _outer = hand.steps.step(Ticker::new("down"));
    let _inner = hand.steps.step(Ticker::new("waiting for r1"));
    assert_eq!(
        hand.shown_at(secs(1)),
        ["waiting for r1: still working (1 s)\n"]
    );
    assert!(hand.shown_at(secs(4)).is_empty());
    assert_eq!(
        hand.shown_at(secs(6)),
        ["waiting for r1: still working (6 s)\n"]
    );
}

#[test]
fn a_question_takes_the_line_away_and_nothing_is_drawn_until_it_is_answered() {
    let hand = Hand::new(true);
    let _step = hand.steps.step(Ticker::new("copying"));
    assert_eq!(hand.shown_at(secs(1)), [drawn("copying", 1)]);
    let question = hand.steps.pause();
    assert_eq!(hand.shown(), [erase()]);
    assert!(hand.shown_at(secs(30)).is_empty());
    drop(question);
    assert!(hand.shown_at(Duration::from_millis(30_900)).is_empty());
    assert_eq!(hand.shown_at(secs(31)), [drawn("copying", 31)]);
}

#[test]
fn other_output_takes_the_line_away_and_an_unfinished_line_is_not_overwritten() {
    let hand = Hand::new(true);
    let _step = hand.steps.step(Ticker::new("copying"));
    assert_eq!(hand.shown_at(secs(1)), [drawn("copying", 1)]);
    hand.steps
        .between(b"half a line", || assert_eq!(hand.shown(), [erase()]));
    assert!(hand.shown_at(secs(5)).is_empty());
    hand.steps.between(b" and its end\n", || ());
    assert_eq!(hand.shown_at(secs(6)), [drawn("copying", 6)]);
}

#[test]
fn a_status_line_of_the_step_itself_is_a_sign_of_life() {
    let hand = Hand::new(true);
    let _step = hand.steps.step(Ticker::new("downloading"));
    assert!(hand.shown_at(Duration::from_millis(900)).is_empty());
    hand.steps.show("1 of 40 MB");
    assert_eq!(hand.shown(), [rewrite("1 of 40 MB")]);
    assert!(hand.shown_at(Duration::from_millis(1800)).is_empty());
    assert_eq!(hand.shown_at(secs(2)), [drawn("downloading", 2)]);
    let pipe = Hand::new(false);
    let _step = pipe.steps.step(Ticker::new("downloading"));
    pipe.steps.show("1 of 40 MB");
    assert!(pipe.shown_at(secs(4)).is_empty());
    assert_eq!(
        pipe.shown_at(secs(5)),
        ["downloading: still working (5 s)\n"]
    );
}

struct BlockingAgent(Hand);

impl Agents for BlockingAgent {
    fn run(&self, program: &Program) -> Result<String, String> {
        let _step = self.0.steps.step(Ticker::new(program.line()));
        self.0.at(secs(1));
        self.0
            .shown
            .recv_timeout(HANG)
            .map_err(|_| "no line while the call blocks".to_string())
            .and_then(|line| match line.contains(&program.line()) {
                true => Err(format!("seen {line}")),
                false => Err(format!("another line: {line}")),
            })
    }
}

#[test]
fn a_call_that_blocks_its_thread_still_gets_the_line() {
    let agent = BlockingAgent(Hand::new(false));
    let copies =
        parse_claude_list(r#"[{"id":"localrunner@m","version":"0.1.0","scope":"user"}]"#).unwrap();
    let mut lines = Vec::new();
    run_updates(&agent, &copies, &mut |l| lines.push(l.to_string()));
    assert!(
        lines[0].contains("seen claude plugin marketplace update m: still working (1 s)"),
        "{lines:?}"
    );
}

struct FakePace(Cell<Duration>);

impl Pace for FakePace {
    fn now(&self) -> Duration {
        self.0.get()
    }

    fn rest(&self, time: Duration) {
        self.0.set(self.0.get() + time);
    }
}

#[test]
fn a_wait_ends_with_the_answer_or_at_its_limit() {
    let pace = FakePace(Cell::new(secs(100)));
    assert_eq!(within::<()>(LIST_WITHIN, &pace, || None), None);
    assert_eq!(pace.now(), secs(160));
    let pace = FakePace(Cell::new(Duration::ZERO));
    let answer = within(LIST_WITHIN, &pace, || {
        (pace.now() >= secs(59)).then_some("late")
    });
    assert_eq!(answer, Some("late"));
}

fn this_test_as_a_child(name: &str) -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", name, "--nocapture"]);
    command
}

#[test]
fn a_child_that_only_waits() {
    if std::env::var_os(HANGING_CHILD).is_some() {
        loop {
            std::thread::park();
        }
    }
    println!("the child has ended");
}

#[test]
fn a_program_that_gives_no_answer_is_killed_and_reported() {
    let mut command = this_test_as_a_child("slow_command::a_child_that_only_waits");
    command.env(HANGING_CHILD, "1");
    let pace = FakePace(Cell::new(Duration::ZERO));
    assert_eq!(
        output_within(&mut command, LIST_WITHIN, &pace).unwrap_err(),
        "no answer within 60 s"
    );
}

#[test]
fn a_child_that_starts_another() {
    if let Some(port) = std::env::var_os(DESCENDANT) {
        let port = port.to_str().unwrap().parse().unwrap();
        let mut to = TcpStream::connect(("127.0.0.1", port)).unwrap();
        to.write_all(b"!").unwrap();
        let _ = to.read(&mut [0]);
        return;
    }
    if let Some(port) = std::env::var_os(DESCENDANT_OF) {
        let mut command = this_test_as_a_child("slow_command::a_child_that_starts_another");
        let _ = command.env(DESCENDANT, port).status();
    }
}

struct AfterTheDescendant {
    now: Cell<Duration>,
    connected: Receiver<TcpStream>,
    link: RefCell<Option<TcpStream>>,
}

impl Pace for AfterTheDescendant {
    fn now(&self) -> Duration {
        self.now.get()
    }

    fn rest(&self, _: Duration) {
        if self.link.borrow().is_none() {
            let link = self.connected.recv_timeout(HANG);
            *self.link.borrow_mut() = Some(link.expect("the descendant runs"));
        }
        self.now.set(LIST_WITHIN);
    }
}

fn descendant() -> (u16, Receiver<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (send, connected) = channel();
    std::thread::spawn(move || {
        let (mut link, _) = listener.accept().unwrap();
        link.read_exact(&mut [0]).unwrap();
        let _ = send.send(link);
    });
    (port, connected)
}

fn has_ended(mut link: TcpStream) -> bool {
    link.set_read_timeout(Some(HANG)).unwrap();
    match link.read(&mut [0]) {
        Ok(n) => n == 0,
        Err(e) => e.kind() == std::io::ErrorKind::ConnectionReset,
    }
}

#[test]
fn a_program_that_gives_no_answer_is_killed_with_the_programs_it_started() {
    let (port, connected) = descendant();
    let pace = AfterTheDescendant {
        now: Cell::new(Duration::ZERO),
        connected,
        link: RefCell::new(None),
    };
    let mut command = this_test_as_a_child("slow_command::a_child_that_starts_another");
    command.env(DESCENDANT_OF, port.to_string());
    output_within(&mut command, LIST_WITHIN, &pace).unwrap_err();
    let link = pace.link.take().unwrap();
    assert!(has_ended(link), "the descendant still runs");
}

#[cfg(unix)]
#[test]
fn a_child_that_calls_a_program() {
    use tokio::signal::unix::{signal, SignalKind};
    let Some(caller) = std::env::var_os(CALLER) else {
        return;
    };
    let mut command = this_test_as_a_child("slow_command::a_child_that_starts_another");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut heard = (caller == "listens").then(|| signal(SignalKind::interrupt()).unwrap());
        let ended = output_within(&mut command, LIST_WITHIN, &RealPace::new());
        assert!(!ended.unwrap().status.success());
        if let Some(heard) = &mut heard {
            heard.recv().await.unwrap();
        }
    });
}

#[cfg(unix)]
fn interrupt_the_caller(caller: &str) -> std::process::ExitStatus {
    let (port, connected) = descendant();
    let mut process = this_test_as_a_child("slow_command::a_child_that_calls_a_program")
        .env(CALLER, caller)
        .env(DESCENDANT_OF, port.to_string())
        .spawn()
        .unwrap();
    let link = connected.recv_timeout(HANG).expect("the descendant runs");
    let pid = libc::pid_t::try_from(process.id()).unwrap();
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    let ended = has_ended(link);
    let status = process.wait().unwrap();
    assert!(ended, "the descendant still runs");
    status
}

#[cfg(unix)]
#[test]
fn an_interrupt_ends_the_called_program_with_the_programs_it_started_and_then_the_caller() {
    use std::os::unix::process::ExitStatusExt;
    let status = interrupt_the_caller("does not listen");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status}");
}

#[cfg(unix)]
#[test]
fn an_interrupt_that_the_caller_listens_for_ends_the_called_program_and_is_heard() {
    let status = interrupt_the_caller("listens");
    assert!(status.success(), "{status}");
}

#[test]
fn a_program_that_answers_gives_its_output() {
    let mut command = this_test_as_a_child("slow_command::a_child_that_only_waits");
    let out = output_within(&mut command, LIST_WITHIN, &RealPace::new()).unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("the child has ended"), "{text}");
}

struct Logged(RefCell<Vec<String>>);

impl Agents for &Logged {
    fn run(&self, program: &Program) -> Result<String, String> {
        self.0.borrow_mut().push(program.line());
        Ok(String::new())
    }
}

#[test]
fn the_line_of_a_plugin_copy_appears_before_the_next_copy_is_updated() {
    let copies = parse_claude_list(
        r#"[{"id":"localrunner@a","version":"0.1.0"},{"id":"localrunner@b","version":"0.1.0"}]"#,
    )
    .unwrap();
    let log = Logged(RefCell::default());
    run_updates(&&log, &copies, &mut |line| {
        log.0.borrow_mut().push(line.to_string())
    });
    let log = log.0.into_inner();
    assert_eq!(log.len(), 6, "{log:?}");
    assert_eq!(log[2], "ok    plugin localrunner@a in claude updated");
    assert_eq!(log[5], "ok    plugin localrunner@b in claude updated");
}

#[test]
fn every_command_has_a_step_but_the_ones_that_serve_follow_or_wait_for_a_job() {
    let named = |line: &str| {
        let words = std::iter::once("localrunner").chain(line.split_whitespace());
        step_name(&Cli::try_parse_from(words).unwrap().command)
    };
    for (line, name) in [
        ("status", "status"),
        ("doctor --json", "doctor"),
        ("runners", "runners"),
        ("explain j1", "explain"),
        ("history", "history"),
        ("log j1", "log"),
        ("up", "up"),
        ("down --wait", "down"),
        ("restart r1", "restart"),
        ("upgrade", "upgrade"),
        ("dashboard", "dashboard"),
        ("submit p --as me", "submit"),
        ("broker update-service", "broker update-service"),
        ("runner restart-service r1", "runner restart-service"),
        ("autostart status", "autostart"),
    ] {
        assert_eq!(named(line), Some(name), "{line}");
    }
    for line in [
        "run p --as me",
        "submit p --as me --wait",
        "wait j1",
        "log j1 -f",
        "hub run",
        "broker run",
        "runner run",
        "dashboard --foreground",
        "slot release r1 --log l",
    ] {
        assert_eq!(named(line), None, "{line}");
    }
}
