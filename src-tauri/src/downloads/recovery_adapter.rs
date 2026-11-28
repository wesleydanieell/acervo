//! Logical, scoped download destination images. No URLs, staging paths or
//! complete global registry backups enter a library journal.
use super::restructure::analyze_projected;
use super::{
    DownloadManager, DownloadRecord, destination_parts, read_download_registry,
    write_download_registry,
};
use crate::{
    catalog_lists::CatalogTarget,
    library_reference_impact::{PathRemap, revision},
};
use serde::{Deserialize, Serialize};
use std::path::Path;

const MAX_BYTES: usize = 1024 * 1024;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    id: String,
    identity: String,
    status: String,
    pending_import: bool,
    planned_destination: String,
    catalog_target: Option<CatalogTarget>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Snapshot {
    version: u8,
    root: String,
    entries: Vec<Entry>,
}

fn snapshot(root: &Path, records: &[DownloadRecord]) -> Result<Snapshot, String> {
    let root = root.to_str().ok_or("Raiz não UTF-8.")?;
    let mut entries = Vec::new();
    for record in records {
        let info = &record.info;
        let bound = info
            .catalog_target
            .as_ref()
            .map(|target| target.root.as_str());
        let pending = info
            .import_intent
            .as_ref()
            .is_some_and(|intent| intent.root == root)
            || ((bound == Some(root) || bound.is_none()) && info.import_intent.is_some());
        if !pending && (info.status == "saved" || bound.is_some_and(|r| r != root)) {
            continue;
        }
        // Hash identities and transfer metadata, but never persist credentials or URL strings.
        let target_identity = info
            .catalog_target
            .as_ref()
            .map(|t| (&t.root, &t.title, &t.author, t.legacy_id));
        let identity = revision(&(
            1u8,
            &info.id,
            &info.title,
            &info.source_name,
            &info.format,
            &info.filename,
            &info.filename_suffix,
            &info.naming_preset,
            &info.edition,
            target_identity,
            info.auto_import,
            info.catalog_linked,
            &info.import_intent,
            &record.url,
            &record.etag,
        ))?;
        entries.push(Entry {
            id: info.id.clone(),
            identity,
            status: info.status.clone(),
            pending_import: pending,
            planned_destination: info.planned_destination.clone(),
            catalog_target: info.catalog_target.clone(),
        });
    }
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Snapshot {
        version: 1,
        root: root.into(),
        entries,
    })
}
fn encode(value: &Snapshot) -> Result<Vec<u8>, String> {
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("Snapshot da fila excede 1 MiB.".into());
    }
    Ok(bytes)
}
fn decode(bytes: &[u8], root: &Path) -> Result<Snapshot, String> {
    if bytes.len() > MAX_BYTES {
        return Err("Snapshot da fila excede 1 MiB.".into());
    }
    let s: Snapshot = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if s.version != 1
        || root.to_str() != Some(&s.root)
        || s.entries.len() > super::MAX_HISTORY
        || s.entries.windows(2).any(|w| w[0].id >= w[1].id)
        || encode(&s)? != bytes
    {
        return Err("Snapshot da fila inválido ou não canônico.".into());
    }
    Ok(s)
}

fn registry_equivalent(a: &[DownloadRecord], b: &[DownloadRecord]) -> Result<bool, String> {
    // Compare the entire persisted model before replacing it. Do not overwrite
    // disk state changed outside this manager, even for another library.
    let serialize = |items: &[DownloadRecord]| {
        crate::library_reference_impact::revision(
            &items
                .iter()
                .map(|r| (&r.info, &r.url, &r.etag))
                .collect::<Vec<_>>(),
        )
    };
    Ok(serialize(a)? == serialize(b)?)
}
fn registry_path(manager: &DownloadManager) -> Result<&Path, String> {
    if let Some(error) = &manager.2 {
        return Err(error.clone());
    }
    manager
        .1
        .as_deref()
        .ok_or("Registro de downloads indisponível.".into())
}
fn check_disk(manager: &DownloadManager, records: &[DownloadRecord]) -> Result<(), String> {
    let disk = read_download_registry(registry_path(manager)?)?;
    if !registry_equivalent(records, &disk)? {
        return Err("Fila em memória diverge do registro persistido.".into());
    }
    Ok(())
}

