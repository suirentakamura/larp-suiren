//! Named, typed, bounds-checked access to the title's memory.
//!
//! A script never sees an address. It names a [`Field`] ("player.health");
//! the per-build table says where that is (an offset into the mapped
//! image) and what type it holds. Reads need `memory.read`, writes need
//! `memory.write` *and* a field the table marks writable.

use std::collections::HashMap;

/// The type a field holds, in the title's (little-endian) layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ty {
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
}

impl Ty {
    pub fn size(self) -> usize {
        match self {
            Ty::U8 | Ty::I8 => 1,
            Ty::U16 | Ty::I16 => 2,
            Ty::U32 | Ty::I32 | Ty::F32 => 4,
            Ty::U64 | Ty::I64 | Ty::F64 => 8,
        }
    }

    pub fn is_float(self) -> bool {
        matches!(self, Ty::F32 | Ty::F64)
    }
}

/// One named place in the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    /// Offset from the image base.
    pub rva: u64,
    pub ty: Ty,
    /// Whether scripts holding `memory.write` may change it.
    pub writable: bool,
}

/// A value read from or written to a field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Num {
    Int(i64),
    Float(f64),
}

/// Raw access to the image. Offsets are from the image base.
pub trait Memory: Send + Sync {
    /// Fills `out` from `rva`; false if any of it lies outside the image.
    fn read(&self, rva: u64, out: &mut [u8]) -> bool;
    /// Stores `data` at `rva`; false if any of it lies outside the image.
    fn write(&self, rva: u64, data: &[u8]) -> bool;
}

/// Why an access was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MemError {
    #[error("no field named {0:?}")]
    Unknown(String),
    #[error("field {0:?} is read-only")]
    ReadOnly(String),
    #[error("field {name:?} holds {expected}, not {got}")]
    Type { name: String, expected: &'static str, got: &'static str },
    #[error("field {0:?} does not fit the integer range of a script number")]
    Range(String),
    #[error("field {0:?} lies outside the image")]
    Outside(String),
}

/// The fields of one build, over some memory.
pub struct FieldMap {
    fields: HashMap<String, Field>,
    memory: Box<dyn Memory>,
}

impl FieldMap {
    pub fn new(fields: impl IntoIterator<Item = Field>, memory: Box<dyn Memory>) -> Self {
        Self { fields: fields.into_iter().map(|f| (f.name.clone(), f)).collect(), memory }
    }

