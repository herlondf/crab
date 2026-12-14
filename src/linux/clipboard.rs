//! Clipboard de texto pelo portal Clipboard, na mesma sessão do RemoteDesktop.
//!
//! Ler: `SelectionRead` devolve um fd de onde se lê o conteúdo até o fim.
//! Escrever: `SetSelection` anuncia os tipos; quando algum app cola, o portal manda o sinal
//! `SelectionTransfer` e o Crab escreve o texto no fd de `SelectionWrite`.

use std::{
    io::{Read, Write},
    os::fd::OwnedFd,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use ashpd::desktop::{
    Session,
    clipboard::{Clipboard, SetSelectionOptions},
    remote_desktop::RemoteDesktop,
};
use futures_util::StreamExt;
use tracing::{debug, warn};

const TEXT_MIMES: &[&str] = &["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];
/// Lista de arquivos copiados (Dolphin, Nautilus...).
const URI_LIST: &str = "text/uri-list";
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);

pub struct TextClipboard {
    clipboard: Arc<Clipboard>,
    session: Arc<Session<RemoteDesktop>>,
    /// O texto que o Crab anunciou por último e entrega quando alguém cola.
    offered: Arc<Mutex<Option<String>>>,
    /// Os tipos que o clipboard oferece agora, pelo último `SelectionOwnerChanged`.
    /// `None` enquanto nenhum sinal chegou.
    available: Arc<Mutex<Option<Vec<String>>>>,
    /// Avisa quando outro programa põe texto no clipboard.
    changes: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<()>>>,
}

impl TextClipboard {
    /// Começa a atender os pedidos de colar. Precisa de uma sessão com o clipboard ativo.
    pub async fn start(clipboard: Clipboard, session: Arc<Session<RemoteDesktop>>) -> Result<Self> {
        let clipboard = Arc::new(clipboard);
        let offered = Arc::new(Mutex::new(None::<String>));
        let available = Arc::new(Mutex::new(None::<Vec<String>>));

        // O KDE não responde a um SelectionRead de tipo que não está na oferta atual, então o
        // Crab acompanha a oferta e só pede o que existe.
        let (owner_tx, owner_ready) = tokio::sync::oneshot::channel();
        let (changes_tx, changes) = tokio::sync::mpsc::unbounded_channel();
        {
            let clipboard = clipboard.clone();
            let available = available.clone();
            tokio::spawn(async move {
                let owner_changes = match clipboard
                    .receive_selection_owner_changed::<RemoteDesktop>()
                    .await
                {
                    Ok(stream) => stream,
                    Err(err) => {
                        let _ = owner_tx.send(Err(err));
                        return;
                    }
                };
                let _ = owner_tx.send(Ok(()));
                let mut owner_changes = std::pin::pin!(owner_changes);
                while let Some((_, change)) = owner_changes.next().await {
                    debug!(
                        mimes = ?change.mime_types(),
                        ours = ?change.session_is_owner(),
                        "o dono do clipboard mudou"
                    );
                    let has_text = change
                        .mime_types()
                        .iter()
                        .any(|m| TEXT_MIMES.contains(&m.as_str()) || m == URI_LIST);
                    *available.lock().unwrap() = Some(change.mime_types().to_vec());
                    if has_text && change.session_is_owner() != Some(true) {
                        let _ = changes_tx.send(());
                    }
                }
            });
        }

        owner_ready
            .await
            .context("a task do clipboard morreu")?
            .context("não deu para ouvir o sinal SelectionOwnerChanged")?;

        let (subscribed_tx, subscribed) = tokio::sync::oneshot::channel();
        {
            let clipboard = clipboard.clone();
            let session = session.clone();
            let offered = offered.clone();
            tokio::spawn(async move {
                let transfers = match clipboard
                    .receive_selection_transfer::<RemoteDesktop>()
                    .await
                {
                    Ok(stream) => stream,
                    Err(err) => {
                        let _ = subscribed_tx.send(Err(err));
                        return;
                    }
                };
                let _ = subscribed_tx.send(Ok(()));
                let mut transfers = std::pin::pin!(transfers);
                while let Some((_, mime, serial)) = transfers.next().await {
                    debug!(%mime, serial, "pedido para colar");
                    let text = offered.lock().unwrap().clone();
                    let ok = match text {
                        Some(text) => serve(&clipboard, &session, serial, text).await,
                        None => false,
                    };
                    if let Err(err) = clipboard.selection_write_done(&session, serial, ok).await {
                        warn!(%err, "SelectionWriteDone falhou");
                    }
                }
            });
        }
        subscribed
            .await
            .context("a task do clipboard morreu")?
            .context("não deu para ouvir o sinal SelectionTransfer")?;

        Ok(Self {
            clipboard,
            session,
            offered,
            available,
            changes: Mutex::new(Some(changes)),
        })
    }

    /// O canal que avisa quando outro programa copia texto. Só pode ser pego uma vez.
    pub fn take_changes(&self) -> Option<tokio::sync::mpsc::UnboundedReceiver<()>> {
        self.changes.lock().unwrap().take()
    }

    /// Arquivos copiados (`text/uri-list` com `file://`). Vazio se o clipboard não tiver.
    pub async fn read_files(&self) -> Result<Vec<std::path::PathBuf>> {
        let offered = self
            .available
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|m| m.iter().any(|m| m == URI_LIST));
        if !offered {
            return Ok(Vec::new());
        }
        let call = self.clipboard.selection_read(&self.session, URI_LIST);
        let fd: OwnedFd = match tokio::time::timeout(IO_TIMEOUT, call).await {
            Ok(Ok(fd)) => fd.into(),
            Ok(Err(err)) => {
                debug!(%err, "SelectionRead de text/uri-list recusado");
                return Ok(Vec::new());
            }
            Err(_) => return Ok(Vec::new()),
        };
        let bytes = blocking_io(move || {
            let mut buf = Vec::new();
            std::fs::File::from(fd).read_to_end(&mut buf)?;
            Ok(buf)
        })
        .await?;
        Ok(crate::files::parse_uri_list(&String::from_utf8_lossy(
            &bytes,
        )))
    }

    /// Lê o texto do clipboard do sistema. `None` se não houver texto.
    pub async fn read(&self) -> Result<Option<String>> {
        let available = self.available.lock().unwrap().clone();
        let (candidates, timeout): (Vec<&str>, _) = match &available {
            // Oferta conhecida: só o primeiro tipo de texto que ela tem.
            Some(mimes) => (
                TEXT_MIMES
                    .iter()
                    .copied()
                    .filter(|m| mimes.iter().any(|o| o == m))
                    .take(1)
                    .collect(),
                IO_TIMEOUT,
            ),
            // Ainda sem sinal: tenta cada tipo, com espera curta, porque um tipo ausente fica
            // sem resposta em vez de dar erro.
            None => (TEXT_MIMES.to_vec(), PROBE_TIMEOUT),
        };

        for mime in candidates {
            debug!(%mime, "SelectionRead");
            let call = self.clipboard.selection_read(&self.session, mime);
            let fd = match tokio::time::timeout(timeout, call).await {
                Ok(Ok(fd)) => fd,
                Ok(Err(err)) => {
                    debug!(%mime, %err, "SelectionRead recusado");
                    continue;
                }
                Err(_) => {
                    debug!(%mime, "SelectionRead sem resposta; o tipo não está na oferta");
                    continue;
                }
            };
            let fd: OwnedFd = fd.into();
            let bytes = blocking_io(move || {
                let mut buf = Vec::new();
                std::fs::File::from(fd).read_to_end(&mut buf)?;
                Ok(buf)
            })
            .await?;
            return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
        }
        Ok(None)
    }

    /// Põe um texto no clipboard do sistema.
    pub async fn write(&self, text: String) -> Result<()> {
        *self.offered.lock().unwrap() = Some(text);
        self.clipboard
            .set_selection(
                &self.session,
                SetSelectionOptions::default().set_mime_types(TEXT_MIMES),
            )
            .await
            .context("SetSelection falhou")
    }
}

async fn serve(
    clipboard: &Clipboard,
    session: &Session<RemoteDesktop>,
    serial: u32,
    text: String,
) -> bool {
    let fd: OwnedFd = match clipboard.selection_write(session, serial).await {
        Ok(fd) => fd.into(),
        Err(err) => {
            warn!(%err, "SelectionWrite falhou");
            return false;
        }
    };
    let result = blocking_io(move || {
        std::fs::File::from(fd).write_all(text.as_bytes())?;
        Ok(())
    })
    .await;
    if let Err(err) = &result {
        warn!(%err, "falha ao escrever o texto no clipboard");
    }
    result.is_ok()
}

async fn blocking_io<T: Send + 'static>(
    f: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::time::timeout(IO_TIMEOUT, tokio::task::spawn_blocking(f)).await {
        Ok(joined) => Ok(joined??),
        Err(_) => bail!("o clipboard não respondeu em {IO_TIMEOUT:?}"),
    }
}
