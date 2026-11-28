//! Fail-fast in-process queue lease. No mutex guard is held across I/O or await.
use super::{DownloadManager, recovery_adapter};
use crate::library_reference_impact::PathRemap;
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(super) struct Gate {
    ordinary: usize,
    exclusive: bool,
}
pub(super) type SharedGate = Arc<Mutex<Gate>>;

#[must_use]
pub(super) struct Activity(SharedGate);
impl Activity {
    pub(super) fn acquire(gate: &SharedGate) -> Result<Self, String> {
        let mut state = gate
            .lock()
            .map_err(|_| "Coordenador da fila indisponível.")?;
        if state.exclusive {
            return Err("Fila reservada para reorganização da biblioteca. Tente novamente.".into());
        }
        state.ordinary = state
            .ordinary
            .checked_add(1)
            .ok_or("Limite de atividades da fila.")?;
        Ok(Self(gate.clone()))
    }
}
impl Drop for Activity {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.lock() {
            state.ordinary -= 1;
        }
    }
}

#[must_use]
pub(crate) struct QueueLease {
    manager: DownloadManager,
}
impl QueueLease {
    /// The caller must hold the library reservation. The global queue is
    /// conservatively quiesced because its persisted registry is shared.
    #[allow(dead_code)]
    pub(crate) fn acquire(manager: &DownloadManager) -> Result<Self, String> {
        if let Some(error) = &manager.2 {
            return Err(error.clone());
        }
        {
            let mut state = manager
                .3
                .lock()
                .map_err(|_| "Coordenador da fila indisponível.")?;
            if state.exclusive || state.ordinary != 0 {
                return Err("A fila ainda possui atividades em andamento.".into());
            }
            state.exclusive = true;
        }
        let lease = Self {
            manager: manager.clone(),
        };
        // The gate is already closed, so no ordinary worker can change status.
        let items = manager.0.lock().map_err(|_| "Fila indisponível.")?;
        if items.iter().any(|item| {
            item.info.import_intent.is_some()
                || !matches!(
                    item.info.status.as_str(),
                    "ready" | "paused" | "failed" | "cancelled" | "saved"
                )
        }) {
            return Err("Conclua ou pause os downloads e resolva importações pendentes antes de reorganizar.".into());
        }
        drop(items);
        Ok(lease)
    }
    pub(crate) fn manager(&self) -> &DownloadManager {
        &self.manager
    }
    #[allow(dead_code)]
    pub(crate) fn plan(
        &self,
        root: &Path,
        remap: &PathRemap<'_>,
        created: &[String],
    ) -> Result<Option<(Vec<u8>, Vec<u8>)>, String> {
        recovery_adapter::plan(root, remap, &self.manager, created)
    }
    #[allow(dead_code)]
    pub(crate) fn replace(
        &self,
        root: &Path,
        expected: &[u8],
        desired: &[u8],
    ) -> Result<(), String> {
        recovery_adapter::replace(root, &self.manager, expected, desired)
    }
}
impl Drop for QueueLease {
    fn drop(&mut self) {
        if let Ok(mut state) = self.manager.3.lock() {
            state.exclusive = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn activity_and_exclusive_lease_are_mutually_exclusive_across_clones() {
        let manager = DownloadManager::default();
        let activity = Activity::acquire(&manager.3).unwrap();
        let clone = manager.clone();
        assert!(
            std::thread::spawn(move || QueueLease::acquire(&clone).is_err())
                .join()
                .unwrap()
        );
        let second = Activity::acquire(&manager.3).unwrap();
        drop(activity);
        assert!(QueueLease::acquire(&manager).is_err());
        drop(second);
        let lease = QueueLease::acquire(&manager).unwrap();
        let clone = manager.clone();
        assert!(
            std::thread::spawn(move || Activity::acquire(&clone.3).is_err())
                .join()
                .unwrap()
        );
        assert!(QueueLease::acquire(&manager).is_err());
        drop(lease);
        assert!(Activity::acquire(&manager.3).is_ok());
    }
}
