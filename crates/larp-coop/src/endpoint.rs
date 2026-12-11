//! One side of an established link: packet acks, a reliable-ordered
//! channel and an unreliable one, over datagrams that may be lost,
//! duplicated or reordered. No sockets, no clock of its own: the caller
//! passes `now` in milliseconds.
//!
//! - Every Data packet carries `seq`, and `ack` + `ack_bits` for the 33
//!   newest packets seen from the peer.
//! - A reliable message is resent when its retransmission timeout passes,
//!   until a packet that carried it is acked. The receiver delivers
//!   reliable messages in order, once.
//! - An unreliable message rides one packet, once.
//! - Messages are not fragmented: payloads are at most
//!   [`MAX_PAYLOAD`](crate::wire::MAX_PAYLOAD) bytes.

use std::collections::{HashMap, VecDeque};

use crate::wire::{MAX_BODY, MAX_PAYLOAD, Put, Reader, newer};

/// A quiet link still sends a packet this often, so the peer sees it
/// is alive and its acks keep flowing.
pub const KEEPALIVE_MS: u64 = 250;
/// Sent packets remembered for matching acks.
const SENT_WINDOW: usize = 128;
/// Reliable messages queued, unacked, at most; and how far ahead of the
/// next one to deliver a received reliable message may be.
const REL_WINDOW: usize = 256;
/// Unreliable messages queued at most (the oldest are dropped).
const UNREL_QUEUE: usize = 64;
const FLAG_ACK: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    #[error("message is larger than {MAX_PAYLOAD} bytes")]
    TooLarge,
    #[error("too many reliable messages are waiting for an ack")]
    QueueFull,
}

struct SentPacket {
    seq: u16,
    at: u64,
    rseqs: Vec<u16>,
}

struct RelOut {
    rseq: u16,
    payload: Vec<u8>,
    last_sent: Option<u64>,
}

pub struct Endpoint {
    // sending
    next_seq: u16,
    sent: VecDeque<SentPacket>,
    next_rseq: u16,
    rel_out: VecDeque<RelOut>,
    unrel_out: VecDeque<Vec<u8>>,
    last_send: u64,
    // receiving
    latest: Option<u16>,
    bits: u32,
    ack_pending: bool,
    next_deliver: u16,
    rel_in: HashMap<u16, Vec<u8>>,
    inbox: VecDeque<Vec<u8>>,
    last_recv: u64,
    // timing
    srtt: f64,
    has_rtt: bool,
}

impl Endpoint {
    pub fn new(now: u64) -> Self {
        Self {
            next_seq: 0,
            sent: VecDeque::new(),
            next_rseq: 0,
            rel_out: VecDeque::new(),
            unrel_out: VecDeque::new(),
            last_send: now,
            latest: None,
            bits: 0,
            ack_pending: false,
            next_deliver: 0,
            rel_in: HashMap::new(),
            inbox: VecDeque::new(),
            last_recv: now,
            srtt: 100.0,
            has_rtt: false,
        }
    }

    pub fn queue_reliable(&mut self, payload: &[u8]) -> Result<(), SendError> {
        if payload.len() > MAX_PAYLOAD {
            return Err(SendError::TooLarge);
        }
        if self.rel_out.len() >= REL_WINDOW {
            return Err(SendError::QueueFull);
        }
        self.rel_out.push_back(RelOut { rseq: self.next_rseq, payload: payload.to_vec(), last_sent: None });
        self.next_rseq = self.next_rseq.wrapping_add(1);
        Ok(())
    }

    pub fn queue_unreliable(&mut self, payload: &[u8]) -> Result<(), SendError> {
        if payload.len() > MAX_PAYLOAD {
            return Err(SendError::TooLarge);
        }
        if self.unrel_out.len() >= UNREL_QUEUE {
            self.unrel_out.pop_front();
        }
        self.unrel_out.push_back(payload.to_vec());
        Ok(())
    }

    /// The next delivered message, reliable ones in order.
    pub fn pop(&mut self) -> Option<Vec<u8>> {
        self.inbox.pop_front()
    }

    /// Smoothed round-trip time in ms (100 until the first ack).
    pub fn rtt_ms(&self) -> f64 {
        self.srtt
    }

