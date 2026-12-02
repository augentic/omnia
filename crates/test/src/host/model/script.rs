//! The FIFO of turns behind [`ScriptedModel`](super::ScriptedModel).
//!
//! A request that finds the queue exhausted is recorded as an overrun, so
//! the test still fails at `assert_exhausted` or when the last handle
//! drops. Clones share one queue, so a scenario and the backend it hands to
//! the runtime observe the same state.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::{fmt, thread};

pub struct Script<Req, Turn> {
    inner: Arc<Inner<Req, Turn>>,
}

impl<Req, Turn> Script<Req, Turn> {
    pub fn new(turns: impl IntoIterator<Item = Turn>) -> Self {
        Self {
            inner: Arc::new(Inner {
                turns: Mutex::new(turns.into_iter().collect()),
                seen: Mutex::new(Vec::new()),
                fallback: OnceLock::new(),
                overruns: AtomicUsize::new(0),
                checked: AtomicBool::new(false),
            }),
        }
    }

    pub fn then(self, fallback: impl Fn() -> Turn + Send + Sync + 'static) -> Self {
        assert!(
            self.inner.fallback.set(Box::new(fallback)).is_ok(),
            "script already has a fallback"
        );
        self
    }

    #[track_caller]
    pub fn edit(self, index: usize, edit: impl FnOnce(&mut Turn)) -> Self {
        let mut turns = self.inner.turns.lock().expect("script lock");
        let len = turns.len();
        let turn = turns
            .get_mut(index)
            .unwrap_or_else(|| panic!("no scripted turn at index {index} ({len} scripted)"));
        edit(turn);
        drop(turns);
        self
    }

    // `None` once the script is exhausted and no fallback was set
    pub fn try_next(&self, request: Req) -> Option<Turn> {
        self.inner.seen.lock().expect("seen lock").push(request);
        let popped = self.inner.turns.lock().expect("script lock").pop_front();
        let turn = popped.or_else(|| self.inner.fallback.get().map(|fallback| fallback()));
        if turn.is_none() {
            self.inner.overruns.fetch_add(1, Ordering::SeqCst);
        }
        turn
    }

    pub fn seen(&self) -> Vec<Req>
    where
        Req: Clone,
    {
        self.inner.seen.lock().expect("seen lock").clone()
    }

    pub fn remaining(&self) -> usize {
        self.inner.turns.lock().expect("script lock").len()
    }

    fn overruns(&self) -> usize {
        self.inner.overruns.load(Ordering::SeqCst)
    }

    #[track_caller]
    pub fn assert_exhausted(&self) {
        self.inner.checked.store(true, Ordering::SeqCst);
        let left = self.remaining();
        let overruns = self.overruns();
        assert!(
            left == 0 && overruns == 0,
            "script has {left} unconsumed turn(s) and {overruns} request(s) past the end"
        );
    }
}

impl<Req, Turn> Clone for Script<Req, Turn> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<Req, Turn> fmt::Debug for Script<Req, Turn> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Script")
            .field("remaining", &self.remaining())
            .field("seen", &self.inner.seen.lock().map_or(0, |seen| seen.len()))
            .field("overruns", &self.overruns())
            .field("soft", &self.inner.fallback.get().is_some())
            .finish()
    }
}

struct Inner<Req, Turn> {
    turns: Mutex<VecDeque<Turn>>,
    seen: Mutex<Vec<Req>>,
    fallback: OnceLock<Fallback<Turn>>,
    // requests that found the script exhausted with no fallback
    overruns: AtomicUsize,
    // Set once `assert_exhausted` has reported, so the drop check does not
    // fail the same test a second time.
    checked: AtomicBool,
}

// The last handle dropping with turns left or overruns is a forgotten
// assertion. A panic already unwinding must not be masked, since a panic
// during unwinding aborts the process.
impl<Req, Turn> Drop for Inner<Req, Turn> {
    fn drop(&mut self) {
        if thread::panicking() || self.checked.load(Ordering::SeqCst) {
            return;
        }
        let left = self.turns.get_mut().map_or(0, |turns| turns.len());
        let overruns = self.overruns.load(Ordering::SeqCst);
        assert!(
            left == 0 && overruns == 0,
            "script dropped with {left} unconsumed turn(s) and {overruns} request(s) past the \
             end; assert_exhausted() names them earlier"
        );
    }
}

type Fallback<Turn> = Box<dyn Fn() -> Turn + Send + Sync>;
