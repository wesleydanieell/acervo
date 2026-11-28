//! Fail-fast in-process queue lease. No mutex guard is held across I/O or await.
use super::{DownloadManager, fence, recovery_adapter};
use crate::library_reference_impact::PathRemap;
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(super) struct Gate {
    ordinary: usize,
    exclusive: bool,
    fenced: bool,
}
pub(super) type SharedGate = Arc<Mutex<Gate>>;
pub(super) fn diagnostic_flags(manager: &DownloadManager) -> Result<(bool, bool), String> {
    let gate = manager
        .3
        .lock()
        .map_err(|_| "Coordenador da fila indisponível.")?;
    Ok((gate.exclusive, gate.fenced))
}

pub(super) fn gate(fenced: bool) -> SharedGate {
    Arc::new(Mutex::new(Gate {
        fenced,
        ..Gate::default()
    }))
}

#[must_use]
pub(super) struct Activity(SharedGate);
impl Activity {
    pub(super) fn acquire(gate: &SharedGate) -> Result<Self, String> {
        let mut state = gate
            .lock()
            .map_err(|_| "Coordenador da fila indisponível.")?;
        if state.exclusive || state.fenced {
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
    fence: Option<fence::Fence>,
}
impl QueueLease {
    /// The caller must hold the library reservation. The global queue is
    /// conservatively quiesced because its persisted registry is shared.
    #[allow(dead_code)]
    pub(crate) fn acquire(manager: &DownloadManager) -> Result<Self, String> {
        Self::acquire_mode(manager, None)
    }
    fn acquire_mode(
        manager: &DownloadManager,
        fence: Option<fence::Fence>,
    ) -> Result<Self, String> {
        if let Some(error) = &manager.2 {
            return Err(error.clone());
        }
        {
            let mut state = manager
                .3
                .lock()
                .map_err(|_| "Coordenador da fila indisponível.")?;
            if state.exclusive || state.ordinary != 0 || state.fenced != fence.is_some() {
                return Err("A fila ainda possui atividades em andamento.".into());
            }
            state.exclusive = true;
        }
        let lease = Self {
            manager: manager.clone(),
            fence,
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
    fn registry(&self) -> Result<&Path, String> {
        self.manager
            .1
            .as_deref()
            .ok_or("Registro indisponível.".into())
    }
    /// Arm before creating the journal. Absence of a journal after a crash is
    /// ambiguous; do not clear automatically in that case.
    #[allow(dead_code)]
    pub(crate) fn arm(
        &mut self,
        reservation: &crate::library_mutations::Reservation,
        revision: &str,
    ) -> Result<(), String> {
        let root = reservation.root();
        if self.fence.is_some() || crate::library_journal::operation_status(root)?.is_some() {
            return Err("Journal ou cerca anterior deve ser resolvido.".into());
        }
        let marker = fence::Fence::new(root, revision)?;
        let registry = self.registry()?.to_path_buf();
        if fence::read(&registry)?.is_some() {
            return Err("Cerca anterior existente.".into());
        }
        // Check that the current registry exists and matches the memory model.
        if !std::fs::symlink_metadata(&registry)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_file()
        {
            return Err("Registro persistido inválido.".into());
        }
        recovery_adapter::capture(root, &self.manager)?;
        self.manager
            .3
            .lock()
            .map_err(|_| "Coordenador indisponível.")?
            .fenced = true;
        fence::publish(&registry, &marker)?;
        self.fence = Some(marker);
        Ok(())
    }
    pub(crate) fn require_unfenced(&self) -> Result<(), String> {
        if self.fence.is_some() || fence::read(self.registry()?)?.is_some() {
            return Err("Resolva o marcador de recuperação antes de arquivar.".into());
        }
        let (_, fenced) = diagnostic_flags(&self.manager)?;
        if fenced {
            return Err("Fila ainda bloqueada.".into());
        }
        Ok(())
    }
    pub(crate) fn require_fence(&self, root: &Path, revision: &str) -> Result<(), String> {
        let marker = self.fence.as_ref().ok_or("Cerca durável não publicada.")?;
        if !marker.matches(root, revision)
            || fence::read(self.registry()?)?.as_ref() != Some(marker)
        {
            return Err("Cerca de recuperação não corresponde à operação.".into());
        }
        Ok(())
    }
    #[allow(dead_code)]
    pub(crate) fn resume(
        manager: &DownloadManager,
        reservation: &crate::library_mutations::RecoveryReservation,
    ) -> Result<Self, String> {
        Self::resume_mode(manager, reservation.root(), true)
    }
    #[allow(dead_code)]
    pub(crate) fn resume_terminal(
        manager: &DownloadManager,
        reservation: &crate::library_mutations::Reservation,
    ) -> Result<Self, String> {
        Self::resume_mode(manager, reservation.root(), false)
    }
    fn resume_mode(manager: &DownloadManager, root: &Path, pending: bool) -> Result<Self, String> {
        let registry = manager.1.as_deref().ok_or("Registro indisponível.")?;
        let marker = fence::read(registry)?.ok_or("Cerca de recuperação ausente.")?;
        let (revision, state) = crate::library_journal::operation_status(root)?
            .ok_or("Journal ausente; recuperação manual necessária.")?;
        if !marker.matches(root, &revision) || state.pending() != pending {
            return Err("Journal incompatível com a cerca.".into());
        }
        Self::acquire_mode(manager, Some(marker))
    }
    /// Terminal checkpoint is necessary, never infer completion from an absent journal.
    #[allow(dead_code)]
    pub(crate) fn finish(&mut self, root: &Path) -> Result<(), String> {
        let (revision, state) =
            crate::library_journal::operation_status(root)?.ok_or("Journal ausente.")?;
        self.require_fence(root, &revision)?;
        if state.pending() {
            return Err("Journal ainda pendente.".into());
        }
        let actual = recovery_adapter::capture(root, &self.manager)?;
        crate::library_journal::confirm_terminal_queue(root, &revision, &actual)?;
        fence::clear(
            self.registry()?,
            self.fence.as_ref().ok_or("Cerca ausente.")?,
        )?;
        self.manager
            .3
            .lock()
            .map_err(|_| "Coordenador indisponível.")?
            .fenced = false;
        self.fence = None;
        Ok(())
    }

    /// Ensure the observed queue state is persisted before checkpointing it.
    pub(crate) fn durable_capture(&self, root: &Path, revision: &str) -> Result<Vec<u8>, String> {
        self.require_fence(root, revision)?;
        let registry = self.registry()?;
        crate::library_editions::open_regular(registry)?
            .sync_all()
            .map_err(|e| e.to_string())?;
        crate::library_journal::sync_directory(
            registry.parent().ok_or("Pasta de registro inválida.")?,
        )?;
        recovery_adapter::capture(root, &self.manager)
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
        let (revision, state) =
            crate::library_journal::operation_status(root)?.ok_or("Journal ausente.")?;
        self.require_fence(root, &revision)?;
        if !state.pending() {
            return Err("Journal não está pendente.".into());
        }
        crate::library_journal::authorize_download_rewrite(root, expected, desired)?;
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
