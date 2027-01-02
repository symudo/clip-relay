use cpui::Waker;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Shared debounce window before dispatching async full-text search queries.
pub const SEARCH_DEBOUNCE_WINDOW: Duration = Duration::from_millis(175);

/// Explicit state transition returned by [`SearchDebounceController::sync_at`]
/// and [`SearchDebounceController::flush_if_due`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchSyncOutcome {
    /// No state change and no search dispatch needed.
    Idle,
    /// Search query became empty after previously having a dispatched query or cached matches.
    Cleared,
    /// A new debounced search was scheduled; caller should invalidate stale cached matches.
    Scheduled,
    /// Debounce window elapsed; caller should invalidate cached matches and dispatch async search.
    Dispatch { seq: u64, query: String },
}

/// Shared search debounce state machine encapsulating query coalescing,
/// deadline scheduling, sequence numbering, and timer cancellation.
pub struct SearchDebounceController {
    last_dispatched_search: String,
    pending_search_query: Option<String>,
    pending_search_deadline: Option<Instant>,
    search_debounce_timer: SearchDebounceTimer,
    search_seq: u64,
}

impl Default for SearchDebounceController {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchDebounceController {
    pub fn new() -> Self {
        Self {
            last_dispatched_search: String::new(),
            pending_search_query: None,
            pending_search_deadline: None,
            search_debounce_timer: SearchDebounceTimer::new(),
            search_seq: 0,
        }
    }

    pub fn seq(&self) -> u64 {
        self.search_seq
    }

    pub fn last_dispatched(&self) -> &str {
        &self.last_dispatched_search
    }

    pub fn pending_query(&self) -> Option<&str> {
        self.pending_search_query.as_deref()
    }

    pub fn pending_deadline(&self) -> Option<Instant> {
        self.pending_search_deadline
    }

    pub fn has_pending(&self) -> bool {
        self.pending_search_deadline.is_some()
    }

    /// Immediately cancel any pending debounce timer and advance the sequence number,
    /// returning `Some((seq, trimmed_query))` if the trimmed query is non-empty.
    pub fn dispatch(&mut self, raw_query: &str) -> Option<(u64, String)> {
        let trimmed = raw_query.trim().to_string();
        self.pending_search_query = None;
        self.pending_search_deadline = None;
        self.search_debounce_timer.cancel();
        self.last_dispatched_search = trimmed.clone();
        self.search_seq = self.search_seq.wrapping_add(1);
        if trimmed.is_empty() {
            None
        } else {
            Some((self.search_seq, trimmed))
        }
    }

    /// Synchronize the controller with the current raw search query at timestamp `now`.
    pub fn sync_at(
        &mut self,
        raw_query: &str,
        has_cached_matches: bool,
        now: Instant,
        waker: Option<Waker>,
    ) -> SearchSyncOutcome {
        let trimmed = raw_query.trim().to_string();
        if trimmed.is_empty() {
            self.pending_search_query = None;
            self.pending_search_deadline = None;
            self.search_debounce_timer.cancel();
            if !self.last_dispatched_search.is_empty() || has_cached_matches {
                self.last_dispatched_search.clear();
                self.search_seq = self.search_seq.wrapping_add(1);
                return SearchSyncOutcome::Cleared;
            }
            return SearchSyncOutcome::Idle;
        }
        if trimmed == self.last_dispatched_search {
            if self.pending_search_query.is_none() || has_cached_matches {
                self.pending_search_query = None;
                self.pending_search_deadline = None;
                self.search_debounce_timer.cancel();
                return SearchSyncOutcome::Idle;
            }
            self.last_dispatched_search.clear();
        }
        if self.pending_search_query.as_deref() != Some(trimmed.as_str()) {
            let deadline = now + SEARCH_DEBOUNCE_WINDOW;
            self.pending_search_query = Some(trimmed);
            self.pending_search_deadline = Some(deadline);
            if let Some(waker) = waker {
                self.search_debounce_timer.schedule(deadline, waker);
            }
            return SearchSyncOutcome::Scheduled;
        }
        if self
            .pending_search_deadline
            .map(|deadline| now >= deadline)
            .unwrap_or(false)
        {
            if let Some((seq, query)) = self.dispatch(raw_query) {
                return SearchSyncOutcome::Dispatch { seq, query };
            }
        }
        SearchSyncOutcome::Idle
    }

