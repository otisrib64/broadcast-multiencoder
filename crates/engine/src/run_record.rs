//! Remembers how each run ended, so that the next one can say why the program was off air.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::Result;
use bme_core::PreviousRun;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::mapping_store::{file_name, warn, write_atomically, FILE_VERSION};

#[derive(Serialize, Deserialize)]
struct SavedRun {
    version: u32,
    /// `None` while the run lasts, and for good if it is interrupted.
    end: Option<PreviousRun>,
}

pub struct RunRecord {
    path: Option<PathBuf>,
    previous: PreviousRun,
}

impl RunRecord {
    /// Reads how the previous run ended and marks this one as begun.
    pub fn begin(state_dir: Option<&Path>, program_id: &str) -> Self {
        let path = state_dir.map(|dir| dir.join(file_name(program_id, "run")));
        let previous = path.as_deref().map_or(PreviousRun::Unknown, |path| {
            read(path).unwrap_or_else(|err| {
                warn("previous_run_unknown", path, &format!("{err:#}"));
                PreviousRun::Unknown
            })
        });
        let record = Self { path, previous };
        record.save(None);
        record
    }

    pub fn previous(&self) -> &PreviousRun {
        &self.previous
    }

    /// `error` is already free of secrets.
    pub fn end(&self, error: Option<String>) {
        self.save(Some(error.map_or(PreviousRun::Clean, |error| {
            PreviousRun::Failed { error }
        })));
    }

    fn save(&self, end: Option<PreviousRun>) {
        let Some(path) = &self.path else {
            return;
        };
        let version = FILE_VERSION;
        let content = json!(SavedRun { version, end }).to_string();
        if let Err(err) = write_atomically(path, &content) {
            warn("run_not_recorded", path, &err.to_string());
        }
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
}
