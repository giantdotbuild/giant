//! Ctrl-C handling.
//!
//! Piped tasks run in their own process group, so the terminal's SIGINT only
//! reaches giant, which then interrupts each group (the whole process tree,
//! not just the shell). New tasks stop starting; a second Ctrl-C kills the
//! groups and exits.
//!
//! A task attached to the terminal (one task alone, or `interactive`) stays in
//! giant's group and receives Ctrl-C itself; giant ignores the signal while it
//! runs, so a REPL or dev server decides what Ctrl-C means.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static FOREGROUND: AtomicUsize = AtomicUsize::new(0);
static GROUPS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

pub fn set_interrupted() {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub fn install() {
    let _ = ctrlc::set_handler(|| {
        if FOREGROUND.load(Ordering::Relaxed) > 0 {
            return;
        }
        if INTERRUPTED.swap(true, Ordering::Relaxed) {
            signal_groups(Signal::Kill);
            std::process::exit(130);
        }
        signal_groups(Signal::Interrupt);
    });
}

/// Run `f` with a task attached to the terminal.
pub fn foreground<T>(f: impl FnOnce() -> T) -> T {
    FOREGROUND.fetch_add(1, Ordering::Relaxed);
    let out = f();
    FOREGROUND.fetch_sub(1, Ordering::Relaxed);
    out
}

/// Track a process group (by leader pid) while `f` runs.
pub fn with_group<T>(pid: u32, f: impl FnOnce() -> T) -> T {
    GROUPS.lock().unwrap().push(pid);
    // A Ctrl-C that landed between spawn and registration still applies.
    if interrupted() {
        send(pid, Signal::Interrupt);
    }
    let out = f();
    GROUPS.lock().unwrap().retain(|p| *p != pid);
    out
}

#[derive(Clone, Copy)]
enum Signal {
    Interrupt,
    Kill,
}

fn signal_groups(sig: Signal) {
    for &pid in GROUPS.lock().unwrap().iter() {
        send(pid, sig);
    }
}

#[cfg(unix)]
fn send(pid: u32, sig: Signal) {
    let sig = match sig {
        Signal::Interrupt => libc::SIGINT,
        Signal::Kill => libc::SIGKILL,
    };
    // SAFETY: kill(2) has no memory-safety preconditions; a negative pid
    // addresses the process group.
    unsafe {
        libc::kill(-(pid as libc::pid_t), sig);
    }
}

#[cfg(not(unix))]
fn send(_: u32, _: Signal) {}

/// Put a command's process in its own group (piped tasks only).
pub fn own_group(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
}

/// Did the process die from SIGINT?
pub fn killed_by_interrupt(status: &std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::process::ExitStatusExt::signal(status) == Some(libc::SIGINT) || status.code() == Some(130)
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        false
    }
}