    /// Flush a pending debounced search if a deadline is currently armed and due.
    pub fn flush_if_due(
        &mut self,
        raw_query: &str,
        has_cached_matches: bool,
        now: Instant,
        waker: Option<Waker>,
    ) -> SearchSyncOutcome {
        if self.pending_search_deadline.is_some() {
            self.sync_at(raw_query, has_cached_matches, now, waker)
        } else {
            SearchSyncOutcome::Idle
        }
    }

    /// Clear dispatched and pending state, cancel any pending timer, and invalidate in-flight results.
    pub fn reset(&mut self) {
        self.last_dispatched_search.clear();
        self.pending_search_query = None;
        self.pending_search_deadline = None;
        self.search_debounce_timer.cancel();
        self.search_seq = self.search_seq.wrapping_add(1);
    }
}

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

    #[test]
    fn controller_coalesces_dispatches_clears_and_resets() {
        let mut ctrl = SearchDebounceController::new();
        let t0 = Instant::now();

        // Empty query when idle is a no-op
        assert_eq!(ctrl.sync_at("   ", false, t0, None), SearchSyncOutcome::Idle);
        assert_eq!(ctrl.seq(), 0);
        assert!(!ctrl.has_pending());

        // Rapid edits coalesce and postpone deadline
        assert_eq!(
            ctrl.sync_at("in", false, t0, None),
            SearchSyncOutcome::Scheduled
        );
        assert_eq!(ctrl.pending_query(), Some("in"));
        assert_eq!(ctrl.pending_deadline(), Some(t0 + SEARCH_DEBOUNCE_WINDOW));

        let t1 = t0 + Duration::from_millis(50);
        assert_eq!(
            ctrl.sync_at("invoice", false, t1, None),
            SearchSyncOutcome::Scheduled
        );
        assert_eq!(ctrl.pending_query(), Some("invoice"));
        assert_eq!(ctrl.pending_deadline(), Some(t1 + SEARCH_DEBOUNCE_WINDOW));

        // Before deadline expires, flush_if_due remains Idle
        assert_eq!(
            ctrl.flush_if_due("invoice", false, t1 + Duration::from_millis(100), None),
            SearchSyncOutcome::Idle
        );
        assert_eq!(ctrl.seq(), 0);

        // Once deadline elapses, flush_if_due dispatches
        assert_eq!(
            ctrl.flush_if_due(" invoice ", false, t1 + SEARCH_DEBOUNCE_WINDOW, None),
            SearchSyncOutcome::Dispatch {
                seq: 1,
                query: "invoice".to_string(),
            }
        );
        assert_eq!(ctrl.seq(), 1);
        assert_eq!(ctrl.last_dispatched(), "invoice");
        assert!(!ctrl.has_pending());

        // Same query as last_dispatched is Idle
        assert_eq!(
            ctrl.sync_at("invoice", true, t1 + Duration::from_millis(200), None),
            SearchSyncOutcome::Idle
        );

        // Clearing query emits Cleared and advances seq
        assert_eq!(
            ctrl.sync_at("", true, t1 + Duration::from_millis(210), None),
            SearchSyncOutcome::Cleared
        );
        assert_eq!(ctrl.seq(), 2);
        assert!(ctrl.last_dispatched().is_empty());

        // Direct dispatch trims and advances seq; empty returns None
        assert_eq!(
            ctrl.dispatch("  direct "),
            Some((3, "direct".to_string()))
        );
        assert_eq!(ctrl.dispatch("   "), None);
        assert_eq!(ctrl.seq(), 4);

        // Reset clears pending/dispatched state and advances seq
        assert_eq!(
            ctrl.sync_at("pending", false, t1 + Duration::from_millis(220), None),
            SearchSyncOutcome::Scheduled
        );
        ctrl.reset();
        assert_eq!(ctrl.seq(), 5);
        assert!(ctrl.last_dispatched().is_empty());
        assert!(ctrl.pending_query().is_none());
        assert!(ctrl.pending_deadline().is_none());
    }

