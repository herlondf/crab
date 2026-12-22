//! Clipboard do cliente no Windows: texto e arquivos copiados (pelo número de sequência do
//! clipboard, como no servidor do Windows), com a mesma interface do cliente Linux.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;

pub struct TextClipboard {
    /// Número de sequência depois da última escrita do Crab (essa mudança não volta).
    own_seq: Arc<Mutex<u32>>,
    changes: Mutex<Option<mpsc::UnboundedReceiver<()>>>,
}

fn seq() -> u32 {
    // SAFETY: GetClipboardSequenceNumber não tem pré-condições.
    unsafe { GetClipboardSequenceNumber() }
}

impl TextClipboard {
    pub fn start_windows() -> Result<Self> {
        let own_seq = Arc::new(Mutex::new(seq()));
        let (tx, rx) = mpsc::unbounded_channel();
        {
            let own_seq = own_seq.clone();
            std::thread::Builder::new()
                .name("crab-clipboard".into())
                .spawn(move || {
                    let mut last = seq();
                    loop {
                        std::thread::sleep(Duration::from_millis(250));
                        let now = seq();
                        if now == last {
                            continue;
                        }
                        last = now;
                        if now == *own_seq.lock().unwrap() {
                            continue; // foi o próprio Crab
                        }
                        if tx.send(()).is_err() {
                            return;
                        }
                    }
                })?;
        }
        Ok(Self {
            own_seq,
            changes: Mutex::new(Some(rx)),
        })
    }

    /// O canal que avisa quando outro programa copia algo. Só pode ser pego uma vez.
    pub fn take_changes(&self) -> Option<mpsc::UnboundedReceiver<()>> {
        self.changes.lock().unwrap().take()
    }

    /// Arquivos copiados no Explorer (vazio se o clipboard não tiver).
    pub async fn read_files(&self) -> Result<Vec<PathBuf>> {
        tokio::task::spawn_blocking(|| {
            Ok(arboard::Clipboard::new()
                .and_then(|mut c| c.get().file_list())
                .unwrap_or_default())
        })
        .await?
    }

    /// Texto do clipboard (`None` se não houver).
    pub async fn read(&self) -> Result<Option<String>> {
        tokio::task::spawn_blocking(|| match arboard::Clipboard::new()?.get_text() {
            Ok(t) => Ok(Some(t)),
            Err(arboard::Error::ContentNotAvailable) => Ok(None),
            Err(e) => Err(e.into()),
        })
        .await?
    }

    /// Põe um texto no clipboard (vindo do servidor).
    pub async fn write(&self, text: String) -> Result<()> {
        let own_seq = self.own_seq.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            arboard::Clipboard::new()
                .and_then(|mut c| c.set_text(text))
                .context("não deu para escrever no clipboard")?;
            *own_seq.lock().unwrap() = seq();
            Ok(())
        })
        .await?
    }
}
