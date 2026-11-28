//! Durable recovery fence for the global queue. Never cleared by dropping a lease.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
const NAME: &str = "downloads-structural-fence.json";
const MAX: u64 = 8192;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Fence {
    version: u8,
    pub(super) root: String,
    pub(super) revision: String,
    root_identity: crate::library_journal::FolderIdentity,
    checksum: String,
}
impl Fence {
    pub(super) fn new(root: &Path, revision: &str) -> Result<Self, String> {
        let root_identity = crate::library_journal::FolderIdentity::capture_root(root)?;
        let root = root.to_str().ok_or("Raiz não UTF-8.")?.to_owned();
        let checksum =
            crate::library_reference_impact::revision(&(2u8, &root, revision, &root_identity))?;
        let value = Self {
            version: 2,
            root,
            revision: revision.into(),
            root_identity,
            checksum,
        };
        value.validate()?;
        Ok(value)
    }
    fn validate(&self) -> Result<(), String> {
        if self.version != 2
            || !Path::new(&self.root).is_absolute()
            || self.root.len() > 4096
            || self.root.chars().any(char::is_control)
            || self.revision.len() != 64
            || !self
                .revision
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || self.checksum
                != crate::library_reference_impact::revision(&(
                    2u8,
                    &self.root,
                    &self.revision,
                    &self.root_identity,
                ))?
        {
            return Err("Cerca de recuperação da fila inválida.".into());
        }
        Ok(())
    }
    pub(super) fn matches(&self, root: &Path, revision: &str) -> bool {
        root.to_str() == Some(&self.root)
            && self.revision == revision
            && crate::library_journal::FolderIdentity::capture_root(root)
                .is_ok_and(|actual| actual == self.root_identity)
    }
}
fn path(registry: &Path) -> Result<PathBuf, String> {
    Ok(registry
        .parent()
        .ok_or("Pasta de registro inválida.")?
        .join(NAME))
}
pub(super) fn read(registry: &Path) -> Result<Option<Fence>, String> {
    let path = path(registry)?;
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.file_type().is_file() && m.len() <= MAX => {}
        _ => return Err("Cerca de recuperação inválida ou simbólica.".into()),
    }
    let mut bytes = Vec::new();
    crate::library_editions::open_regular(&path)?
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX {
        return Err("Cerca de recuperação excede limite.".into());
    }
    let fence: Fence = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Cerca de recuperação corrompida: {e}"))?;
    fence.validate()?;
    Ok(Some(fence))
}
pub(super) fn publish(registry: &Path, fence: &Fence) -> Result<(), String> {
    fence.validate()?;
    let dir = registry.parent().ok_or("Pasta de registro inválida.")?;
    crate::library_journal::sync_directory(dir)?;
    let bytes = serde_json::to_vec(fence).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX {
        return Err("Cerca de recuperação excede limite.".into());
    }
    crate::library_journal::publish(dir, NAME, &bytes)
}
pub(super) fn clear(registry: &Path, fence: &Fence) -> Result<(), String> {
    if read(registry)?.as_ref() != Some(fence) {
        return Err("Cerca de recuperação mudou.".into());
    }
    let dir = registry.parent().ok_or("Pasta de registro inválida.")?;
    // Persist the registry rename before allowing any ordinary activity.
    crate::library_journal::sync_directory(dir)?;
    fs::remove_file(path(registry)?).map_err(|e| e.to_string())?;
    crate::library_journal::sync_directory(dir)
}
