//! Keep changes to the stereo mixes across restarts. Before the program starts,
//! restore each destination only if its configured mix still matches the saved baseline.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::Result;
use bme_core::{AudioMapping, CoreError, DestinationMapping, MappingStorage, TrackMapping};
use bme_service::{log_event, Level};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::program::pipeline::lock;
use crate::state::state_file::{file_name, warn, Writer, FILE_VERSION};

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

/// Configured reset target and optional writer for operator changes.
pub struct MappingStore {
    configured: AudioMapping,
    storage: Arc<Mutex<MappingStorage>>,
    writer: Mutex<Option<Writer>>,
}

impl MappingStore {
    /// Read synchronously at startup and return the initial mix. An unreadable file
    /// leaves configured routes in use and skips the startup probe write. Rejected
    /// files are backed up before they can be replaced. `None` disables disk storage. Failure to start the background
    /// writer aborts setup.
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

    /// Original program mapping used by the reset command.
    pub fn configured(&self) -> &AudioMapping {
        &self.configured
    }

    /// Latest writer state for status and shutdown polling.
    pub fn storage(&self) -> MappingStorage {
        *lock(&self.storage)
    }

    /// Queue the mix before applying it on air. Success can mean storage is disabled
    /// or a write is pending. A closed writer refuses the change.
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

    /// Close the writer and return its handle without waiting for disk I/O.
    /// None means persistence is disabled or the writer was already closed.
    pub fn close(&self) -> Option<thread::JoinHandle<()>> {
        lock(&self.writer).take().map(Writer::close)
    }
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

/// Returns the starting mapping and whether to write it back at once. An unreadable file is
/// left alone here, but the next live change replaces it. Preserve rejected data first.
fn restore(path: &Path, configured: &AudioMapping) -> (AudioMapping, bool) {
    let mut mapping = configured.clone();
    let saved = match read(path) {
        Ok(Some(saved)) => saved.destinations,
        Ok(None) => return (mapping, true),
        Err(err) => {
            warn("audio_mapping_ignored", path, &format!("{err:#}"));
            backup_rejected(path);
            return (mapping, false);
        }
    };
    let mut rejected = false;
    for destination in saved {
        let id = destination.id.clone();
        match restore_destination(&mut mapping, destination) {
            Ok(()) => log_event(
                Level::Info,
                "audio_mapping_restored",
                json!({ "destination": id }),
            ),
            Err(reason) => {
                rejected = true;
                warn("audio_mapping_ignored", path, &format!("'{id}': {reason}"));
            }
        }
    }
    if rejected {
        backup_rejected(path);
    }
    (mapping, true)
}

fn backup_rejected(path: &Path) {
    // Keep the most recent rejected file, with bounded disk use.
    let backup = path.with_extension("json.rejected");
    if let Err(err) = fs::copy(path, &backup) {
        warn("audio_mapping_backup_failed", &backup, &err.to_string());
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use bme_core::{AudioMappingUpdate, ProgramConfig};
    use std::path::PathBuf;

    const YAML: &str = include_str!("../../../../config/examples/program-4x-8ch-cbr.yaml");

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
            if_revision: None,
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
            if_revision: None,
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
    fn preserves_rejected_files_before_the_next_save() {
        let dir = state_dir("rejected");
        let path = dir.join("pgm1.audio-mapping.json");
        let backup = path.with_extension("json.rejected");
        for content in ["{", r#"{"version":2,"destinations":[]}"#] {
            fs::write(&path, content).unwrap();
            let (store, mapping) = open(&dir, configured(YAML));
            assert_eq!(mapping, configured(YAML));
            store.save(&swapped(&mapping)).unwrap();
            assert_eq!(finish(&store), MappingStorage::Saved);
            assert_eq!(fs::read_to_string(&backup).unwrap(), content);
            assert_ne!(fs::read_to_string(&path).unwrap(), content);
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    }

    #[test]
    fn preserves_the_whole_file_when_only_some_destinations_restore() {
        let dir = state_dir("partial");
        let path = dir.join("pgm1.audio-mapping.json");
        let first = configured(YAML);
        let mut saved = snapshot(&first, &swapped(&first));
        saved.destinations.push(SavedDestination {
            id: "removed".into(),
            configured: vec![],
            tracks: vec![],
        });
        let content = serde_json::to_string(&saved).unwrap();
        fs::write(&path, &content).unwrap();
        let (store, restored) = open(&dir, first.clone());
        assert_eq!(restored, swapped(&first));
        assert_eq!(finish(&store), MappingStorage::Saved);
        assert_eq!(
            fs::read_to_string(path.with_extension("json.rejected")).unwrap(),
            content
        );
        assert_ne!(fs::read_to_string(&path).unwrap(), content);
    }

    #[test]
    fn saves_live_edits_even_when_the_backup_fails() {
        let dir = state_dir("backup-fails");
        let path = dir.join("pgm1.audio-mapping.json");
        fs::create_dir_all(path.with_extension("json.rejected")).unwrap();
        fs::write(&path, "{").unwrap();
        let (store, mapping) = open(&dir, configured(YAML));
        store.save(&swapped(&mapping)).unwrap();
        assert_eq!(finish(&store), MappingStorage::Saved);
        assert_eq!(open(&dir, configured(YAML)).1, swapped(&mapping));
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
