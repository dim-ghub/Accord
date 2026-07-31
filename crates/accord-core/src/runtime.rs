//! A tokio runtime owned by the backend, so the UI (GPUI's own executor, or Android's main
//! thread) never has to run tokio itself.

use std::{future::Future, sync::Arc};

use tokio::{runtime::Runtime, task::JoinHandle};

use crate::{manager::AccountManager, BackendConfig, Result};

pub struct Backend {
    rt: Runtime,
    manager: Arc<AccountManager>,
}

impl Backend {
    /// Build the runtime, load the registry and start restoring accounts in the background.
    pub fn start(config: BackendConfig) -> Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .thread_name("accord-backend")
            .worker_threads(std::thread::available_parallelism().map(|n| n.get().clamp(2, 4)).unwrap_or(2))
            .enable_all()
            .build()
            .map_err(crate::Error::other)?;
        let manager = rt.block_on(async { AccountManager::new(config) })?;
        let m = manager.clone();
        rt.spawn(async move {
            if let Err(e) = m.restore_all().await {
                tracing::error!("restore failed: {e}");
            }
        });
        Ok(Self { rt, manager })
    }

    pub fn manager(&self) -> &Arc<AccountManager> {
        &self.manager
    }

    pub fn handle(&self) -> tokio::runtime::Handle {
        self.rt.handle().clone()
    }

    /// Run a future on the backend runtime. The returned handle can be awaited from any
    /// executor.
    pub fn spawn<F>(&self, fut: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.rt.spawn(fut)
    }

    pub fn block_on<F: Future>(&self, fut: F) -> F::Output {
        self.rt.block_on(fut)
    }

    /// Stop all accounts and the runtime.
    pub fn shutdown(self) {
        let m = self.manager.clone();
        self.rt.block_on(async move { m.shutdown().await });
        self.rt.shutdown_timeout(std::time::Duration::from_secs(2));
    }
}
