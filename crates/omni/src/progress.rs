//! What a long task reports to its caller, and how the caller stops it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Asked from another thread; the task looks at it between two pieces of work.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn set(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    pub fn check(&self) -> Result<(), Cancelled> {
        if self.is_set() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("annulé")
    }
}
impl std::error::Error for Cancelled {}

/// True when an error only says that the caller asked to stop.
pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Cancelled>().is_some()
}

pub type Say<'a> = &'a (dyn Fn(&str) + Sync);
pub type Count<'a> = &'a (dyn Fn(u64, u64) + Sync);

#[derive(Clone)]
pub struct Task<'a> {
    pub say: Say<'a>,
    /// (name, number of items): a new step begins, `count` follows it from now on.
    pub stage: &'a (dyn Fn(&str, u64) + Sync),
    /// (done, total)
    pub count: Count<'a>,
    pub cancel: Cancel,
}

pub fn quiet() -> Task<'static> {
    Task {
        say: &|_| {},
        stage: &|_, _| {},
        count: &|_, _| {},
        cancel: Cancel::default(),
    }
}
