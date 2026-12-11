//! What the two players share, on top of a [`Session`]:
//!
//! - **Events**: `emit(name, args)` reaches the peer reliably and in order.
//! - **State**: a key/value store the *host* owns. The host sets keys and
//!   every change reaches the client; the client asks (`state_set`) and
//!   sees the change only when the host has applied it and sent it back.
//!   A client that joins gets the whole store first.
//! - **Entity**: each side publishes its own small vector of numbers
//!   (say position and heading) up to 30 times a second, unreliably, and
//!   reads the other's interpolated about [`INTERP_DELAY_MS`] in the past.
//!   Each sample is a full state, so a lost one costs only a moment of
//!   hold: no delta against acked frames is needed for this size.
//!
//! Timestamps are the sender's own milliseconds as `u32` (wraps after 49
//! days of uptime). The receiver finds the clock offset as the smallest
//! `arrival - timestamp` seen in the last few seconds, which is the offset
//! plus the fastest one-way delay.

use std::collections::{HashMap, VecDeque};

use crate::endpoint::SendError;
use crate::session::{Config, Event, Session, SessionError, State};
use crate::transport::Transport;
use crate::wire::{MAX_PAYLOAD, Put, Reader};

/// How far in the past the other player's entity is shown.
pub const INTERP_DELAY_MS: i64 = 100;
/// Entity samples go out at most this often.
pub const ENTITY_INTERVAL_MS: u64 = 33;
/// Numbers in one entity.
pub const MAX_ENTITY_VALUES: usize = 16;
/// Keys in the shared store (the reliable queue must hold a full resend).
pub const MAX_STATE_KEYS: usize = 128;
const MAX_ARGS: usize = 8;
const OFFSET_WINDOW_MS: u64 = 5000;

/// A value that can cross the network.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    /// At most 255 bytes.
    Str(String),
}

impl Value {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), GameError> {
        match self {
            Value::Nil => out.put_u8(0),
            Value::Bool(b) => {
                out.put_u8(1);
                out.put_u8(u8::from(*b));
            }
            Value::Int(i) => {
                out.put_u8(2);
                out.put_u64(*i as u64);
            }
            Value::Float(f) => {
                out.put_u8(3);
                out.put_u64(f.to_bits());
            }
            Value::Str(s) => {
                out.put_u8(4);
                put_str(out, s)?;
            }
        }
        Ok(())
    }

    fn get(r: &mut Reader<'_>) -> Option<Value> {
        Some(match r.u8()? {
            0 => Value::Nil,
            1 => Value::Bool(r.u8()? != 0),
            2 => Value::Int(r.u64()? as i64),
            3 => Value::Float(f64::from_bits(r.u64()?)),
            4 => Value::Str(get_str(r)?),
            _ => return None,
        })
    }
}

fn put_str(out: &mut Vec<u8>, s: &str) -> Result<(), GameError> {
    let len = u8::try_from(s.len()).map_err(|_| GameError::TooLarge)?;
    out.put_u8(len);
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn get_str(r: &mut Reader<'_>) -> Option<String> {
    let len = usize::from(r.u8()?);
    String::from_utf8(r.bytes(len)?.to_vec()).ok()
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GameError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("a name, key or string is longer than 255 bytes, or the message is too big")]
    TooLarge,
    #[error("too many arguments (at most {MAX_ARGS}) or entity values (at most {MAX_ENTITY_VALUES})")]
    TooMany,
    #[error("the shared store is full ({MAX_STATE_KEYS} keys)")]
    StoreFull,
}

const MSG_EVENT: u8 = 1;
const MSG_STATE_SET: u8 = 2;
const MSG_STATE_REQ: u8 = 3;
const MSG_ENTITY: u8 = 4;

/// Samples of the other player's entity, and the clock offset to them.
#[derive(Default)]
pub struct Interp {
    /// `(sender timestamp, values)`, ascending by timestamp.
    samples: VecDeque<(u32, Vec<f32>)>,
    /// `(arrival ms, arrival - timestamp)`.
    offsets: VecDeque<(u64, i64)>,
}

impl Interp {
    pub fn clear(&mut self) {
        self.samples.clear();
        self.offsets.clear();
    }

    pub fn push(&mut self, now: u64, ts: u32, values: Vec<f32>) {
        self.offsets.push_back((now, now as i64 - i64::from(ts)));
        while self.offsets.front().is_some_and(|(t, _)| now.saturating_sub(*t) > OFFSET_WINDOW_MS) {
            self.offsets.pop_front();
        }
        // Keep ascending order; a sample for a timestamp already held is a
        // duplicate.
        let at = self.samples.partition_point(|(t, _)| *t < ts);
        if self.samples.get(at).is_some_and(|(t, _)| *t == ts) {
            return;
        }
        self.samples.insert(at, (ts, values));
        while self.samples.len() > 64 {
            self.samples.pop_front();
        }
    }

