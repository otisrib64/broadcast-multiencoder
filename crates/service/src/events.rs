//! The recent past of this process, for whoever asks through the API: every log line is an event.

use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::watch;

use crate::Level;

/// Hours of normal operation, and minutes of a destination that fails without pause.
const CAPACITY: usize = 2_000;
const DEFAULT_PAGE: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Grows by one with each event of the process, from 1.
    pub id: u64,
    /// Unix time.
    pub at_ms: u64,
    pub level: Level,
    #[serde(rename = "type")]
    pub kind: String,
    /// The program it is about, when the process looks after several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    pub details: Map<String, Value>,
}

/// Events after a given one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventPage {
    /// Another value means another run of the process, whose ids start again.
    pub run_id: u64,
    pub events: Vec<Arc<Event>>,
    /// Events after the requested one that are no longer kept.
    pub missed: u64,
    /// Pass it as `after` to continue.
    pub next_after: u64,
}

/// The query string of a request for events.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventQuery {
    pub after: u64,
    /// The `run_id` that `after` belongs to.
    pub run_id: Option<u64>,
    pub limit: Option<usize>,
}

impl EventQuery {
    pub fn read(&self, history: &EventHistory) -> EventPage {
        let limit = self.limit.unwrap_or(DEFAULT_PAGE).min(CAPACITY);
        history.page(self.after, self.run_id, limit)
    }
}

pub struct EventHistory {
    run_id: u64,
    kept: Mutex<VecDeque<Arc<Event>>>,
    latest: watch::Sender<u64>,
}

static HISTORY: LazyLock<EventHistory> = LazyLock::new(EventHistory::new);

/// The history that `log_event` writes to.
pub fn history() -> &'static EventHistory {
    &HISTORY
}

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl EventHistory {
    fn new() -> Self {
        Self {
            run_id: unix_ms(),
            kept: Mutex::default(),
            latest: watch::Sender::new(0),
        }
    }

    pub fn run_id(&self) -> u64 {
        self.run_id
    }

    /// Gives the event its id. Readers copy only pointers, so a media thread never waits for them.
    pub fn record(&self, mut event: Event) {
        let mut kept = self.lock();
        event.id = *self.latest.borrow() + 1;
        let id = event.id;
        if kept.len() == CAPACITY {
            kept.pop_front();
        }
        kept.push_back(Arc::new(event));
        self.latest.send_replace(id);
    }

    /// Up to `limit` events after `after`, oldest first. An `after` from another run starts over.
    pub fn page(&self, after: u64, run_id: Option<u64>, limit: usize) -> EventPage {
        let kept = self.lock();
        let latest = kept.back().map_or(0, |event| event.id);
        let is_same_run = run_id.is_none_or(|id| id == self.run_id);
        let after = if is_same_run && after <= latest {
            after
        } else {
            0
        };
        let first_kept = kept.front().map_or(latest + 1, |event| event.id);
        let missed = first_kept.saturating_sub(after + 1);
        let skip = (after + 1).saturating_sub(first_kept) as usize;
        let events: Vec<_> = kept.iter().skip(skip).take(limit).cloned().collect();
        EventPage {
            run_id: self.run_id,
            next_after: events.last().map_or(after + missed, |event| event.id),
            events,
            missed,
        }
    }

    /// Changes with every event.
    pub fn watch(&self) -> watch::Receiver<u64> {
        self.latest.subscribe()
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<Arc<Event>>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(count: usize) -> EventHistory {
        let history = EventHistory::new();
        for _ in 0..count {
            history.record(Event {
                id: 0,
                at_ms: 0,
                level: Level::Info,
                kind: "test".into(),
                program: None,
                details: Map::new(),
            });
        }
        history
    }

    fn ids(page: &EventPage) -> Vec<u64> {
        page.events.iter().map(|event| event.id).collect()
    }

    #[test]
    fn continues_where_the_reader_stopped() {
        let history = filled(5);
        let first = history.page(0, None, 3);
        assert_eq!(
            (ids(&first), first.missed, first.next_after),
            (vec![1, 2, 3], 0, 3)
        );
        let rest = history.page(3, Some(first.run_id), 3);
        assert_eq!((ids(&rest), rest.next_after), (vec![4, 5], 5));
        let nothing = history.page(5, Some(first.run_id), 3);
        assert_eq!((ids(&nothing), nothing.next_after), (vec![], 5));
    }

    #[test]
    fn tells_how_many_events_are_gone() {
        let history = filled(CAPACITY + 10);
        let page = history.page(4, None, 1);
        assert_eq!((ids(&page), page.missed), (vec![11], 6));
        assert_eq!(history.page(10, None, 1).missed, 0);
    }

    #[test]
    fn starts_over_for_a_reader_of_another_run() {
        let history = filled(5);
        assert_eq!(
            ids(&history.page(4, Some(history.run_id() + 1), 9)).len(),
            5
        );
        // Without a run id, an id from the future can only come from another run.
        assert_eq!(ids(&history.page(900, None, 9)).len(), 5);
        assert_eq!(filled(0).page(0, None, 9).next_after, 0);
    }
}
