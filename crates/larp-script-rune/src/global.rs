//! The one script engine of the process: [`start`] names the scripts
//! folder, and [`tick`] (a plain `fn()`, as a present hook wants) runs it.
//!
//! Rune's VM is not `Send`, so the engine is built on the first `tick`, on
//! the thread that ticks, and stays there. Only the first thread to tick
//! owns the engine; a tick from any other thread does nothing.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use larp_script::memory::FieldMap;
use larp_script::{Engine, Host, Level};

use crate::RuneRuntime;

/// Logs through `tracing`, and counts time from when it was made.
struct TracingHost {
    start: Instant,
}

impl Host for TracingHost {
    fn log(&self, script: &str, level: Level, message: &str) {
        match level {
            Level::Info => tracing::info!(script, "{message}"),
            Level::Warn => tracing::warn!(script, "{message}"),
            Level::Error => tracing::error!(script, "{message}"),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn fields(&self) -> Option<&FieldMap> {
        FIELDS.get()
    }
}

static SCRIPTS_DIR: OnceLock<PathBuf> = OnceLock::new();
static FIELDS: OnceLock<FieldMap> = OnceLock::new();
static OWNER_TAKEN: AtomicBool = AtomicBool::new(false);

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
}

/// Names the folder the scripts are loaded from, and the game memory
/// fields they may name (`None`: no `mem::*`). The scripts run once
/// [`tick`] is called. Only the first call counts.
pub fn start(scripts_dir: &Path, fields: Option<FieldMap>) {
    if SCRIPTS_DIR.set(scripts_dir.to_owned()).is_err() {
        tracing::warn!("scripts: start called twice; keeping the first");
        return;
    }
    if let Some(fields) = fields {
        let _ = FIELDS.set(fields);
    }
}

/// Runs a slice of every script that is due. Does nothing before [`start`].
pub fn tick() {
    let Some(dir) = SCRIPTS_DIR.get() else { return };
    ENGINE.with(|cell| {
        let mut engine = cell.borrow_mut();
        if engine.is_none() {
            // Only one thread may own the engine; claim it on first use.
            if OWNER_TAKEN.swap(true, Ordering::AcqRel) {
                return;
            }
            let runtime = match RuneRuntime::new() {
                Ok(runtime) => runtime,
                Err(e) => {
                    tracing::error!("scripts: the Rune runtime did not start: {e}");
                    return;
                }
            };
            let host = Arc::new(TracingHost { start: Instant::now() });
            let mut built = Engine::new(Box::new(runtime), host);
            built.load_dir(dir);
            *engine = Some(built);
        }
        if let Some(engine) = engine.as_mut() {
            engine.tick();
        }
    });
}
