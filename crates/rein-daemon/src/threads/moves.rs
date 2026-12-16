//! Move a thread to a registered project on another account computer (ADR-176).
use super::*;

impl ThreadManager {
    pub(crate) async fn thread_moves_enabled(&self) -> bool {
        self.thread_lifecycle_settings().await.thread_moves == Some(true)
    }

    pub(crate) fn subscribe_thread_moves(&self) -> tokio::sync::broadcast::Receiver<bool> {
        self.inner
            .lifecycle_settings_store()
            .subscribe_thread_moves()
    }

    pub(crate) async fn set_thread_moves_enabled(
        &self,
        enabled: bool,
    ) -> Result<rein_protocol::ThreadLifecycleSettings, ManagerError> {
        self.inner
            .lifecycle_settings_store()
            .set_thread_moves(enabled)
            .await
            .map_err(ManagerError::InvalidRequest)
    }
}
