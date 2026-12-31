//! Remember which destinations the operator took off air. The engine checks
//! this set before starting output connections after a restart.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::Result;
use bme_core::{CoreError, MappingStorage};
use bme_service::{log_event, Level};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::program::pipeline::lock;
use crate::state::state_file::{file_name, Writer, FILE_VERSION};

#[derive(Serialize, Deserialize)]
struct SavedStops {
    version: u32,
    stopped: BTreeSet<String>,
}

/// Serialize start and stop decisions with the set used for restart.
pub struct StopStore {
    stopped: Mutex<BTreeSet<String>>,
    storage: Arc<Mutex<MappingStorage>>,
    writer: Mutex<Option<Writer>>,
}

impl StopStore {
    /// Read once at startup. None disables persistence. A missing file means no saved stops.
    /// Failure to start the writer aborts setup.
    /// A file that cannot be read holds every destination in `ids` off air: nobody
    /// knows which of them the operator had stopped, and one of those must never
    /// come back by itself.
    pub fn open(state_dir: Option<&Path>, program_id: &str, ids: &[String]) -> Result<Self> {
        let Some(dir) = state_dir else {
            return Ok(Self {
                stopped: Mutex::default(),
                storage: Arc::new(Mutex::new(MappingStorage::Disabled)),
                writer: Mutex::new(None),
            });
        };
        let path = dir.join(file_name(program_id, "stopped"));
        let saved = read(&path).inspect_err(|err| {
            log_event(
                Level::Error,
                "stopped_destinations_unreadable",
                json!({ "file": path.display().to_string(), "error": format!("{err:#}") }),
            );
        });
        let is_readable = saved.is_ok();
        let storage = Arc::new(Mutex::new(MappingStorage::Failed));
        let writer = Writer::spawn(path, "stopped_destinations_not_saved", storage.clone())?;
        let store = Self {
            stopped: Mutex::new(saved.unwrap_or_else(|_| ids.iter().cloned().collect())),
            storage,
            writer: Mutex::new(Some(writer)),
        };
        // Shows at once, and not at the first stop, that the directory cannot be written. A file
        // that could not be read stays as evidence until the operator decides.
        if is_readable {
            store.save(&lock(&store.stopped));
        }
        Ok(store)
    }

    /// Latest writer state for status and shutdown polling.
    pub fn storage(&self) -> MappingStorage {
        *lock(&self.storage)
    }

    fn save(&self, stopped: &BTreeSet<String>) {
        let writer = lock(&self.writer);
        let Some(writer) = writer.as_ref() else {
            return;
        };
        let snapshot = SavedStops {
            version: FILE_VERSION,
            stopped: stopped.clone(),
        };
        let mut storage = lock(&self.storage);
        *storage = MappingStorage::Saving;
        writer.send(json!(snapshot).to_string());
    }

    /// Whether automatic startup must skip this ID, independent of connection state.
    pub fn is_stopped(&self, id: &str) -> bool {
        lock(&self.stopped).contains(id)
    }

    /// Sends a command and remembers it as one step: of two at once, the last one sent counts.
    /// Runs `send` under the stopped-set lock, so it must not block or re-enter this store.
    /// Closing an enabled writer prevents further actions. Success does not confirm disk or
    /// network delivery.
    pub fn record<'a>(
        &self,
        ids: impl Iterator<Item = &'a str>,
        is_stopped: bool,
        send: impl FnOnce(),
    ) -> Result<(), CoreError> {
        let mut stopped = lock(&self.stopped);
        let is_closed = lock(&self.writer).is_none();
        if is_closed && self.storage() != MappingStorage::Disabled {
            return Err(CoreError::ShuttingDown);
        }
        send();
        let before = stopped.clone();
        for id in ids {
            if is_stopped {
                stopped.insert(id.to_owned());
            } else {
                stopped.remove(id);
            }
        }
        // A command that changes nothing still retries a file that failed.
        if *stopped != before || self.storage() == MappingStorage::Failed {
            self.save(&stopped);
        }
        Ok(())
    }

    /// Close the writer and return its handle without waiting for disk I/O.
    /// None means persistence is disabled or the writer was already closed.
    pub fn close(&self) -> Option<thread::JoinHandle<()>> {
        // A command in progress is saved first; the ones after it are refused.
        let _in_progress = lock(&self.stopped);
        lock(&self.writer).take().map(Writer::close)
    }
}

fn read(path: &Path) -> Result<BTreeSet<String>> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(err) => return Err(err.into()),
    };
    let saved: SavedStops = serde_json::from_str(&content)?;
    anyhow::ensure!(
        saved.version == FILE_VERSION,
        "unknown version {}",
        saved.version
    );
    Ok(saved.stopped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn state_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bme-stops-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ids() -> Vec<String> {
        vec!["srt".into(), "rtmp".into()]
    }

    fn open(dir: &Path) -> StopStore {
        StopStore::open(Some(dir), "pgm1", &ids()).unwrap()
    }

    fn finish(store: &StopStore) {
        store.close().expect("open store").join().unwrap();
    }

    #[test]
    fn remembers_the_last_command_of_each_destination() {
        let dir = state_dir("restart");
        let store = open(&dir);
        assert!(!store.is_stopped("srt"));
        store
            .record(["srt", "rtmp"].into_iter(), true, || {})
            .unwrap();
        store.record(["rtmp"].into_iter(), false, || {}).unwrap();
        finish(&store);
        let store = open(&dir);
        assert!(store.is_stopped("srt") && !store.is_stopped("rtmp"));
        store.record(["srt"].into_iter(), false, || {}).unwrap();
        finish(&store);
        assert!(!open(&dir).is_stopped("srt"));
    }

    #[test]
    fn stays_off_air_when_the_file_is_unusable_until_the_operator_decides() {
        let dir = state_dir("broken");
        let path = dir.join("pgm1.stopped.json");
        for content in ["", "[]", r#"{"version":2,"stopped":["srt"]}"#] {
            fs::write(&path, content).unwrap();
            let store = open(&dir);
            assert!(
                store.is_stopped("srt") && store.is_stopped("rtmp"),
                "{content}"
            );
            assert_eq!(store.storage(), MappingStorage::Failed);
            finish(&store);
            assert_eq!(fs::read_to_string(&path).unwrap(), content);

            let store = open(&dir);
            store.record(["rtmp"].into_iter(), false, || {}).unwrap();
            finish(&store);
            let store = open(&dir);
            assert!(store.is_stopped("srt") && !store.is_stopped("rtmp"));
            finish(&store);
        }
    }

    #[test]
    fn says_when_a_stop_would_be_lost() {
        let store = StopStore::open(Some(Path::new("/nonexistent")), "pgm1", &ids()).unwrap();
        assert!(!store.is_stopped("srt"));
        finish(&store);
        assert_eq!(store.storage(), MappingStorage::Failed);
    }

    #[test]
    fn works_without_a_directory() {
        let store = StopStore::open(None, "pgm1", &ids()).unwrap();
        store.record(["srt"].into_iter(), true, || {}).unwrap();
        assert!(store.is_stopped("srt"));
        assert!(store.close().is_none());
    }

    #[test]
    fn refuses_a_stop_that_it_can_no_longer_save() {
        let store = open(&state_dir("closed"));
        finish(&store);
        let result = store.record(["srt"].into_iter(), true, || panic!("sent"));
        assert!(matches!(result, Err(CoreError::ShuttingDown)));
        assert!(!store.is_stopped("srt"));
        assert_eq!(store.storage(), MappingStorage::Saved);
    }
}
