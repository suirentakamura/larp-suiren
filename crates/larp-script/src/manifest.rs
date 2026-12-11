//! A script's `script.toml`.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The script API version this host serves. A manifest asking for another
/// one is not loaded.
pub const API_VERSION: u32 = 1;

/// What a script folder's `script.toml` says.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// The name shown in logs; also the script's identity for reloads.
    pub name: String,
    /// The script's own version, free text.
    #[serde(default)]
    pub version: String,
    /// The host API version the script was written for.
    pub api: u32,
    /// The source file, relative to the script's folder.
    pub entry: String,
    /// What the script may reach beyond logging and time. Each of
    /// [`PERMISSIONS`]; nothing by default.
    #[serde(default)]
    pub permissions: Vec<String>,
}

/// The permissions a manifest may ask for.
pub const PERMISSIONS: &[&str] = &["memory.read", "memory.write", "net"];

impl Manifest {
    /// Whether the manifest asked for `permission`.
    pub fn allows(&self, permission: &str) -> bool {
        self.permissions.iter().any(|p| p == permission)
    }
}

/// Why a manifest was refused.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("cannot read {}: {source}", path.display())]
    Read { path: PathBuf, source: std::io::Error },
    #[error("{}: {message}", path.display())]
    Parse { path: PathBuf, message: String },
    #[error("{}: script asks for api {asked}, this host serves api {API_VERSION}", path.display())]
    Api { path: PathBuf, asked: u32 },
    #[error("{}: name is empty", path.display())]
    EmptyName { path: PathBuf },
    #[error("{}: unknown permission {permission:?} (known: memory.read, memory.write, net)", path.display())]
    Permission { path: PathBuf, permission: String },
    #[error("{}: entry {entry:?} must be a plain relative path inside the script folder", path.display())]
    Entry { path: PathBuf, entry: String },
}

impl Manifest {
    /// Parses and checks manifest text; `path` is only for messages.
    pub fn parse(text: &str, path: &Path) -> Result<Self, ManifestError> {
        let manifest: Manifest = toml::from_str(text)
            .map_err(|e| ManifestError::Parse { path: path.to_owned(), message: e.to_string() })?;
        if manifest.api != API_VERSION {
            return Err(ManifestError::Api { path: path.to_owned(), asked: manifest.api });
        }
        if manifest.name.trim().is_empty() {
            return Err(ManifestError::EmptyName { path: path.to_owned() });
        }
        if !plain_relative(&manifest.entry) {
            return Err(ManifestError::Entry { path: path.to_owned(), entry: manifest.entry });
        }
        if let Some(p) = manifest.permissions.iter().find(|p| !PERMISSIONS.contains(&p.as_str())) {
            return Err(ManifestError::Permission { path: path.to_owned(), permission: p.clone() });
        }
        Ok(manifest)
    }

    /// Reads and checks the manifest file at `path`.
    pub fn read(path: &Path) -> Result<Self, ManifestError> {
        let text = std::fs::read_to_string(path)
            .map_err(|source| ManifestError::Read { path: path.to_owned(), source })?;
        Self::parse(&text, path)
    }
}

/// A relative path made only of normal components: no `..`, no root or
/// drive, no empty path, so an entry cannot name a file outside the folder.
fn plain_relative(entry: &str) -> bool {
    !entry.is_empty()
        && !entry.contains('\\')
        && Path::new(entry).components().all(|c| matches!(c, std::path::Component::Normal(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Manifest, ManifestError> {
        Manifest::parse(text, Path::new("script.toml"))
    }

    #[test]
    fn accepts_a_minimal_manifest() {
        let m = parse("name = \"demo\"\napi = 1\nentry = \"main.rn\"\n").unwrap();
        assert_eq!(m.name, "demo");
        assert_eq!(m.entry, "main.rn");
        assert_eq!(m.version, "");
    }

    #[test]
    fn refuses_another_api_version() {
        let e = parse("name = \"d\"\napi = 2\nentry = \"main.rn\"\n").unwrap_err();
        assert!(matches!(e, ManifestError::Api { asked: 2, .. }));
    }

    #[test]
    fn refuses_unknown_keys_and_missing_keys() {
        assert!(matches!(
            parse("name = \"d\"\napi = 1\nentry = \"m.rn\"\nextra = 1\n"),
            Err(ManifestError::Parse { .. })
        ));
        assert!(matches!(parse("name = \"d\"\napi = 1\n"), Err(ManifestError::Parse { .. })));
    }

    #[test]
    fn refuses_entries_that_leave_the_folder() {
        for entry in ["../x.rn", "/etc/x.rn", "a/../../x.rn", "", "a\\\\b.rn", "./"] {
            let text = format!("name = \"d\"\napi = 1\nentry = \"{entry}\"\n");
            assert!(
                matches!(parse(&text), Err(ManifestError::Entry { .. })),
                "entry {entry:?} was accepted"
            );
        }
        assert!(parse("name = \"d\"\napi = 1\nentry = \"sub/main.rn\"\n").is_ok());
    }

    #[test]
    fn permissions_default_to_none_and_must_be_known() {
        let m = parse("name = \"d\"\napi = 1\nentry = \"m.rn\"\n").unwrap();
        assert!(!m.allows("net"));
        let m = parse("name = \"d\"\napi = 1\nentry = \"m.rn\"\npermissions = [\"net\", \"memory.read\"]\n")
            .unwrap();
        assert!(m.allows("net") && m.allows("memory.read") && !m.allows("memory.write"));
        assert!(matches!(
            parse("name = \"d\"\napi = 1\nentry = \"m.rn\"\npermissions = [\"root\"]\n"),
            Err(ManifestError::Permission { .. })
        ));
    }

    #[test]
    fn refuses_an_empty_name() {
        assert!(matches!(
            parse("name = \" \"\napi = 1\nentry = \"m.rn\"\n"),
            Err(ManifestError::EmptyName { .. })
        ));
    }
}
