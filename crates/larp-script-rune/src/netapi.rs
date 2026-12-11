//! The `net` module: a two-player link for scripts holding the `net`
//! permission. One link per process, shared by the scripts that hold it;
//! the first `host`/`join` makes it and `stop` ends it.
//!
//! ```text
//! net::host(7777, "password")          // listen on all interfaces (LAN)
//! net::join("192.168.1.20:7777", "password")
//! net::status()        // "idle" | "waiting" | "connecting" | "connected" | "closed: why"
//! net::emit("name", [1, 2.5, "x", true, ()])   // reliable, in order; false if not connected
//! net::next_event()    // Some(("name", [..])) or None
//! net::state_set("k", v) / net::state_get("k") // the host owns the store
//! net::publish([x, y, z, yaw])  // your entity, up to 16 numbers
//! net::remote()        // the other player's entity, interpolated, or None
//! net::stop()
//! ```
//!
//! Wrong use (no `net` grant, a bad address, an unsupported value, too
//! long a name) stops the script with a message. Being disconnected does
//! not: `emit`/`state_set` return `false` and the script carries on.

use std::cell::RefCell;
use std::net::{SocketAddr, ToSocketAddrs};

use larp_coop::{Coop, GameError, SessionError, State, Value as Wire};
use rune::runtime::VmResult;
use rune::{ContextError, Module, Value};

use crate::api::with_current;

const GAME_TAG: &str = "larp-coop/1";

thread_local! {
    static LINK: RefCell<Option<Coop>> = const { RefCell::new(None) };
}

fn need_grant() -> VmResult<()> {
    match with_current(|c| c.grants.net) {
        Some(true) => VmResult::Ok(()),
        Some(false) => VmResult::panic("this script has not been granted `net`".to_owned()),
        None => VmResult::panic("net:: called outside a script slice".to_owned()),
    }
}

fn to_wire(v: &Value) -> Option<Wire> {
    if let Ok(()) = rune::from_value::<()>(v.clone()) {
        return Some(Wire::Nil);
    }
    if let Ok(b) = rune::from_value::<bool>(v.clone()) {
        return Some(Wire::Bool(b));
    }
    if let Ok(i) = rune::from_value::<i64>(v.clone()) {
        return Some(Wire::Int(i));
    }
    if let Ok(f) = rune::from_value::<f64>(v.clone()) {
        return Some(Wire::Float(f));
    }
    rune::from_value::<String>(v.clone()).ok().map(Wire::Str)
}

fn from_wire(v: Wire) -> Result<Value, rune::runtime::RuntimeError> {
    match v {
        Wire::Nil => rune::to_value(()),
        Wire::Bool(b) => rune::to_value(b),
        Wire::Int(i) => rune::to_value(i),
        Wire::Float(f) => rune::to_value(f),
        Wire::Str(s) => rune::to_value(s),
    }
}

/// Runs `f` on the link; stops the script if there is none.
fn link<R>(f: impl FnOnce(&Coop) -> R) -> VmResult<R> {
    match LINK.with(|l| l.borrow().as_ref().map(f)) {
        Some(r) => VmResult::Ok(r),
        None => VmResult::panic("no link: call net::host or net::join first".to_owned()),
    }
}

/// Maps a send result: `Ok(true)` sent, `Ok(false)` not connected or
/// queue full, an error for what the script got wrong.
fn sent(r: Result<(), GameError>) -> VmResult<bool> {
    match r {
        Ok(()) => VmResult::Ok(true),
        Err(GameError::Session(SessionError::NotConnected)) => VmResult::Ok(false),
        Err(GameError::Session(SessionError::Send(larp_coop::SendError::QueueFull))) => VmResult::Ok(false),
        Err(e) => VmResult::panic(e.to_string()),
    }
}

fn start(make: impl FnOnce() -> std::io::Result<Coop>) -> VmResult<()> {
    if LINK.with(|l| l.borrow().is_some()) {
        return VmResult::panic("a link is already active: call net::stop() first".to_owned());
    }
    match make() {
        Ok(coop) => {
            LINK.with(|l| *l.borrow_mut() = Some(coop));
            VmResult::Ok(())
        }
        Err(e) => VmResult::panic(format!("cannot open the socket: {e}")),
    }
}

/// `net::host(port, password)`: wait for one player on UDP `port`.
#[rune::function]
fn host(port: i64, password: &str) -> VmResult<()> {
    rune::vm_try!(need_grant());
    let Ok(port) = u16::try_from(port) else {
        return VmResult::panic(format!("{port} is not a port"));
    };
    let bind: SocketAddr = ([0, 0, 0, 0], port).into();
    start(|| Coop::host(bind, GAME_TAG, password))
}

/// `net::join(address, password)`: connect to a host, `"ip:port"`.
#[rune::function]
fn join(address: &str, password: &str) -> VmResult<()> {
    rune::vm_try!(need_grant());
    let remote = match address.to_socket_addrs().ok().and_then(|mut a| a.next()) {
        Some(a) => a,
        None => return VmResult::panic(format!("{address:?} is not an address like \"192.168.1.20:7777\"")),
    };
    start(|| Coop::join(remote, GAME_TAG, password))
}

