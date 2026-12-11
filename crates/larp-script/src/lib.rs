//! A script host that does not care which language the scripts are in.
//!
//! A script is a folder with a `script.toml` ([`Manifest`]) and an entry
//! source file. A [`ScriptRuntime`] turns the source into a [`Coroutine`];
//! the [`Engine`] resumes each one once per frame (or when its `wait` is
//! over), keeps one script's failure from stopping the others, and can
//! load everything again ([`Engine::reload`]).
//!
//! The crate knows nothing of the game, the GPU or the loader, so it
//! builds and tests on any host.

mod engine;
mod manifest;
pub mod memory;
mod runtime;

pub use engine::{Engine, LoadFailure, State};
pub use manifest::{API_VERSION, Manifest, ManifestError, PERMISSIONS};
pub use runtime::{Coroutine, Host, Level, ScriptError, ScriptRuntime, Step};

#[cfg(test)]
mod tests;
