//! Datagram transports: the real one (a non-blocking UDP socket) and, in
//! tests, a deterministic in-memory network that loses, duplicates and
//! reorders packets.

use std::io;
use std::net::{SocketAddr, UdpSocket};

/// Something datagrams can be sent and received on. Never blocks.
pub trait Transport {
    /// Best effort: a datagram that cannot be sent is dropped, as the
    /// network might.
    fn send_to(&mut self, addr: SocketAddr, data: &[u8]);
    /// The next datagram waiting, with where it came from.
    fn recv_from(&mut self) -> Option<(Vec<u8>, SocketAddr)>;
    fn local_addr(&self) -> Option<SocketAddr>;
}

/// A non-blocking UDP socket.
pub struct UdpTransport {
    socket: UdpSocket,
    buf: Vec<u8>,
}

impl UdpTransport {
    /// Binds `addr` (port 0 picks a free one).
    pub fn bind(addr: SocketAddr) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr)?;
        socket.set_nonblocking(true)?;
        Ok(Self { socket, buf: vec![0; 2048] })
    }
}

impl Transport for UdpTransport {
    fn send_to(&mut self, addr: SocketAddr, data: &[u8]) {
        let _ = self.socket.send_to(data, addr);
    }

    fn recv_from(&mut self) -> Option<(Vec<u8>, SocketAddr)> {
        loop {
            match self.socket.recv_from(&mut self.buf) {
                Ok((n, from)) => return Some((self.buf[..n].to_vec(), from)),
                // Windows reports an earlier send's ICMP "port unreachable"
                // as a receive error; it says nothing about this datagram.
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
                Err(_) => return None,
            }
        }
    }

    fn local_addr(&self) -> Option<SocketAddr> {
        self.socket.local_addr().ok()
    }
}

#[cfg(test)]
pub(crate) mod sim {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::rc::Rc;

    use super::*;

    /// How the simulated network treats packets.
    #[derive(Clone, Copy)]
    pub struct Link {
        pub loss_pct: u64,
        pub dup_pct: u64,
        pub latency_ms: u64,
        /// Extra random delay up to this much: reorders packets.
        pub jitter_ms: u64,
    }

    impl Link {
        pub const PERFECT: Link = Link { loss_pct: 0, dup_pct: 0, latency_ms: 0, jitter_ms: 0 };
    }

    struct Packet {
        deliver_at: u64,
        order: u64,
        from: SocketAddr,
        data: Vec<u8>,
    }

    struct Inner {
        link: Link,
        rng: u64,
        order: u64,
        queues: HashMap<SocketAddr, Vec<Packet>>,
    }

    /// The network. The test advances `clock`.
    #[derive(Clone)]
    pub struct MemNet {
        pub clock: Rc<Cell<u64>>,
        inner: Rc<RefCell<Inner>>,
    }

    impl MemNet {
        pub fn new(link: Link, seed: u64) -> Self {
            Self {
                clock: Rc::new(Cell::new(0)),
                inner: Rc::new(RefCell::new(Inner {
                    link,
                    rng: seed | 1,
                    order: 0,
                    queues: HashMap::new(),
                })),
            }
        }

        pub fn set_link(&self, link: Link) {
            self.inner.borrow_mut().link = link;
        }

        pub fn endpoint(&self, addr: &str) -> MemEnd {
            let addr: SocketAddr = addr.parse().unwrap();
            self.inner.borrow_mut().queues.entry(addr).or_default();
            MemEnd { addr, net: self.clone() }
        }
    }

    fn next(rng: &mut u64) -> u64 {
        // xorshift64
        *rng ^= *rng << 13;
        *rng ^= *rng >> 7;
        *rng ^= *rng << 17;
        *rng
    }

    pub struct MemEnd {
        addr: SocketAddr,
        net: MemNet,
    }

    impl Transport for MemEnd {
        fn send_to(&mut self, to: SocketAddr, data: &[u8]) {
            let now = self.net.clock.get();
            let mut n = self.net.inner.borrow_mut();
            let link = n.link;
            if !n.queues.contains_key(&to) {
                return; // nobody there
            }
            if next(&mut n.rng) % 100 < link.loss_pct {
                return;
            }
            let copies = if next(&mut n.rng) % 100 < link.dup_pct { 2 } else { 1 };
            for _ in 0..copies {
                let jitter = if link.jitter_ms == 0 { 0 } else { next(&mut n.rng) % (link.jitter_ms + 1) };
                n.order += 1;
                let packet = Packet {
                    deliver_at: now + link.latency_ms + jitter,
                    order: n.order,
                    from: self.addr,
                    data: data.to_vec(),
                };
                if let Some(q) = n.queues.get_mut(&to) {
                    q.push(packet);
                }
            }
        }

        fn recv_from(&mut self) -> Option<(Vec<u8>, SocketAddr)> {
            let now = self.net.clock.get();
            let mut n = self.net.inner.borrow_mut();
            let q = n.queues.get_mut(&self.addr)?;
            let best = q
                .iter()
                .enumerate()
                .filter(|(_, p)| p.deliver_at <= now)
                .min_by_key(|(_, p)| (p.deliver_at, p.order))
                .map(|(i, _)| i)?;
            let p = q.swap_remove(best);
            Some((p.data, p.from))
        }

        fn local_addr(&self) -> Option<SocketAddr> {
            Some(self.addr)
        }
    }
}