    /// When a packet from the peer last arrived.
    pub fn last_recv_ms(&self) -> u64 {
        self.last_recv
    }

    /// Reliable messages not yet acked.
    pub fn unacked(&self) -> usize {
        self.rel_out.len()
    }

    fn rto(&self) -> u64 {
        (self.srtt * 1.5 + 10.0).clamp(30.0, 1000.0) as u64
    }

    /// The next Data packet's contents (after the session id), if one is
    /// due: something to send, an ack to give, or a keepalive.
    pub fn build(&mut self, now: u64) -> Option<Vec<u8>> {
        let rto = self.rto();
        let due = |m: &RelOut| m.last_sent.is_none_or(|t| now.saturating_sub(t) >= rto);
        let rel_due = self.rel_out.iter().any(due);
        let keepalive = now.saturating_sub(self.last_send) >= KEEPALIVE_MS;
        if !(rel_due || !self.unrel_out.is_empty() || self.ack_pending || keepalive) {
            return None;
        }

        let seq = self.next_seq;
        let mut out = Vec::with_capacity(64);
        out.put_u16(seq);
        out.put_u16(self.latest.unwrap_or(0));
        out.put_u32(self.bits);
        out.put_u8(if self.latest.is_some() { FLAG_ACK } else { 0 });

        let mut rseqs = Vec::new();
        let start = out.len();
        for m in self.rel_out.iter_mut().filter(|m| m.last_sent.is_none_or(|t| now.saturating_sub(t) >= rto)) {
            if out.len() - start + 5 + m.payload.len() > MAX_BODY {
                break;
            }
            out.put_u8(1);
            out.put_u16(m.rseq);
            out.put_u16(m.payload.len() as u16);
            out.extend_from_slice(&m.payload);
            m.last_sent = Some(now);
            rseqs.push(m.rseq);
        }
        while let Some(front) = self.unrel_out.front() {
            if out.len() - start + 3 + front.len() > MAX_BODY {
                break;
            }
            let payload = self.unrel_out.pop_front().unwrap_or_default();
            out.put_u8(0);
            out.put_u16(payload.len() as u16);
            out.extend_from_slice(&payload);
        }

        self.sent.push_back(SentPacket { seq, at: now, rseqs });
        if self.sent.len() > SENT_WINDOW {
            self.sent.pop_front();
        }
        self.next_seq = seq.wrapping_add(1);
        self.ack_pending = false;
        self.last_send = now;
        Some(out)
    }

    /// Takes a Data packet's contents (after the session id). False if it
    /// was malformed, a duplicate, or too old to tell; its messages are
    /// then not delivered.
    pub fn receive(&mut self, now: u64, body: &[u8]) -> bool {
        let mut r = Reader::new(body);
        let (Some(seq), Some(ack), Some(ack_bits), Some(flags)) = (r.u16(), r.u16(), r.u32(), r.u8())
        else {
            return false;
        };
        // Parse every message before changing any state.
        let mut messages: Vec<(Option<u16>, &[u8])> = Vec::new();
        while !r.is_empty() {
            let Some(channel) = r.u8() else { return false };
            let rseq = match channel {
                0 => None,
                1 => match r.u16() {
                    Some(s) => Some(s),
                    None => return false,
                },
                _ => return false,
            };
            let Some(len) = r.u16() else { return false };
            let Some(payload) = r.bytes(usize::from(len)) else { return false };
            messages.push((rseq, payload));
        }

        if !self.track_recv(seq) {
            return false;
        }
        self.last_recv = now;
        self.ack_pending = true;
        if flags & FLAG_ACK != 0 {
            self.apply_ack(now, ack, ack_bits);
        }
        for (rseq, payload) in messages {
            match rseq {
                None => self.inbox.push_back(payload.to_vec()),
                Some(rseq) => self.take_reliable(rseq, payload),
            }
        }
        true
    }

