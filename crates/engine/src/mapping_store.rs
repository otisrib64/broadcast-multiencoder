//! Keeps the audio mapping across restarts, in a file that only the engine writes.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result};
use bme_core::{AudioMapping, CoreError, DestinationMapping, MappingStorage, TrackMapping};
use bme_service::{log_event, Level};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::program::lock;

pub(crate) const FILE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct SavedMapping {
    version: u32,
    destinations: Vec<SavedDestination>,
}

#[derive(Serialize, Deserialize)]
struct SavedDestination {
    id: String,
    /// What the configuration said when this was saved: an edited configuration wins.
    configured: Vec<TrackMapping>,
    tracks: Vec<TrackMapping>,
}

/// Saves on its own thread: a slow disk delays the file, never a command or the program.
pub(crate) struct Writer {
    snapshots: Sender<String>,
    thread: thread::JoinHandle<()>,
}

impl Writer {
    /// `failure` names the log line for a file that cannot be written.
    pub(crate) fn spawn(
        path: PathBuf,
        failure: &'static str,
        storage: Arc<Mutex<MappingStorage>>,
    ) -> Result<Self> {
        let (snapshots, receiver) = channel();
        let thread = thread::Builder::new()
            .name("state-writer".into())
            .spawn(move || write_snapshots(&path, failure, &receiver, &storage))
            .context("start the state writer")?;
        Ok(Self { snapshots, thread })
    }

    pub(crate) fn send(&self, snapshot: String) {
        // The receiver lives until this sender is dropped.
        let _ = self.snapshots.send(snapshot);
    }

    /// Accepts nothing more; the returned thread ends after the last snapshot is on disk.
    pub(crate) fn close(self) -> thread::JoinHandle<()> {
        self.thread
    }
}

pub struct MappingStore {
    configured: AudioMapping,
    storage: Arc<Mutex<MappingStorage>>,
    writer: Mutex<Option<Writer>>,
}

impl MappingStore {
    /// Returns the store and the mapping to go on air with. A bad file never keeps the program off air.
    pub fn open(
        state_dir: Option<&Path>,
        program_id: &str,
        configured: AudioMapping,
    ) -> Result<(Self, AudioMapping)> {
        let Some(dir) = state_dir else {
            let store = Self {
                configured: configured.clone(),
                storage: Arc::new(Mutex::new(MappingStorage::Disabled)),
                writer: Mutex::new(None),
            };
            return Ok((store, configured));
        };
        let path = dir.join(file_name(program_id, "audio-mapping"));
        let (current, can_save) = restore(&path, &configured);
        let storage = Arc::new(Mutex::new(MappingStorage::Saving));
        let writer = Writer::spawn(path, "audio_mapping_not_saved", storage.clone())?;
        let store = Self {
            configured,
            storage,
            writer: Mutex::new(Some(writer)),
        };
        // Shows at once, and not at the first change, that the directory cannot be written.
        if can_save {
            store.save(&current)?;
        } else {
            *lock(&store.storage) = MappingStorage::Failed;
        }
        Ok((store, current))
    }

    pub fn configured(&self) -> &AudioMapping {
        &self.configured
    }

    pub fn storage(&self) -> MappingStorage {
        *lock(&self.storage)
    }

    /// Refuses after `close`: whoever asked must not believe that this one is on disk.
    pub fn save(&self, mapping: &AudioMapping) -> Result<(), CoreError> {
        let writer = lock(&self.writer);
        let Some(writer) = writer.as_ref() else {
            return match self.storage() {
                MappingStorage::Disabled => Ok(()),
                _ => Err(CoreError::ShuttingDown),
            };
        };
        let snapshot = json!(snapshot(&self.configured, mapping)).to_string();
        let mut storage = lock(&self.storage);
        *storage = MappingStorage::Saving;
        writer.send(snapshot);
        Ok(())
    }

    /// Accepts no more changes; the returned thread ends after the last one is on disk.
    pub fn close(&self) -> Option<thread::JoinHandle<()>> {
        lock(&self.writer).take().map(Writer::close)
    }
}

