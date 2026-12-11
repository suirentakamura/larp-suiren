//! Byte-level helpers and the outer packet format.
//!
//! ```text
//! packet  = "LC" version:u8 kind:u8 body
//! Hello   = game_tag:u32 token:u32 nonce:u32          (client -> host)
//! Welcome = nonce:u32 session:u32                     (host -> client)
//! Reject  = nonce:u32 reason:u8                       (host -> client)
//! Data    = session:u32 seq:u16 ack:u16 ack_bits:u32 flags:u8 messages
//! Bye     = session:u32
//! message = channel:u8 [rseq:u16 if reliable] len:u16 payload
//! ```
//! All integers are little-endian.

/// Bumped when the format changes; a packet with another version is
/// ignored.
pub const VERSION: u8 = 1;
const MAGIC: [u8; 2] = *b"LC";

/// Bytes of messages one Data packet carries at most (below a typical
/// path MTU with room for the headers).
pub const MAX_BODY: usize = 1100;
/// The largest message payload.
pub const MAX_PAYLOAD: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Hello = 1,
    Welcome = 2,
    Reject = 3,
    Data = 4,
    Bye = 5,
}

impl Kind {
    fn from_u8(b: u8) -> Option<Self> {
        Some(match b {
            1 => Kind::Hello,
            2 => Kind::Welcome,
            3 => Kind::Reject,
            4 => Kind::Data,
            5 => Kind::Bye,
            _ => return None,
        })
    }
}

/// Starts a packet of `kind`.
pub(crate) fn packet(kind: Kind) -> Vec<u8> {
    vec![MAGIC[0], MAGIC[1], VERSION, kind as u8]
}

/// Splits a datagram into its kind and body; `None` if it is not ours.
pub(crate) fn parse(datagram: &[u8]) -> Option<(Kind, &[u8])> {
    if datagram.len() < 4 || datagram[..2] != MAGIC || datagram[2] != VERSION {
        return None;
    }
    Some((Kind::from_u8(datagram[3])?, &datagram[4..]))
}

pub(crate) trait Put {
    fn put_u8(&mut self, v: u8);
    fn put_u16(&mut self, v: u16);
    fn put_u32(&mut self, v: u32);
    fn put_u64(&mut self, v: u64);
}

impl Put for Vec<u8> {
    fn put_u64(&mut self, v: u64) {
        self.extend_from_slice(&v.to_le_bytes());
    }
    fn put_u8(&mut self, v: u8) {
        self.push(v);
    }
    fn put_u16(&mut self, v: u16) {
        self.extend_from_slice(&v.to_le_bytes());
    }
    fn put_u32(&mut self, v: u32) {
        self.extend_from_slice(&v.to_le_bytes());
    }
}

/// A cursor over received bytes; every read can fail on short input.
pub(crate) struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }
    pub(crate) fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.rest.len() < n {
            return None;
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Some(head)
    }
    pub(crate) fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }
    pub(crate) fn u16(&mut self) -> Option<u16> {
        self.bytes(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }
    pub(crate) fn u32(&mut self) -> Option<u32> {
        self.bytes(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub(crate) fn u64(&mut self) -> Option<u64> {
        self.bytes(8).map(|b| u64::from_le_bytes(b.try_into().unwrap_or([0; 8])))
    }
}

/// `a` is after `b` on the 16-bit sequence circle.
pub(crate) fn newer(a: u16, b: u16) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000
}

/// FNV-1a, for turning a password or a game name into a `u32`.
pub fn hash32(text: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in text.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_order_survives_wraparound() {
        assert!(newer(1, 0));
        assert!(!newer(0, 1));
        assert!(!newer(5, 5));
        assert!(newer(0, 65535));
        assert!(newer(10, 65530));
        assert!(!newer(65530, 10));
    }

    #[test]
    fn reader_stops_at_short_input() {
        let mut r = Reader::new(&[1, 2, 3]);
        assert_eq!(r.u16(), Some(0x0201));
        assert_eq!(r.u16(), None);
        assert_eq!(r.u8(), Some(3));
        assert!(r.is_empty());
    }

    #[test]
    fn foreign_datagrams_are_not_ours() {
        assert!(parse(b"").is_none());
        assert!(parse(b"LC").is_none());
        assert!(parse(&[b'L', b'X', VERSION, 1]).is_none());
        assert!(parse(&[b'L', b'C', VERSION + 1, 1]).is_none());
        assert!(parse(&[b'L', b'C', VERSION, 99]).is_none());
        let p = packet(Kind::Bye);
        assert_eq!(parse(&p).map(|(k, b)| (k, b.len())), Some((Kind::Bye, 0)));
    }

    #[test]
    fn hash32_is_stable() {
        assert_eq!(hash32(""), 0x811c_9dc5);
        assert_eq!(hash32("a"), 0xe40c_292c);
    }
}
