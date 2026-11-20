//! A folder that is slow to re-list and changes all the time (a browser's
//! disk cache: 150,000 files, several writes a second) would keep the index's
//! applier listing it without pause: a whole core, and the index write-locked
//! a quarter of the time, which stalls everything that reads it (opening a
//! folder asks the index for its sizes).
//!
//! So each re-list is timed, and a folder that was slow rests for a multiple
//! of what it cost before it is listed again. A change to it meanwhile is
//! only owed: it is applied once when the rest ends. Quick folders, nearly
//! all of them, never rest.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// A re-list quicker than this never earns a rest.
const SLOW: Duration = Duration::from_millis(15);
/// A slow folder rests this many times what its re-list cost: at most about
/// 2% of a core however often it changes.
const REST_FOR: u32 = 50;
const LONGEST: Duration = Duration::from_secs(30);

struct Rest {
    until: Instant,
    /// A change that waits: whether it asked for the subfolders too, and the
    /// id of the first event that waits.
    owed: Option<(bool, u64)>,
}

#[derive(Default)]
pub(crate) struct Rests(HashMap<Vec<u8>, Rest>);

impl Rests {
    /// The folders whose rest is over with a change owed, to list now.
    pub(crate) fn due(&mut self, now: Instant) -> Vec<(Vec<u8>, bool)> {
        let mut due = Vec::new();
        self.0.retain(|path, rest| {
            if rest.until > now {
                return true;
            }
            if let Some((recursive, _)) = rest.owed {
                due.push((path.clone(), recursive));
            }
            false
        });
        due
    }

    /// A change to `path` arrived as event `id`: whether it waits. Call
    /// after [`Rests::due`], which forgets the folders done resting.
    pub(crate) fn holds(&mut self, path: &[u8], recursive: bool, id: u64) -> bool {
        let Some(rest) = self.0.get_mut(path) else {
            return false;
        };
        let (subfolders, first) = rest.owed.get_or_insert((recursive, id));
        *subfolders |= recursive;
        *first = (*first).min(id);
        true
    }

    /// A re-list of `path` is about to start: false when it is resting or
    /// already being listed, and then it must not start. Being listed counts
    /// as resting from this moment, or every change arriving while a slow
    /// folder is being listed would start another listing of it beside the
    /// first: dozens at once, each slowing the others, none finishing.
    /// Follow with [`Rests::timed`].
    pub(crate) fn begin(&mut self, path: &[u8], now: Instant) -> bool {
        if self.0.get(path).is_some_and(|rest| rest.until > now) {
            return false;
        }
        let owed = self.0.remove(path).and_then(|rest| rest.owed);
        self.0.insert(path.to_vec(), Rest { until: now + LONGEST, owed });
        true
    }

    /// The re-list of `path` begun with [`Rests::begin`] is done and took
    /// `cost`: slow, it rests; quick, it is free again. A change noted while
    /// it was being listed stays owed either way.
    pub(crate) fn timed(&mut self, path: &[u8], cost: Duration, now: Instant) {
        let owed = self.0.remove(path).and_then(|rest| rest.owed);
        let slow = cost >= SLOW;
        if slow || owed.is_some() {
            let until = if slow { now + (cost * REST_FOR).min(LONGEST) } else { now };
            self.0.insert(path.to_vec(), Rest { until, owed });
        }
    }

    /// The first event still owed to a resting folder: nothing from it on
    /// counts as applied yet.
    pub(crate) fn owed_from(&self) -> Option<u64> {
        self.0.values().filter_map(|rest| rest.owed.map(|(_, first)| first)).min()
    }

    /// When the next owed folder is due.
    pub(crate) fn next_due(&self) -> Option<Instant> {
        self.0.values().filter(|rest| rest.owed.is_some()).map(|rest| rest.until).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quick_folder_never_rests() {
        let (mut rests, now) = (Rests::default(), Instant::now());
        rests.timed(b"/quick", Duration::from_millis(2), now);
        assert!(!rests.holds(b"/quick", false, 7));
        assert_eq!(rests.owed_from(), None);
    }

    #[test]
    fn a_slow_folder_rests_and_is_listed_once_when_due() {
        let (mut rests, now) = (Rests::default(), Instant::now());
        rests.timed(b"/cache", Duration::from_millis(200), now);
        // Three changes while it rests: owed, from the first of them.
        assert!(rests.holds(b"/cache", false, 12));
        assert!(rests.holds(b"/cache", true, 15));
        assert!(rests.holds(b"/cache", false, 11));
        assert_eq!(rests.owed_from(), Some(11));
        assert_eq!(rests.next_due(), Some(now + Duration::from_secs(10)));
        assert!(rests.due(now + Duration::from_secs(9)).is_empty());
        // Due once, with the subfolders one of the changes asked for.
        assert_eq!(rests.due(now + Duration::from_secs(10)), vec![(b"/cache".to_vec(), true)]);
        assert_eq!(rests.owed_from(), None);
        assert!(!rests.holds(b"/cache", false, 20));
    }

    #[test]
    fn a_folder_being_listed_is_not_listed_again_beside_it() {
        let (mut rests, now) = (Rests::default(), Instant::now());
        assert!(rests.begin(b"/cache", now));
        // Asked again while the first listing runs: no, and a change that
        // arrives meanwhile is owed.
        assert!(!rests.begin(b"/cache", now + Duration::from_millis(40)));
        assert!(rests.holds(b"/cache", false, 9));
        // It was slow: it rests, still owing that change.
        rests.timed(b"/cache", Duration::from_millis(100), now + Duration::from_millis(100));
        assert!(!rests.begin(b"/cache", now + Duration::from_secs(1)));
        assert_eq!(rests.owed_from(), Some(9));
        assert_eq!(rests.due(now + Duration::from_secs(6)), vec![(b"/cache".to_vec(), false)]);
        assert!(rests.begin(b"/cache", now + Duration::from_secs(6)));
    }

    #[test]
    fn a_quick_listing_frees_the_folder_at_once() {
        let (mut rests, now) = (Rests::default(), Instant::now());
        assert!(rests.begin(b"/quick", now));
        rests.timed(b"/quick", Duration::from_millis(1), now);
        assert!(rests.begin(b"/quick", now));
        // A change noted during a quick listing is due right away.
        assert!(rests.holds(b"/quick", false, 4));
        rests.timed(b"/quick", Duration::from_millis(1), now);
        assert_eq!(rests.due(now), vec![(b"/quick".to_vec(), false)]);
    }

    #[test]
    fn a_rest_without_changes_just_ends() {
        let (mut rests, now) = (Rests::default(), Instant::now());
        rests.timed(b"/cache", Duration::from_secs(10), now);
        assert_eq!(rests.next_due(), None);
        // Capped: ten seconds of listing does not earn eight minutes of rest.
        assert!(rests.due(now + LONGEST).is_empty());
        assert!(!rests.holds(b"/cache", false, 3));
    }
}