/// An id may hold any character, and a path must not leave the directory.
pub(crate) fn file_name(program_id: &str, kind: &str) -> String {
    let is_safe = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let id = program_id.replace(|c| !is_safe(c), "_");
    format!("{id}.{kind}.json")
}

fn snapshot(configured: &AudioMapping, mapping: &AudioMapping) -> SavedMapping {
    let pairs = configured.destinations().iter().zip(mapping.destinations());
    SavedMapping {
        version: FILE_VERSION,
        destinations: pairs
            .filter(|(before, now)| before != now)
            .map(|(before, now)| SavedDestination {
                id: now.id.clone(),
                configured: before.tracks.clone(),
                tracks: now.tracks.clone(),
            })
            .collect(),
    }
}

fn write_snapshots(
    path: &Path,
    failure: &str,
    snapshots: &Receiver<String>,
    storage: &Mutex<MappingStorage>,
) {
    while let Ok(mut latest) = snapshots.recv() {
        loop {
            latest = snapshots.try_iter().last().unwrap_or(latest);
            let result = write_atomically(path, &latest);
            let mut storage = lock(storage);
            if let Ok(newer) = snapshots.try_recv() {
                latest = newer;
                continue;
            }
            *storage = match result {
                Ok(()) => MappingStorage::Saved,
                Err(err) => {
                    warn(failure, path, &err.to_string());
                    MappingStorage::Failed
                }
            };
            break;
        }
    }
}

/// A power cut leaves the old file or the new one, never half of one.
pub(crate) fn write_atomically(path: &Path, content: &str) -> io::Result<()> {
    let partial: PathBuf = path.with_extension("json.partial");
    let mut file = File::create(&partial)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    fs::rename(&partial, path)?;
    let parent = path.parent().unwrap_or(Path::new("."));
    match File::open(parent)?.sync_all() {
        Err(err) if err.kind() == io::ErrorKind::InvalidInput => {
            warn("directory_sync_unsupported", path, &err.to_string());
            Ok(())
        }
        result => result,
    }
}

fn read(path: &Path) -> Result<Option<SavedMapping>> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let saved: SavedMapping = serde_json::from_str(&content)?;
    anyhow::ensure!(
        saved.version == FILE_VERSION,
        "unknown version {}",
        saved.version
    );
    Ok(Some(saved))
}

/// The mapping to start with, and whether the file may be replaced: not one that nobody could read.
fn restore(path: &Path, configured: &AudioMapping) -> (AudioMapping, bool) {
    let mut mapping = configured.clone();
    let saved = match read(path) {
        Ok(Some(saved)) => saved.destinations,
        Ok(None) => return (mapping, true),
        Err(err) => {
            warn("audio_mapping_ignored", path, &format!("{err:#}"));
            return (mapping, false);
        }
    };
    for destination in saved {
        let id = destination.id.clone();
        match restore_destination(&mut mapping, destination) {
            Ok(()) => log_event(
                Level::Info,
                "audio_mapping_restored",
                json!({ "destination": id }),
            ),
            Err(reason) => warn("audio_mapping_ignored", path, &format!("'{id}': {reason}")),
        }
    }
    (mapping, true)
}

fn restore_destination(mapping: &mut AudioMapping, saved: SavedDestination) -> Result<(), String> {
    let current = mapping.destinations().iter().find(|d| d.id == saved.id);
    let current = current.ok_or("no longer in the configuration")?;
    if current.tracks != saved.configured {
        return Err("its audio changed in the configuration, which wins".into());
    }
    let wanted = DestinationMapping {
        id: saved.id,
        tracks: saved.tracks,
    };
    mapping.replace(&wanted).map_err(|err| err.to_string())
}

