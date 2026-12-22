//! Mostrar a tela deste computador (cliente Windows) no servidor: ainda não existe. Esta é a
//! mesma interface do cliente Linux, sem captura, para o cliente comum compilar nos dois.

use std::sync::Arc;

use anyhow::{Result, bail};
use tokio::sync::watch;

pub struct Capture {
    pub size: (u32, u32),
}

pub struct Running {
    pub frames: watch::Receiver<Option<Arc<Vec<u8>>>>,
}

impl Capture {
    pub fn test() -> Self {
        Self { size: (1920, 1080) }
    }

    pub async fn start(&self, _quality: u8) -> Result<Running> {
        bail!("mostrar a tela de um cliente Windows ainda não existe")
    }
}

pub fn test_requested() -> bool {
    false
}

pub fn gstreamer_ok() -> bool {
    false
}
