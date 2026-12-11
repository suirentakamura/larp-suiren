//! Finds scripts, loads them through a runtime, and ticks them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::manifest::{Manifest, ManifestError};
use crate::runtime::{Coroutine, Host, Level, ScriptError, ScriptRuntime, Step};

/// Where a script stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Runs again at this host time (ms).
    Sleeping { until_ms: u64 },
    /// Returned.
    Finished,
    /// Stopped by an error; the rest keep running.
    Failed,
}

struct Slot {
    manifest: Manifest,
    dir: PathBuf,
    co: Box<dyn Coroutine>,
    state: State,
    /// When the script last ran (ms); `dt` for the next slice.
    last_ms: u64,
}

/// A folder that did not load, and why. Kept so a reload can report it.
#[derive(Debug)]
pub struct LoadFailure {
    pub dir: PathBuf,
    pub error: String,
}

/// The scripts of one host.
pub struct Engine {
    runtime: Box<dyn ScriptRuntime>,
    host: Arc<dyn Host>,
    root: Option<PathBuf>,
    slots: Vec<Slot>,
}

impl Engine {
    pub fn new(runtime: Box<dyn ScriptRuntime>, host: Arc<dyn Host>) -> Self {
        Self { runtime, host, root: None, slots: Vec::new() }
    }

    /// Loads every `<root>/<folder>/script.toml` script, sorted by folder
    /// name so the start order does not depend on the file system. A folder
    /// that fails is logged and skipped. Replaces the scripts already
    /// loaded (this is also the reload).
    pub fn load_dir(&mut self, root: &Path) -> Vec<LoadFailure> {
        self.root = Some(root.to_owned());
        self.slots.clear();
        let mut failures = Vec::new();
        let mut dirs: Vec<PathBuf> = match std::fs::read_dir(root) {
            Ok(entries) => entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.join("script.toml").is_file())
                .collect(),
            Err(e) => {
                self.host.log("host", Level::Warn, &format!("no scripts at {}: {e}", root.display()));
                return failures;
            }
        };
        dirs.sort();
        for dir in dirs {
            match self.load_one(&dir) {
                Ok(slot) => {
                    self.host.log(
                        &slot.manifest.name,
                        Level::Info,
                        &format!("loaded {} {}", slot.manifest.name, slot.manifest.version),
                    );
                    self.slots.push(slot);
                }
                Err(error) => {
                    self.host.log("host", Level::Error, &format!("{}: {error}", dir.display()));
                    failures.push(LoadFailure { dir, error });
                }
            }
        }
        failures
    }

    /// Loads the scripts again from the folder last given to
    /// [`Engine::load_dir`]. Does nothing before a first load.
    pub fn reload(&mut self) -> Vec<LoadFailure> {
        match self.root.clone() {
            Some(root) => self.load_dir(&root),
            None => Vec::new(),
        }
    }

    fn load_one(&self, dir: &Path) -> Result<Slot, String> {
        let manifest =
            Manifest::read(&dir.join("script.toml")).map_err(|e: ManifestError| e.to_string())?;
        let ext = self.runtime.extension();
        if Path::new(&manifest.entry).extension().and_then(|e| e.to_str()) != Some(ext) {
            return Err(format!("entry {:?} is not a .{ext} file", manifest.entry));
        }
        let entry = dir.join(&manifest.entry);
        let source = std::fs::read_to_string(&entry)
            .map_err(|e| format!("cannot read {}: {e}", entry.display()))?;
        let co = self
            .runtime
            .load(&manifest, &source, self.host.clone())
            .map_err(|e: ScriptError| e.to_string())?;
        let now = self.host.now_ms();
        Ok(Slot {
            manifest,
            dir: dir.to_owned(),
            co,
            state: State::Sleeping { until_ms: now },
            last_ms: now,
        })
    }

    /// Runs one slice of every script whose time has come, in load order.
    /// Call once per frame. An error stops only the script it came from.
    pub fn tick(&mut self) {
        let now = self.host.now_ms();
        for slot in &mut self.slots {
            let State::Sleeping { until_ms } = slot.state else { continue };
            if now < until_ms {
                continue;
            }
            let dt = now.saturating_sub(slot.last_ms);
            slot.last_ms = now;
            match slot.co.resume(dt) {
                Ok(Step::Wait(ms)) => slot.state = State::Sleeping { until_ms: now.saturating_add(ms) },
                Ok(Step::Done) => {
                    slot.state = State::Finished;
                    self.host.log(&slot.manifest.name, Level::Info, "finished");
                }
                Err(e) => {
                    slot.state = State::Failed;
                    self.host.log(&slot.manifest.name, Level::Error, &format!("stopped: {e}"));
                }
            }
        }
    }

    /// Name, folder and state of each loaded script, in load order.
    pub fn scripts(&self) -> impl Iterator<Item = (&str, &Path, &State)> {
        self.slots.iter().map(|s| (s.manifest.name.as_str(), s.dir.as_path(), &s.state))
    }
}
