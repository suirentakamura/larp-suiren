//! Rune (<https://rune-rs.github.io>) as the language of `larp-script`.
//!
//! A script's entry file defines `pub fn main()`. `main` waits by
//! yielding a number of milliseconds and gets the time that really passed
//! back as the value of the `yield`:
//!
//! ```text
//! pub fn main() {
//!     larp::log("hello");
//!     loop {
//!         let waited = yield 1000;       // sleep one second
//!         larp::log(`woke after ${waited} ms`);
//!     }
//! }
//! ```
//!
//! What a script can reach is what [`RuneRuntime::new`] installs: Rune's
//! core modules (no files, no network, no processes, no stdout) and the
//! `larp` module below.

mod api;
mod global;
mod netapi;

use std::sync::Arc;

use api::{CURRENT, Current, Grants};
use larp_script::{Coroutine, Host, Manifest, ScriptError, ScriptRuntime, Step};
use rune::runtime::{Generator, GeneratorState, RuntimeContext, budget};
use rune::termcolor::{Buffer, NoColor};
use rune::{Context, Diagnostics, Source, Sources, Vm};

pub use global::{start, tick};
pub use larp_script::memory;

/// What one slice of a script may cost, in VM instructions, before it is
/// stopped. A script that loops without a `yield` hits this.
pub const DEFAULT_BUDGET: usize = 2_000_000;

/// The Rune runtime. Cheap to share: the compiled context is built once.
pub struct RuneRuntime {
    context: Context,
    runtime: Arc<RuntimeContext>,
    budget: usize,
}

impl RuneRuntime {
    pub fn new() -> Result<Self, String> {
        Self::with_budget(DEFAULT_BUDGET)
    }

    /// A runtime whose scripts get `budget` VM instructions per slice.
    pub fn with_budget(budget: usize) -> Result<Self, String> {
        let build = || -> Result<(Context, Arc<RuntimeContext>), rune::ContextError> {
            // `false`: no stdout for scripts; they log through `larp::log`.
            let mut context = Context::with_config(false)?;
            context.install(api::larp_module()?)?;
            context.install(api::mem_module()?)?;
            context.install(netapi::net_module()?)?;
            let runtime = Arc::new(context.runtime()?);
            Ok((context, runtime))
        };
        let (context, runtime) = build().map_err(|e| e.to_string())?;
        Ok(Self { context, runtime, budget })
    }
}

impl ScriptRuntime for RuneRuntime {
    fn extension(&self) -> &'static str {
        "rn"
    }

    fn load(
        &self,
        manifest: &Manifest,
        source: &str,
        host: Arc<dyn Host>,
    ) -> Result<Box<dyn Coroutine>, ScriptError> {
        let mut sources = Sources::new();
        let src = Source::memory(source).map_err(|e| ScriptError::Load(e.to_string()))?;
        sources.insert(src).map_err(|e| ScriptError::Load(e.to_string()))?;

        let mut diagnostics = Diagnostics::new();
        let built = rune::prepare(&mut sources)
            .with_context(&self.context)
            .with_diagnostics(&mut diagnostics)
            .build();
        let unit = match built {
            Ok(unit) => unit,
            Err(_) => return Err(ScriptError::Load(render(&diagnostics, &sources))),
        };

        let mut vm = Vm::new(self.runtime.clone(), Arc::new(unit));
        let generator = vm
            .execute(["main"], ())
            .map_err(|e| ScriptError::Load(format!("no `pub fn main()`: {e}")))?
            .into_generator()
            .into_owned();
        Ok(Box::new(RuneScript {
            name: manifest.name.clone(),
            grants: Grants::of(manifest),
            host,
            generator,
            budget: self.budget,
        }))
    }
}

/// Compiler diagnostics as plain text, one message per line.
fn render(diagnostics: &Diagnostics, sources: &Sources) -> String {
    let mut out = NoColor::new(Buffer::no_color());
    if diagnostics.emit(&mut out, sources).is_err() {
        return "compile failed (diagnostics could not be rendered)".to_owned();
    }
    String::from_utf8_lossy(out.get_ref().as_slice()).trim().to_owned()
}

struct RuneScript {
    name: String,
    grants: Grants,
    host: Arc<dyn Host>,
    generator: Generator<Vm>,
    budget: usize,
}

impl Coroutine for RuneScript {
    fn resume(&mut self, dt_ms: u64) -> Result<Step, ScriptError> {
        let dt = rune::to_value(i64::try_from(dt_ms).unwrap_or(i64::MAX))
            .map_err(|e| ScriptError::Run(e.to_string()))?;

        CURRENT.with(|c| {
            *c.borrow_mut() = Some(Current {
                host: self.host.clone(),
                name: self.name.clone(),
                grants: self.grants,
            });
        });
        let generator = &mut self.generator;
        let result = budget::with(self.budget, || generator.resume(dt)).call().into_result();
        CURRENT.with(|c| *c.borrow_mut() = None);

        match result {
            Ok(GeneratorState::Yielded(value)) => match rune::from_value::<i64>(value) {
                Ok(ms) if ms >= 0 => Ok(Step::Wait(ms as u64)),
                Ok(ms) => Err(ScriptError::Run(format!("yield of {ms}: milliseconds cannot be negative"))),
                Err(_) => Err(ScriptError::Run("`yield` takes a whole number of milliseconds".into())),
            },
            Ok(GeneratorState::Complete(_)) => Ok(Step::Done),
            Err(e) => {
                let text = e.to_string();
                // Rune reports a spent budget as "Halted for unexpected
                // reason `limited`"; the text is checked by a test.
                if text.contains("`limited`") {
                    Err(ScriptError::Budget)
                } else {
                    Err(ScriptError::Run(text))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