    /// The other player's entity as it was [`INTERP_DELAY_MS`] ago, by
    /// their clock. Holds the newest sample if the stream has stalled.
    pub fn sample(&mut self, now: u64) -> Option<Vec<f64>> {
        let offset = self.offsets.iter().map(|(_, o)| *o).min()?;
        let render = now as i64 - offset - INTERP_DELAY_MS;
        // Samples wholly before the render time except the last of them
        // are no longer needed.
        while self.samples.len() > 2 && i64::from(self.samples[1].0) <= render {
            self.samples.pop_front();
        }
        let first = self.samples.front()?;
        let last = self.samples.back()?;
        if render <= i64::from(first.0) {
            return Some(first.1.iter().map(|v| f64::from(*v)).collect());
        }
        if render >= i64::from(last.0) {
            return Some(last.1.iter().map(|v| f64::from(*v)).collect());
        }
        let after = self.samples.partition_point(|(t, _)| i64::from(*t) <= render);
        let (t0, a) = &self.samples[after - 1];
        let (t1, b) = &self.samples[after];
        let f = (render - i64::from(*t0)) as f64 / f64::from(*t1 - *t0);
        if a.len() != b.len() {
            return Some(b.iter().map(|v| f64::from(*v)).collect());
        }
        Some(a.iter().zip(b).map(|(x, y)| f64::from(*x) + (f64::from(*y) - f64::from(*x)) * f).collect())
    }
}

pub struct Game<T: Transport> {
    session: Session<T>,
    state: HashMap<String, Value>,
    events: VecDeque<(String, Vec<Value>)>,
    local: Option<Vec<f32>>,
    last_entity_send: Option<u64>,
    remote: Interp,
}

impl<T: Transport> Game<T> {
    pub fn host(transport: T, cfg: Config, now: u64) -> Self {
        Self::new(Session::host(transport, cfg, now))
    }

    pub fn join(transport: T, remote: std::net::SocketAddr, cfg: Config, now: u64) -> Self {
        Self::new(Session::join(transport, remote, cfg, now))
    }

    fn new(session: Session<T>) -> Self {
        Self {
            session,
            state: HashMap::new(),
            events: VecDeque::new(),
            local: None,
            last_entity_send: None,
            remote: Interp::default(),
        }
    }

    pub fn session(&self) -> &Session<T> {
        &self.session
    }

    pub fn state_kind(&self) -> State {
        self.session.state()
    }

    pub fn close(&mut self) {
        self.session.close();
    }

    /// Receives, applies, and sends whatever is due. Call every few ms.
    pub fn poll(&mut self, now: u64) {
        self.session.poll(now);
        while let Some(event) = self.session.next_event() {
            match event {
                Event::Connected => {
                    self.remote.clear();
                    self.last_entity_send = None;
                    if self.session.is_host() {
                        // A joining client starts from the whole store.
                        let all: Vec<(String, Value)> =
                            self.state.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                        for (k, v) in all {
                            let _ = self.send_state_set(&k, &v);
                        }
                    }
                }
                Event::Disconnected(_) => {
                    self.remote.clear();
                    if !self.session.is_host() {
                        self.state.clear();
                    }
                }
            }
        }
        while let Some(msg) = self.session.recv() {
            self.on_message(now, &msg);
        }
        self.send_entity(now);
        // Anything the handlers queued goes out this poll, not the next.
        self.session.poll(now);
    }

