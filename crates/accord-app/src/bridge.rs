//! Running backend (tokio) work from GPUI.

use std::future::Future;

use tokio::runtime::Handle;

/// Run `fut` on the backend runtime; the returned future can be awaited on GPUI's executor.
pub fn on_backend<T: Send + 'static>(
    rt: &Handle,
    fut: impl Future<Output = T> + Send + 'static,
) -> impl Future<Output = Option<T>> {
    let handle = rt.spawn(fut);
    async move { handle.await.ok() }
}