/// `net::stop()`: say goodbye and close. Harmless with no link.
#[rune::function]
fn stop() -> VmResult<()> {
    rune::vm_try!(need_grant());
    let taken = LINK.with(|l| l.borrow_mut().take());
    if let Some(coop) = taken {
        coop.stop();
    }
    VmResult::Ok(())
}

/// `net::status()`: where the link stands.
#[rune::function]
fn status() -> VmResult<String> {
    rune::vm_try!(need_grant());
    let s = LINK.with(|l| l.borrow().as_ref().map(Coop::status));
    VmResult::Ok(match s {
        None => "idle".to_owned(),
        Some(s) => match s.state {
            State::Waiting => "waiting".to_owned(),
            State::Connecting => "connecting".to_owned(),
            State::Connected => "connected".to_owned(),
            State::Closed(why) => format!("closed: {why:?}"),
        },
    })
}

/// `net::is_host()`
#[rune::function]
fn is_host() -> VmResult<bool> {
    rune::vm_try!(need_grant());
    VmResult::Ok(LINK.with(|l| l.borrow().as_ref().is_some_and(|c| c.status().is_host)))
}

/// `net::rtt_ms()`: the round trip to the other player.
#[rune::function]
fn rtt_ms() -> VmResult<f64> {
    rune::vm_try!(need_grant());
    VmResult::Ok(LINK.with(|l| l.borrow().as_ref().map_or(0.0, |c| c.status().rtt_ms)))
}

/// `net::emit(name, args)`: an event for the other player.
#[rune::function]
fn emit(name: &str, args: Vec<Value>) -> VmResult<bool> {
    rune::vm_try!(need_grant());
    let mut wire = Vec::with_capacity(args.len());
    for a in &args {
        match to_wire(a) {
            Some(w) => wire.push(w),
            None => {
                return VmResult::panic(
                    "an event argument must be (), a bool, an integer, a float or a string".to_owned(),
                );
            }
        }
    }
    let r = rune::vm_try!(link(|c| c.with(|g, _| g.emit(name, &wire))));
    sent(r)
}

/// `net::next_event()`: the oldest event from the other player, if any.
#[rune::function]
fn next_event() -> VmResult<Option<(String, Vec<Value>)>> {
    rune::vm_try!(need_grant());
    let ev = rune::vm_try!(link(|c| c.with(|g, _| g.next_event())));
    let Some((name, args)) = ev else { return VmResult::Ok(None) };
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        match from_wire(a) {
            Ok(v) => out.push(v),
            Err(e) => return VmResult::panic(e.to_string()),
        }
    }
    VmResult::Ok(Some((name, out)))
}

/// `net::state_set(key, value)`: set a shared key (`()` removes it). The
/// host sets it; a client asks the host.
#[rune::function]
fn state_set(key: &str, value: Value) -> VmResult<bool> {
    rune::vm_try!(need_grant());
    let Some(wire) = to_wire(&value) else {
        return VmResult::panic("a state value must be (), a bool, an integer, a float or a string".to_owned());
    };
    let r = rune::vm_try!(link(|c| c.with(|g, _| g.state_set(key, wire))));
    sent(r)
}

/// `net::state_get(key)`: the shared value, or `None`.
#[rune::function]
fn state_get(key: &str) -> VmResult<Option<Value>> {
    rune::vm_try!(need_grant());
    let v = rune::vm_try!(link(|c| c.with(|g, _| g.state_get(key).cloned())));
    match v.map(from_wire) {
        None => VmResult::Ok(None),
        Some(Ok(v)) => VmResult::Ok(Some(v)),
        Some(Err(e)) => VmResult::panic(e.to_string()),
    }
}

/// `net::publish(values)`: your entity, up to 16 numbers.
#[rune::function]
fn publish(values: Vec<f64>) -> VmResult<bool> {
    rune::vm_try!(need_grant());
    let v: Vec<f32> = values.iter().map(|x| *x as f32).collect();
    let r = rune::vm_try!(link(|c| c.with(|g, _| g.publish(&v))));
    sent(r)
}

/// `net::remote()`: the other player's entity, interpolated.
#[rune::function]
fn remote() -> VmResult<Option<Vec<f64>>> {
    rune::vm_try!(need_grant());
    VmResult::Ok(rune::vm_try!(link(|c| c.with(|g, now| g.remote(now)))))
}

pub(crate) fn net_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("net")?;
    m.function_meta(host)?;
    m.function_meta(join)?;
    m.function_meta(stop)?;
    m.function_meta(status)?;
    m.function_meta(is_host)?;
    m.function_meta(rtt_ms)?;
    m.function_meta(emit)?;
    m.function_meta(next_event)?;
    m.function_meta(state_set)?;
    m.function_meta(state_get)?;
    m.function_meta(publish)?;
    m.function_meta(remote)?;
    Ok(m)
}
