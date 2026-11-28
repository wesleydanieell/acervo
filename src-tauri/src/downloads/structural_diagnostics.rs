//! Read-only operational status. Never clears a fence or writes a checkpoint.
use super::{DownloadManager, coordination, fence};
use crate::library_journal::{self, State};
use serde::Serialize;
use std::fs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    Clear,
    Active,
    FenceInvalid,
    FenceMissing,
    RootUnavailable,
    RootIdentityMismatch,
    JournalMissing,
    JournalIncomplete,
    JournalInvalid,
    JournalMismatch,
    Prepared,
    Pending,
    Terminal,
    Unavailable,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Diagnostic {
    status: Status,
    root: Option<String>,
    queue_blocked: bool,
    journal_state: Option<State>,
}
fn diagnose(manager: &DownloadManager, selected: Option<&str>) -> Diagnostic {
    let mut result = Diagnostic {
        status: Status::Unavailable,
        root: None,
        queue_blocked: true,
        journal_state: None,
    };
    let Ok((exclusive, fenced)) = coordination::diagnostic_flags(manager) else {
        return result;
    };
    let Some(registry) = manager.1.as_deref() else {
        return result;
    };
    if exclusive {
        result.status = Status::Active;
        return result;
    }
    let marker = match fence::read(registry) {
        Ok(marker) => marker,
        Err(_) => {
            result.status = Status::FenceInvalid;
            return result;
        }
    };
    result.queue_blocked = fenced || marker.is_some() || manager.2.is_some();
    if marker.is_none() && fenced {
        result.status = Status::FenceMissing;
        return result;
    }
    let root = marker
        .as_ref()
        .map(|m| m.root.as_str())
        .or(selected.filter(|s| !s.is_empty()));
    let Some(root) = root else {
        result.status = if manager.2.is_some() {
            Status::Unavailable
        } else {
            Status::Clear
        };
        return result;
    };
    result.root = Some(root.into());
    let canonical = match fs::canonicalize(root) {
        Ok(path) if path.is_dir() => path,
        _ => {
            result.status = Status::RootUnavailable;
            return result;
        }
    };
    if let Some(marker) = &marker {
        if !marker.matches(&canonical, &marker.revision) {
            result.status = Status::RootIdentityMismatch;
            return result;
        }
    }
    match library_journal::diagnostic_status(&canonical) {
        Ok(Some((revision, state, untouched))) => {
            if marker.as_ref().is_some_and(|m| m.revision != revision) {
                result.status = Status::JournalMismatch;
                return result;
            }
            result.status = if !state.pending() {
                Status::Terminal
            } else if untouched {
                Status::Prepared
            } else {
                Status::Pending
            };
            result.journal_state = Some(state);
        }
        Ok(None) => {
            result.status = if marker.is_some() {
                Status::JournalMissing
            } else if manager.2.is_some() {
                Status::Unavailable
            } else {
                Status::Clear
            }
        }
        Err(_) => {
            result.status = if library_journal::preparation_incomplete(&canonical) == Ok(true) {
                Status::JournalIncomplete
            } else {
                Status::JournalInvalid
            }
        }
    }
    result
}

