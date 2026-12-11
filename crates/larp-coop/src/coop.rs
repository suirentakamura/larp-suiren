//! A [`Game`] over a real UDP socket, polled by its own thread every few
//! milliseconds, so the link stays alive when a frame takes long. The
//! script side (or anything else) calls [`Coop::with`] to use it; that
//! takes a lock the thread also takes for each poll.

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::game::Game;
use crate::session::{Config, State};
use crate::transport::UdpTransport;
use crate::wire::hash32;

const POLL_EVERY: Duration = Duration::from_millis(4);

struct Shared {
    game: Mutex<Game<UdpTransport>>,
    stop: AtomicBool,
    start: Instant,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Game<UdpTransport>> {
        // A panic inside a poll must not make the link unusable for good.
        self.game.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// What [`Coop::status`] reports.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Status {
    pub state: State,
    pub is_host: bool,
    pub rtt_ms: f64,
    pub peer: Option<SocketAddr>,
}

pub struct Coop {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    local_addr: Option<SocketAddr>,
}

impl Coop {
    /// Listens on `bind` for one peer. `password` is the shared secret
    /// (may be empty); `game_tag` names the game and protocol version.
    pub fn host(bind: SocketAddr, game_tag: &str, password: &str) -> io::Result<Self> {
        let transport = UdpTransport::bind(bind)?;
        let start = Instant::now();
        let game = Game::host(transport, config(game_tag, password), 0);
        Ok(Self::spawn(game, start))
    }

    /// Connects to a host at `remote`.
    pub fn join(remote: SocketAddr, game_tag: &str, password: &str) -> io::Result<Self> {
        let any: SocketAddr = if remote.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
        let transport = UdpTransport::bind(any)?;
        let start = Instant::now();
        let game = Game::join(transport, remote, config(game_tag, password), 0);
        Ok(Self::spawn(game, start))
    }

    fn spawn(game: Game<UdpTransport>, start: Instant) -> Self {
        let local_addr = game.session().local_addr();
        let shared = Arc::new(Shared { game: Mutex::new(game), stop: AtomicBool::new(false), start });
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("larp-coop".into())
            .spawn(move || {
                while !worker.stop.load(Ordering::Acquire) {
                    let now = worker.now_ms();
                    worker.lock().poll(now);
                    std::thread::sleep(POLL_EVERY);
                }
            })
            .ok();
        Self { shared, thread, local_addr }
    }

    /// The socket's address (the real port when the host bound port 0).
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.local_addr
    }

    /// Milliseconds since this link was made; the clock `with` passes.
    pub fn now_ms(&self) -> u64 {
        self.shared.now_ms()
    }

    /// Runs `f` on the game with the current time.
    pub fn with<R>(&self, f: impl FnOnce(&mut Game<UdpTransport>, u64) -> R) -> R {
        let now = self.shared.now_ms();
        f(&mut self.shared.lock(), now)
    }

    pub fn status(&self) -> Status {
        self.with(|g, _| Status {
            state: g.state_kind(),
            is_host: g.session().is_host(),
            rtt_ms: g.session().rtt_ms(),
            peer: g.session().peer(),
        })
    }

    /// Says goodbye, stops the thread and closes the socket.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.shared.lock().close();
    }
}

impl Drop for Coop {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn config(game_tag: &str, password: &str) -> Config {
    Config::new(hash32(game_tag), if password.is_empty() { 0 } else { hash32(password) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::Value;
    use std::time::Instant;

    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let t = Instant::now();
        while !ok() {
            assert!(t.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Two real sockets on 127.0.0.1, each polled by its own thread.
    #[test]
    fn two_peers_talk_over_real_udp_on_loopback() {
        let host = Coop::host(([127, 0, 0, 1], 0).into(), "test", "pw").unwrap();
        let addr = host.local_addr().unwrap();
        let client = Coop::join(addr, "test", "pw").unwrap();

        wait_until("connection", || {
            host.status().state == State::Connected && client.status().state == State::Connected
        });
        assert!(host.status().is_host && !client.status().is_host);

        host.with(|g, _| g.state_set("phase", Value::Str("go".into()))).unwrap();
        client.with(|g, _| g.emit("hello", &[Value::Int(7)])).unwrap();
        client.with(|g, _| g.publish(&[1.0, 2.0])).unwrap();

        wait_until("state", || client.with(|g, _| g.state_get("phase").cloned()) == Some(Value::Str("go".into())));
        wait_until("event", || host.with(|g, _| g.next_event()) == Some(("hello".into(), vec![Value::Int(7)])));
        wait_until("entity", || host.with(|g, now| g.remote(now)).is_some_and(|v| v == [1.0, 2.0]));

        client.stop();
        wait_until("the host to notice the goodbye", || host.status().state == State::Waiting);
    }

    #[test]
    fn a_wrong_password_never_connects() {
        let host = Coop::host(([127, 0, 0, 1], 0).into(), "test", "pw").unwrap();
        let client = Coop::join(host.local_addr().unwrap(), "test", "wrong").unwrap();
        wait_until("rejection", || matches!(client.status().state, State::Closed(_)));
        assert_eq!(host.status().state, State::Waiting);
    }
}
