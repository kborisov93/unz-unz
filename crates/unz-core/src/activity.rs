//! The activity log the app shows: the latest messages of this library's logging.
//!
//! The app's logger hands every `unz_core` message to [`record`]; the overview
//! reads [`recent`]. A global list is fine here: there's one per running program,
//! and it's only ever appended to and read.

use std::collections::VecDeque;
use std::sync::Mutex;

use chrono::NaiveDateTime;

const KEEP: usize = 300;

#[derive(Debug, Clone)]
pub struct Entry {
    pub at: NaiveDateTime,
    pub message: String,
    /// A warning or an error.
    pub problem: bool,
}

// `Mutex::new` is a `const fn`, so the list needs no lazy setup
static LOG: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

pub fn record(message: String, problem: bool) {
    let mut log = LOG.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    log.push_front(Entry {
        at: crate::db::now(),
        message,
        problem,
    });
    log.truncate(KEEP);
}

/// Newest first.
pub fn recent(limit: usize) -> Vec<Entry> {
    let log = LOG.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    log.iter().take(limit).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_and_bounded() {
        for i in 0..KEEP + 5 {
            record(format!("m{i}"), i % 2 == 0);
        }
        let last = recent(2);
        assert_eq!(last[0].message, format!("m{}", KEEP + 4));
        assert!(last[0].problem && !last[1].problem);
        assert_eq!(recent(usize::MAX).len(), KEEP);
    }
}