#[tauri::command]
pub async fn inspect_structural_status(
    root: Option<String>,
    manager: tauri::State<'_, DownloadManager>,
) -> Result<Diagnostic, String> {
    let manager = manager.inner().clone();
    tauri::async_runtime::spawn_blocking(move || Ok(diagnose(&manager, root.as_deref())))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::super::{coordination::QueueLease, write_download_registry};
    use super::*;
    use crate::library_journal::{Event, Images, Intent, Step, append};
    use crate::library_mutations::Reservation;
    struct Fixture {
        base: std::path::PathBuf,
        root: std::path::PathBuf,
        registry: std::path::PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let base = std::env::temp_dir().join(format!(
                "acervo-diagnostics-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(base.join("Library")).unwrap();
            let base = fs::canonicalize(base).unwrap();
            let root = base.join("Library");
            let registry = base.join("downloads.json");
            write_download_registry(&registry, &[]).unwrap();
            Self {
                base,
                root,
                registry,
            }
        }
        fn manager(&self) -> DownloadManager {
            DownloadManager::restore_registry(Some(self.registry.clone()), |_| None)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }
    #[cfg(unix)]
    #[test]
    fn diagnostics_track_fence_and_journal_without_mutation() {
        let f = Fixture::new();
        let manager = f.manager();
        let revision = "a".repeat(64);
        assert_eq!(diagnose(&manager, None).status, Status::Clear);
        let guard = Reservation::acquire(&f.root).unwrap();
        let mut lease = QueueLease::acquire(&manager).unwrap();
        assert_eq!(diagnose(&manager, None).status, Status::Active);
        lease.arm(&guard, &revision).unwrap();
        drop(lease);
        let initial = diagnose(&manager, None);
        assert_eq!(initial.status, Status::JournalMissing);
        assert!(initial.queue_blocked);
        assert_eq!(initial.root.as_deref(), f.root.to_str());
        let dir = f.root.join("99 - Catálogo/.acervo-structural-journal");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(diagnose(&manager, None).status, Status::JournalIncomplete);
        fs::write(dir.join("000001.json"), b"invalid").unwrap();
        assert_eq!(diagnose(&manager, None).status, Status::JournalInvalid);
        fs::remove_dir_all(&dir).unwrap();
        // Fixture installs a valid journal with the matching revision through
        // the same low-level preparation API used before a fence was introduced.
        let intent = Intent {
            root: f.root.to_str().unwrap().into(),
            plan_revision: revision,
            steps: vec![Step::CreateFolder { path: "New".into() }],
        };
        crate::library_journal::prepare(&guard, intent, &Images::default()).unwrap();
        let before = fs::read(&f.registry).unwrap();
        let prepared = diagnose(&manager, Some("/other"));
        assert_eq!(prepared.status, Status::Prepared);
        assert_eq!(prepared.root.as_deref(), f.root.to_str());
        append(&guard, Event::BeginStep { index: 0 }).unwrap();
        assert_eq!(diagnose(&manager, None).status, Status::Pending);
        append(&guard, Event::StepNotApplied { index: 0 }).unwrap();
        append(&guard, Event::BeginRollback).unwrap();
        append(&guard, Event::RolledBack).unwrap();
        assert_eq!(diagnose(&manager, None).status, Status::Terminal);
        assert!(diagnose(&manager, None).queue_blocked);
        assert_eq!(fs::read(&f.registry).unwrap(), before);
        assert!(!f.root.join("New").exists());
    }
    #[cfg(unix)]
    #[test]
    fn diagnostics_report_unavailable_replaced_and_invalid_markers() {
        let f = Fixture::new();
        let manager = f.manager();
        let guard = Reservation::acquire(&f.root).unwrap();
        let mut lease = QueueLease::acquire(&manager).unwrap();
        lease.arm(&guard, &"a".repeat(64)).unwrap();
        drop(lease);
        drop(guard);
        let old = f.base.join("Original");
        fs::rename(&f.root, &old).unwrap();
        assert_eq!(diagnose(&manager, None).status, Status::RootUnavailable);
        fs::create_dir(&f.root).unwrap();
        assert_eq!(
            diagnose(&manager, None).status,
            Status::RootIdentityMismatch
        );
        fs::write(f.base.join("downloads-structural-fence.json"), b"corrupt").unwrap();
        assert_eq!(diagnose(&manager, None).status, Status::FenceInvalid);
        fs::remove_file(f.base.join("downloads-structural-fence.json")).unwrap();
        assert_eq!(diagnose(&manager, None).status, Status::FenceMissing);
    }
    #[test]
    fn ipc_returns_camel_case_status_without_selected_library() {
        use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder, mock_context, noop_assets};
        let f = Fixture::new();
        let app = mock_builder()
            .manage(f.manager())
            .invoke_handler(tauri::generate_handler![inspect_structural_status])
            .build(mock_context(noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let result = get_ipc_response(
            &window,
            tauri::webview::InvokeRequest {
                cmd: "inspect_structural_status".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: if cfg!(windows) {
                    "http://tauri.localhost"
                } else {
                    "tauri://localhost"
                }
                .parse()
                .unwrap(),
                body: tauri::ipc::InvokeBody::Json(serde_json::json!({"root":null})),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.into(),
            },
        )
        .unwrap()
        .deserialize::<serde_json::Value>()
        .unwrap();
        assert_eq!(
            result,
            serde_json::json!({"status":"clear","root":null,"queueBlocked":false,"journalState":null})
        );
    }
}
