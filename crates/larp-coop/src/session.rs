//! A two-peer session: one host, one client, over a [`Transport`].
//!
//! Handshake (client resends `Hello` every [`HELLO_INTERVAL_MS`]):
//!
//! ```text
//! client                                host
//!   Hello{tag, token, nonce}  ------>   checks tag and token, one peer only
//!   <------  Welcome{nonce, session}    (or Reject{nonce, reason})
//!   Data{session, ...}        <----->   both sides, until Bye or silence
//! ```
//!
//! The `session` id on every Data packet keeps a stale or foreign sender
//! from feeding the link; packets from any address but the peer's are
//! ignored. This is not encryption or authentication against an attacker
//! on the path: the token only keeps strangers and mismatched games out.
//!
//! The session has no thread and no clock: the owner calls
//! [`Session::poll`] often (a few ms apart) with the time in ms.

use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::net::SocketAddr;

use crate::endpoint::{Endpoint, SendError};
use crate::transport::Transport;
use crate::wire::{self, Kind, Put, Reader};

pub const HELLO_INTERVAL_MS: u64 = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Identifies the game and its protocol version; both sides must match.
    pub game_tag: u32,
    /// A shared secret ([`wire::hash32`] of a password); 0 for none.
    pub token: u32,
    /// How long silence is tolerated, in ms.
    pub timeout_ms: u64,
}

