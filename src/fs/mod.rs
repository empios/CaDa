#[cfg(not(target_os = "windows"))]
use std::sync::Arc;

#[cfg(target_os = "windows")]
pub mod winfsp;

#[cfg(target_os = "windows")]
pub use winfsp::mount_vfs;

#[cfg(not(target_os = "windows"))]
pub fn mount_vfs(
    _mount_point: &str,
    _db: Arc<crate::db::Database>,
    _storage_dir: std::path::PathBuf,
    _tx: tokio::sync::mpsc::Sender<String>,
) -> crate::error::Result<()> {
    tracing::warn!("Virtual file system is only supported on Windows.");
    Ok(())
}
