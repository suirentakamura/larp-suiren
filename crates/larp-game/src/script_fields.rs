//! Named places in the title's memory that scripts may read (and, where
//! marked, write), per build.
//!
//! Scripts use the name; the offset stays here. A field is added only
//! after the offset was checked against the build it is listed under, and
//! `writable` only for data the title keeps in writable pages. No fields
//! are known yet: the table of the one supported build is empty, so a
//! script's `mem::*` calls report "no field named ..." until someone adds
//! verified entries.

/// The type a field holds (little-endian, as in the title's memory).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldTy {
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

/// One named place, as an offset from the image base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptField {
    /// Lower-case, dot-separated: `"player.health"`.
    pub name: &'static str,
    pub rva: u64,
    pub ty: FieldTy,
    pub writable: bool,
}

/// Fields by the BLAKE3 hash (hex) of the original executable.
const TABLES: &[(&str, &[ScriptField])] = &[
    // Xbox Series master (see `KNOWN_BUILDS`): nothing verified yet.
    ("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93", &[]),
];

/// The fields of the build with this hash; empty for an unknown build.
pub fn script_fields(blake3_hex: &str) -> &'static [ScriptField] {
    TABLES
        .iter()
        .find(|(hash, _)| hash.eq_ignore_ascii_case(blake3_hex))
        .map_or(&[], |(_, fields)| fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_table_is_for_a_known_build() {
        for (hash, _) in TABLES {
            assert!(
                crate::KNOWN_BUILDS.iter().any(|b| b.blake3.eq_ignore_ascii_case(hash)),
                "fields listed for unknown build {hash}"
            );
        }
    }

    #[test]
    fn names_are_unique_and_well_formed() {
        for (hash, fields) in TABLES {
            let mut seen = std::collections::HashSet::new();
            for f in *fields {
                assert!(seen.insert(f.name), "{hash}: {} listed twice", f.name);
                assert!(
                    !f.name.is_empty()
                        && f.name.split('.').all(|part| {
                            !part.is_empty()
                                && part.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                        }),
                    "{hash}: bad field name {:?}",
                    f.name
                );
            }
        }
    }

    #[test]
    fn an_unknown_build_has_no_fields() {
        assert!(script_fields("00").is_empty());
    }
}
