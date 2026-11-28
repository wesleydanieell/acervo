//! Library-owned rules, optimistic revision checks, and explicit legacy migration.
use crate::{
    library_mutations::Reservation,
    smart_organization::{Rules, validate_rules},
};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(crate) const FILE: &str = "Acervo_Regras_Organizacao.json";
const MAX_BYTES: usize = 65_536;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Envelope {
    version: u8,
    pub(crate) rules: Rules,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredRules {
    rules: Rules,
    revision: String,
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Envelope, String> {
    if bytes.len() > MAX_BYTES {
        return Err("Configurações de organização excedem 64 KiB.".into());
    }
    let envelope: Envelope =
        serde_json::from_slice(bytes).map_err(|e| format!("Regras inválidas: {e}"))?;
    if envelope.version != 1 {
        return Err("Versão de regras não suportada.".into());
    }
    validate_rules(&envelope.rules)?;
    Ok(envelope)
}

pub(crate) fn encode(rules: Rules) -> Result<Vec<u8>, String> {
    validate_rules(&rules)?;
    let bytes = serde_json::to_vec(&Envelope { version: 1, rules }).map_err(|e| e.to_string())?;
    decode(&bytes)?;
    Ok(bytes)
}

pub(crate) fn read_bytes(root: &Path) -> Result<Option<Vec<u8>>, String> {
    crate::library_editions::canonical_root(root)?;
    let Some(service) = crate::library_editions::service(root)? else {
        return Ok(None);
    };
    let path = service.join(FILE);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.file_type().is_file() && m.len() <= MAX_BYTES as u64 => {}
        _ => return Err("Arquivo de regras inválido ou excede limite.".into()),
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    crate::library_editions::open_regular(&path)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    decode(&bytes)?;
    Ok(Some(bytes))
}
fn revision(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}
pub(crate) fn load(root: &Path) -> Result<Option<StoredRules>, String> {
    read_bytes(root)?
        .map(|bytes| {
            Ok(StoredRules {
                rules: decode(&bytes)?.rules,
                revision: revision(&bytes),
            })
        })
        .transpose()
}
pub(crate) fn effective(root: &Path, legacy: Option<Rules>) -> Result<Option<Rules>, String> {
    Ok(match load(root)? {
        Some(native) => Some(native.rules),
        None => legacy,
    })
}
fn save(
    reservation: &Reservation,
    rules: Rules,
    expected: Option<&str>,
) -> Result<StoredRules, String> {
    let root = reservation.root();
    let bytes = encode(rules)?;
    let current = read_bytes(root)?;
    if current.as_deref().map(revision).as_deref() != expected {
        return Err("As regras salvas mudaram. Reabra o organizador antes de salvar.".into());
    }
    if current.as_deref() != Some(bytes.as_slice()) {
        let envelope = decode(&bytes)?;
        crate::library_editions::persist_json(root, FILE, &envelope)?;
    }
    load(root)?.ok_or("Regras não encontradas após gravação.".into())
}
#[tauri::command]
pub async fn load_organization_rules(root: String) -> Result<Option<StoredRules>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
        load(&root)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
pub async fn save_organization_rules(
    root: String,
    rules: Rules,
    expected_revision: Option<String>,
) -> Result<StoredRules, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let guard = Reservation::acquire(Path::new(&root))?;
        save(&guard, rules, expected_revision.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "acervo-rules-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(std::fs::canonicalize(path).unwrap())
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn rules(destination: &str) -> Rules {
        serde_json::from_value(serde_json::json!({"catalog":true,"format":"PDF","destination":destination,"custom":[]})).unwrap()
    }
    #[test]
    fn migration_is_explicit_native_wins_and_stale_saves_fail() {
        let f = Fixture::new();
        assert!(load(&f.0).unwrap().is_none());
        assert!(effective(&f.0, Some(rules("Legacy"))).unwrap().is_some());
        assert!(!f.0.join("99 - Catálogo").exists());
        let guard = Reservation::acquire(&f.0).unwrap();
        let first = save(&guard, rules("Legacy"), None).unwrap();
        assert_eq!(
            encode(effective(&f.0, Some(rules("Other"))).unwrap().unwrap()).unwrap(),
            encode(rules("Legacy")).unwrap()
        );
        assert!(save(&guard, rules("Other"), None).is_err());
        let next = save(&guard, rules("New"), Some(&first.revision)).unwrap();
        assert_ne!(first.revision, next.revision);
        assert!(save(&guard, rules("Old"), Some(&first.revision)).is_err());
        assert_eq!(
            save(&guard, rules("New"), Some(&next.revision))
                .unwrap()
                .revision,
            next.revision
        );
    }
    #[test]
    fn ipc_load_and_save_use_the_same_revision_contract() {
        use serde_json::{Value, json};
        use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder, mock_context, noop_assets};
        let f = Fixture::new();
        let app = mock_builder()
            .invoke_handler(tauri::generate_handler![
                load_organization_rules,
                save_organization_rules
            ])
            .build(mock_context(noop_assets()))
            .unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let invoke = |command: &str, body: Value| {
            get_ipc_response(
                &window,
                tauri::webview::InvokeRequest {
                    cmd: command.into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: if cfg!(windows) {
                        "http://tauri.localhost"
                    } else {
                        "tauri://localhost"
                    }
                    .parse()
                    .unwrap(),
                    body: tauri::ipc::InvokeBody::Json(body),
                    headers: Default::default(),
                    invoke_key: INVOKE_KEY.into(),
                },
            )
            .map(|r| r.deserialize::<Value>().unwrap())
        };
        assert_eq!(
            invoke("load_organization_rules", json!({"root":f.0})).unwrap(),
            Value::Null
        );
        let body = json!({"root":f.0,"rules":rules("Legacy"),"expectedRevision":null});
        let result = invoke("save_organization_rules", body.clone()).unwrap();
        assert_eq!(result["rules"]["destination"], "Legacy");
        assert_eq!(
            invoke("load_organization_rules", json!({"root":f.0})).unwrap(),
            result
        );
        assert!(invoke("save_organization_rules", body).is_err());
    }

    #[test]
    fn invalid_native_does_not_fall_back_or_allow_overwrite() {
        let f = Fixture::new();
        let guard = Reservation::acquire(&f.0).unwrap();
        assert!(save(&guard, rules("../bad"), None).is_err());
        let service = f.0.join("99 - Catálogo");
        std::fs::create_dir(&service).unwrap();
        let path = service.join(FILE);
        std::fs::write(&path, b"corrupt").unwrap();
        assert!(effective(&f.0, Some(rules("Legacy"))).is_err());
        assert!(save(&guard, rules("Legacy"), None).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"corrupt");
    }
    #[cfg(unix)]
    #[test]
    fn symlink_and_reservation_conflicts_are_rejected() {
        let f = Fixture::new();
        let guard = Reservation::acquire(&f.0).unwrap();
        assert!(Reservation::acquire(&f.0).is_err());
        let service = f.0.join("99 - Catálogo");
        std::fs::create_dir(&service).unwrap();
        let outside = f.0.join("other.json");
        std::fs::write(&outside, encode(rules("Other")).unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside, service.join(FILE)).unwrap();
        assert!(load(&f.0).is_err());
        assert!(save(&guard, rules("New"), None).is_err());
        assert_eq!(
            std::fs::read(&outside).unwrap(),
            encode(rules("Other")).unwrap()
        );
    }
}