    fn on_message(&mut self, now: u64, msg: &[u8]) {
        let mut r = Reader::new(msg);
        match r.u8() {
            Some(MSG_EVENT) => {
                let (Some(name), Some(argc)) = (get_str(&mut r), r.u8()) else { return };
                if usize::from(argc) > MAX_ARGS {
                    return;
                }
                let mut args = Vec::new();
                for _ in 0..argc {
                    let Some(v) = Value::get(&mut r) else { return };
                    args.push(v);
                }
                if self.events.len() < 256 {
                    self.events.push_back((name, args));
                }
            }
            // Only the client takes the host's word for state.
            Some(MSG_STATE_SET) if !self.session.is_host() => {
                let (Some(key), Some(value)) = (get_str(&mut r), Value::get(&mut r)) else { return };
                self.apply_state(key, value);
            }
            // Only the host takes requests.
            Some(MSG_STATE_REQ) if self.session.is_host() => {
                let (Some(key), Some(value)) = (get_str(&mut r), Value::get(&mut r)) else { return };
                let _ = self.state_set(&key, value);
            }
            Some(MSG_ENTITY) => {
                let (Some(ts), Some(n)) = (r.u32(), r.u8()) else { return };
                if usize::from(n) > MAX_ENTITY_VALUES {
                    return;
                }
                let mut values = Vec::with_capacity(usize::from(n));
                for _ in 0..n {
                    let Some(b) = r.bytes(4) else { return };
                    values.push(f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                }
                self.remote.push(now, ts, values);
            }
            _ => {}
        }
    }

    fn apply_state(&mut self, key: String, value: Value) {
        if value == Value::Nil {
            self.state.remove(&key);
        } else if self.state.contains_key(&key) || self.state.len() < MAX_STATE_KEYS {
            self.state.insert(key, value);
        }
    }

    fn send_state_set(&mut self, key: &str, value: &Value) -> Result<(), GameError> {
        let mut out = vec![MSG_STATE_SET];
        put_str(&mut out, key)?;
        value.put(&mut out)?;
        self.send_reliable(&out)
    }

    fn send_reliable(&mut self, payload: &[u8]) -> Result<(), GameError> {
        if payload.len() > MAX_PAYLOAD {
            return Err(GameError::TooLarge);
        }
        self.session.send_reliable(payload).map_err(|e| match e {
            SessionError::Send(SendError::TooLarge) => GameError::TooLarge,
            other => GameError::Session(other),
        })
    }

    /// Sends an event to the peer. Needs a connection.
    pub fn emit(&mut self, name: &str, args: &[Value]) -> Result<(), GameError> {
        if args.len() > MAX_ARGS {
            return Err(GameError::TooMany);
        }
        let mut out = vec![MSG_EVENT];
        put_str(&mut out, name)?;
        out.put_u8(args.len() as u8);
        for a in args {
            a.put(&mut out)?;
        }
        self.send_reliable(&out)
    }

    /// The next event from the peer, oldest first.
    pub fn next_event(&mut self) -> Option<(String, Vec<Value>)> {
        self.events.pop_front()
    }

    /// The store's value for `key`.
    pub fn state_get(&self, key: &str) -> Option<&Value> {
        self.state.get(key)
    }

    /// The host sets `key` (a `Nil` removes it) and tells the client; the
    /// client asks the host, and its own view changes when the host's
    /// answer arrives.
    pub fn state_set(&mut self, key: &str, value: Value) -> Result<(), GameError> {
        if self.session.is_host() {
            if value != Value::Nil && !self.state.contains_key(key) && self.state.len() >= MAX_STATE_KEYS {
                return Err(GameError::StoreFull);
            }
            // Check it encodes before changing anything.
            let mut probe = Vec::new();
            put_str(&mut probe, key)?;
            value.put(&mut probe)?;
            self.apply_state(key.to_owned(), value.clone());
            if self.session.state() == State::Connected {
                self.send_state_set(key, &value)?;
            }
            Ok(())
        } else {
            let mut out = vec![MSG_STATE_REQ];
            put_str(&mut out, key)?;
            value.put(&mut out)?;
            self.send_reliable(&out)
        }
    }

    /// Sets this player's entity, sent at the next opportunity.
    pub fn publish(&mut self, values: &[f32]) -> Result<(), GameError> {
        if values.len() > MAX_ENTITY_VALUES {
            return Err(GameError::TooMany);
        }
        self.local = Some(values.to_vec());
        Ok(())
    }

    /// The other player's entity, interpolated; `None` before any arrives.
    pub fn remote(&mut self, now: u64) -> Option<Vec<f64>> {
        self.remote.sample(now)
    }

    fn send_entity(&mut self, now: u64) {
        let Some(values) = &self.local else { return };
        if self.session.state() != State::Connected {
            return;
        }
        if self.last_entity_send.is_some_and(|t| now.saturating_sub(t) < ENTITY_INTERVAL_MS) {
            return;
        }
        let mut out = vec![MSG_ENTITY];
        out.put_u32(now as u32);
        out.put_u8(values.len() as u8);
        for v in values {
            out.extend_from_slice(&v.to_le_bytes());
        }
        if self.session.send_unreliable(&out).is_ok() {
            self.last_entity_send = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::CloseReason;
    use crate::transport::sim::{Link, MemEnd, MemNet};
    use crate::wire::hash32;

    const HOST: &str = "10.0.0.1:7000";
    const CLIENT: &str = "10.0.0.2:7001";

    fn cfg() -> Config {
        Config::new(1, hash32("pw"))
    }

    fn pair(net: &MemNet) -> (Game<MemEnd>, Game<MemEnd>) {
        (
            Game::host(net.endpoint(HOST), cfg(), 0),
            Game::join(net.endpoint(CLIENT), HOST.parse().unwrap(), cfg(), 0),
        )
    }

    fn run(net: &MemNet, a: &mut Game<MemEnd>, b: &mut Game<MemEnd>, ms: u64) {
        let end = net.clock.get() + ms;
        while net.clock.get() < end {
            net.clock.set(net.clock.get() + 5);
            a.poll(net.clock.get());
            b.poll(net.clock.get());
        }
    }

    fn connected(link: Link, seed: u64) -> (MemNet, Game<MemEnd>, Game<MemEnd>) {
        let net = MemNet::new(link, seed);
        let (mut h, mut c) = pair(&net);
        run(&net, &mut h, &mut c, 4000);
        assert_eq!(h.state_kind(), State::Connected);
        assert_eq!(c.state_kind(), State::Connected);
        (net, h, c)
    }

    #[test]
    fn values_round_trip_through_events() {
        let (net, mut h, mut c) = connected(Link::PERFECT, 1);
        let args = vec![
            Value::Nil,
            Value::Bool(true),
            Value::Int(-5),
            Value::Float(2.5),
            Value::Str("héllo".into()),
        ];
        h.emit("go", &args).unwrap();
        c.emit("back", &[Value::Int(1)]).unwrap();
        run(&net, &mut h, &mut c, 100);
        assert_eq!(c.next_event(), Some(("go".into(), args)));
        assert_eq!(h.next_event(), Some(("back".into(), vec![Value::Int(1)])));
        assert_eq!(c.next_event(), None);
    }

    #[test]
    fn events_arrive_in_order_over_a_bad_link() {
        let (net, mut h, mut c) = connected(Link { loss_pct: 25, dup_pct: 10, latency_ms: 15, jitter_ms: 40 }, 3);
        for i in 0..100 {
            h.emit("n", &[Value::Int(i)]).unwrap();
            run(&net, &mut h, &mut c, 10);
        }
        run(&net, &mut h, &mut c, 5000);
        let got: Vec<_> = std::iter::from_fn(|| c.next_event()).map(|(_, a)| a[0].clone()).collect();
        assert_eq!(got, (0..100).map(Value::Int).collect::<Vec<_>>());
    }

    #[test]
    fn oversized_and_excessive_messages_are_refused() {
        let (_net, mut h, _c) = connected(Link::PERFECT, 1);
        let long = "x".repeat(256);
        assert_eq!(h.emit(&long, &[]), Err(GameError::TooLarge));
        assert_eq!(h.emit("e", &[Value::Str(long.clone())]), Err(GameError::TooLarge));
        assert_eq!(h.emit("e", &vec![Value::Nil; MAX_ARGS + 1]), Err(GameError::TooMany));
        assert_eq!(h.publish(&[0.0; MAX_ENTITY_VALUES + 1]), Err(GameError::TooMany));
        assert_eq!(h.state_set(&long, Value::Int(1)), Err(GameError::TooLarge));
        // A refused set changed nothing.
        assert_eq!(h.state_get(&long), None);
    }

    #[test]
    fn host_state_reaches_the_client_and_a_late_joiner_gets_all_of_it() {
        let net = MemNet::new(Link::PERFECT, 1);
        let mut h = Game::host(net.endpoint(HOST), cfg(), 0);
        h.state_set("phase", Value::Str("lobby".into())).unwrap();
        h.state_set("round", Value::Int(1)).unwrap();
        assert_eq!(h.state_get("round"), Some(&Value::Int(1)));

        let mut c = Game::join(net.endpoint(CLIENT), HOST.parse().unwrap(), cfg(), 0);
        run(&net, &mut h, &mut c, 300);
        assert_eq!(c.state_get("phase"), Some(&Value::Str("lobby".into())));
        assert_eq!(c.state_get("round"), Some(&Value::Int(1)));

        h.state_set("round", Value::Int(2)).unwrap();
        h.state_set("phase", Value::Nil).unwrap();
        run(&net, &mut h, &mut c, 100);
        assert_eq!(c.state_get("round"), Some(&Value::Int(2)));
        assert_eq!(c.state_get("phase"), None, "Nil removes a key");
    }

    #[test]
    fn a_client_write_is_a_request_the_host_decides() {
        let (net, mut h, mut c) = connected(Link::PERFECT, 1);
        c.state_set("ready", Value::Bool(true)).unwrap();
        assert_eq!(c.state_get("ready"), None, "not visible until the host applies it");
        run(&net, &mut h, &mut c, 100);
        assert_eq!(h.state_get("ready"), Some(&Value::Bool(true)));
        assert_eq!(c.state_get("ready"), Some(&Value::Bool(true)));
    }

    #[test]
    fn the_store_is_capped() {
        let (_net, mut h, _c) = connected(Link::PERFECT, 1);
        for i in 0..MAX_STATE_KEYS {
            h.state_set(&format!("k{i}"), Value::Int(i as i64)).unwrap();
        }
        assert_eq!(h.state_set("one-too-many", Value::Int(0)), Err(GameError::StoreFull));
        h.state_set("k0", Value::Int(99)).unwrap(); // existing keys still change
    }

    #[test]
    fn a_client_forgets_the_store_when_it_loses_the_host() {
        let (net, mut h, mut c) = connected(Link::PERFECT, 1);
        h.state_set("a", Value::Int(1)).unwrap();
        run(&net, &mut h, &mut c, 100);
        assert_eq!(c.state_get("a"), Some(&Value::Int(1)));
        h.close();
        run(&net, &mut h, &mut c, 100);
        assert_eq!(c.session().state(), State::Closed(CloseReason::PeerLeft));
        assert_eq!(c.state_get("a"), None);
    }

    #[test]
    fn a_moving_entity_is_seen_smoothly_under_loss_and_jitter() {
        let (net, mut h, mut c) = connected(Link { loss_pct: 15, dup_pct: 5, latency_ms: 30, jitter_ms: 20 }, 7);
        // The host moves at 0.1 units/ms along x.
        let t0 = net.clock.get();
        let mut worst: f64 = 0.0;
        let mut checked = 0;
        for _ in 0..400 {
            let now = net.clock.get();
            h.publish(&[((now - t0) as f32) * 0.1, 5.0]).unwrap();
            run(&net, &mut h, &mut c, 10);
            let now = net.clock.get();
            if now - t0 > 1500
                && let Some(v) = c.remote(now)
            {
                // Shown about 100 ms (delay) + the one-way delay behind.
                let shown_at = v[0] / 0.1;
                let behind = (now - t0) as f64 - shown_at;
                worst = worst.max((behind - 130.0).abs());
                assert_eq!(v[1], 5.0);
                checked += 1;
            }
        }
        assert!(checked > 100);
        assert!(worst < 60.0, "entity strayed {worst} ms from the expected delay");
    }

    #[test]
    fn interp_lerps_holds_and_ignores_duplicates_and_disorder() {
        let mut i = Interp::default();
        // Zero offset: arrival == timestamp.
        i.push(1000, 1000, vec![0.0]);
        i.push(1100, 1100, vec![10.0]);
        i.push(1100, 1100, vec![999.0]); // duplicate timestamp: ignored
        i.push(1050, 1050, vec![5.0]); // arrives late: sorted in
        // now=1200 -> render=1100 -> exactly the last sample.
        assert_eq!(i.sample(1200), Some(vec![10.0]));
        // render=1025 -> between 1000 and 1050.
        let mut i2 = Interp::default();
        i2.push(1000, 1000, vec![0.0]);
        i2.push(1100, 1100, vec![10.0]);
        assert_eq!(i2.sample(1150), Some(vec![5.0])); // render 1050
        // Stalled stream: holds the newest.
        assert_eq!(i2.sample(9000), Some(vec![10.0]));
        // Before the first sample: holds the first.
        let mut i3 = Interp::default();
        i3.push(5000, 5000, vec![7.0]);
        assert_eq!(i3.sample(5050), Some(vec![7.0]));
        assert_eq!(Interp::default().sample(0), None);
    }

    #[test]
    fn garbage_messages_are_ignored() {
        let (net, mut h, mut c) = connected(Link::PERFECT, 1);
        // Hand-built reliable junk through the session layer.
        c.session.send_reliable(&[MSG_EVENT, 200]).unwrap(); // name length past the end
        c.session.send_reliable(&[99, 1, 2, 3]).unwrap(); // unknown kind
        c.session.send_reliable(&[MSG_ENTITY, 0, 0, 0, 0, 200]).unwrap(); // too many values
        c.emit("fine", &[]).unwrap();
        run(&net, &mut h, &mut c, 100);
        assert_eq!(h.next_event(), Some(("fine".into(), vec![])));
        assert_eq!(h.next_event(), None);
        assert_eq!(h.state_kind(), State::Connected);
    }
}
