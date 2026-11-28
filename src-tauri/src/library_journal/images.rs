//! Exact byte snapshots for journal resources. No resource restoration here.
use super::{Resource, Step};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
};

pub(super) const DIRECTORY: &str = "snapshots";
const MAX_BLOB: u64 = 16 * 1024 * 1024;
const MAX_TOTAL: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Image {
    Missing,
    Bytes { length: u64, sha256: String },
}
impl Image {
    pub(crate) fn of(bytes: Option<&[u8]>) -> Result<Self, String> {
        match bytes {
            None => Ok(Self::Missing),
            Some(bytes) if bytes.len() as u64 <= MAX_BLOB => Ok(Self::Bytes {
                length: bytes.len() as u64,
                sha256: format!("{:x}", Sha256::digest(bytes)),
            }),
            _ => Err("Snapshot excede 16 MiB.".into()),
        }
    }
    pub(super) fn validate(&self) -> Result<(), String> {
        match self {
            Self::Missing => Ok(()),
            Self::Bytes { length, sha256 }
                if *length <= MAX_BLOB && super::digest_valid(sha256) =>
            {
                Ok(())
            }
            _ => Err("Descritor de snapshot inválido.".into()),
        }
    }
}

#[derive(Default)]
pub(crate) struct Images(BTreeMap<String, Vec<u8>>);
impl Images {
    pub(super) fn get(&self, image: &Image) -> Result<&[u8], String> {
        match image {
            Image::Bytes { sha256, .. } => self
                .0
                .get(sha256)
                .map(Vec::as_slice)
                .ok_or("Snapshot ausente.".into()),
            Image::Missing => Err("Recurso exige imagem existente.".into()),
        }
    }
    #[allow(dead_code)]
    pub(crate) fn insert(&mut self, bytes: Option<Vec<u8>>) -> Result<Image, String> {
        let image = Image::of(bytes.as_deref())?;
        if let (Image::Bytes { sha256, .. }, Some(bytes)) = (&image, bytes) {
            let total: u64 = self.0.values().map(|b| b.len() as u64).sum();
            if !self.0.contains_key(sha256) && total + bytes.len() as u64 > MAX_TOTAL {
                return Err("Snapshots excedem 64 MiB.".into());
            }
            self.0.entry(sha256.clone()).or_insert(bytes);
        }
        Ok(image)
    }
}

fn required(steps: &[Step]) -> Result<BTreeMap<String, u64>, String> {
    let mut required = BTreeMap::new();
    let mut resources = BTreeSet::new();
    for step in steps {
        if let Step::RewriteReferences {
            resource,
            before,
            after,
        } = step
        {
            if !resources.insert(resource) {
                return Err("Recurso repetido no journal.".into());
            }
            for image in [before, after] {
                image.validate()?;
                if let Image::Bytes { length, sha256 } = image {
                    if required
                        .insert(sha256.clone(), *length)
                        .is_some_and(|old| old != *length)
                    {
                        return Err("Tamanhos de snapshot divergentes.".into());
                    }
                }
            }
        }
    }
    if required.values().sum::<u64>() > MAX_TOTAL {
        return Err("Snapshots excedem 64 MiB.".into());
    }
    Ok(required)
}

pub(super) fn validate_inputs(steps: &[Step], images: &Images) -> Result<(), String> {
    let required = required(steps)?;
    if required.len() != images.0.len() {
        return Err("Conjunto de snapshots incompleto ou excedente.".into());
    }
    for (hash, length) in required {
        let bytes = images.0.get(&hash).ok_or("Snapshot ausente.")?;
        if Image::of(Some(bytes))?
            != (Image::Bytes {
                length,
                sha256: hash,
            })
        {
            return Err("Snapshot divergente.".into());
        }
    }
    Ok(())
}

pub(super) fn persist(dir: &Path, images: &Images) -> Result<(), String> {
    if images.0.is_empty() {
        return Ok(());
    }
    let snapshots = dir.join(DIRECTORY);
    fs::create_dir(&snapshots).map_err(|e| e.to_string())?;
    super::sync_directory(dir)?;
    for (hash, bytes) in &images.0 {
        super::publish(&snapshots, &format!("{hash}.bin"), bytes)?;
    }
    Ok(())
}