    pub fn len(&self) -> usize {
        self.fields.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    fn field(&self, name: &str) -> Result<&Field, MemError> {
        self.fields.get(name).ok_or_else(|| MemError::Unknown(name.to_owned()))
    }

    pub fn read(&self, name: &str) -> Result<Num, MemError> {
        let f = self.field(name)?;
        let mut buf = [0u8; 8];
        let bytes = &mut buf[..f.ty.size()];
        if !self.memory.read(f.rva, bytes) {
            return Err(MemError::Outside(name.to_owned()));
        }
        let b = *bytes.first().unwrap_or(&0);
        Ok(match f.ty {
            Ty::U8 => Num::Int(i64::from(b)),
            Ty::I8 => Num::Int(i64::from(b as i8)),
            Ty::U16 => Num::Int(i64::from(u16::from_le_bytes([buf[0], buf[1]]))),
            Ty::I16 => Num::Int(i64::from(i16::from_le_bytes([buf[0], buf[1]]))),
            Ty::U32 => Num::Int(i64::from(u32::from_le_bytes(buf[..4].try_into().unwrap()))),
            Ty::I32 => Num::Int(i64::from(i32::from_le_bytes(buf[..4].try_into().unwrap()))),
            Ty::I64 => Num::Int(i64::from_le_bytes(buf)),
            Ty::U64 => Num::Int(
                i64::try_from(u64::from_le_bytes(buf)).map_err(|_| MemError::Range(name.to_owned()))?,
            ),
            Ty::F32 => Num::Float(f64::from(f32::from_le_bytes(buf[..4].try_into().unwrap()))),
            Ty::F64 => Num::Float(f64::from_le_bytes(buf)),
        })
    }

    /// Writes `value`, which must be of the field's kind (an integer for an
    /// integer field, a float for a float field) and fit its type.
    pub fn write(&self, name: &str, value: Num) -> Result<(), MemError> {
        let f = self.field(name)?;
        if !f.writable {
            return Err(MemError::ReadOnly(name.to_owned()));
        }
        let range = || MemError::Range(name.to_owned());
        let mut buf = [0u8; 8];
        match (f.ty, value) {
            (Ty::F32, Num::Float(v)) => buf[..4].copy_from_slice(&(v as f32).to_le_bytes()),
            (Ty::F64, Num::Float(v)) => buf.copy_from_slice(&v.to_le_bytes()),
            (ty, Num::Int(v)) if !ty.is_float() => match ty {
                Ty::U8 => buf[..1].copy_from_slice(&u8::try_from(v).map_err(|_| range())?.to_le_bytes()),
                Ty::I8 => buf[..1].copy_from_slice(&i8::try_from(v).map_err(|_| range())?.to_le_bytes()),
                Ty::U16 => buf[..2].copy_from_slice(&u16::try_from(v).map_err(|_| range())?.to_le_bytes()),
                Ty::I16 => buf[..2].copy_from_slice(&i16::try_from(v).map_err(|_| range())?.to_le_bytes()),
                Ty::U32 => buf[..4].copy_from_slice(&u32::try_from(v).map_err(|_| range())?.to_le_bytes()),
                Ty::I32 => buf[..4].copy_from_slice(&i32::try_from(v).map_err(|_| range())?.to_le_bytes()),
                Ty::U64 => buf.copy_from_slice(&u64::try_from(v).map_err(|_| range())?.to_le_bytes()),
                Ty::I64 => buf.copy_from_slice(&v.to_le_bytes()),
                Ty::F32 | Ty::F64 => unreachable!("guarded above"),
            },
            (ty, got) => {
                return Err(MemError::Type {
                    name: name.to_owned(),
                    expected: if ty.is_float() { "a float" } else { "an integer" },
                    got: if matches!(got, Num::Float(_)) { "a float" } else { "an integer" },
                });
            }
        }
        if self.memory.write(f.rva, &buf[..f.ty.size()]) {
            Ok(())
        } else {
            Err(MemError::Outside(name.to_owned()))
        }
    }
}

/// The mapped title image as [`Memory`].
pub struct ImageMemory {
    base: *mut u8,
    len: usize,
}

// SAFETY: the image is process-wide memory that outlives the host; the
// pointer is only used through `read`/`write`, which bounds-check.
unsafe impl Send for ImageMemory {}
// SAFETY: as above; concurrent access to the title's memory is racy by
// nature (the title's threads write it too) and yields at worst torn values.
unsafe impl Sync for ImageMemory {}

impl ImageMemory {
    /// # Safety
    /// `base..base+len` must stay mapped, readable, and (for any field
    /// marked writable) writable, for as long as this value is used.
    pub unsafe fn new(base: *mut u8, len: usize) -> Self {
        Self { base, len }
    }

    fn span(&self, rva: u64, n: usize) -> Option<usize> {
        let start = usize::try_from(rva).ok()?;
        (start.checked_add(n)? <= self.len).then_some(start)
    }
}

impl Memory for ImageMemory {
    fn read(&self, rva: u64, out: &mut [u8]) -> bool {
        let Some(start) = self.span(rva, out.len()) else { return false };
        // SAFETY: bounds-checked against `len`; `new`'s contract keeps it mapped.
        unsafe { std::ptr::copy_nonoverlapping(self.base.add(start), out.as_mut_ptr(), out.len()) };
        true
    }

