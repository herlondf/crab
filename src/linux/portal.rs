//! Sessão do portal RemoteDesktop, com o clipboard pedido na mesma sessão.
//!
//! Na primeira vez o sistema mostra o diálogo de permissão. O portal devolve um token de
//! restauração, que fica salvo em `$XDG_STATE_HOME/crab/portal-token`; nas próximas vezes a
//! sessão abre sem diálogo (`PersistMode::ExplicitlyRevoked`).

use std::{os::unix::net::UnixStream, path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use ashpd::desktop::{
    PersistMode, Session,
    clipboard::Clipboard,
    remote_desktop::{ConnectToEISOptions, DeviceType, RemoteDesktop, SelectDevicesOptions},
};
use tracing::{info, warn};

pub struct PortalSession {
    pub remote: RemoteDesktop,
    pub clipboard: Clipboard,
    pub session: Arc<Session<RemoteDesktop>>,
    pub devices: DeviceType,
    pub clipboard_enabled: bool,
}

impl PortalSession {
    pub async fn open() -> Result<Self> {
        let remote = RemoteDesktop::new()
            .await
            .context("portal RemoteDesktop indisponível")?;
        let clipboard = Clipboard::new()
            .await
            .context("portal Clipboard indisponível")?;
        info!(
            remote_desktop = remote.version(),
            clipboard = clipboard.version(),
            "versões do portal"
        );

        let session = remote.create_session(Default::default()).await?;

        let token = read_token();
        if token.is_some() {
            info!("usando token salvo; o diálogo não deve aparecer");
        } else {
            info!("primeira sessão: aceite o pedido de controle remoto na tela");
        }
        remote
            .select_devices(
                &session,
                SelectDevicesOptions::default()
                    .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
                    .set_persist_mode(PersistMode::ExplicitlyRevoked)
                    .set_restore_token(token.as_deref()),
            )
            .await?
            .response()
            .context("SelectDevices recusado")?;

        // O clipboard precisa ser pedido antes do Start.
        if let Err(err) = clipboard.request(&session, Default::default()).await {
            warn!(%err, "RequestClipboard falhou; o clipboard não vai funcionar nesta sessão");
        }

        let started = remote
            .start(&session, None, Default::default())
            .await?
            .response()
            .context("o pedido de controle remoto foi recusado ou cancelado")?;

        match started.restore_token() {
            Some(new) => save_token(new)?,
            None => warn!("o portal não devolveu token; o diálogo vai aparecer de novo"),
        }

        Ok(Self {
            devices: started.devices(),
            clipboard_enabled: started.is_clipboard_enabled(),
            remote,
            clipboard,
            session: Arc::new(session),
        })
    }

    /// Abre o socket do EIS (libei) desta sessão.
    pub async fn connect_eis(&self) -> Result<reis::ei::Context> {
        let fd = self
            .remote
            .connect_to_eis(&self.session, ConnectToEISOptions::default())
            .await
            .context("ConnectToEIS falhou")?;
        Ok(reis::ei::Context::new(UnixStream::from(fd))?)
    }
}

fn token_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("crab/portal-token"))
}

fn read_token() -> Option<String> {
    let text = std::fs::read_to_string(token_path()?).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn save_token(token: &str) -> Result<()> {
    let path = token_path().context("sem HOME para salvar o token")?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, token)?;
    Ok(())
}

/// Apaga o token salvo, para forçar o diálogo de novo.
pub fn forget_token() -> Result<()> {
    if let Some(path) = token_path() {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}