    #[test]
    fn controller_reschedules_after_edit_and_backspace_when_cache_was_cleared() {
        let mut ctrl = SearchDebounceController::new();
        let t0 = Instant::now();

        assert_eq!(
            ctrl.sync_at("invoice", false, t0, None),
            SearchSyncOutcome::Scheduled
        );
        let t1 = t0 + SEARCH_DEBOUNCE_WINDOW;
        assert_eq!(
            ctrl.flush_if_due("invoice", false, t1, None),
            SearchSyncOutcome::Dispatch {
                seq: 1,
                query: "invoice".to_string(),
            }
        );

        // While the dispatched search is still in flight (no pending edit, no cached matches),
        // subsequent syncs for the same query must stay Idle without re-scheduling.
        let t2 = t1 + Duration::from_millis(20);
        assert_eq!(ctrl.sync_at("invoice", false, t2, None), SearchSyncOutcome::Idle);
        assert!(!ctrl.has_pending());
        assert_eq!(ctrl.last_dispatched(), "invoice");

        // User edits the query; caller clears cached matches on Scheduled.
        let t3 = t2 + Duration::from_millis(20);
        assert_eq!(
            ctrl.sync_at("invoicex", true, t3, None),
            SearchSyncOutcome::Scheduled
        );
        assert_eq!(ctrl.pending_query(), Some("invoicex"));

        // User backspaces back to "invoice" within the debounce window after cache was cleared.
        // Controller must re-schedule "invoice" instead of returning Idle.
        let t4 = t3 + Duration::from_millis(40);
        assert_eq!(
            ctrl.sync_at("invoice", false, t4, None),
            SearchSyncOutcome::Scheduled
        );
        assert_eq!(ctrl.pending_query(), Some("invoice"));
        assert_eq!(ctrl.pending_deadline(), Some(t4 + SEARCH_DEBOUNCE_WINDOW));
        assert!(ctrl.last_dispatched().is_empty());

        // Before the new debounce deadline, sync remains Idle.
        assert_eq!(
            ctrl.flush_if_due("invoice", false, t4 + Duration::from_millis(100), None),
            SearchSyncOutcome::Idle
        );
        assert_eq!(ctrl.seq(), 1);

        // Once the new debounce deadline elapses, "invoice" dispatches again with a new seq.
        let t5 = t4 + SEARCH_DEBOUNCE_WINDOW;
        assert_eq!(
            ctrl.flush_if_due("invoice", false, t5, None),
            SearchSyncOutcome::Dispatch {
                seq: 2,
                query: "invoice".to_string(),
            }
        );
        assert_eq!(ctrl.seq(), 2);
        assert_eq!(ctrl.last_dispatched(), "invoice");
        assert!(!ctrl.has_pending());

        // If a caller still has cached matches when backspacing back to the dispatched query,
        // the pending edit is cancelled and sync returns Idle.
        let t6 = t5 + Duration::from_millis(20);
        assert_eq!(
            ctrl.sync_at("invoicey", true, t6, None),
            SearchSyncOutcome::Scheduled
        );
        assert_eq!(
            ctrl.sync_at("invoice", true, t6 + Duration::from_millis(20), None),
            SearchSyncOutcome::Idle
        );
        assert!(!ctrl.has_pending());
        assert_eq!(ctrl.last_dispatched(), "invoice");
    }
}
