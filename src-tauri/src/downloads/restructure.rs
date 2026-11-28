//! Read-only download impact. Never rewrite historical records or guess an unbound root.
use super::{DownloadInfo, DownloadManager, destination_parts};
use crate::library_reference_impact::{PathChange, PathRemap};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[derive(Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DownloadImpact {
    pub(super) changes: Vec<DownloadChange>,
    pub(super) blockers: Vec<DownloadBlocker>,
    pub(super) destination_conflicts: Vec<DestinationConflict>,
    pub(super) physical_conflicts: Vec<PhysicalConflict>,
    pub(crate) revision: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DownloadChange {
    pub(super) id: String,
    title: String,
    status: String,
    pub(super) planned_destination: Option<PathChange>,
    pub(super) catalog_destination: Option<PathChange>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DownloadBlocker {
    id: String,
    title: String,
    reason: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DestinationConflict {
    target: String,
    download_ids: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct PhysicalConflict {
    download_id: String,
    target: String,
    occupied_path: String,
    reason: &'static str,
}

/// Resolve a projected path component by component without following symlinks.
/// A future missing directory is permitted; a file/special ancestor is not.
fn occupied(
    root: &Path,
    target: &str,
    remap: &PathRemap<'_>,
    inverse: &PathRemap<'_>,
    created: &[String],
) -> Result<Option<(String, &'static str)>, String> {
    let mut prefix = String::new();
    let mut parts = target.split('/').peekable();
    while let Some(part) = parts.next() {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        let leaf = parts.peek().is_none();
        if created.contains(&prefix) {
            if leaf {
                return Ok(Some((prefix, "directory")));
            }
            continue;
        }
        let physical = if let Some(change) = inverse.map(&prefix)? {
            // Inverse projection can jump to a different parent chain. Check
            // that chain explicitly before inspecting the final component.
            let mut ancestor = root.to_path_buf();
            let mut chain = change.after.split('/').peekable();
            while let Some(part) = chain.next() {
                if chain.peek().is_none() {
                    break;
                }
                ancestor.push(part);
                match fs::symlink_metadata(&ancestor) {
                    Ok(meta) if meta.file_type().is_dir() => {}
                    Ok(meta) => {
                        return Ok(Some((
                            prefix,
                            if meta.file_type().is_symlink() {
                                "symlink"
                            } else {
                                "invalidAncestor"
                            },
                        )));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(e.to_string()),
                }
            }
            change.after
        } else if remap.map(&prefix)?.is_some() {
            // Original branch will no longer exist.
            return Ok(None);
        } else {
            prefix.clone()
        };
        match fs::symlink_metadata(root.join(&physical)) {
            Ok(meta) if meta.file_type().is_dir() => {
                if leaf {
                    return Ok(Some((prefix, "directory")));
                }
            }
            Ok(meta) => {
                return Ok(Some((
                    prefix,
                    if meta.file_type().is_symlink() {
                        "symlink"
                    } else if meta.is_file() && leaf {
                        "file"
                    } else {
                        "invalidAncestor"
                    },
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(format!(
                    "Não foi possível inspecionar destino de download: {e}"
                ));
            }
        }
    }
    Ok(None)
}

fn physical_conflicts(
    root: &Path,
    remap: &PathRemap<'_>,
    created: &[String],
    records: &[DownloadInfo],
) -> Result<Vec<PhysicalConflict>, String> {
    let root_str = root.to_str().ok_or("Raiz não UTF-8.")?;
    let inverse = remap.inverse();
    let identity = PathRemap::new(vec![]);
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for info in records {
        let Some(target) = &info.catalog_target else {
            continue;
        };
        if target.root != root_str || info.status == "saved" || info.import_intent.is_some() {
            continue;
        }
        // Registry filenames are generated internally; never allow malformed
        // filenames to escape the projected relative path.
        if info.filename.is_empty()
            || info.filename.contains(['/', '\\', ':'])
            || info.filename.starts_with('.')
            || info.filename.chars().any(char::is_control)
        {
            continue;
        }
        for dest in [&info.planned_destination, &target.destination] {
            let dest = if dest == "." { "" } else { dest.as_str() };
            if destination_parts(dest).is_err() || dest.contains(':') {
                continue;
            }
            let Ok(change) = remap.map(dest) else {
                continue;
            };
            let after = change.as_ref().map_or(dest, |c| c.after.as_str());
            if destination_parts(after).is_err() || after.contains(':') {
                continue;
            }
            let join = |dir: &str| {
                if dir.is_empty() {
                    info.filename.clone()
                } else {
                    format!("{dir}/{}", info.filename)
                }
            };
            let original = join(dest);
            let projected = join(after);
            let Some((path, reason)) = occupied(root, &projected, remap, &inverse, created)? else {
                continue;
            };
            // Do not introduce blockers for unrelated, already occupied paths.
            let prior = occupied(root, &original, &identity, &identity, &[])?;
            if change.is_some()
                || prior.as_ref() != Some(&(path.clone(), reason))
                || inverse.map(&path)?.is_some()
                || created.contains(&path)
            {
                if !seen.insert((info.id.clone(), projected.clone())) {
                    continue;
                }
                result.push(PhysicalConflict {
                    download_id: info.id.clone(),
                    target: projected,
                    occupied_path: path,
                    reason,
                });
            }
        }
    }
    result.sort_by(|a, b| (&a.target, &a.download_id).cmp(&(&b.target, &b.download_id)));
    Ok(result)
}

/// Only newly converging planned paths are reported here. Existing duplicate
/// destinations, unbound jobs and historical downloads have separate semantics.
fn destination_conflicts(
    root: &str,
    remap: &PathRemap<'_>,
    records: &[DownloadInfo],
) -> Result<Vec<DestinationConflict>, String> {
    let mut groups = BTreeMap::<String, BTreeSet<(String, String)>>::new();
    for info in records {
        let Some(target) = &info.catalog_target else {
            continue;
        };
        if target.root != root || info.status == "saved" || info.import_intent.is_some() {
            continue;
        }
        // Both manually suggested and automatic import destinations are meaningful.
        for destination in [&info.planned_destination, &target.destination] {
            let destination = if destination == "." {
                ""
            } else {
                destination.as_str()
            };
            if destination_parts(destination).is_err() {
                continue;
            }
            let Ok(change) = remap.map(destination) else {
                continue;
            };
            let after = change
                .as_ref()
                .map_or(destination, |change| change.after.as_str());
            if destination_parts(after).is_err() {
                continue;
            }
            let join = |dir: &str| {
                if dir.is_empty() {
                    info.filename.clone()
                } else {
                    format!("{dir}/{}", info.filename)
                }
            };
            groups
                .entry(join(after))
                .or_default()
                .insert((info.id.clone(), join(destination)));
        }
    }
    Ok(groups
        .into_iter()
        .filter_map(|(target, entries)| {
            let ids: BTreeSet<_> = entries.iter().map(|(id, _)| id.clone()).collect();
            let origins: BTreeSet<_> = entries.iter().map(|(_, path)| path).collect();
            if ids.len() < 2 || origins.len() < 2 {
                return None;
            }
            Some(DestinationConflict {
                target,
                download_ids: ids.into_iter().collect(),
            })
        })
        .collect())
}

fn block(result: &mut DownloadImpact, info: &DownloadInfo, reason: &'static str) {
    result.blockers.push(DownloadBlocker {
        id: info.id.clone(),
        title: info.title.clone(),
        reason,
    });
}

pub(crate) fn preview(
    root: &Path,
    remap: &PathRemap<'_>,
    manager: &DownloadManager,
    created: &[String],
) -> Result<DownloadImpact, String> {
    analyze_projected(root, remap, &manager.snapshot()?, created)
}

#[cfg(test)]
fn analyze(
    root: &Path,
    remap: &PathRemap<'_>,
    records: &[DownloadInfo],
) -> Result<DownloadImpact, String> {
    analyze_projected(root, remap, records, &[])
}
pub(super) fn analyze_projected(
    root: &Path,
    remap: &PathRemap<'_>,
    records: &[DownloadInfo],
    created: &[String],
) -> Result<DownloadImpact, String> {
    let physical = physical_conflicts(root, remap, created, records)?;
    let root = root.to_str().ok_or("Raiz não UTF-8.")?;
    let mut result = DownloadImpact::default();
    result.physical_conflicts = physical;
    // Scope to this library and unbound records; ignore saved history and progress counters.
    let mut relevant: Vec<_> = records
        .iter()
        .filter(|info| {
            info.import_intent
                .as_ref()
                .is_some_and(|intent| intent.root == root)
                || (info.status != "saved"
                    && info
                        .catalog_target
                        .as_ref()
                        .is_none_or(|target| target.root == root))
        })
        .collect();
    relevant.sort_by(|a, b| a.id.cmp(&b.id));
    let state: Vec<_> = relevant
        .iter()
        .map(|info| {
            (
                &info.id,
                &info.title,
                &info.status,
                &info.filename,
                &info.planned_destination,
                &info.catalog_target,
                info.auto_import,
                &info.import_intent,
                &info.edition,
            )
        })
        .collect();
    result.revision = crate::library_reference_impact::revision(&(1u8, state))?;
    result.destination_conflicts = destination_conflicts(root, remap, records)?;
    for info in records {
        let bound = info.catalog_target.as_ref().map(|t| t.root.as_str());
        // An approved import is immutable. Even if its destination is unrelated,
        // the future executor must wait for all imports in this library to settle.
        if let Some(intent) = &info.import_intent {
            if intent.root == root || bound == Some(root) {
                block(&mut result, info, "pendingImport");
            }
            continue;
        }
        if info.status == "saved" {
            continue;
        }
        if bound.is_some_and(|r| r != root) {
            continue;
        }
        if matches!(info.status.as_str(), "saving" | "recovery") {
            block(&mut result, info, "pendingImport");
            continue;
        }

        let planned = match remap.map(&info.planned_destination) {
            Ok(change) => change,
            Err(_) => {
                block(&mut result, info, "invalidDestination");
                continue;
            }
        };
        if bound.is_none() {
            if planned.is_some() {
                block(&mut result, info, "unknownLibrary");
            }
            continue;
        }
        let target = info.catalog_target.as_ref().expect("bound target");
        let catalog = match remap.map(&target.destination) {
            Ok(change) => change,
            Err(_) => {
                block(&mut result, info, "invalidDestination");
                continue;
            }
        };
        if planned.is_none() && catalog.is_none() {
            continue;
        }
        if planned
            .iter()
            .chain(catalog.iter())
            .any(|change| destination_parts(&change.after).is_err())
        {
            block(&mut result, info, "invalidDestination");
            continue;
        }
        if target.validate().is_err() {
            block(&mut result, info, "staleCatalogTarget");
            continue;
        }
        // Waiting and transferring jobs can start auto-import without another click.
        // Only quiescent, explicitly retryable states are candidates for future updates.
        if !matches!(
            info.status.as_str(),
            "paused" | "ready" | "failed" | "cancelled"
        ) {
            block(&mut result, info, "activeTransfer");
        }
        result.changes.push(DownloadChange {
            id: info.id.clone(),
            title: info.title.clone(),
            status: info.status.clone(),
            planned_destination: planned,
            catalog_destination: catalog,
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_lists::CatalogTarget;
    use std::fs;
    fn info(id: &str, status: &str, root: Option<&str>, destination: &str) -> DownloadInfo {
        serde_json::from_value(serde_json::json!({
            "id":id,"title":"Book","sourceName":"Fixture","format":"pdf","filename":"Book.pdf",
            "plannedDestination":destination,"status":status,"downloadedBytes":0,"totalBytes":null,
            "error":"","savedPath":"A/Book.pdf",
            "catalogTarget":root.map(|r| CatalogTarget{root:r.into(),title:"Book".into(),author:"Author".into(),destination:destination.into(),legacy_id:None})
        })).unwrap()
    }

    #[test]
    fn newly_converging_download_destinations_report_only_matching_filenames_and_root() {
        let map = PathRemap::new(vec![("A", "New")]);
        let mut records = vec![
            info("first", "ready", Some("/library"), "A/Future"),
            info("second", "paused", Some("/library"), "New/Future"),
            info("different", "ready", Some("/library"), "New/Future"),
            info("other", "ready", Some("/other"), "New/Future"),
            info("saved", "saved", Some("/library"), "New/Future"),
            info("unbound", "ready", None, "New/Future"),
        ];
        records[2].filename = "Other.pdf".into();
        let conflicts = destination_conflicts("/library", &map, &records).unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].target, "New/Future/Book.pdf");
        assert_eq!(conflicts[0].download_ids, vec!["first", "second"]);
        records[1].planned_destination = "A/Future".into();
        records[1].catalog_target.as_mut().unwrap().destination = "A/Future".into();
        assert!(
            destination_conflicts("/library", &map, &records)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn projected_physical_conflicts_cover_moved_files_created_folders_and_existing_ancestors() {
        let root = std::env::temp_dir().join(format!(
            "acervo-physical-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("A/Future")).unwrap();
        fs::create_dir_all(root.join("AB")).unwrap();
        fs::write(root.join("A/Future/Book.pdf"), b"existing").unwrap();
        fs::write(root.join("A/Blocked"), b"not a folder").unwrap();
        fs::write(root.join("AB/Book.pdf"), b"unrelated").unwrap();
        let root = fs::canonicalize(root).unwrap();
        let r = root.to_str().unwrap();
        let records = vec![
            info("moved", "ready", Some(r), "A/Future"),
            info("incoming", "ready", Some(r), "New/Future"),
            info("blocked", "ready", Some(r), "New/Blocked/Child"),
            info("created", "ready", Some(r), "Fresh"),
            info("unrelated", "ready", Some(r), "AB"),
            info("history", "saved", Some(r), "A/Future"),
            info("other", "ready", Some("/other"), "New/Future"),
            info("vacated", "ready", Some(r), "A/Future"),
        ];
        let mut records = records;
        records[7].filename = "Vacant.pdf".into();
        let map = PathRemap::new(vec![("A", "New")]);
        let created = vec!["Fresh".into(), "Fresh/Book.pdf".into()];
        let conflicts = physical_conflicts(&root, &map, &created, &records).unwrap();
        let observed = conflicts
            .iter()
            .map(|c| {
                (
                    c.download_id.as_str(),
                    c.target.as_str(),
                    c.occupied_path.as_str(),
                    c.reason,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            observed,
            vec![
                ("created", "Fresh/Book.pdf", "Fresh/Book.pdf", "directory"),
                (
                    "blocked",
                    "New/Blocked/Child/Book.pdf",
                    "New/Blocked",
                    "invalidAncestor"
                ),
                (
                    "incoming",
                    "New/Future/Book.pdf",
                    "New/Future/Book.pdf",
                    "file"
                ),
                (
                    "moved",
                    "New/Future/Book.pdf",
                    "New/Future/Book.pdf",
                    "file"
                ),
            ]
        );
        assert!(root.join("A/Future/Book.pdf").is_file());
        assert!(!root.join("New").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn projected_lookup_never_traverses_symbolic_source_ancestors() {
        let root = std::env::temp_dir().join(format!(
            "acervo-physical-link-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("Actual/Sub")).unwrap();
        std::os::unix::fs::symlink(root.join("Actual"), root.join("Alias")).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let map = PathRemap::new(vec![("Alias/Sub", "New")]);
        let result = occupied(&root, "New/Book.pdf", &map, &map.inverse(), &[]).unwrap();
        assert_eq!(result, Some(("New".into(), "symlink")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn download_revision_ignores_progress_and_history_but_tracks_pending_state() {
        let root = Path::new("/library");
        let map = PathRemap::new(vec![("A", "New")]);
        let mut records = vec![
            info("current", "ready", Some("/library"), "AB"),
            info("other", "ready", Some("/other"), "A"),
            info("saved", "saved", Some("/library"), "A"),
        ];
        let first = analyze(root, &map, &records).unwrap().revision;
        records[0].downloaded_bytes = 42;
        records[1].status = "paused".into();
        records[2].saved_path = "Changed.pdf".into();
        records.reverse();
        assert_eq!(first, analyze(root, &map, &records).unwrap().revision);
        records[2].status = "saving".into();
        assert_ne!(first, analyze(root, &map, &records).unwrap().revision);
    }

    #[test]
    fn maps_only_bound_current_destinations_and_preserves_history() {
        let root = std::env::temp_dir().join(format!(
            "acervo-download-impact-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let r = root.to_str().unwrap();
        crate::catalog_lists::import_catalog_json(
            r.into(),
            r#"[{"titulo":"Book","autor":"Author","local_indicado":"A/Future"}]"#.into(),
        )
        .unwrap();
        let mut records = vec![
            info("ready", "ready", Some(r), "A/Future"),
            info("active", "downloading", Some(r), "A/Future"),
            info("other", "ready", Some("/other"), "A/Future"),
            info("saved", "saved", Some(r), "A/Future"),
            info("unbound", "ready", None, "A/Future"),
            info("unrelated", "ready", None, "AB/Future"),
            info("saving", "saving", None, "AB"),
            info("recovery", "recovery", Some(r), "AB"),
            info("stale", "ready", Some(r), "A/Missing"),
        ];
        let path = root.join("fixture.pdf");
        fs::write(&path, b"fixture").unwrap();
        records[7].import_intent = Some(super::super::ImportIntent {
            root: r.into(),
            destination: "AB".into(),
            link_catalog: false,
            fingerprint: crate::import_fingerprint::fingerprint(&path).unwrap(),
        });
        let before = serde_json::to_vec(&records).unwrap();
        let impact = analyze(&root, &PathRemap::new(vec![("A", "New")]), &records).unwrap();
        assert_eq!(impact.changes.len(), 2);
        assert_eq!(
            impact.changes[0]
                .planned_destination
                .as_ref()
                .unwrap()
                .after,
            "New/Future"
        );
        assert_eq!(
            impact.changes[0]
                .catalog_destination
                .as_ref()
                .unwrap()
                .after,
            "New/Future"
        );
        let blockers: Vec<_> = impact
            .blockers
            .iter()
            .map(|b| (b.id.as_str(), b.reason))
            .collect();
        assert_eq!(
            blockers,
            vec![
                ("active", "activeTransfer"),
                ("unbound", "unknownLibrary"),
                ("saving", "pendingImport"),
                ("recovery", "pendingImport"),
                ("stale", "staleCatalogTarget")
            ]
        );
        assert_eq!(serde_json::to_vec(&records).unwrap(), before);
        fs::remove_dir_all(root).unwrap();
    }
}
