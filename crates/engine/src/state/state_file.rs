//! Atomic writes keep a partial snapshot from replacing the last good state on restart.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result};
use bme_core::MappingStorage;
use bme_service::{log_event, Level};
use serde_json::json;

use crate::program::pipeline::lock;

pub(crate) const FILE_VERSION: u32 = 1;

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

/// An id may hold any character, and a path must not leave the directory.
pub(crate) fn file_name(program_id: &str, kind: &str) -> String {
    let is_safe = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let id = program_id.replace(|c| !is_safe(c), "_");
    format!("{id}.{kind}.json")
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

pub(crate) fn warn(operation: &str, path: &Path, error: &str) {
    log_event(
        Level::Warn,
        operation,
        json!({ "file": path.display().to_string(), "error": error }),
    );
}