    fn write(&self, rva: u64, data: &[u8]) -> bool {
        let Some(start) = self.span(rva, data.len()) else { return false };
        // SAFETY: as in `read`; the field table marks what may be written.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), self.base.add(start), data.len()) };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Buf(Mutex<Vec<u8>>);
    impl Memory for Buf {
        fn read(&self, rva: u64, out: &mut [u8]) -> bool {
            let b = self.0.lock().unwrap();
            let Some(s) = usize::try_from(rva).ok().filter(|s| s + out.len() <= b.len()) else {
                return false;
            };
            out.copy_from_slice(&b[s..s + out.len()]);
            true
        }
        fn write(&self, rva: u64, data: &[u8]) -> bool {
            let mut b = self.0.lock().unwrap();
            let Some(s) = usize::try_from(rva).ok().filter(|s| s + data.len() <= b.len()) else {
                return false;
            };
            b[s..s + data.len()].copy_from_slice(data);
            true
        }
    }

    fn field(name: &str, rva: u64, ty: Ty, writable: bool) -> Field {
        Field { name: name.into(), rva, ty, writable }
    }

    fn map() -> FieldMap {
        let mut bytes = vec![0u8; 64];
        bytes[0..4].copy_from_slice(&(-7i32).to_le_bytes());
        bytes[8..12].copy_from_slice(&1.5f32.to_le_bytes());
        bytes[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
        FieldMap::new(
            [
                field("hp", 0, Ty::I32, true),
                field("speed", 8, Ty::F32, true),
                field("big", 16, Ty::U64, false),
                field("locked", 0, Ty::I32, false),
                field("off", 62, Ty::U32, true),
                field("byte", 32, Ty::U8, true),
            ],
            Box::new(Buf(Mutex::new(bytes))),
        )
    }

    #[test]
    fn reads_each_type() {
        let m = map();
        assert_eq!(m.read("hp"), Ok(Num::Int(-7)));
        assert_eq!(m.read("speed"), Ok(Num::Float(1.5)));
        assert_eq!(m.read("big"), Err(MemError::Range("big".into())));
        assert_eq!(m.read("nope"), Err(MemError::Unknown("nope".into())));
    }

    #[test]
    fn a_field_past_the_image_is_refused_not_read() {
        assert_eq!(map().read("off"), Err(MemError::Outside("off".into())));
        assert_eq!(map().write("off", Num::Int(1)), Err(MemError::Outside("off".into())));
    }

    #[test]
    fn writes_round_trip_and_check_range_kind_and_flag() {
        let m = map();
        m.write("hp", Num::Int(100)).unwrap();
        assert_eq!(m.read("hp"), Ok(Num::Int(100)));
        m.write("speed", Num::Float(2.25)).unwrap();
        assert_eq!(m.read("speed"), Ok(Num::Float(2.25)));
        assert_eq!(m.write("locked", Num::Int(1)), Err(MemError::ReadOnly("locked".into())));
        assert_eq!(m.write("byte", Num::Int(256)), Err(MemError::Range("byte".into())));
        assert_eq!(m.write("byte", Num::Int(-1)), Err(MemError::Range("byte".into())));
        m.write("byte", Num::Int(255)).unwrap();
        assert!(matches!(m.write("hp", Num::Float(1.0)), Err(MemError::Type { .. })));
        assert!(matches!(m.write("speed", Num::Int(1)), Err(MemError::Type { .. })));
        // A refused write changed nothing.
        assert_eq!(m.read("hp"), Ok(Num::Int(100)));
    }

    #[test]
    fn image_memory_checks_bounds_including_overflow() {
        let mut backing = vec![1u8, 2, 3, 4];
        // SAFETY: `backing` outlives `mem` within this test.
        let mem = unsafe { ImageMemory::new(backing.as_mut_ptr(), backing.len()) };
        let mut out = [0u8; 2];
        assert!(mem.read(2, &mut out));
        assert_eq!(out, [3, 4]);
        assert!(!mem.read(3, &mut out));
        assert!(!mem.read(u64::MAX, &mut out));
        assert!(mem.write(0, &[9, 9]));
        assert!(!mem.write(4, &[1]));
        assert_eq!(backing, [9, 9, 3, 4]);
    }
}