    /// Records `seq` as received; false if it is a duplicate or older than
    /// the 33 packets the ack window covers.
    fn track_recv(&mut self, seq: u16) -> bool {
        let Some(latest) = self.latest else {
            self.latest = Some(seq);
            self.bits = 0;
            return true;
        };
        if seq == latest {
            return false;
        }
        if newer(seq, latest) {
            let shift = u32::from(seq.wrapping_sub(latest));
            self.bits = if shift > 32 { 0 } else { self.bits.checked_shl(shift).unwrap_or(0) | (1 << (shift - 1)) };
            self.latest = Some(seq);
            true
        } else {
            let d = u32::from(latest.wrapping_sub(seq));
            if d > 32 {
                return false;
            }
            let bit = 1u32 << (d - 1);
            if self.bits & bit != 0 {
                return false;
            }
            self.bits |= bit;
            true
        }
    }

    fn apply_ack(&mut self, now: u64, ack: u16, ack_bits: u32) {
        let mut acked_rseqs: Vec<u16> = Vec::new();
        let mut i = 0;
        while i < self.sent.len() {
            let seq = self.sent[i].seq;
            let d = u32::from(ack.wrapping_sub(seq));
            let hit = ack.wrapping_sub(seq) < 0x8000
                && (d == 0 || (d <= 32 && ack_bits & (1 << (d - 1)) != 0));
            if hit {
                if let Some(p) = self.sent.remove(i) {
                    let sample = now.saturating_sub(p.at) as f64;
                    self.srtt = if self.has_rtt { self.srtt * 0.875 + sample * 0.125 } else { sample.max(1.0) };
                    self.has_rtt = true;
                    acked_rseqs.extend(p.rseqs);
                }
            } else {
                i += 1;
            }
        }
        if !acked_rseqs.is_empty() {
            self.rel_out.retain(|m| !acked_rseqs.contains(&m.rseq));
        }
    }

