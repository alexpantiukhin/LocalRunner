//! Passes the signals of a terminal on to a program that runs in a process group of its own, which
//! the terminal does not reach (Unix).

use libc::{c_int, c_void, pid_t, sigaction, siginfo_t};
use std::mem::MaybeUninit;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, PoisonError};

const SIGNALS: [c_int; 3] = [libc::SIGINT, libc::SIGHUP, libc::SIGQUIT];

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
static GROUP: AtomicI32 = AtomicI32::new(0);
static PENDING: AtomicI32 = AtomicI32::new(0);
static BEFORE: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static BEFORE_WITH_INFO: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];

fn ours() -> usize {
    on_signal as *const () as usize
}

/// Async-signal-safe: atomics, `killpg`, `signal` and `raise` only.
extern "C" fn on_signal(signal: c_int, info: *mut siginfo_t, context: *mut c_void) {
    PENDING.store(signal, SeqCst);
    let group = GROUP.load(SeqCst);
    if group == 0 || PENDING.swap(0, SeqCst) == 0 {
        return;
    }
    unsafe { libc::killpg(group, signal) };
    let Some(i) = SIGNALS.iter().position(|s| *s == signal) else {
        return;
    };
    let before = BEFORE[i].load(SeqCst);
    unsafe {
        if before == libc::SIG_DFL {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        } else if BEFORE_WITH_INFO[i].load(SeqCst) {
            let before: extern "C" fn(c_int, *mut siginfo_t, *mut c_void) =
                std::mem::transmute(before);
            before(signal, info, context);
        } else {
            let before: extern "C" fn(c_int) = std::mem::transmute(before);
            before(signal);
        }
    }
}

fn current(signal: c_int) -> Option<sigaction> {
    let mut action = MaybeUninit::<sigaction>::zeroed();
    let read = unsafe { libc::sigaction(signal, null(), action.as_mut_ptr()) };
    (read == 0).then(|| unsafe { action.assume_init() })
}

/// While it lives, SIGINT, SIGHUP and SIGQUIT go to the group of the program first and then do to
/// this process what they did before. One program at a time: a second caller waits.
pub struct Forwarding {
    before: Vec<(c_int, sigaction)>,
    _one: MutexGuard<'static, ()>,
}

impl Forwarding {
    /// Begins before the program is started: a signal that comes until [`Forwarding::to`] is kept.
    pub fn new() -> Forwarding {
        let one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let mut before = Vec::new();
        for (i, signal) in SIGNALS.into_iter().enumerate() {
            let Some(was) = current(signal).filter(|a| a.sa_sigaction != libc::SIG_IGN) else {
                continue;
            };
            BEFORE[i].store(was.sa_sigaction, SeqCst);
            BEFORE_WITH_INFO[i].store(was.sa_flags & libc::SA_SIGINFO != 0, SeqCst);
            before.push((signal, was));
        }
        let forwarding = Forwarding { before, _one: one };
        forwarding.install();
        forwarding
    }

    /// The program runs as the leader of the process group `group`.
    pub fn to(&self, group: pid_t) {
        GROUP.store(group, SeqCst);
        let kept = PENDING.swap(0, SeqCst);
        if kept != 0 {
            unsafe { libc::killpg(group, kept) };
            self.restore();
            unsafe { libc::raise(kept) };
            self.install();
        }
    }

    fn install(&self) {
        for (signal, _) in &self.before {
            unsafe {
                let mut action = MaybeUninit::<sigaction>::zeroed().assume_init();
                action.sa_sigaction = ours();
                action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                libc::sigaction(*signal, &action, null_mut());
            }
        }
    }

    fn restore(&self) {
        for (signal, before) in &self.before {
            if current(*signal).is_some_and(|a| a.sa_sigaction == ours()) {
                unsafe { libc::sigaction(*signal, before, null_mut()) };
            }
        }
    }
}

impl Drop for Forwarding {
    fn drop(&mut self) {
        self.restore();
        GROUP.store(0, SeqCst);
        let kept = PENDING.swap(0, SeqCst);
        if kept != 0 {
            unsafe { libc::raise(kept) };
        }
    }
}
