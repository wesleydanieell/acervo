//! Read-only evidence for an interrupted step, under exclusive recovery access.
use super::{FolderIdentity, Image, Resource, State, Step, images, load};
use crate::library_mutations::RecoveryReservation;
use serde::Serialize;
use std::{fs, path::Path};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Evidence {
    Before,
    After,
    Conflict,
    Unsupported,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecoveryInspection {
    state: State,
    step_index: Option<usize>,
    evidence: Option<Evidence>,
}

#[derive(Debug, PartialEq, Eq)]
enum Location {
    Missing,
    Directory(FolderIdentity),
    Invalid,
}

fn locate(root: &Path, relative: &str) -> Result<Location, String> {
    let path = crate::library_restructure::relative(relative)?;
    let mut current = root.to_path_buf();
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Ok(Location::Invalid),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Missing ancestors mean that the expected parent is no longer present.
                return Ok(if parts.peek().is_none() {
                    Location::Missing
                } else {
                    Location::Invalid
                });
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(Location::Directory(FolderIdentity::capture(
        root, relative,
    )?))
}

fn classify(root: &Path, step: &Step) -> Result<Evidence, String> {
    use Evidence::*;
    match step {
        Step::MoveFolder {
            source,
            target,
            identity,
            proof,
        } => {
            if proof.is_some() {
                return super::physical::classify_verified(root, step);
            }
            // Without birth time, inode reuse cannot be distinguished reliably.
            if identity.created_ns.is_none() {
                return Ok(Unsupported);
            }
            match (locate(root, source)?, locate(root, target)?) {
                (Location::Directory(actual), Location::Missing) if &actual == identity => {
                    Ok(Before)
                }
                (Location::Missing, Location::Directory(actual)) if &actual == identity => {
                    Ok(After)
                }
                _ => Ok(Conflict),
            }
        }
        Step::CreateFolder { path } => match locate(root, path)? {
            Location::Missing => Ok(Before),
            // An existing directory may have been created by somebody else.
            Location::Directory(_) | Location::Invalid => Ok(Conflict),
        },
        Step::RewriteReferences {
            resource,
            before,
            after,
        } => {
            if !matches!(
                resource,
                Resource::LegacyCatalog
                    | Resource::Lists
                    | Resource::ManualMetadata
                    | Resource::Editions
                    | Resource::Rules
            ) {
                return Ok(Unsupported);
            }
            let actual = images::capture_resource(root, *resource)?;
            let image = Image::of(actual.as_deref())?;
            Ok(if &image == before {
                Before
            } else if &image == after {
                After
            } else {
                Conflict
            })
        }
    }
}

#[cfg(test)]
pub(crate) fn inspect(reservation: &RecoveryReservation) -> Result<RecoveryInspection, String> {
    inspect_with_downloads(reservation, None)
}

pub(crate) fn inspect_with_downloads(
    reservation: &RecoveryReservation,
    manager: Option<&crate::downloads::DownloadManager>,
) -> Result<RecoveryInspection, String> {
    let root = reservation.root();
    let journal = load(root)?.ok_or("Journal ausente.")?;
    let step_index = match &journal.state {
        State::Applying { in_flight, .. } | State::RollingBack { in_flight, .. } => *in_flight,
        _ => return Err("Journal não está pendente.".into()),
    };
    let evidence = step_index
        .map(|i| {
            if let Step::RewriteReferences {
                resource: Resource::Downloads,
                before,
                after,
            } = &journal.intent.steps[i]
            {
                if let Some(manager) = manager {
                    let actual = Image::of(Some(&crate::downloads::recovery_adapter::capture(
                        root, manager,
                    )?))?;
                    return Ok(if &actual == before {
                        Evidence::Before
                    } else if &actual == after {
                        Evidence::After
                    } else {
                        Evidence::Conflict
                    });
                }
            }
            classify(root, &journal.intent.steps[i])
        })
        .transpose()?;
    Ok(RecoveryInspection {
        state: journal.state,
        step_index,
        evidence,
    })
}

/// Reconcile only an interrupted reference write whose exact, durable state
/// can be proved. Never changes the resource itself or marks the operation
/// terminal. Physical steps and SQLite remain diagnostic-only here.
#[allow(dead_code)]
pub(crate) fn reconcile_reference(
    reservation: &RecoveryReservation,
    lease: &crate::downloads::coordination::QueueLease,
) -> Result<State, String> {
    let root = reservation.root();
    let journal = load(root)?.ok_or("Journal ausente.")?;
    lease.require_fence(root, &journal.intent.plan_revision)?;
    let (index, rollback) = match &journal.state {
        State::Applying { in_flight, .. } => (*in_flight, false),
        State::RollingBack { in_flight, .. } => (*in_flight, true),
        _ => return Err("Journal não está pendente.".into()),
    };
    let Some(index) = index else {
        return Ok(journal.state);
    };
    let Step::RewriteReferences {
        resource,
        before,
        after,
    } = &journal.intent.steps[index]
    else {
        return Err("Etapa física exige evidência adicional.".into());
    };
    let dir = super::directory(root)?.ok_or("Journal ausente.")?;
    let original = images::read_image(&dir, before)?
        .ok_or("Imagem ausente não suportada para recuperação.")?;
    let proposed =
        images::read_image(&dir, after)?.ok_or("Imagem ausente não suportada para recuperação.")?;
    if original == proposed {
        return Err("Imagens de referência indistinguíveis.".into());
    }
    let actual = match resource {
        Resource::Downloads => lease.durable_capture(root, &journal.intent.plan_revision)?,
        Resource::Lists | Resource::ManualMetadata | Resource::Editions | Resource::Rules => {
            let service =
                crate::library_editions::service(root)?.ok_or("Pasta de serviço ausente.")?;
            let path = service.join(images::json_name(*resource)?);
            crate::library_editions::open_regular(&path)?
                .sync_all()
                .map_err(|e| e.to_string())?;
            super::sync_directory(&service)?;
            images::capture_resource(root, *resource)?.ok_or("Recurso ausente.")?
        }
        Resource::LegacyCatalog => {
            return Err("Checkpoint SQLite exige validação adicional de durabilidade.".into());
        }
    };
    let applied = if actual == original {
        false
    } else if actual == proposed {
        true
    } else {
        return Err("Referência diverge das imagens do journal.".into());
    };
    let event = match (rollback, applied) {
        (false, false) => super::Event::StepNotApplied { index },
        (false, true) => super::Event::StepApplied { index },
        (true, false) => super::Event::StepCompensated { index },
        (true, true) => super::Event::CompensationNotApplied { index },
    };
    // Re-read the chain before committing the derived checkpoint.
    let latest = load(root)?.ok_or("Journal ausente.")?;
    if latest.checksum != journal.checksum {
        return Err("Journal mudou durante recuperação.".into());
    }
    super::append_loaded(root, latest, event)
}

/// Abort only a verified preparation whose journal proves that no step ever
/// began. A missing or incomplete journal is NOT evidence of non-execution.
/// The fence stays armed until finish verifies the terminal queue state.
#[allow(dead_code)]
pub(crate) fn abort_preparation(
    reservation: &RecoveryReservation,
    lease: &crate::downloads::coordination::QueueLease,
) -> Result<State, String> {
    let root = reservation.root();
    let journal = load(root)?.ok_or("Journal ausente.")?;
    lease.require_fence(root, &journal.intent.plan_revision)?;
    let pristine = journal.next == 1
        && matches!(
            journal.state,
            State::Applying {
                completed: 0,
                in_flight: None
            }
        );
    let abort_started = journal.next == 2
        && matches!(
            journal.state,
            State::RollingBack {
                remaining: 0,
                in_flight: None
            }
        );
    if !pristine && !abort_started {
        return Err("Preparação não pode ser cancelada: etapas já iniciadas.".into());
    }
    // A preparation may contain directories not yet created by earlier steps.
    // Prove reference baselines, but never delete or relocate physical entries.
    for step in &journal.intent.steps {
        if let Step::RewriteReferences {
            resource, before, ..
        } = step
        {
            let actual = match resource {
                Resource::Downloads => {
                    Some(lease.durable_capture(root, &journal.intent.plan_revision)?)
                }
                _ => images::capture_resource(root, *resource)?,
            };
            if Image::of(actual.as_deref())? != *before {
                return Err("Referência mudou desde a preparação.".into());
            }
        }
    }
    let current = load(root)?.ok_or("Journal ausente.")?;
    if current.checksum != journal.checksum {
        return Err("Journal mudou durante cancelamento.".into());
    }
    if pristine {
        super::append_loaded(root, current, super::Event::BeginRollback)?;
    }
    let current = load(root)?.ok_or("Journal ausente.")?;
    if current.next != 2
        || !matches!(
            current.state,
            State::RollingBack {
                remaining: 0,
                in_flight: None
            }
        )
    {
        return Err("Checkpoint de cancelamento divergente.".into());
    }
    super::append_loaded(root, current, super::Event::RolledBack)
}

/// Diagnostics only. No checkpoint, mutation or compensation is authorized.
#[tauri::command]
pub async fn inspect_library_recovery(
    root: String,
    manager: tauri::State<'_, crate::downloads::DownloadManager>,
) -> Result<RecoveryInspection, String> {
    let manager = manager.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let reservation = RecoveryReservation::acquire(Path::new(&root))?;
        inspect_with_downloads(&reservation, Some(&manager))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::super::{Event, Images, append, prepare, tests::Fixture};
    use super::*;
    use crate::library_mutations::Reservation;

    #[cfg(unix)]
    #[test]
    fn interrupted_move_evidence_is_repeatable_and_never_writes() {
        let f = Fixture::new();
        let root = &f.0;
        let guard = Reservation::acquire(root).unwrap();
        let mut intent = f.intent();
        intent.steps.remove(0);
        fs::create_dir(root.join("New")).unwrap();
        prepare(&guard, intent, &Images::default()).unwrap();
        append(&guard, Event::BeginStep { index: 0 }).unwrap();
        drop(guard);
        let recovery = RecoveryReservation::acquire(root).unwrap();
        assert!(Reservation::acquire(root).is_err());
        assert!(RecoveryReservation::acquire(root).is_err());
        assert!(Reservation::acquire(&root.join("A")).is_err());
        let first = inspect(&recovery).unwrap().evidence;
        if first == Some(Evidence::Unsupported) {
            return;
        }
        assert_eq!(first, Some(Evidence::Before));
        fs::rename(root.join("A"), root.join("New/A")).unwrap();
        for _ in 0..2 {
            assert_eq!(inspect(&recovery).unwrap().evidence, Some(Evidence::After));
        }
        fs::create_dir(root.join("A")).unwrap();
        assert_eq!(
            inspect(&recovery).unwrap().evidence,
            Some(Evidence::Conflict)
        );
        assert_eq!(
            super::super::inspect(root).unwrap(),
            Some(State::Applying {
                completed: 0,
                in_flight: Some(0)
            })
        );
        assert!(root.join("New/A").is_dir());
        drop(recovery);
        assert!(Reservation::acquire(root).is_err());
        assert!(RecoveryReservation::acquire(root).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn interrupted_compensation_reports_original_image_without_changing_checkpoints() {
        let f = Fixture::new();
        let root = &f.0;
        let guard = Reservation::acquire(root).unwrap();
        let mut intent = f.intent();
        let mut images = Images::default();
        let before = images.insert(None).unwrap();
        let after = images.insert(Some(b"new".to_vec())).unwrap();
        intent.steps = vec![Step::RewriteReferences {
            resource: Resource::Lists,
            before,
            after,
        }];
        prepare(&guard, intent, &images).unwrap();
        append(&guard, Event::BeginStep { index: 0 }).unwrap();
        let path = root.join("99 - Catálogo/Acervo_Listas.json");
        fs::write(&path, b"new").unwrap();
        append(&guard, Event::StepApplied { index: 0 }).unwrap();
        append(&guard, Event::BeginRollback).unwrap();
        append(&guard, Event::BeginCompensation { index: 0 }).unwrap();
        drop(guard);
        let recovery = RecoveryReservation::acquire(root).unwrap();
        assert_eq!(inspect(&recovery).unwrap().evidence, Some(Evidence::After));
        fs::remove_file(path).unwrap();
        let result = inspect(&recovery).unwrap();
        assert_eq!(result.evidence, Some(Evidence::Before));
        assert_eq!(
            result.state,
            State::RollingBack {
                remaining: 1,
                in_flight: Some(0)
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn json_images_and_created_folder_are_classified_conservatively() {
        let f = Fixture::new();
        let root = &f.0;
        let before = Image::Missing;
        let after = Image::of(Some(b"new")).unwrap();
        let step = Step::RewriteReferences {
            resource: Resource::Lists,
            before,
            after,
        };
        assert_eq!(classify(root, &step).unwrap(), Evidence::Before);
        fs::create_dir(root.join("99 - Catálogo")).unwrap();
        let file = root.join("99 - Catálogo/Acervo_Listas.json");
        fs::write(&file, b"new").unwrap();
        assert_eq!(classify(root, &step).unwrap(), Evidence::After);
        fs::write(&file, b"changed").unwrap();
        assert_eq!(classify(root, &step).unwrap(), Evidence::Conflict);
        let create = Step::CreateFolder { path: "New".into() };
        assert_eq!(classify(root, &create).unwrap(), Evidence::Before);
        fs::create_dir(root.join("New")).unwrap();
        assert_eq!(classify(root, &create).unwrap(), Evidence::Conflict);
        let unsupported = Step::RewriteReferences {
            resource: Resource::Downloads,
            before: Image::Missing,
            after: Image::of(Some(b"db")).unwrap(),
        };
        assert_eq!(classify(root, &unsupported).unwrap(), Evidence::Unsupported);
        assert!(RecoveryReservation::acquire(root).is_err());
    }
}