    fn take_reliable(&mut self, rseq: u16, payload: &[u8]) {
        let ahead = rseq.wrapping_sub(self.next_deliver);
        // Before `next_deliver` (a resend of what was delivered) or too far ahead.
        if ahead >= 0x8000 || usize::from(ahead) >= REL_WINDOW {
            return;
        }
        self.rel_in.entry(rseq).or_insert_with(|| payload.to_vec());
        while let Some(p) = self.rel_in.remove(&self.next_deliver) {
            self.inbox.push_back(p);
            self.next_deliver = self.next_deliver.wrapping_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moves every due packet from `from` to `to` (lossless, instant).
    fn pump(from: &mut Endpoint, to: &mut Endpoint, now: u64) {
        while let Some(p) = from.build(now) {
            to.receive(now, &p);
        }
    }

    #[test]
    fn reliable_messages_arrive_in_order_and_are_acked() {
        let (mut a, mut b) = (Endpoint::new(0), Endpoint::new(0));
        for i in 0..5u8 {
            a.queue_reliable(&[i]).unwrap();
        }
        pump(&mut a, &mut b, 0);
        let got: Vec<_> = std::iter::from_fn(|| b.pop()).collect();
        assert_eq!(got, vec![vec![0], vec![1], vec![2], vec![3], vec![4]]);
        pump(&mut b, &mut a, 5); // b's packet carries the ack
        assert_eq!(a.unacked(), 0);
    }

    #[test]
    fn a_lost_packet_is_resent_after_the_timeout() {
        let (mut a, mut b) = (Endpoint::new(0), Endpoint::new(0));
        a.queue_reliable(b"x").unwrap();
        let _lost = a.build(0).unwrap();
        assert!(a.build(10).is_none(), "nothing is due before the timeout");
        let again = a.build(500).expect("resent after the timeout");
        assert!(b.receive(500, &again));
        assert_eq!(b.pop(), Some(b"x".to_vec()));
    }

    #[test]
    fn duplicates_and_reordering_deliver_each_message_once_in_order() {
        let (mut a, mut b) = (Endpoint::new(0), Endpoint::new(0));
        a.queue_reliable(b"1").unwrap();
        let p1 = a.build(0).unwrap();
        a.queue_reliable(b"2").unwrap();
        let p2 = a.build(0).unwrap();
        // 2 arrives first (held until 1), then 1, then both again.
        assert!(b.receive(1, &p2));
        assert_eq!(b.pop(), None);
        assert!(b.receive(1, &p1));
        assert!(!b.receive(1, &p1), "a duplicate packet is dropped");
        assert!(!b.receive(1, &p2));
        assert_eq!(b.pop(), Some(b"1".to_vec()));
        assert_eq!(b.pop(), Some(b"2".to_vec()));
        assert_eq!(b.pop(), None);
    }

    #[test]
    fn a_resent_reliable_message_in_a_new_packet_is_not_delivered_twice() {
        let (mut a, mut b) = (Endpoint::new(0), Endpoint::new(0));
        a.queue_reliable(b"x").unwrap();
        let p1 = a.build(0).unwrap();
        let p2 = a.build(500).unwrap(); // resent in a fresh packet
        assert!(b.receive(501, &p1));
        assert!(b.receive(501, &p2));
        assert_eq!(b.pop(), Some(b"x".to_vec()));
        assert_eq!(b.pop(), None);
    }

    #[test]
    fn unreliable_messages_ride_once_and_may_be_lost() {
        let (mut a, mut b) = (Endpoint::new(0), Endpoint::new(0));
        a.queue_unreliable(b"u").unwrap();
        let p = a.build(0).unwrap();
        assert!(a.build(1).is_none(), "not resent");
        assert!(b.receive(1, &p));
        assert_eq!(b.pop(), Some(b"u".to_vec()));
    }

    #[test]
    fn an_idle_link_sends_keepalives_and_acks_promptly() {
        let (mut a, mut b) = (Endpoint::new(0), Endpoint::new(0));
        assert!(a.build(100).is_none());
        let k = a.build(KEEPALIVE_MS).expect("keepalive");
        assert!(b.receive(KEEPALIVE_MS, &k));
        assert!(b.build(KEEPALIVE_MS).is_some(), "an ack is owed");
        assert!(b.build(KEEPALIVE_MS).is_none(), "and given once");
    }

    #[test]
    fn size_limits_and_queue_limits() {
        let mut a = Endpoint::new(0);
        assert_eq!(a.queue_reliable(&[0; MAX_PAYLOAD + 1]), Err(SendError::TooLarge));
        assert_eq!(a.queue_unreliable(&[0; MAX_PAYLOAD + 1]), Err(SendError::TooLarge));
        for _ in 0..REL_WINDOW {
            a.queue_reliable(b"x").unwrap();
        }
        assert_eq!(a.queue_reliable(b"x"), Err(SendError::QueueFull));
    }

    #[test]
    fn malformed_packets_change_nothing() {
        let mut b = Endpoint::new(0);
        assert!(!b.receive(0, &[]));
        // Valid header, then a message whose length runs past the end.
        let mut p = Vec::new();
        p.put_u16(0);
        p.put_u16(0);
        p.put_u32(0);
        p.put_u8(0);
        p.put_u8(1);
        p.put_u16(0);
        p.put_u16(50);
        assert!(!b.receive(0, &p));
        assert_eq!(b.pop(), None);
        // The sequence was not consumed: the same seq can still arrive validly.
        let mut a = Endpoint::new(0);
        a.queue_reliable(b"ok").unwrap();
        assert!(b.receive(0, &a.build(0).unwrap()));
    }

    #[test]
    fn sequence_numbers_wrap_without_losing_messages() {
        let (mut a, mut b) = (Endpoint::new(0), Endpoint::new(0));
        let mut now = 0;
        for i in 0..70_000u32 {
            a.queue_reliable(&i.to_le_bytes()).unwrap();
            now += 1;
            pump(&mut a, &mut b, now);
            pump(&mut b, &mut a, now);
            assert_eq!(b.pop(), Some(i.to_le_bytes().to_vec()), "message {i}");
        }
    }

    #[test]
    fn rtt_follows_the_ack_delay() {
        let (mut a, mut b) = (Endpoint::new(0), Endpoint::new(0));
        for round in 0..20u64 {
            let t = round * 1000;
            a.queue_reliable(b"p").unwrap();
            let p = a.build(t).unwrap();
            b.receive(t + 20, &p);
            let ack = b.build(t + 20).unwrap();
            a.receive(t + 40, &ack);
        }
        assert!((a.rtt_ms() - 40.0).abs() < 2.0, "rtt {}", a.rtt_ms());
    }
}
