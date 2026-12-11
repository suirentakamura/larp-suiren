//! What a language runtime gives the scheduler, and what the host gives
//! the runtime.

use crate::manifest::Manifest;

/// How serious a script's log line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

/// What the host offers every script. Shared by all scripts and all
/// runtimes; calls come from the thread that ticks the scheduler.
pub trait Host: Send + Sync {
    /// A line from `script`.
    fn log(&self, script: &str, level: Level, message: &str);
    /// Milliseconds since the host started; never goes back.
    fn now_ms(&self) -> u64;
    /// The title's memory by field name, if this host has any. Scripts
    /// reach it only with `memory.read` / `memory.write`.
    fn fields(&self) -> Option<&crate::memory::FieldMap> {
        None
    }
}

/// Why a script stopped, or could not start.
#[derive(Debug, thiserror::Error)]
pub enum ScriptError {
    /// The source did not compile or load.
    #[error("load: {0}")]
    Load(String),
    /// The script failed while running.
    #[error("run: {0}")]
    Run(String),
    /// The script used up its time budget in one slice.
    #[error("over its budget for one slice")]
    Budget,
}

/// What a script did in one slice of running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Asked to sleep this many milliseconds before the next slice.
    Wait(u64),
    /// Returned: the script is over.
    Done,
}

/// One running script, as a coroutine the scheduler resumes.
pub trait Coroutine {
    /// Runs the script until it asks to wait or ends. `dt_ms` is the time
    /// since its last slice (0 for the first); the script sees it as the
    /// result of its last wait.
    fn resume(&mut self, dt_ms: u64) -> Result<Step, ScriptError>;
}

/// A language the host can run scripts in.
pub trait ScriptRuntime {
    /// Compiles `source` (the manifest's entry file) into a script that
    /// has not yet run.
    fn load(
        &self,
        manifest: &Manifest,
        source: &str,
        host: std::sync::Arc<dyn Host>,
    ) -> Result<Box<dyn Coroutine>, ScriptError>;

    /// The extension the entry file must have (without the dot).
    fn extension(&self) -> &'static str;
}
