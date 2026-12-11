//! The field map handed to the script engine: this build's named places
//! (`larp_game::script_fields`) over the mapped title image.

use larp_game::script_fields::{FieldTy, ScriptField, script_fields};
use larp_script_rune::memory::{Field, FieldMap, ImageMemory, Ty};

fn ty(t: FieldTy) -> Ty {
    match t {
        FieldTy::U8 => Ty::U8,
        FieldTy::U16 => Ty::U16,
        FieldTy::U32 => Ty::U32,
        FieldTy::U64 => Ty::U64,
        FieldTy::I8 => Ty::I8,
        FieldTy::I16 => Ty::I16,
        FieldTy::I32 => Ty::I32,
        FieldTy::I64 => Ty::I64,
        FieldTy::F32 => Ty::F32,
        FieldTy::F64 => Ty::F64,
    }
}

fn field(f: &ScriptField) -> Field {
    Field { name: f.name.to_owned(), rva: f.rva, ty: ty(f.ty), writable: f.writable }
}

/// # Safety
/// `base..base+len` is the title image, mapped for the life of the
/// process (it is released only after the title exits, when scripts no
/// longer tick).
pub unsafe fn field_map(blake3_hex: &str, base: usize, len: usize) -> FieldMap {
    // SAFETY: the caller's contract.
    let memory = unsafe { ImageMemory::new(base as *mut u8, len) };
    FieldMap::new(script_fields(blake3_hex).iter().map(field), Box::new(memory))
}