pub(crate) fn warn(operation: &str, path: &Path, error: &str) {
    log_event(
        Level::Warn,
        operation,
        json!({ "file": path.display().to_string(), "error": error }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use bme_core::{AudioMappingUpdate, ProgramConfig};

    const YAML: &str = include_str!("../../../config/examples/program-4x-8ch-cbr.yaml");

    fn configured(yaml: &str) -> AudioMapping {
        AudioMapping::from_config(&ProgramConfig::from_yaml_str(yaml).expect("valid example"))
    }

    fn state_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bme-mapping-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn open(dir: &Path, configured: AudioMapping) -> (MappingStore, AudioMapping) {
        MappingStore::open(Some(dir), "pgm1", configured).unwrap()
    }

    /// Waits until everything is on disk, as a clean stop does.
    fn finish(store: &MappingStore) -> MappingStorage {
        store.close().expect("open store").join().unwrap();
        store.storage()
    }

    /// The same program with left and right swapped in every track.
    fn swapped(mapping: &AudioMapping) -> AudioMapping {
        let mut destinations = mapping.destinations().to_vec();
        for track in destinations.iter_mut().flat_map(|d| &mut d.tracks) {
            std::mem::swap(&mut track.left, &mut track.right);
        }
        let update = AudioMappingUpdate {
            destinations,
            ramp_ms: 0,
        };
        mapping.updated(&update).unwrap()
    }

    #[test]
    fn comes_back_with_the_last_of_many_changes() {
        let dir = state_dir("restart");
        let (store, first) = open(&dir, configured(YAML));
        assert_eq!(first, configured(YAML));
        for _ in 0..50 {
            store.save(&first).unwrap();
            store.save(&swapped(&first)).unwrap();
        }
        assert_eq!(finish(&store), MappingStorage::Saved);
        let (store, restored) = open(&dir, configured(YAML));
        assert_eq!(restored, swapped(&first));
        store.save(store.configured()).unwrap();
        finish(&store);
        assert_eq!(open(&dir, configured(YAML)).1, first);
    }

    #[test]
    fn lets_an_edited_configuration_win() {
        let dir = state_dir("edited");
        let (store, first) = open(&dir, configured(YAML));
        store.save(&swapped(&first)).unwrap();
        finish(&store);
        let mut edited = first.destinations().to_vec();
        for track in edited.iter_mut().flat_map(|d| &mut d.tracks) {
            track.left[0].gain_db = -9.0;
        }
        let update = AudioMappingUpdate {
            destinations: edited,
            ramp_ms: 0,
        };
        let edited = first.updated(&update).unwrap();
        let (store, mapping) = open(&dir, edited.clone());
        assert_eq!(mapping, edited);
        assert_eq!(finish(&store), MappingStorage::Saved);
    }

    #[test]
    fn goes_on_air_with_the_configuration_when_the_file_is_unusable() {
        let dir = state_dir("broken");
        for content in ["", "{", "[]", r#"{"version":2,"destinations":[]}"#] {
            fs::write(dir.join("pgm1.audio-mapping.json"), content).unwrap();
            let (store, mapping) = open(&dir, configured(YAML));
            assert_eq!(mapping, configured(YAML), "{content}");
            finish(&store);
            assert_eq!(
                fs::read_to_string(dir.join("pgm1.audio-mapping.json")).unwrap(),
                content
            );
        }
    }

    #[test]
    fn stays_inside_the_state_directory() {
        assert_eq!(
            file_name("pgm-1_b", "audio-mapping"),
            "pgm-1_b.audio-mapping.json"
        );
        assert_eq!(
            file_name("../a/b", "audio-mapping"),
            "___a_b.audio-mapping.json"
        );
    }

    #[test]
    fn reports_when_nothing_can_be_saved() {
        let missing = state_dir("missing").join("not-there");
        let (store, mapping) = open(&missing, configured(YAML));
        assert_eq!(mapping, configured(YAML));
        assert_eq!(finish(&store), MappingStorage::Failed);
        let (store, _) = MappingStore::open(None, "pgm1", configured(YAML)).unwrap();
        store.save(&swapped(&mapping)).unwrap();
        assert_eq!(store.storage(), MappingStorage::Disabled);
    }

    #[test]
    fn refuses_a_change_that_it_can_no_longer_save() {
        let (store, first) = open(&state_dir("closed"), configured(YAML));
        finish(&store);
        let result = store.save(&swapped(&first));
        assert!(matches!(result, Err(CoreError::ShuttingDown)));
        assert_eq!(store.storage(), MappingStorage::Saved);
    }
}
