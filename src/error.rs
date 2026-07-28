use thiserror::Error;

#[derive(Error, Debug)]
pub enum CadaError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[cfg(target_os = "windows")]
    #[error("WinFSP error: {0}")]
    WinFsp(#[from] winfsp::FspError),
}

pub type Result<T> = std::result::Result<T, CadaError>;
