//! Remembers which destinations the operator took off air, so that a restart does not put them back.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::Result;
use bme_core::MappingStorage;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::mapping_store::{file_name, warn, Writer, FILE_VERSION};
use crate::program::lock;

#[derive(Serialize, Deserialize)]
struct SavedStops {
    version: u32,
    stopped: BTreeSet<String>,
}

pub struct StopStore {
    stopped: Mutex<BTreeSet<String>>,
    writer: Mutex<Option<Writer>>,
}

impl StopStore {
    /// A bad file never keeps the program off air.
    pub fn open(state_dir: Option<&Path>, program_id: &str) -> Result<Self> {
        let Some(dir) = state_dir else {
            return Ok(Self {
                stopped: Mutex::default(),
                writer: Mutex::new(None),
            });
        };
        let path = dir.join(file_name(program_id, "stopped"));
        let stopped = read(&path).unwrap_or_else(|err| {
            warn("stopped_destinations_ignored", &path, &format!("{err:#}"));
            BTreeSet::new()
        });
        let storage = Arc::new(Mutex::new(MappingStorage::Saving));
        let writer = Writer::spawn(path, "stopped_destinations_not_saved", storage)?;
        Ok(Self {
            stopped: Mutex::new(stopped),
            writer: Mutex::new(Some(writer)),
        })
    }

    pub fn is_stopped(&self, id: &str) -> bool {
        lock(&self.stopped).contains(id)
    }

    /// Sends a command and remembers it as one step: of two at once, the last one sent counts.
    pub fn record<'a>(
        &self,
        ids: impl Iterator<Item = &'a str>,
        is_stopped: bool,
        send: impl FnOnce(),
    ) {
        let mut stopped = lock(&self.stopped);
        send();
        let before = stopped.clone();
        for id in ids {
            if is_stopped {
                stopped.insert(id.to_owned());
            } else {
                stopped.remove(id);
            }
        }
        if *stopped == before {
            return;
        }
        if let Some(writer) = lock(&self.writer).as_ref() {
            let snapshot = SavedStops {
                version: FILE_VERSION,
                stopped: stopped.clone(),
            };
            writer.send(json!(snapshot).to_string());
        }
    }

    /// Accepts no more changes; the returned thread ends after the last one is on disk.
    pub fn close(&self) -> Option<thread::JoinHandle<()>> {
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

    fn finish(store: &StopStore) {
        store.close().expect("open store").join().unwrap();
    }

    #[test]
    fn remembers_the_last_command_of_each_destination() {
        let dir = state_dir("restart");
        let store = StopStore::open(Some(&dir), "pgm1").unwrap();
        assert!(!store.is_stopped("srt"));
        store.record(["srt", "rtmp"].into_iter(), true, || {});
        store.record(["rtmp"].into_iter(), false, || {});
        finish(&store);
        let store = StopStore::open(Some(&dir), "pgm1").unwrap();
        assert!(store.is_stopped("srt") && !store.is_stopped("rtmp"));
        store.record(["srt"].into_iter(), false, || {});
        finish(&store);
        assert!(!StopStore::open(Some(&dir), "pgm1")
            .unwrap()
            .is_stopped("srt"));
    }

    #[test]
    fn goes_on_air_when_the_file_is_unusable() {
        let dir = state_dir("broken");
        for content in ["", "[]", r#"{"version":2,"stopped":["srt"]}"#] {
            fs::write(dir.join("pgm1.stopped.json"), content).unwrap();
            let store = StopStore::open(Some(&dir), "pgm1").unwrap();
            assert!(!store.is_stopped("srt"), "{content}");
        }
    }

    #[test]
    fn works_without_a_directory() {
        let store = StopStore::open(None, "pgm1").unwrap();
        store.record(["srt"].into_iter(), true, || {});
        assert!(store.is_stopped("srt"));
        assert!(store.close().is_none());
    }
}
