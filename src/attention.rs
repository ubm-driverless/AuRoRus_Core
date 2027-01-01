//! What lets an executor sleep until something concerns it: one [`Attention`]
//! per executor, rung by every topic it subscribed to, by a stop, and - for an
//! [`crate::Algorithm`] - by its turn beginning or ending.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// The run/stop flags a [`crate::Captain`] and every [`Attention`] share.
pub(crate) struct RunFlags {
    all: AtomicBool,
    /// One flag per possible executor id - indexed directly, so the check every
    /// executor makes in its loop stays lock-free.
    each: Box<[AtomicBool]>,
}

impl RunFlags {
    pub(crate) fn new() -> Self {
        Self {
            all: AtomicBool::new(true),
            each: (0..=u16::MAX).map(|_| AtomicBool::new(true)).collect(),
        }
    }

    pub(crate) fn is_running(&self, id: u16) -> bool {
        // Whoever sees that everything stops also sees what was written before that:
        // whether a restart was requested.
        self.all.load(Ordering::Acquire) && self.each[id as usize].load(Ordering::Relaxed)
    }

    pub(crate) fn stop_all(&self) {
        self.all.store(false, Ordering::Release);
    }

    pub(crate) fn stop(&self, id: u16) {
        self.each[id as usize].store(false, Ordering::Relaxed);
    }
}

/// No turn at all: what [`Attention::granted`] is while nobody granted one, and
/// [`Attention::serving`] while an algorithm stands by.
pub(crate) const NO_TURN: u64 = 0;
/// [`Attention::serving`] of whoever doesn't care about turns: an ordinary
/// executor, or an algorithm still preparing.
const HEEDLESS: u64 = u64::MAX;

/// See the [module docs](self).
pub struct Attention {
    id: u16,
    flags: Arc<RunFlags>,
    /// How many times it was rung. Read before looking for news, and slept on
    /// only while unchanged, so a ring between the two is never lost.
    rings: Mutex<u64>,
    rung: Condvar,
    /// The turn the orchestrator last granted, or [`NO_TURN`]. Only it writes it.
    granted: AtomicU64,
    /// The turn being served, [`NO_TURN`] or [`HEEDLESS`]. Only the executor
    /// itself writes it.
    serving: AtomicU64,
}

impl Attention {
    pub(crate) fn new(id: u16, flags: Arc<RunFlags>) -> Self {
        Self {
            id,
            flags,
            rings: Mutex::new(0),
            rung: Condvar::new(),
            granted: AtomicU64::new(NO_TURN),
            serving: AtomicU64::new(HEEDLESS),
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.flags.is_running(self.id)
    }

    pub(crate) fn granted(&self) -> u64 {
        self.granted.load(Ordering::SeqCst)
    }

    pub(crate) fn serving(&self) -> u64 {
        self.serving.load(Ordering::SeqCst)
    }

    /// Grants `turn` - or takes any back, with [`NO_TURN`].
    pub(crate) fn grant(&self, turn: u64) {
        self.granted.store(turn, Ordering::SeqCst);
        self.ring();
    }

    /// Starts serving `turn`, or standing by with [`NO_TURN`]. Returns whether
    /// it's still what is granted.
    ///
    /// Announced first and checked second, while the orchestrator takes a turn
    /// back first and looks who's serving second: whatever the timing, either
    /// this sees that the turn is gone, or the orchestrator sees it's served.
    pub(crate) fn serve(&self, turn: u64) -> bool {
        self.serving.store(turn, Ordering::SeqCst);
        self.granted() == turn
    }

    /// Stops caring about turns.
    pub(crate) fn heed_no_turns(&self) {
        self.serving.store(HEEDLESS, Ordering::SeqCst);
    }

    /// Whether to drop everything: the executor was stopped, or its turn isn't
    /// what it was any more.
    pub(crate) fn is_interrupted(&self) -> bool {
        if !self.is_running() {
            return true;
        }
        let serving = self.serving();
        serving != HEEDLESS && serving != self.granted()
    }

    /// Wakes whoever waits, to look for news.
    pub(crate) fn ring(&self) {
        *self.rings.lock().expect("Attention: lock poisoned") += 1;
        self.rung.notify_all();
    }

    /// Calls `look` now and after every ring, until it finds something, for up
    /// to `timeout` - or `None`. A timeout too long for the clock is forever.
    pub(crate) fn wait_until<R>(
        &self,
        timeout: Duration,
        mut look: impl FnMut() -> Option<R>,
    ) -> Option<R> {
        let deadline = Instant::now().checked_add(timeout);
        let rings = || self.rings.lock().expect("Attention: lock poisoned");
        loop {
            let seen = *rings();
            if let Some(found) = look() {
                return Some(found);
            }
            // Only once more after the deadline, never less than once.
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return None;
            }
            let guard = rings();
            match deadline {
                Some(deadline) => drop(
                    self.rung
                        .wait_timeout_while(
                            guard,
                            deadline.saturating_duration_since(Instant::now()),
                            |rings| *rings == seen,
                        )
                        .expect("Attention: lock poisoned"),
                ),
                None => drop(
                    self.rung
                        .wait_while(guard, |rings| *rings == seen)
                        .expect("Attention: lock poisoned"),
                ),
            }
        }
    }
}

/// Whom a topic rings on every write.
#[derive(Default)]
pub(crate) struct Listeners(Mutex<Vec<Weak<Attention>>>);

impl Listeners {
    /// Rings `attention` from now on. Once is enough, however often it's added.
    pub(crate) fn add(&self, attention: &Arc<Attention>) {
        let mut listeners = self.0.lock().expect("Listeners: lock poisoned");
        listeners.retain(|listener| listener.strong_count() > 0);
        let known = listeners
            .iter()
            .any(|listener| std::ptr::eq(listener.as_ptr(), Arc::as_ptr(attention)));
        if !known {
            listeners.push(Arc::downgrade(attention));
        }
    }

    pub(crate) fn ring(&self) {
        for listener in self.0.lock().expect("Listeners: lock poisoned").iter() {
            if let Some(attention) = listener.upgrade() {
                attention.ring();
            }
        }
    }
}