impl Config {
    pub fn new(game_tag: u32, token: u32) -> Self {
        Self { game_tag, token, timeout_ms: 5000 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    BadGame = 1,
    BadToken = 2,
    Full = 3,
}

impl RejectReason {
    fn from_u8(b: u8) -> Option<Self> {
        Some(match b {
            1 => Self::BadGame,
            2 => Self::BadToken,
            3 => Self::Full,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    Rejected(RejectReason),
    TimedOut,
    PeerLeft,
    Local,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Host with nobody connected.
    Waiting,
    /// Client sending `Hello`.
    Connecting,
    Connected,
    /// Over. A host returns to `Waiting` when its peer goes; a client stays
    /// closed.
    Closed(CloseReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Connected,
    Disconnected(CloseReason),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    #[error("not connected")]
    NotConnected,
    #[error(transparent)]
    Send(#[from] SendError),
}

enum Role {
    Host,
    Client { remote: SocketAddr, nonce: u32, started: u64, last_hello: Option<u64> },
}

pub struct Session<T: Transport> {
    transport: T,
    cfg: Config,
    role: Role,
    state: State,
    peer: Option<SocketAddr>,
    peer_nonce: u32,
    session: u32,
    endpoint: Endpoint,
    events: VecDeque<Event>,
}

fn random_u32(salt: impl std::hash::Hash) -> u32 {
    let h = RandomState::new().hash_one(salt);
    (h as u32) | 1
}

impl<T: Transport> Session<T> {
    /// A host waiting for one peer on `transport`'s address.
    pub fn host(transport: T, cfg: Config, now: u64) -> Self {
        Self {
            transport,
            cfg,
            role: Role::Host,
            state: State::Waiting,
            peer: None,
            peer_nonce: 0,
            session: 0,
            endpoint: Endpoint::new(now),
            events: VecDeque::new(),
        }
    }

    /// A client that will connect to `remote`.
    pub fn join(transport: T, remote: SocketAddr, cfg: Config, now: u64) -> Self {
        let nonce = random_u32((now, remote));
        Self {
            transport,
            cfg,
            role: Role::Client { remote, nonce, started: now, last_hello: None },
            state: State::Connecting,
            peer: None,
            peer_nonce: 0,
            session: 0,
            endpoint: Endpoint::new(now),
            events: VecDeque::new(),
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn is_host(&self) -> bool {
        matches!(self.role, Role::Host)
    }

    pub fn peer(&self) -> Option<SocketAddr> {
        self.peer
    }

    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.transport.local_addr()
    }

    pub fn rtt_ms(&self) -> f64 {
        self.endpoint.rtt_ms()
    }

    /// Connection changes since the last call.
    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    pub fn send_reliable(&mut self, payload: &[u8]) -> Result<(), SessionError> {
        if self.state != State::Connected {
            return Err(SessionError::NotConnected);
        }
        Ok(self.endpoint.queue_reliable(payload)?)
    }

    pub fn send_unreliable(&mut self, payload: &[u8]) -> Result<(), SessionError> {
        if self.state != State::Connected {
            return Err(SessionError::NotConnected);
        }
        Ok(self.endpoint.queue_unreliable(payload)?)
    }

    /// The next message from the peer (reliable ones in order).
    pub fn recv(&mut self) -> Option<Vec<u8>> {
        self.endpoint.pop()
    }

    /// Tells the peer goodbye and stops.
    pub fn close(&mut self) {
        if self.state == State::Connected
            && let Some(peer) = self.peer
        {
            let mut bye = wire::packet(Kind::Bye);
            bye.put_u32(self.session);
            for _ in 0..3 {
                self.transport.send_to(peer, &bye);
            }
        }
        if !matches!(self.state, State::Closed(_)) {
            self.state = State::Closed(CloseReason::Local);
            self.peer = None;
        }
    }

    /// Receives everything waiting, then sends whatever is due.
    pub fn poll(&mut self, now: u64) {
        while let Some((data, from)) = self.transport.recv_from() {
            self.handle(now, &data, from);
        }
        self.tick(now);
    }

    fn tick(&mut self, now: u64) {
        match self.state {
            State::Connecting => {
                let Role::Client { remote, nonce, started, last_hello } = &mut self.role else { return };
                if now.saturating_sub(*started) >= self.cfg.timeout_ms {
                    self.state = State::Closed(CloseReason::TimedOut);
                    self.events.push_back(Event::Disconnected(CloseReason::TimedOut));
                    return;
                }
                if last_hello.is_none_or(|t| now.saturating_sub(t) >= HELLO_INTERVAL_MS) {
                    let mut p = wire::packet(Kind::Hello);
                    p.put_u32(self.cfg.game_tag);
                    p.put_u32(self.cfg.token);
                    p.put_u32(*nonce);
                    self.transport.send_to(*remote, &p);
                    *last_hello = Some(now);
                }
            }
            State::Connected => {
                if now.saturating_sub(self.endpoint.last_recv_ms()) >= self.cfg.timeout_ms {
                    self.peer_lost(CloseReason::TimedOut);
                    return;
                }
                let Some(peer) = self.peer else { return };
                // A burst larger than this waits for the next poll.
                for _ in 0..16 {
                    let Some(body) = self.endpoint.build(now) else { break };
                    let mut p = wire::packet(Kind::Data);
                    p.put_u32(self.session);
                    p.extend_from_slice(&body);
                    self.transport.send_to(peer, &p);
                }
            }
            State::Waiting | State::Closed(_) => {}
        }
    }

    /// The peer is gone: a host goes back to waiting, a client is done.
    fn peer_lost(&mut self, reason: CloseReason) {
        self.events.push_back(Event::Disconnected(reason));
        self.peer = None;
        self.state = if self.is_host() { State::Waiting } else { State::Closed(reason) };
    }

    fn handle(&mut self, now: u64, data: &[u8], from: SocketAddr) {
        let Some((kind, body)) = wire::parse(data) else { return };
        let mut r = Reader::new(body);
        match kind {
            Kind::Hello if self.is_host() => {
                let (Some(tag), Some(token), Some(nonce)) = (r.u32(), r.u32(), r.u32()) else { return };
                self.on_hello(now, from, tag, token, nonce);
            }
            Kind::Welcome if self.state == State::Connecting => {
                let (Some(nonce), Some(session)) = (r.u32(), r.u32()) else { return };
                if let Role::Client { remote, nonce: mine, .. } = &self.role
                    && from == *remote
                    && nonce == *mine
                {
                    self.session = session;
                    self.peer = Some(from);
                    self.endpoint = Endpoint::new(now);
                    self.state = State::Connected;
                    self.events.push_back(Event::Connected);
                }
            }
            Kind::Reject if self.state == State::Connecting => {
                let (Some(nonce), Some(reason)) = (r.u32(), r.u8()) else { return };
                if let Role::Client { remote, nonce: mine, .. } = &self.role
                    && from == *remote
                    && nonce == *mine
                {
                    let reason = CloseReason::Rejected(
                        RejectReason::from_u8(reason).unwrap_or(RejectReason::BadGame),
                    );
                    self.state = State::Closed(reason);
                    self.events.push_back(Event::Disconnected(reason));
                }
            }
            Kind::Data if self.state == State::Connected && Some(from) == self.peer => {
                if r.u32() == Some(self.session) {
                    let rest = &body[4..];
                    self.endpoint.receive(now, rest);
                }
            }
            Kind::Bye if self.state == State::Connected && Some(from) == self.peer => {
                if r.u32() == Some(self.session) {
                    self.peer_lost(CloseReason::PeerLeft);
                }
            }
            _ => {}
        }
    }

    fn on_hello(&mut self, now: u64, from: SocketAddr, tag: u32, token: u32, nonce: u32) {
        let reject = |this: &mut Self, reason: RejectReason| {
            let mut p = wire::packet(Kind::Reject);
            p.put_u32(nonce);
            p.put_u8(reason as u8);
            this.transport.send_to(from, &p);
        };
        if tag != self.cfg.game_tag {
            return reject(self, RejectReason::BadGame);
        }
        if token != self.cfg.token {
            return reject(self, RejectReason::BadToken);
        }
        match (self.state, self.peer) {
            (State::Waiting, _) => self.accept(now, from, nonce),
            (State::Connected, Some(peer)) if peer == from => {
                if nonce == self.peer_nonce {
                    // The Welcome was lost; say it again.
                    self.welcome(from, nonce);
                } else {
                    // The peer started over: a new link.
                    self.events.push_back(Event::Disconnected(CloseReason::PeerLeft));
                    self.accept(now, from, nonce);
                }
            }
            _ => reject(self, RejectReason::Full),
        }
    }

    fn accept(&mut self, now: u64, from: SocketAddr, nonce: u32) {
        self.session = random_u32((nonce, from, now));
        self.peer = Some(from);
        self.peer_nonce = nonce;
        self.endpoint = Endpoint::new(now);
        self.state = State::Connected;
        self.events.push_back(Event::Connected);
        self.welcome(from, nonce);
    }

    fn welcome(&mut self, to: SocketAddr, nonce: u32) {
        let mut p = wire::packet(Kind::Welcome);
        p.put_u32(nonce);
        p.put_u32(self.session);
        self.transport.send_to(to, &p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::sim::{Link, MemEnd, MemNet};

    const GAME: u32 = 0xC0DE;
    const HOST: &str = "10.0.0.1:7000";
    const CLIENT: &str = "10.0.0.2:7001";

    fn cfg() -> Config {
        Config::new(GAME, wire::hash32("pw"))
    }

    fn pair(net: &MemNet) -> (Session<MemEnd>, Session<MemEnd>) {
        let host = Session::host(net.endpoint(HOST), cfg(), 0);
        let client = Session::join(net.endpoint(CLIENT), HOST.parse().unwrap(), cfg(), 0);
        (host, client)
    }

    /// Runs both sessions for `ms` of virtual time in 5 ms steps.
    fn run(net: &MemNet, sessions: &mut [&mut Session<MemEnd>], ms: u64) {
        let end = net.clock.get() + ms;
        while net.clock.get() < end {
            net.clock.set(net.clock.get() + 5);
            for s in sessions.iter_mut() {
                s.poll(net.clock.get());
            }
        }
    }

    #[test]
    fn handshake_connects_both_sides() {
        let net = MemNet::new(Link::PERFECT, 1);
        let (mut h, mut c) = pair(&net);
        assert_eq!((h.state(), c.state()), (State::Waiting, State::Connecting));
        run(&net, &mut [&mut h, &mut c], 100);
        assert_eq!((h.state(), c.state()), (State::Connected, State::Connected));
        assert_eq!(h.next_event(), Some(Event::Connected));
        assert_eq!(c.next_event(), Some(Event::Connected));
        assert_eq!(h.peer(), Some(CLIENT.parse().unwrap()));
    }

    #[test]
    fn the_handshake_survives_heavy_loss() {
        for seed in 1..=20 {
            // 40% loss each way: one Hello/Welcome round trip works 36% of
            // the time, and the client tries every 250 ms for 5 s.
            let net = MemNet::new(Link { loss_pct: 40, dup_pct: 10, latency_ms: 20, jitter_ms: 30 }, seed);
            let (mut h, mut c) = pair(&net);
            run(&net, &mut [&mut h, &mut c], 4500);
            assert_eq!(c.state(), State::Connected, "seed {seed}");
            assert_eq!(h.state(), State::Connected, "seed {seed}");
        }
    }

    #[test]
    fn a_wrong_token_or_game_is_rejected() {
        let net = MemNet::new(Link::PERFECT, 1);
        let mut h = Session::host(net.endpoint(HOST), cfg(), 0);
        let mut bad_token = Session::join(
            net.endpoint(CLIENT),
            HOST.parse().unwrap(),
            Config::new(GAME, wire::hash32("other")),
            0,
        );
        run(&net, &mut [&mut h, &mut bad_token], 100);
        assert_eq!(bad_token.state(), State::Closed(CloseReason::Rejected(RejectReason::BadToken)));
        assert_eq!(h.state(), State::Waiting, "the host stays open for the right peer");

        let mut bad_game = Session::join(
            net.endpoint("10.0.0.3:7002"),
            HOST.parse().unwrap(),
            Config::new(GAME + 1, cfg().token),
            net.clock.get(),
        );
        run(&net, &mut [&mut h, &mut bad_game], 100);
        assert_eq!(bad_game.state(), State::Closed(CloseReason::Rejected(RejectReason::BadGame)));
    }

    #[test]
    fn a_third_peer_is_told_the_host_is_full() {
        let net = MemNet::new(Link::PERFECT, 1);
        let (mut h, mut c) = pair(&net);
        run(&net, &mut [&mut h, &mut c], 100);
        let mut third = Session::join(net.endpoint("10.0.0.3:7002"), HOST.parse().unwrap(), cfg(), net.clock.get());
        run(&net, &mut [&mut h, &mut c, &mut third], 100);
        assert_eq!(third.state(), State::Closed(CloseReason::Rejected(RejectReason::Full)));
        assert_eq!(h.state(), State::Connected, "the first peer is undisturbed");
    }

    #[test]
    fn messages_flow_exactly_once_in_order_over_a_bad_link() {
        for seed in 1..=10 {
            let net = MemNet::new(Link { loss_pct: 25, dup_pct: 10, latency_ms: 15, jitter_ms: 40 }, seed);
            let (mut h, mut c) = pair(&net);
            run(&net, &mut [&mut h, &mut c], 3000);
            assert_eq!(c.state(), State::Connected, "seed {seed}");

            let (mut from_c, mut from_h) = (Vec::new(), Vec::new());
            for i in 0..200u32 {
                c.send_reliable(&i.to_le_bytes()).unwrap();
                h.send_reliable(&(i + 1000).to_le_bytes()).unwrap();
                run(&net, &mut [&mut h, &mut c], 20);
                while let Some(m) = h.recv() {
                    from_c.push(u32::from_le_bytes(m.try_into().unwrap()));
                }
                while let Some(m) = c.recv() {
                    from_h.push(u32::from_le_bytes(m.try_into().unwrap()));
                }
            }
            run(&net, &mut [&mut h, &mut c], 6000);
            while let Some(m) = h.recv() {
                from_c.push(u32::from_le_bytes(m.try_into().unwrap()));
            }
            while let Some(m) = c.recv() {
                from_h.push(u32::from_le_bytes(m.try_into().unwrap()));
            }
            assert_eq!(from_c, (0..200).collect::<Vec<_>>(), "seed {seed}: client -> host");
            assert_eq!(from_h, (1000..1200).collect::<Vec<_>>(), "seed {seed}: host -> client");
        }
    }

    #[test]
    fn silence_times_out_and_a_host_goes_back_to_waiting() {
        let net = MemNet::new(Link::PERFECT, 1);
        let (mut h, mut c) = pair(&net);
        run(&net, &mut [&mut h, &mut c], 100);
        h.next_event();
        c.next_event();
        net.set_link(Link { loss_pct: 100, ..Link::PERFECT });
        run(&net, &mut [&mut h, &mut c], 6000);
        assert_eq!(h.state(), State::Waiting);
        assert_eq!(c.state(), State::Closed(CloseReason::TimedOut));
        assert_eq!(h.next_event(), Some(Event::Disconnected(CloseReason::TimedOut)));
        assert_eq!(c.next_event(), Some(Event::Disconnected(CloseReason::TimedOut)));
        assert_eq!(h.send_reliable(b"x"), Err(SessionError::NotConnected));
    }

    #[test]
    fn goodbye_frees_the_host_for_a_new_peer() {
        let net = MemNet::new(Link::PERFECT, 1);
        let (mut h, mut c) = pair(&net);
        run(&net, &mut [&mut h, &mut c], 100);
        c.close();
        run(&net, &mut [&mut h], 50);
        assert_eq!(h.state(), State::Waiting);
        assert_eq!(c.state(), State::Closed(CloseReason::Local));

        let mut c2 = Session::join(net.endpoint("10.0.0.9:7009"), HOST.parse().unwrap(), cfg(), net.clock.get());
        run(&net, &mut [&mut h, &mut c2], 100);
        assert_eq!(c2.state(), State::Connected);
        assert_eq!(h.state(), State::Connected);
    }

    #[test]
    fn a_connecting_client_gives_up() {
        let net = MemNet::new(Link::PERFECT, 1);
        // Nobody is listening at HOST.
        let mut c = Session::join(net.endpoint(CLIENT), HOST.parse().unwrap(), cfg(), 0);
        run(&net, &mut [&mut c], 5200);
        assert_eq!(c.state(), State::Closed(CloseReason::TimedOut));
    }

    #[test]
    fn data_from_a_stranger_or_with_the_wrong_session_is_ignored() {
        let net = MemNet::new(Link::PERFECT, 1);
        let (mut h, mut c) = pair(&net);
        run(&net, &mut [&mut h, &mut c], 100);

        // A stranger who sends a well-formed Data packet with a guessed session.
        let mut stranger = net.endpoint("10.0.0.66:9999");
        let mut forged = Endpoint::new(0);
        forged.queue_reliable(b"evil").unwrap();
        let body = forged.build(0).unwrap();
        for session in [0u32, 1, 12345] {
            let mut p = wire::packet(Kind::Data);
            p.put_u32(session);
            p.extend_from_slice(&body);
            stranger.send_to(HOST.parse().unwrap(), &p);
        }
        run(&net, &mut [&mut h, &mut c], 50);
        assert_eq!(h.recv(), None);
        assert_eq!(h.state(), State::Connected);
    }
}
