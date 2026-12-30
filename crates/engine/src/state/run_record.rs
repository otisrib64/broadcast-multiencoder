//! Record the engine outcome for the next startup and status response.
//! An unfinished record indicates interruption. A clean outcome can be
//! recorded before pipeline teardown finishes.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::Result;
use bme_core::PreviousRun;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::state::state_file::{file_name, warn, write_atomically, FILE_VERSION};

#[derive(Serialize, Deserialize)]
struct SavedRun {
    version: u32,
    /// `None` while the run lasts, and for good if it is interrupted.
    end: Option<PreviousRun>,
}

/// One program’s prior outcome and optional path for this run.
pub struct RunRecord {
    path: Option<PathBuf>,
    previous: PreviousRun,
}

impl RunRecord {
    /// Read the previous run and mark this one as begun. This can block on disk.
    /// None disables recording. Missing or unreadable records yield Unknown.
    pub fn begin(state_dir: Option<&Path>, program_id: &str) -> Self {
        let path = state_dir.map(|dir| dir.join(file_name(program_id, "run")));
        let previous = path.as_deref().map_or(PreviousRun::Unknown, |path| {
            read(path).unwrap_or_else(|err| {
                warn("previous_run_unknown", path, &format!("{err:#}"));
                PreviousRun::Unknown
            })
        });
        let record = Self { path, previous };
        if !record.save(None) {
            record.forget();
        }
        record
    }

    /// Startup snapshot retained even after writing the current outcome.
    pub fn previous(&self) -> &PreviousRun {
        &self.previous
    }

    /// Record a clean outcome for None or a failure with an already redacted message.
    /// The caller waits for the write. Errors are logged and do not replace the outcome.
    pub fn end(&self, error: Option<String>) {
        self.save(Some(error.map_or(PreviousRun::Clean, |error| {
            PreviousRun::Failed { error }
        })));
    }

    /// The end of the run before must not pass for the end of this one. A full disk still deletes.
    fn forget(&self) {
        let Some(path) = &self.path else {
            return;
        };
        match fs::remove_file(path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                warn("run_not_recorded", path, &err.to_string());
            }
            _ => {}
        }
    }

    fn save(&self, end: Option<PreviousRun>) -> bool {
        let Some(path) = &self.path else {
            return true;
        };
        let version = FILE_VERSION;
        let content = json!(SavedRun { version, end }).to_string();
        let result = write_atomically(path, &content);
        if let Err(err) = &result {
            warn("run_not_recorded", path, &err.to_string());
        }
        result.is_ok()
    }
}

fn read(path: &Path) -> Result<PreviousRun> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(PreviousRun::Unknown),
        Err(err) => return Err(err.into()),
    };
    let saved: SavedRun = serde_json::from_str(&content)?;
    anyhow::ensure!(
        saved.version == FILE_VERSION,
        "unknown version {}",
        saved.version
    );
    Ok(saved.end.unwrap_or(PreviousRun::Interrupted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_clean_end_from_a_failure_and_from_silence() {
        let dir = std::env::temp_dir().join(format!("bme-run-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let begin = || RunRecord::begin(Some(&dir), "pgm1");
        assert_eq!(begin().previous(), &PreviousRun::Unknown);
        let second = begin();
        assert_eq!(second.previous(), &PreviousRun::Interrupted);
        second.end(None);
        let third = begin();
        assert_eq!(third.previous(), &PreviousRun::Clean);
        third.end(Some("encoder stopped".into()));
        let error = "encoder stopped".to_string();
        assert_eq!(begin().previous(), &PreviousRun::Failed { error });
        fs::write(dir.join("pgm1.run.json"), "{").unwrap();
        assert_eq!(begin().previous(), &PreviousRun::Unknown);
        assert_eq!(
            RunRecord::begin(None, "pgm1").previous(),
            &PreviousRun::Unknown
        );
    }

    #[test]
    fn does_not_call_a_run_clean_when_its_begin_was_not_saved() {
        let dir = std::env::temp_dir().join(format!("bme-run-full-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let begin = || RunRecord::begin(Some(&dir), "pgm1");
        begin().end(None);
        // Where the new content goes first: it cannot be written, like on a full disk.
        let partial = dir.join("pgm1.run.json.partial");
        fs::create_dir_all(&partial).unwrap();
        assert_eq!(begin().previous(), &PreviousRun::Clean);
        fs::remove_dir(&partial).unwrap();
        assert_eq!(begin().previous(), &PreviousRun::Unknown);
    }
}