/// Re-read the exact referenced bytes after journal validation. Never trust a
/// path supplied by the caller or a previous successful verification.
pub(super) fn read_image(dir: &Path, image: &Image) -> Result<Option<Vec<u8>>, String> {
    image.validate()?;
    let Image::Bytes { length, sha256 } = image else {
        return Ok(None);
    };
    let snapshots = dir.join(DIRECTORY);
    if !fs::symlink_metadata(&snapshots)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_dir()
    {
        return Err("Diretório de snapshots inválido.".into());
    }
    let path = snapshots.join(format!("{sha256}.bin"));
    let mut bytes = Vec::new();
    crate::library_editions::open_regular(&path)?
        .take(length + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if &Image::of(Some(&bytes))? != image {
        return Err("Snapshot corrompido.".into());
    }
    Ok(Some(bytes))
}

pub(super) fn verify(dir: &Path, steps: &[Step]) -> Result<(), String> {
    let required = required(steps)?;
    let snapshots = dir.join(DIRECTORY);
    match fs::symlink_metadata(&snapshots) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && required.is_empty() => return Ok(()),
        Ok(m) if m.file_type().is_dir() => {}
        _ => return Err("Diretório de snapshots ausente ou inválido.".into()),
    }
    let mut seen = BTreeSet::new();
    for entry in fs::read_dir(&snapshots).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "Nome de snapshot inválido.")?;
        let hash = name
            .strip_suffix(".bin")
            .ok_or("Nome de snapshot inválido.")?;
        let length = *required.get(hash).ok_or("Snapshot não referenciado.")?;
        if !seen.insert(hash.to_owned()) {
            return Err("Snapshot repetido.".into());
        }
        read_image(
            dir,
            &Image::Bytes {
                length,
                sha256: hash.into(),
            },
        )?;
    }
    if seen.len() != required.len() {
        return Err("Snapshot ausente.".into());
    }
    Ok(())
}

/// Exact bytes of supported library-owned JSON resources. Never copy a live SQLite
/// database file: WAL/transaction semantics need a dedicated logical snapshot.
#[allow(dead_code)]
pub(crate) fn capture_json(root: &Path, resource: Resource) -> Result<Option<Vec<u8>>, String> {
    if matches!(resource, Resource::Rules) {
        return crate::organization_rules_store::read_bytes(root);
    }
    let name = json_name(resource)?;
    let Some(service) = crate::library_editions::service(root)? else {
        return Ok(None);
    };
    let path = service.join(name);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.file_type().is_file() && m.len() <= MAX_BLOB => {}
        _ => return Err("Recurso inválido ou excede limite.".into()),
    }
    let mut bytes = Vec::new();
    crate::library_editions::open_regular(&path)?
        .take(MAX_BLOB + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    Image::of(Some(&bytes))?;
    Ok(Some(bytes))
}

pub(super) fn json_name(resource: Resource) -> Result<&'static str, String> {
    Ok(match resource {
        Resource::Lists => "Acervo_Listas.json",
        Resource::ManualMetadata => "Acervo_Metadados_Manuais.json",
        Resource::Editions => "Acervo_Edicoes.json",
        Resource::Rules => crate::organization_rules_store::FILE,
        _ => return Err("Recurso exige adaptador de snapshot próprio.".into()),
    })
}

pub(super) fn capture_resource(root: &Path, resource: Resource) -> Result<Option<Vec<u8>>, String> {
    match resource {
        Resource::LegacyCatalog => super::sqlite::capture_bytes(root),
        _ => capture_json(root, resource),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn read_image_distinguishes_missing_empty_and_corrupt_or_replaced_blobs() {
        let f = super::super::tests::Fixture::new();
        let dir = f.0.join("test-snapshots");
        fs::create_dir(&dir).unwrap();
        let mut images = Images::default();
        let empty = images.insert(Some(vec![])).unwrap();
        let exact = images.insert(Some(b"exact".to_vec())).unwrap();
        persist(&dir, &images).unwrap();
        assert_eq!(read_image(&dir, &Image::Missing).unwrap(), None);
        assert_eq!(read_image(&dir, &empty).unwrap(), Some(vec![]));
        assert_eq!(read_image(&dir, &exact).unwrap(), Some(b"exact".to_vec()));
        let Image::Bytes { sha256, .. } = &exact else {
            panic!()
        };
        let file = dir.join(DIRECTORY).join(format!("{sha256}.bin"));
        fs::write(&file, b"wrong").unwrap();
        assert!(read_image(&dir, &exact).is_err());
        fs::remove_file(&file).unwrap();
        let alternate = dir.join("alternate");
        fs::write(&alternate, b"exact").unwrap();
        std::os::unix::fs::symlink(&alternate, &file).unwrap();
        assert!(read_image(&dir, &exact).is_err());
    }
}
