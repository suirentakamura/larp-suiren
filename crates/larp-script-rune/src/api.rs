//! What scripts can call: the `larp` and `mem` modules (and `net`, in
//! `netapi.rs`). Every call reads the running script from [`CURRENT`],
//! which the runtime sets around each slice.

use std::cell::RefCell;
use std::sync::Arc;

use larp_script::memory::Num;
use larp_script::{Host, Level, Manifest};
use rune::runtime::VmResult;
use rune::{ContextError, Module};

/// What the running script was granted.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Grants {
    pub mem_read: bool,
    pub mem_write: bool,
    pub net: bool,
}

impl Grants {
    pub(crate) fn of(manifest: &Manifest) -> Self {
        Self {
            mem_read: manifest.allows("memory.read"),
            mem_write: manifest.allows("memory.write"),
            net: manifest.allows("net"),
        }
    }
}

pub(crate) struct Current {
    pub host: Arc<dyn Host>,
    pub name: String,
    pub grants: Grants,
}

thread_local! {
    /// The script running on this thread.
    pub(crate) static CURRENT: RefCell<Option<Current>> = const { RefCell::new(None) };
}

/// Runs `f` with the running script; `None` outside a slice.
pub(crate) fn with_current<R>(f: impl FnOnce(&Current) -> R) -> Option<R> {
    CURRENT.with(|c| c.borrow().as_ref().map(f))
}

/// `larp::log(text)`: a line in the log, as an info line.
#[rune::function]
fn log(text: &str) {
    with_current(|c| c.host.log(&c.name, Level::Info, text));
}

/// `larp::warn(text)`: a line in the log, as a warning.
#[rune::function]
fn warn(text: &str) {
    with_current(|c| c.host.log(&c.name, Level::Warn, text));
}

/// `larp::now_ms()`: milliseconds since the host started.
#[rune::function]
fn now_ms() -> i64 {
    let now = with_current(|c| c.host.now_ms()).unwrap_or(0);
    i64::try_from(now).unwrap_or(i64::MAX)
}

/// Runs `f` on the field map, or stops the script with a message saying why not.
fn fields<R>(
    need_write: bool,
    f: impl FnOnce(&larp_script::memory::FieldMap) -> Result<R, larp_script::memory::MemError>,
) -> VmResult<R> {
    let outcome = with_current(|c| {
        let allowed = if need_write { c.grants.mem_write } else { c.grants.mem_read };
        if !allowed {
            let p = if need_write { "memory.write" } else { "memory.read" };
            return Err(format!("this script has not been granted `{p}`"));
        }
        match c.host.fields() {
            None => Err("this host has no game memory fields".to_owned()),
            Some(map) => f(map).map_err(|e| e.to_string()),
        }
    });
    match outcome {
        Some(Ok(v)) => VmResult::Ok(v),
        Some(Err(message)) => VmResult::panic(message),
        None => VmResult::panic("mem:: called outside a script slice".to_owned()),
    }
}

/// `mem::get_int(name)`: an integer field.
#[rune::function]
fn get_int(name: &str) -> VmResult<i64> {
    fields(false, |m| match m.read(name)? {
        Num::Int(v) => Ok(v),
        Num::Float(_) => Err(larp_script::memory::MemError::Type {
            name: name.to_owned(),
            expected: "a float",
            got: "an integer",
        }),
    })
}

/// `mem::get_float(name)`: a float field.
#[rune::function]
fn get_float(name: &str) -> VmResult<f64> {
    fields(false, |m| match m.read(name)? {
        Num::Float(v) => Ok(v),
        Num::Int(_) => Err(larp_script::memory::MemError::Type {
            name: name.to_owned(),
            expected: "an integer",
            got: "a float",
        }),
    })
}

/// `mem::set_int(name, value)`: store into a writable integer field.
#[rune::function]
fn set_int(name: &str, value: i64) -> VmResult<()> {
    fields(true, |m| m.write(name, Num::Int(value)))
}

/// `mem::set_float(name, value)`: store into a writable float field.
#[rune::function]
fn set_float(name: &str, value: f64) -> VmResult<()> {
    fields(true, |m| m.write(name, Num::Float(value)))
}

/// `larp::sin(radians)` (Rune has no trigonometry of its own).
#[rune::function]
fn sin(x: f64) -> f64 {
    x.sin()
}

/// `larp::cos(radians)`
#[rune::function]
fn cos(x: f64) -> f64 {
    x.cos()
}

/// `larp::atan2(y, x)`: the angle of the point (x, y), in radians.
#[rune::function]
fn atan2(y: f64, x: f64) -> f64 {
    y.atan2(x)
}

pub(crate) fn larp_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("larp")?;
    m.function_meta(log)?;
    m.function_meta(warn)?;
    m.function_meta(now_ms)?;
    m.function_meta(sin)?;
    m.function_meta(cos)?;
    m.function_meta(atan2)?;
    Ok(m)
}

pub(crate) fn mem_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("mem")?;
    m.function_meta(get_int)?;
    m.function_meta(get_float)?;
    m.function_meta(set_int)?;
    m.function_meta(set_float)?;
    Ok(m)
}