pub(crate) fn capture(root: &Path, manager: &DownloadManager) -> Result<Vec<u8>, String> {
    let records = manager.0.lock().map_err(|_| "Fila indisponível.")?;
    check_disk(manager, &records)?;
    encode(&snapshot(root, &records)?)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Evidence {
    Before,
    After,
    Conflict,
}

/// Planned images cover all potentially relevant non-historical records. The
/// writer must revalidate them under the same queue mutex before publishing.
#[allow(dead_code)]
pub(super) fn plan(
    root: &Path,
    remap: &PathRemap<'_>,
    manager: &DownloadManager,
    created: &[String],
) -> Result<Option<(Vec<u8>, Vec<u8>)>, String> {
    registry_path(manager)?;
    let records = manager.0.lock().map_err(|_| "Fila indisponível.")?;
    let infos = records.iter().map(|r| r.info.clone()).collect::<Vec<_>>();
    let impact = analyze_projected(root, remap, &infos, created)?;
    if !impact.blockers.is_empty()
        || !impact.destination_conflicts.is_empty()
        || !impact.physical_conflicts.is_empty()
    {
        return Err("Fila possui bloqueios de reorganização.".into());
    }
    if impact.changes.is_empty() {
        return Ok(None);
    }
    check_disk(manager, &records)?;
    let before = snapshot(root, &records)?;
    let mut after = before.clone();
    for change in impact.changes {
        let item = after
            .entries
            .iter_mut()
            .find(|item| item.id == change.id)
            .ok_or("Download não encontrado no snapshot.")?;
        if let Some(path) = change.planned_destination {
            item.planned_destination = path.after;
        }
        if let Some(path) = change.catalog_destination {
            item.catalog_target
                .as_mut()
                .ok_or("Ficha ausente.")?
                .destination = path.after;
        }
    }
    pair(&before, &after)?;
    Ok(Some((encode(&before)?, encode(&after)?)))
}

fn valid_destination(path: &str) -> bool {
    path == "." || (destination_parts(path).is_ok() && !path.contains(':'))
}
fn pair(before: &Snapshot, after: &Snapshot) -> Result<(), String> {
    if before.root != after.root || before.entries.len() != after.entries.len() {
        return Err("Escopo do snapshot divergiu.".into());
    }
    for (a, b) in before.entries.iter().zip(&after.entries) {
        let mut unchanged = b.clone();
        unchanged.planned_destination = a.planned_destination.clone();
        match (&a.catalog_target, &mut unchanged.catalog_target) {
            (Some(a), Some(b)) => b.destination = a.destination.clone(),
            (None, None) => {}
            _ => return Err("Vínculo da aquisição mudou.".into()),
        }
        if &unchanged != a {
            return Err("Snapshot tenta alterar identidade ou estado do download.".into());
        }
        if a != b
            && (a.pending_import
                || !matches!(
                    a.status.as_str(),
                    "ready" | "paused" | "failed" | "cancelled"
                )
                || a.catalog_target
                    .as_ref()
                    .is_none_or(|t| t.root != before.root)
                || !valid_destination(&b.planned_destination)
                || b.catalog_target
                    .as_ref()
                    .is_none_or(|t| !valid_destination(&t.destination)))
        {
            return Err("Download não pode ser remapeado com segurança.".into());
        }
    }
    Ok(())
}
#[allow(dead_code)]
pub(crate) fn inspect(
    root: &Path,
    manager: &DownloadManager,
    before: &[u8],
    after: &[u8],
) -> Result<Evidence, String> {
    let before = decode(before, root)?;
    let after = decode(after, root)?;
    pair(&before, &after)?;
    let records = manager.0.lock().map_err(|_| "Fila indisponível.")?;
    check_disk(manager, &records)?;
    let actual = snapshot(root, &records)?;
    Ok(if actual == before {
        Evidence::Before
    } else if actual == after {
        Evidence::After
    } else {
        Evidence::Conflict
    })
}

/// Internal only: the future executor must hold a library reservation and
/// journal intent. Registry replacement and memory publication are serialized
/// with all ordinary queue writers. A failure leaves memory untouched.
#[allow(dead_code)]
pub(super) fn replace(
    root: &Path,
    manager: &DownloadManager,
    expected: &[u8],
    desired: &[u8],
) -> Result<(), String> {
    let before = decode(expected, root)?;
    let after = decode(desired, root)?;
    pair(&before, &after)?;
    let path = registry_path(manager)?;
    let mut records = manager.0.lock().map_err(|_| "Fila indisponível.")?;
    check_disk(manager, &records)?;
    let actual = snapshot(root, &records)?;
    if actual == after {
        return Ok(());
    }
    if actual != before {
        return Err("Fila divergiu do snapshot esperado.".into());
    }
    let mut next = records.clone();
    for (a, b) in before.entries.iter().zip(&after.entries) {
        if a == b {
            continue;
        }
        let item = next
            .iter_mut()
            .find(|item| item.info.id == a.id)
            .ok_or("Download ausente.")?;
        item.info.planned_destination = b.planned_destination.clone();
        item.info.catalog_target = b.catalog_target.clone();
    }
    if snapshot(root, &next)? != after {
        return Err("Pós-condição da fila divergente.".into());
    }
    write_download_registry(path, &next)?;
    *records = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{DownloadInfo, RUNNING};
    use super::*;
    use std::{
        fs,
        sync::{Arc, Mutex, atomic::AtomicU8},
    };
    struct Fixture {
        root: std::path::PathBuf,
        dir: std::path::PathBuf,
        manager: DownloadManager,
    }
    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "acervo-queue-adapter-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(dir.join("library")).unwrap();
            let dir = fs::canonicalize(dir).unwrap();
            let root = dir.join("library");
            let r = root.to_str().unwrap();
            crate::catalog_lists::import_catalog_json(
                r.into(),
                r#"[{"titulo":"Book","autor":"Author","local_indicado":"A/Future"}]"#.into(),
            )
            .unwrap();
            let record = |id: &str, status: &str, bound: Option<&str>| {
                let info:DownloadInfo=serde_json::from_value(serde_json::json!({
                    "id":id,"title":"Book","sourceName":"Fixture","format":"pdf","filename":"Book.pdf",
                    "plannedDestination":"A/Future","status":status,"downloadedBytes":0,"totalBytes":null,
                    "error":"","savedPath":if status=="saved"{"A/Book.pdf"}else{""},
                    "catalogTarget":bound.map(|root|CatalogTarget{root:root.into(),title:"Book".into(),author:"Author".into(),destination:"A/Future".into(),legacy_id:None})
                })).unwrap();
                DownloadRecord {
                    info,
                    url: "https://example.org/book.pdf?token=private".into(),
                    etag: String::new(),
                    control: Arc::new(AtomicU8::new(RUNNING)),
                }
            };
            let records = vec![
                record("ready-1", "ready", Some(r)),
                record("saved-1", "saved", Some(r)),
                record("other-1", "paused", Some("/other")),
            ];
            let path = dir.join("downloads.json");
            write_download_registry(&path, &records).unwrap();
            let manager = DownloadManager(
                Arc::new(Mutex::new(records)),
                Some(path),
                None,
                Default::default(),
            );
            Self { root, dir, manager }
        }
        fn plan(&self) -> (Vec<u8>, Vec<u8>) {
            plan(
                &self.root,
                &PathRemap::new(vec![("A", "New")]),
                &self.manager,
                &[],
            )
            .unwrap()
            .unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn scoped_roundtrip_updates_disk_and_memory_without_leaking_urls_or_history() {
        let f = Fixture::new();
        let (before, after) = f.plan();
        assert!(!String::from_utf8_lossy(&before).contains("token=private"));
        assert!(!String::from_utf8_lossy(&before).contains("saved-1"));
        assert!(!String::from_utf8_lossy(&before).contains("other-1"));
        assert_eq!(
            inspect(&f.root, &f.manager, &before, &after).unwrap(),
            Evidence::Before
        );
        replace(&f.root, &f.manager, &before, &after).unwrap();
        replace(&f.root, &f.manager, &before, &after).unwrap();
        assert_eq!(
            inspect(&f.root, &f.manager, &before, &after).unwrap(),
            Evidence::After
        );
        let records = read_download_registry(f.manager.1.as_ref().unwrap()).unwrap();
        assert_eq!(records[0].info.planned_destination, "New/Future");
        assert_eq!(
            records[0].info.catalog_target.as_ref().unwrap().destination,
            "New/Future"
        );
        assert_eq!(records[1].info.saved_path, "A/Book.pdf");
        assert_eq!(records[2].info.planned_destination, "A/Future");
        assert_eq!(records[0].url, "https://example.org/book.pdf?token=private");
        replace(&f.root, &f.manager, &after, &before).unwrap();
        assert_eq!(
            inspect(&f.root, &f.manager, &before, &after).unwrap(),
            Evidence::Before
        );
    }

    #[cfg(unix)]
    #[test]
    fn journal_requires_queue_context_and_classifies_the_interrupted_step() {
        use crate::library_journal::{
            Event, Images, Intent, Resource, Step, append, prepare, prepare_with_downloads,
            recovery,
        };
        use crate::library_mutations::{RecoveryReservation, Reservation};
        let f = Fixture::new();
        let (before, after) = f.plan();
        let guard = Reservation::acquire(&f.root).unwrap();
        let mut images = Images::default();
        let intent = Intent {
            root: f.root.to_str().unwrap().into(),
            plan_revision: "a".repeat(64),
            steps: vec![Step::RewriteReferences {
                resource: Resource::Downloads,
                before: images.insert(Some(before.clone())).unwrap(),
                after: images.insert(Some(after.clone())).unwrap(),
            }],
        };
        assert!(prepare(&guard, intent.clone(), &images).is_err());
        let mut lease = super::super::coordination::QueueLease::acquire(&f.manager).unwrap();
        lease.arm(&guard, &intent.plan_revision).unwrap();
        prepare_with_downloads(&guard, intent, &images, Some(&lease)).unwrap();
        append(&guard, Event::BeginStep { index: 0 }).unwrap();
        drop(lease);
        drop(guard);
        let recovery_guard = RecoveryReservation::acquire(&f.root).unwrap();
        let read = || {
            serde_json::to_value(
                recovery::inspect_with_downloads(&recovery_guard, Some(&f.manager)).unwrap(),
            )
            .unwrap()
        };
        assert_eq!(read()["evidence"], "before");
        let lease =
            super::super::coordination::QueueLease::resume(&f.manager, &recovery_guard).unwrap();
        lease.replace(&f.root, &before, &after).unwrap();
        assert_eq!(read()["evidence"], "after");
        assert_eq!(read()["stepIndex"], 0);
        let state = recovery::reconcile_reference(&recovery_guard, &lease).unwrap();
        assert_eq!(
            state,
            crate::library_journal::State::Applying {
                completed: 1,
                in_flight: None
            }
        );
        assert_eq!(
            recovery::reconcile_reference(&recovery_guard, &lease).unwrap(),
            state
        );
        assert_eq!(read()["evidence"], serde_json::Value::Null);
    }

    #[test]
    fn refuses_active_jobs_external_registry_changes_and_stale_images() {
        let f = Fixture::new();
        let (before, after) = f.plan();
        f.manager
            .change("ready-1", |r| r.info.status = "downloading".into());
        f.manager.persist().unwrap();
        assert!(
            plan(
                &f.root,
                &PathRemap::new(vec![("A", "New")]),
                &f.manager,
                &[]
            )
            .is_err()
        );
        assert_eq!(
            inspect(&f.root, &f.manager, &before, &after).unwrap(),
            Evidence::Conflict
        );
        assert!(replace(&f.root, &f.manager, &before, &after).is_err());
        f.manager
            .change("ready-1", |r| r.info.status = "ready".into());
        f.manager.persist().unwrap();
        let path = f.manager.1.as_ref().unwrap();
        let mut disk = read_download_registry(path).unwrap();
        disk[2].info.error = "external".into();
        write_download_registry(path, &disk).unwrap();
        assert!(replace(&f.root, &f.manager, &before, &after).is_err());
        assert_eq!(
            read_download_registry(path).unwrap()[2].info.error,
            "external"
        );
        assert_eq!(
            f.manager.0.lock().unwrap()[0].info.planned_destination,
            "A/Future"
        );
    }

    #[cfg(unix)]
    #[test]
    fn recovery_checkpoints_follow_exact_reference_evidence_in_both_directions() {
        use super::super::coordination::QueueLease;
        use crate::library_journal::{
            Event, Images, Intent, Resource, State, Step, append, prepare_with_downloads, recovery,
        };
        use crate::library_mutations::{RecoveryReservation, Reservation};
        for (rollback, applied) in [(false, false), (false, true), (true, false), (true, true)] {
            let f = Fixture::new();
            let path = f.root.join("99 - Catálogo/Acervo_Listas.json");
            let before = fs::read(&path).unwrap();
            let after =
                br#"[{"titulo":"Book","autor":"Author","local_indicado":"New/Future"}]"#.to_vec();
            let guard = Reservation::acquire(&f.root).unwrap();
            let mut lease = QueueLease::acquire(&f.manager).unwrap();
            let mut images = Images::default();
            let intent = Intent {
                root: f.root.to_str().unwrap().into(),
                plan_revision: "a".repeat(64),
                steps: vec![Step::RewriteReferences {
                    resource: Resource::Lists,
                    before: images.insert(Some(before.clone())).unwrap(),
                    after: images.insert(Some(after.clone())).unwrap(),
                }],
            };
            lease.arm(&guard, &intent.plan_revision).unwrap();
            prepare_with_downloads(&guard, intent, &images, Some(&lease)).unwrap();
            append(&guard, Event::BeginStep { index: 0 }).unwrap();
            if rollback {
                fs::write(&path, &after).unwrap();
                append(&guard, Event::StepApplied { index: 0 }).unwrap();
                append(&guard, Event::BeginRollback).unwrap();
                append(&guard, Event::BeginCompensation { index: 0 }).unwrap();
            }
            drop(lease);
            drop(guard);
            let recovery_guard = RecoveryReservation::acquire(&f.root).unwrap();
            let lease = QueueLease::resume(&f.manager, &recovery_guard).unwrap();
            let initial = crate::library_journal::inspect(&f.root).unwrap();
            fs::write(&path, b"external").unwrap();
            assert!(recovery::reconcile_reference(&recovery_guard, &lease).is_err());
            assert_eq!(crate::library_journal::inspect(&f.root).unwrap(), initial);
            let actual = if applied { &after } else { &before };
            fs::write(&path, actual).unwrap();
            let state = if rollback {
                State::RollingBack {
                    remaining: usize::from(applied),
                    in_flight: None,
                }
            } else {
                State::Applying {
                    completed: usize::from(applied),
                    in_flight: None,
                }
            };
            assert_eq!(
                recovery::reconcile_reference(&recovery_guard, &lease).unwrap(),
                state
            );
            assert_eq!(
                recovery::reconcile_reference(&recovery_guard, &lease).unwrap(),
                state
            );
            assert_eq!(fs::read(&path).unwrap(), *actual);
        }
    }

    #[cfg(unix)]
    #[test]
    fn physical_move_checkpoints_recover_and_compensate_without_overwrite() {
        use super::super::coordination::QueueLease;
        use crate::library_journal::{
            Event, Images, Intent, State, append, archive_terminal, physical,
            prepare_with_downloads,
        };
        use crate::library_mutations::{RecoveryReservation, Reservation};
        let f = Fixture::new();
        fs::create_dir_all(f.root.join("A/Sub")).unwrap();
        fs::write(f.root.join("A/Sub/Book.pdf"), b"original").unwrap();
        fs::write(f.root.join("A/Empty"), b"").unwrap();
        fs::create_dir(f.root.join("Destination")).unwrap();
        let guard = Reservation::acquire(&f.root).unwrap();
        let step = physical::build_move(&guard, "A", "Destination/A").unwrap();
        let mut lease = QueueLease::acquire(&f.manager).unwrap();
        let intent = Intent {
            root: f.root.to_str().unwrap().into(),
            plan_revision: "a".repeat(64),
            steps: vec![step],
        };
        lease.arm(&guard, &intent.plan_revision).unwrap();
        prepare_with_downloads(&guard, intent, &Images::default(), Some(&lease)).unwrap();
        assert!(archive_terminal(&guard, &lease).is_err());
        assert!(physical::apply(&guard, &lease).is_err());
        append(&guard, Event::BeginStep { index: 0 }).unwrap();
        fs::create_dir(f.root.join("Destination/A")).unwrap();
        assert!(physical::apply(&guard, &lease).is_err());
        assert_eq!(
            fs::read(f.root.join("A/Sub/Book.pdf")).unwrap(),
            b"original"
        );
        fs::remove_dir(f.root.join("Destination/A")).unwrap();
        fs::write(f.root.join("A/Sub/Book.pdf"), b"modified").unwrap();
        assert!(physical::apply(&guard, &lease).is_err());
        // Restore the original content and rebuild in a separate fixture below;
        // the mtime evidence intentionally refuses even a same-content rewrite.
        drop(lease);
        drop(guard);

        let f = Fixture::new();
        fs::create_dir_all(f.root.join("A/Sub")).unwrap();
        fs::write(f.root.join("A/Sub/Book.pdf"), b"original").unwrap();
        fs::write(f.root.join("A/Empty"), b"").unwrap();
        fs::create_dir(f.root.join("Destination")).unwrap();
        let guard = Reservation::acquire(&f.root).unwrap();
        let step = physical::build_move(&guard, "A", "Destination/A").unwrap();
        let mut lease = QueueLease::acquire(&f.manager).unwrap();
        let intent = Intent {
            root: f.root.to_str().unwrap().into(),
            plan_revision: "b".repeat(64),
            steps: vec![step],
        };
        lease.arm(&guard, &intent.plan_revision).unwrap();
        prepare_with_downloads(&guard, intent, &Images::default(), Some(&lease)).unwrap();
        append(&guard, Event::BeginStep { index: 0 }).unwrap();
        assert_eq!(
            physical::apply(&guard, &lease).unwrap(),
            State::Applying {
                completed: 1,
                in_flight: None
            }
        );
        assert!(!f.root.join("A").exists());
        assert_eq!(
            fs::read(f.root.join("Destination/A/Sub/Book.pdf")).unwrap(),
            b"original"
        );
        append(&guard, Event::BeginRollback).unwrap();
        append(&guard, Event::BeginCompensation { index: 0 }).unwrap();
        // Simulate interruption after filesystem rename but before checkpoint.
        fs::rename(f.root.join("Destination/A"), f.root.join("A")).unwrap();
        drop(lease);
        drop(guard);
        let recovery_guard = RecoveryReservation::acquire(&f.root).unwrap();
        let lease = QueueLease::resume(&f.manager, &recovery_guard).unwrap();
        assert_eq!(
            physical::recover(&recovery_guard, &lease).unwrap(),
            State::RollingBack {
                remaining: 0,
                in_flight: None
            }
        );
        assert_eq!(
            fs::read(f.root.join("A/Sub/Book.pdf")).unwrap(),
            b"original"
        );
        assert!(!f.root.join("Destination/A").exists());
    }

    #[cfg(unix)]
    #[test]
    fn archive_terminal_keeps_exact_journal_and_allows_new_preparation() {
        use super::super::coordination::QueueLease;
        use crate::library_journal::{
            Event, Images, Intent, Step, append, archive_terminal, prepare_with_downloads,
        };
        use crate::library_mutations::Reservation;
        let f = Fixture::new();
        let guard = Reservation::acquire(&f.root).unwrap();
        let mut lease = QueueLease::acquire(&f.manager).unwrap();
        let intent = Intent {
            root: f.root.to_str().unwrap().into(),
            plan_revision: "a".repeat(64),
            steps: vec![Step::CreateFolder { path: "New".into() }],
        };
        lease.arm(&guard, &intent.plan_revision).unwrap();
        prepare_with_downloads(&guard, intent, &Images::default(), Some(&lease)).unwrap();
        append(&guard, Event::BeginRollback).unwrap();
        append(&guard, Event::RolledBack).unwrap();
        assert!(archive_terminal(&guard, &lease).is_err());
        let active = f.root.join("99 - Catálogo/.acervo-structural-journal");
        let before = fs::read(active.join("000000.json")).unwrap();
        lease.finish(&f.root).unwrap();
        let name = archive_terminal(&guard, &lease).unwrap().unwrap();
        let archived = f
            .root
            .join("99 - Catálogo/.acervo-structural-history")
            .join(name);
        assert_eq!(fs::read(archived.join("000000.json")).unwrap(), before);
        assert!(archived.join("000002.json").is_file());
        assert!(!active.exists());
        assert!(archive_terminal(&guard, &lease).unwrap().is_none());
        lease.arm(&guard, &"b".repeat(64)).unwrap();
        assert!(archived.join("000000.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn untouched_preparation_can_be_aborted_even_after_interrupted_abort() {
        use super::super::{
            coordination::{Activity, QueueLease},
            fence,
        };
        use crate::library_journal::{
            Event, Images, Intent, Resource, State, Step, append, prepare_with_downloads, recovery,
        };
        use crate::library_mutations::{RecoveryReservation, Reservation};
        for interrupted in [false, true] {
            let f = Fixture::new();
            let (before, after) = f.plan();
            let guard = Reservation::acquire(&f.root).unwrap();
            let mut lease = QueueLease::acquire(&f.manager).unwrap();
            let mut images = Images::default();
            let intent = Intent {
                root: f.root.to_str().unwrap().into(),
                plan_revision: "a".repeat(64),
                steps: vec![
                    Step::CreateFolder { path: "New".into() },
                    Step::RewriteReferences {
                        resource: Resource::Downloads,
                        before: images.insert(Some(before.clone())).unwrap(),
                        after: images.insert(Some(after)).unwrap(),
                    },
                ],
            };
            lease.arm(&guard, &intent.plan_revision).unwrap();
            prepare_with_downloads(&guard, intent, &images, Some(&lease)).unwrap();
            if interrupted {
                append(&guard, Event::BeginRollback).unwrap();
            }
            drop(lease);
            drop(guard);
            let recovery_guard = RecoveryReservation::acquire(&f.root).unwrap();
            let mut lease = QueueLease::resume(&f.manager, &recovery_guard).unwrap();
            let registry = f.manager.1.as_ref().unwrap();
            let original = fs::read(registry).unwrap();
            // External directory at proposed destination is not owned by this operation.
            fs::create_dir(f.root.join("New")).unwrap();
            fs::write(f.root.join("New/keep.pdf"), b"untouched").unwrap();
            assert_eq!(
                recovery::abort_preparation(&recovery_guard, &lease).unwrap(),
                State::RolledBack
            );
            assert!(Activity::acquire(&f.manager.3).is_err());
            lease.finish(&f.root).unwrap();
            assert!(fence::read(registry).unwrap().is_none());
            assert_eq!(fs::read(registry).unwrap(), original);
            assert_eq!(fs::read(f.root.join("New/keep.pdf")).unwrap(), b"untouched");
            drop(lease);
            assert!(Activity::acquire(&f.manager.3).is_ok());
        }
    }

    #[cfg(unix)]
    #[test]
    fn abort_rejects_changed_reference_and_any_started_step() {
        use super::super::coordination::QueueLease;
        use crate::library_journal::{
            Event, Images, Intent, Resource, Step, append, prepare_with_downloads, recovery,
        };
        use crate::library_mutations::{RecoveryReservation, Reservation};
        let f = Fixture::new();
        let path = f.root.join("99 - Catálogo/Acervo_Listas.json");
        let before = fs::read(&path).unwrap();
        let guard = Reservation::acquire(&f.root).unwrap();
        let mut lease = QueueLease::acquire(&f.manager).unwrap();
        let mut images = Images::default();
        let intent = Intent {
            root: f.root.to_str().unwrap().into(),
            plan_revision: "a".repeat(64),
            steps: vec![Step::RewriteReferences {
                resource: Resource::Lists,
                before: images.insert(Some(before.clone())).unwrap(),
                after: images.insert(Some(b"[]".to_vec())).unwrap(),
            }],
        };
        lease.arm(&guard, &intent.plan_revision).unwrap();
        prepare_with_downloads(&guard, intent, &images, Some(&lease)).unwrap();
        drop(lease);
        drop(guard);
        let guard = RecoveryReservation::acquire(&f.root).unwrap();
        let lease = QueueLease::resume(&f.manager, &guard).unwrap();
        let state = crate::library_journal::inspect(&f.root).unwrap();
        fs::write(&path, b"external").unwrap();
        assert!(recovery::abort_preparation(&guard, &lease).is_err());
        assert_eq!(crate::library_journal::inspect(&f.root).unwrap(), state);
        fs::write(&path, &before).unwrap();
        // Separate fixture proves a BeginStep is never mistaken for untouched preparation.
        let other = Fixture::new();
        let (before, after) = other.plan();
        let other_guard = Reservation::acquire(&other.root).unwrap();
        let mut other_lease = QueueLease::acquire(&other.manager).unwrap();
        let mut images = Images::default();
        let intent = Intent {
            root: other.root.to_str().unwrap().into(),
            plan_revision: "a".repeat(64),
            steps: vec![Step::RewriteReferences {
                resource: Resource::Downloads,
                before: images.insert(Some(before)).unwrap(),
                after: images.insert(Some(after)).unwrap(),
            }],
        };
        other_lease
            .arm(&other_guard, &intent.plan_revision)
            .unwrap();
        prepare_with_downloads(&other_guard, intent, &images, Some(&other_lease)).unwrap();
        append(&other_guard, Event::BeginStep { index: 0 }).unwrap();
        drop(other_lease);
        drop(other_guard);
        let other_guard = RecoveryReservation::acquire(&other.root).unwrap();
        let other_lease = QueueLease::resume(&other.manager, &other_guard).unwrap();
        let initial = crate::library_journal::inspect(&other.root).unwrap();
        assert!(recovery::abort_preparation(&other_guard, &other_lease).is_err());
        assert_eq!(
            crate::library_journal::inspect(&other.root).unwrap(),
            initial
        );
    }

    #[cfg(unix)]
    #[test]
    fn fence_rejects_replaced_library_at_same_path() {
        use super::super::{coordination::QueueLease, fence};
        use crate::library_mutations::Reservation;
        let f = Fixture::new();
        let guard = Reservation::acquire(&f.root).unwrap();
        let mut lease = QueueLease::acquire(&f.manager).unwrap();
        lease.arm(&guard, &"a".repeat(64)).unwrap();
        let registry = f.manager.1.as_ref().unwrap();
        let marker = fence::read(registry).unwrap().unwrap();
        assert!(marker.matches(&f.root, &"a".repeat(64)));
        let old = f.dir.join("old-root");
        fs::rename(&f.root, &old).unwrap();
        fs::create_dir(&f.root).unwrap();
        assert!(!marker.matches(&f.root, &"a".repeat(64)));
        assert!(lease.require_fence(&f.root, &"a".repeat(64)).is_err());
        fs::remove_dir(&f.root).unwrap();
        fs::rename(old, &f.root).unwrap();
        assert!(lease.require_fence(&f.root, &"a".repeat(64)).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn durable_fence_survives_restore_and_releases_only_matching_terminal_state() {
        use super::super::{
            coordination::{Activity, QueueLease},
            fence,
        };
        use crate::library_journal::{
            Event, Images, Intent, Resource, Step, append, prepare_with_downloads,
        };
        use crate::library_mutations::Reservation;
        let f = Fixture::new();
        let (before, after) = f.plan();
        let guard = Reservation::acquire(&f.root).unwrap();
        let mut images = Images::default();
        let intent = Intent {
            root: f.root.to_str().unwrap().into(),
            plan_revision: "a".repeat(64),
            steps: vec![Step::RewriteReferences {
                resource: Resource::Downloads,
                before: images.insert(Some(before.clone())).unwrap(),
                after: images.insert(Some(after.clone())).unwrap(),
            }],
        };
        let path = f.manager.1.as_ref().unwrap();
        let mut lease = QueueLease::acquire(&f.manager).unwrap();
        assert!(prepare_with_downloads(&guard, intent.clone(), &images, Some(&lease)).is_err());
        lease.arm(&guard, &intent.plan_revision).unwrap();
        assert!(lease.finish(&f.root).is_err());
        assert!(lease.require_fence(&f.root, &"b".repeat(64)).is_err());
        prepare_with_downloads(&guard, intent, &images, Some(&lease)).unwrap();
        assert!(lease.replace(&f.root, &before, &after).is_err());
        append(&guard, Event::BeginStep { index: 0 }).unwrap();
        assert!(lease.replace(&f.root, &after, &before).is_err());
        assert!(lease.finish(&f.root).is_err());
        lease.replace(&f.root, &before, &after).unwrap();
        append(&guard, Event::StepApplied { index: 0 }).unwrap();
        append(&guard, Event::Committed).unwrap();
        drop(lease);
        drop(guard);
        assert!(Activity::acquire(&f.manager.3).is_err());
        let original = fs::read(path).unwrap();
        let restarted = DownloadManager::restore_registry(Some(path.clone()), |_| {
            panic!("fenced restore must not inspect staging")
        });
        assert_eq!(fs::read(path).unwrap(), original);
        assert_eq!(capture(&f.root, &restarted).unwrap(), after);
        assert!(Activity::acquire(&restarted.3).is_err());
        assert!(QueueLease::acquire(&restarted).is_err());
        let guard = Reservation::acquire(&f.root).unwrap();
        let mut terminal = QueueLease::resume_terminal(&restarted, &guard).unwrap();
        terminal.finish(&f.root).unwrap();
        assert!(fence::read(path).unwrap().is_none());
        assert!(Activity::acquire(&restarted.3).is_err());
        drop(terminal);
        assert!(Activity::acquire(&restarted.3).is_ok());
        assert_eq!(fs::read(path).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn absent_journal_and_corrupt_fence_remain_blocked_after_restart() {
        use super::super::{
            coordination::{Activity, QueueLease},
            fence,
        };
        use crate::library_mutations::Reservation;
        let f = Fixture::new();
        let path = f.manager.1.as_ref().unwrap();
        let original = fs::read(path).unwrap();
        let guard = Reservation::acquire(&f.root).unwrap();
        let mut lease = QueueLease::acquire(&f.manager).unwrap();
        lease.arm(&guard, &"a".repeat(64)).unwrap();
        drop(lease);
        let restarted = DownloadManager::restore_registry(Some(path.clone()), |_| {
            panic!("must preserve registry")
        });
        assert!(QueueLease::resume_terminal(&restarted, &guard).is_err());
        assert!(Activity::acquire(&restarted.3).is_err());
        drop(guard);
        fs::rename(&f.root, f.dir.join("unavailable-library")).unwrap();
        let restarted = DownloadManager::restore_registry(Some(path.clone()), |_| {
            panic!("must preserve registry")
        });
        assert!(Activity::acquire(&restarted.3).is_err());
        let marker = f.dir.join("downloads-structural-fence.json");
        fs::write(&marker, b"corrupt").unwrap();
        assert!(fence::read(path).is_err());
        let restarted = DownloadManager::restore_registry(Some(path.clone()), |_| {
            panic!("must preserve corrupt fence")
        });
        assert!(Activity::acquire(&restarted.3).is_err());
        assert_eq!(fs::read(path).unwrap(), original);
        assert_eq!(fs::read(marker).unwrap(), b"corrupt");
    }

    #[test]
    fn exclusive_lease_blocks_ordinary_commands_and_worker_completion() {
        use super::super::{
            coordination::{Activity, QueueLease},
            rename_ready,
        };
        let f = Fixture::new();
        // A worker can still have finalization or auto-import work after status is ready.
        let activity = Activity::acquire(&f.manager.3).unwrap();
        assert!(QueueLease::acquire(&f.manager).is_err());
        drop(activity);
        f.manager
            .change("ready-1", |r| r.info.status = "waiting".into());
        assert!(QueueLease::acquire(&f.manager).is_err());
        f.manager
            .change("ready-1", |r| r.info.status = "ready".into());
        let lease = QueueLease::acquire(&f.manager).unwrap();
        let original = fs::read(f.manager.1.as_ref().unwrap()).unwrap();
        assert!(rename_ready(&f.manager, "ready-1", "Other").is_err());
        assert!(
            lease
                .plan(&f.root, &PathRemap::new(vec![("A", "New")]), &[])
                .unwrap()
                .is_some()
        );
        assert_eq!(fs::read(f.manager.1.as_ref().unwrap()).unwrap(), original);
        drop(lease);
        rename_ready(&f.manager, "ready-1", "Other").unwrap();
    }

    #[test]
    fn occupied_projected_destination_blocks_snapshot_plan_without_writes() {
        let f = Fixture::new();
        fs::create_dir_all(f.root.join("A/Future")).unwrap();
        let file = f.root.join("A/Future/Book.pdf");
        fs::write(&file, b"existing").unwrap();
        let before = fs::read(f.manager.1.as_ref().unwrap()).unwrap();
        assert!(
            plan(
                &f.root,
                &PathRemap::new(vec![("A", "New")]),
                &f.manager,
                &[]
            )
            .is_err()
        );
        assert_eq!(fs::read(f.manager.1.as_ref().unwrap()).unwrap(), before);
        assert_eq!(fs::read(file).unwrap(), b"existing");
        assert!(!f.root.join("New").exists());
    }

    #[test]
    fn rejects_snapshot_changes_to_non_destination_fields_and_unbound_jobs() {
        let f = Fixture::new();
        let (before, after) = f.plan();
        let mut forged = decode(&after, &f.root).unwrap();
        forged.entries[0].status = "paused".into();
        assert!(replace(&f.root, &f.manager, &before, &encode(&forged).unwrap()).is_err());
        f.manager
            .change("ready-1", |r| r.info.catalog_target = None);
        f.manager.persist().unwrap();
        assert!(
            plan(
                &f.root,
                &PathRemap::new(vec![("A", "New")]),
                &f.manager,
                &[]
            )
            .is_err()
        );
    }
}
