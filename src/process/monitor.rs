//! Independent liveness for one research worker, including synchronous nested Pi calls.
use std::{
    cell::OnceCell,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

thread_local! {static CURRENT: OnceCell<Monitor> = const { OnceCell::new() };}

struct State {
    last: Instant,
    groups: Vec<libc::pid_t>,
    cancelled: bool,
}
#[derive(Clone)]
pub(crate) struct Monitor {
    start: Instant,
    state: Arc<Mutex<State>>,
}

impl Monitor {
    pub(crate) fn new() -> Self {
        let start = Instant::now();
        Self {
            start,
            state: Arc::new(Mutex::new(State {
                last: start,
                groups: Vec::new(),
                cancelled: false,
            })),
        }
    }
    // Each queue worker owns a fresh OS thread for a single assignment.
    pub(crate) fn attach(self) {
        CURRENT.with(|slot| assert!(slot.set(self).is_ok()));
    }
    pub(crate) fn expired(&self, total: Duration, idle: Duration) -> bool {
        self.start.elapsed() >= total || self.state.lock().unwrap().last.elapsed() >= idle
    }
    pub(crate) fn cancel(&self) {
        let mut state = self.state.lock().unwrap();
        state.cancelled = true;
        for &pid in &state.groups {
            kill_group(pid);
        }
    }
}

pub(crate) fn progress() {
    CURRENT.with(|slot| {
        if let Some(m) = slot.get() {
            m.state.lock().unwrap().last = Instant::now();
        }
    });
}

fn kill_group(pid: libc::pid_t) {
    // SAFETY: registration only covers ChildGroup's RPC pump. Its leader is
    // not reaped until after removal under the same mutex, preventing PID reuse.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
}

pub(crate) struct Registration(Monitor, libc::pid_t);
pub(crate) fn register(child: &std::process::Child) -> Option<Registration> {
    let monitor = CURRENT.with(|slot| slot.get().cloned())?;
    let pid = child.id() as libc::pid_t;
    {
        let mut state = monitor.state.lock().unwrap();
        state.groups.push(pid);
        if state.cancelled {
            kill_group(pid);
        }
    }
    Some(Registration(monitor, pid))
}
impl Drop for Registration {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap()
            .groups
            .retain(|&pid| pid != self.1);
    }
}
