//! Bounded physical evidence and a journal-authorized same-filesystem move.
//! No user-facing execution command; creation and mixed plans are not enabled.
use super::{Event, FolderIdentity, State, Step, append_loaded, load, recovery::Evidence};
use crate::downloads::coordination::QueueLease;
use crate::library_mutations::{RecoveryReservation, Reservation};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};
const MAX_ENTRIES: usize = 10_000;
const MAX_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MoveProof {
    subtree: String,
    source_parent: FolderIdentity,
    target_parent: FolderIdentity,
}
impl MoveProof {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !super::digest_valid(&self.subtree)
            || self.source_parent.created_ns.is_none()
            || self.target_parent.created_ns.is_none()
            || self.source_parent.inode == 0
            || self.target_parent.inode == 0
            || self.source_parent.device != self.target_parent.device
        {
            return Err("Prova física inválida.".into());
        }
        Ok(())
    }
}
fn parent_identity(root: &Path, relative: &str) -> Result<FolderIdentity, String> {
    let relative = crate::library_restructure::relative(relative)?;
    let parent = relative.parent().ok_or("Pai inválido.")?;
    if parent.as_os_str().is_empty() {
        FolderIdentity::capture_root(root)
    } else {
        FolderIdentity::capture(root, parent.to_str().ok_or("Pai não UTF-8.")?)
    }
}
fn absent(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(unix)]
fn subtree(root: &Path, relative: &str) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt;
    let identity = FolderIdentity::capture(root, relative)?;
    let base = root.join(crate::library_restructure::relative(relative)?);
    let mut entries = std::collections::BTreeMap::new();
    let mut pending = vec![PathBuf::new()];
    let mut budget = MAX_BYTES;
    while let Some(relative) = pending.pop() {
        if entries.len() >= MAX_ENTRIES {
            return Err("Subárvore excede limite de verificação.".into());
        }
        let path = base.join(&relative);
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let key = relative.to_str().ok_or("Caminho não UTF-8.")?.to_owned();
        if meta.dev() != identity.device {
            return Err("Subárvore atravessa outro filesystem.".into());
        }
        let kind = meta.file_type();
        let signature = |m: &fs::Metadata| {
            (
                m.dev(),
                m.ino(),
                m.mode(),
                m.len(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
        };
        let original = signature(&meta);
        let hash = if kind.is_dir() {
            // Exclude the root directory ctime from the persistent digest:
            // rename changes it even when the contents remain identical.
            for child in fs::read_dir(&path).map_err(|e| e.to_string())? {
                let child = child.map_err(|e| e.to_string())?;
                if entries.len() + pending.len() >= MAX_ENTRIES {
                    return Err("Subárvore excede limite.".into());
                }
                pending.push(relative.join(child.file_name()));
            }
            None
        } else if kind.is_file() {
            if meta.nlink() != 1 {
                return Err("Arquivo com múltiplos hard links não suportado.".into());
            }
            budget = budget
                .checked_sub(meta.len().saturating_add(1))
                .ok_or("Subárvore excede orçamento de conteúdo.")?;
            if meta.len() == 0 {
                let file = crate::library_editions::open_regular(&path)?;
                if file.metadata().map_err(|e| e.to_string())?.len() != 0 {
                    return Err("Arquivo vazio mudou.".into());
                }
                Some(crate::library_reference_impact::revision(&"empty-file")?)
            } else {
                Some(crate::import_fingerprint::fingerprint_with_limit(&path, meta.len())?.sha256)
            }
        } else {
            return Err("Subárvore contém link ou arquivo especial.".into());
        };
        let after = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if original != signature(&after) {
            return Err("Subárvore mudou durante verificação.".into());
        }
        entries.insert(
            key,
            (
                kind.is_dir(),
                meta.dev(),
                meta.ino(),
                meta.mode(),
                if kind.is_dir() { 0 } else { meta.len() },
                meta.mtime(),
                meta.mtime_nsec(),
                hash,
            ),
        );
    }
    if FolderIdentity::capture(root, relative)? != identity {
        return Err("Origem mudou.".into());
    }
    super::revision(&(1u8, identity, entries))
}
#[cfg(not(unix))]
fn subtree(_root: &Path, _relative: &str) -> Result<String, String> {
    Err("Prova de subárvore não suportada.".into())
}

#[allow(dead_code)]
pub(crate) fn build_move(
    reservation: &Reservation,
    source: &str,
    target: &str,
) -> Result<Step, String> {
    let root = reservation.root();
    let from = crate::library_restructure::relative(source)?;
    let to = crate::library_restructure::relative(target)?;
    if from.starts_with(&to) || to.starts_with(&from) {
        return Err("Movimento sobreposto.".into());
    }
    let identity = FolderIdentity::capture(root, source)?;
    let source_parent = parent_identity(root, source)?;
    let target_parent = parent_identity(root, target)?;
    if identity.created_ns.is_none()
        || identity.device != source_parent.device
        || identity.device != target_parent.device
        || !absent(&root.join(&to))?
    {
        return Err("Origem/destino não suportado ou ocupado.".into());
    }
    let proof = MoveProof {
        subtree: subtree(root, source)?,
        source_parent,
        target_parent,
    };
    proof.validate()?;
    Ok(Step::MoveFolder {
        source: source.into(),
        target: target.into(),
        identity,
        proof: Some(proof),
    })
}

pub(super) fn classify_verified(root: &Path, step: &Step) -> Result<Evidence, String> {
    let Step::MoveFolder {
        source,
        target,
        identity,
        proof: Some(proof),
    } = step
    else {
        return Ok(Evidence::Unsupported);
    };
    proof.validate()?;
    if parent_identity(root, source).ok().as_ref() != Some(&proof.source_parent)
        || parent_identity(root, target).ok().as_ref() != Some(&proof.target_parent)
    {
        return Ok(Evidence::Conflict);
    }
    for (present, missing, evidence) in [
        (source, target, Evidence::Before),
        (target, source, Evidence::After),
    ] {
        if absent(&root.join(crate::library_restructure::relative(missing)?))?
            && FolderIdentity::capture(root, present).ok().as_ref() == Some(identity)
            && subtree(root, present).ok().as_ref() == Some(&proof.subtree)
        {
            return Ok(evidence);
        }
    }
    Ok(Evidence::Conflict)
}
fn sync_parents(root: &Path, source: &str, target: &str) -> Result<(), String> {
    for relative in [source, target] {
        let path = root.join(crate::library_restructure::relative(relative)?);
        super::sync_directory(path.parent().ok_or("Pai ausente.")?)?;
    }
    Ok(())
}

/// Only a verified move already begun in the journal may be applied or
/// compensated. If it already happened, synchronize and checkpoint it.
fn execute(root: &Path, lease: &QueueLease) -> Result<State, String> {
    let journal = load(root)?.ok_or("Journal ausente.")?;
    lease.require_fence(root, &journal.intent.plan_revision)?;
    let (index, rollback) = match journal.state {
        State::Applying {
            in_flight: Some(index),
            ..
        } => (index, false),
        State::RollingBack {
            in_flight: Some(index),
            ..
        } => (index, true),
        _ => return Err("Nenhuma etapa física iniciada.".into()),
    };
    let step = &journal.intent.steps[index];
    let Step::MoveFolder {
        source,
        target,
        proof: Some(_),
        ..
    } = step
    else {
        return Err("Etapa física sem prova suficiente.".into());
    };
    let (expected, desired, from, to) = if rollback {
        (Evidence::After, Evidence::Before, target, source)
    } else {
        (Evidence::Before, Evidence::After, source, target)
    };
    let observed = classify_verified(root, step)?;
    if observed == expected {
        sync_parents(root, source, target)?;
        if classify_verified(root, step)? != expected {
            return Err("Estrutura mudou antes do movimento.".into());
        }
        crate::rename_without_replace(
            &root.join(crate::library_restructure::relative(from)?),
            &root.join(crate::library_restructure::relative(to)?),
        )
        .map_err(|e| e.to_string())?;
    } else if observed != desired {
        return Err("Evidência física divergente.".into());
    }
    sync_parents(root, source, target)?;
    if classify_verified(root, step)? != desired {
        return Err("Pós-condição física divergente.".into());
    }
    let latest = load(root)?.ok_or("Journal ausente.")?;
    if latest.checksum != journal.checksum {
        return Err("Journal mudou.".into());
    }
    append_loaded(
        root,
        latest,
        if rollback {
            Event::StepCompensated { index }
        } else {
            Event::StepApplied { index }
        },
    )
}
#[allow(dead_code)]
pub(crate) fn apply(reservation: &Reservation, lease: &QueueLease) -> Result<State, String> {
    execute(reservation.root(), lease)
}
#[allow(dead_code)]
pub(crate) fn recover(
    reservation: &RecoveryReservation,
    lease: &QueueLease,
) -> Result<State, String> {
    execute(reservation.root(), lease)
}
