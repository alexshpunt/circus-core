use tokio::task;

/// Runs work that can wait for the disk, so that no thread of the runtime does.
pub async fn waiting<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    task::spawn_blocking(work).await.expect("the work does not panic")
}
