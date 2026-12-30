//! Bounded in-memory event log exposed over HTTP and SSE by `bme-engine` and `bme-control`.
//!
//! Every `log_event` call appends to this process's `EventHistory`. `bme-control` polls
//! each engine's `/v1/events` and copies entries into its own history, assigning local IDs.
//! Readers clone `Arc<Event>` pointers and skip ahead via `missed` when evicted.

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
/// A command is an event too, and may be as large as `MAX_BODY_BYTES`.
const CAPACITY_BYTES: usize = 16 * 1024 * 1024;
/// A page has at least one event, however large, so that a reader always advances.
const PAGE_BYTES: usize = 1024 * 1024;

/// One structured process event kept in `EventHistory` and emitted as JSON on stderr.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Grows by one with each event of the process, from 1. Callers pass 0; `record` assigns it.
    pub id: u64,
    /// Unix time in milliseconds.
    pub at_ms: u64,
    /// Severity level (`INFO`, `WARN`, or `ERROR`).
    pub level: Level,
    /// Operation name (serialized on the wire as `"type"`).
    #[serde(rename = "type")]
    pub kind: String,
    /// The program it is about, when the process looks after several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// Operation-specific JSON fields.
    pub details: Map<String, Value>,
}

/// Events after a given one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventPage {
    /// Another value means another run of the process, whose ids start again.
    pub run_id: u64,
    /// Oldest-first batch of matching events (at least one when available, capped by `PAGE_BYTES`).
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
    /// Return events with `id > after` (0 reads from the oldest retained event).
    pub after: u64,
    /// The `run_id` that `after` belongs to.
    pub run_id: Option<u64>,
    /// Maximum events to return; defaults to 200 and clamps to `1..=2000`.
    pub limit: Option<usize>,
}

impl EventQuery {
    /// Reads a bounded page from `history`, applying the default and maximum page size.
    pub fn read(&self, history: &EventHistory) -> EventPage {
        let limit = self.limit.unwrap_or(DEFAULT_PAGE).clamp(1, CAPACITY);
        history.page(self.after, self.run_id, limit)
    }
}

#[derive(Default)]
struct Kept {
    events: VecDeque<(Arc<Event>, usize)>,
    bytes: usize,
}

/// Thread-safe ring buffer of recent events, capped by both count (2,000) and size (16 MiB).
pub struct EventHistory {
    run_id: u64,
    kept: Mutex<Kept>,
    latest: watch::Sender<u64>,
}

static HISTORY: LazyLock<EventHistory> = LazyLock::new(EventHistory::new);

/// The history that `log_event` writes to.
pub fn history() -> &'static EventHistory {
    &HISTORY
}

/// Current wall-clock time as milliseconds since the Unix epoch (0 if before epoch).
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

    /// Unix timestamp captured when `EventHistory` is first created so clients detect restarts.
    pub fn run_id(&self) -> u64 {
        self.run_id
    }

    /// Gives the event its id. Readers copy only `Arc` pointers under the lock to keep
    /// contention short.
    pub fn record(&self, mut event: Event) {
        // Measure before assigning `id` and outside the lock to keep contention short.
        let bytes = serde_json::to_string(&event).map_or(0, |text| text.len());
        let mut kept = self.lock();
        event.id = *self.latest.borrow() + 1;
        let id = event.id;
        kept.bytes += bytes;
        kept.events.push_back((Arc::new(event), bytes));
        while kept.events.len() > CAPACITY || kept.bytes > CAPACITY_BYTES {
            let Some((_, oldest)) = kept.events.pop_front() else {
                break;
            };
            kept.bytes -= oldest;
        }
        self.latest.send_replace(id);
    }

    /// Up to `limit` events after `after`, oldest first. An `after` from another run starts over.
    pub fn page(&self, after: u64, run_id: Option<u64>, limit: usize) -> EventPage {
        let kept = self.lock();
        let latest = *self.latest.borrow();
        let is_same_run = run_id.is_none_or(|id| id == self.run_id);
        let after = if is_same_run && after <= latest {
            after
        } else {
            0
        };
        let first_kept = kept
            .events
            .front()
            .map_or(latest + 1, |(event, _)| event.id);
        let missed = first_kept.saturating_sub(after + 1);
        let skip = (after + 1).saturating_sub(first_kept) as usize;
        let mut bytes = 0;
        let fits = |(_, size): &&(Arc<Event>, usize)| {
            let is_first = bytes == 0;
            bytes += size;
            is_first || bytes <= PAGE_BYTES
        };
        let wanted = kept.events.iter().skip(skip).take(limit);
        let events: Vec<_> = wanted.take_while(fits).map(|(e, _)| e.clone()).collect();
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

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(count: usize) -> EventHistory {
        filled_with(count, "test")
    }

    fn filled_with(count: usize, kind: &str) -> EventHistory {
        let history = EventHistory::new();
        for _ in 0..count {
            history.record(Event {
                id: 0,
                at_ms: 0,
                level: Level::Info,
                kind: kind.into(),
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
    fn bounds_the_memory_and_still_lets_a_reader_advance() {
        let history = filled_with(40, &"x".repeat(PAGE_BYTES));
        assert!(history.lock().bytes <= CAPACITY_BYTES);
        let page = history.page(0, None, 100);
        assert_eq!((page.events.len(), page.missed), (1, 25));
        let next = history.page(page.next_after, None, 100);
        assert_eq!(ids(&next), [page.next_after + 1]);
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
