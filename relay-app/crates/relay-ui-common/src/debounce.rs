use cpui::Waker;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

struct DebounceTimerState {
    deadline: Option<Instant>,
    on_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    shutdown: bool,
}

/// Reusable single-thread debounce timer that coalesces rapid schedule updates
/// into a single wake at the latest deadline, avoiding per-keystroke OS threads.
pub struct SearchDebounceTimer {
    state: Arc<(Mutex<DebounceTimerState>, Condvar)>,
    thread_started: bool,
}

impl Default for SearchDebounceTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchDebounceTimer {
    pub fn new() -> Self {
        Self {
            state: Arc::new((
                Mutex::new(DebounceTimerState {
                    deadline: None,
                    on_wake: None,
                    shutdown: false,
                }),
                Condvar::new(),
            )),
            thread_started: false,
        }
    }

    pub fn schedule(&mut self, deadline: Instant, waker: Waker) {
        self.schedule_callback(deadline, Arc::new(move || waker.wake()));
    }

    pub fn schedule_callback(&mut self, deadline: Instant, on_wake: Arc<dyn Fn() + Send + Sync>) {
        if !self.thread_started {
            let state = Arc::clone(&self.state);
            if std::thread::Builder::new()
                .name("search-debounce-timer".to_string())
                .spawn(move || {
                    let (lock, cvar) = &*state;
                    let mut guard = match lock.lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    loop {
                        if guard.shutdown {
                            break;
                        }
                        let Some(target) = guard.deadline else {
                            guard = match cvar.wait(guard) {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            continue;
                        };
                        let now = Instant::now();
                        if now >= target {
                            guard.deadline = None;
                            let cb = guard.on_wake.clone();
                            drop(guard);
                            if let Some(wake) = cb {
                                wake();
                            }
                            guard = match lock.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                        } else {
                            let wait = target.saturating_duration_since(now);
                            guard = match cvar.wait_timeout(guard, wait) {
                                Ok((g, _)) => g,
                                Err(e) => e.into_inner().0,
                            };
                        }
                    }
                })
                .is_ok()
            {
                self.thread_started = true;
            }
        }

        let (lock, cvar) = &*self.state;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        guard.deadline = Some(deadline);
        guard.on_wake = Some(on_wake);
        cvar.notify_one();
    }

    pub fn cancel(&self) {
        let (lock, cvar) = &*self.state;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        if guard.deadline.take().is_some() {
            cvar.notify_one();
        }
    }
}

impl Drop for SearchDebounceTimer {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        guard.shutdown = true;
        guard.deadline = None;
        guard.on_wake = None;
        cvar.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn coalesces_rapid_schedules_into_single_wake_on_one_thread() {
        let mut timer = SearchDebounceTimer::new();
        assert!(!timer.thread_started);

        let wakes = Arc::new(AtomicUsize::new(0));
        for _ in 0..5 {
            let w = Arc::clone(&wakes);
            timer.schedule_callback(
                Instant::now() + Duration::from_millis(70),
                Arc::new(move || {
                    w.fetch_add(1, Ordering::SeqCst);
                }),
            );
            assert!(timer.thread_started);
            std::thread::sleep(Duration::from_millis(12));
        }

        // Before the final 70ms deadline expires, no wake should have fired yet
        assert_eq!(wakes.load(Ordering::SeqCst), 0);

        // Wait for the single coalesced wake
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while wakes.load(Ordering::SeqCst) == 0 && Instant::now() < wait_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        // Ensure no extra spurious wakes arrive afterward
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancel_suppresses_pending_wake() {
        let mut timer = SearchDebounceTimer::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = Arc::clone(&wakes);
        timer.schedule_callback(
            Instant::now() + Duration::from_millis(60),
            Arc::new(move || {
                w.fetch_add(1, Ordering::SeqCst);
            }),
        );
        timer.cancel();
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
    }
}
