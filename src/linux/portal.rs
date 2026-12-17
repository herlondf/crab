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
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use tracing::{info, warn};

pub struct PortalSession {
    pub remote: RemoteDesktop,
    pub clipboard: Clipboard,
    pub session: Arc<Session<RemoteDesktop>>,
    pub devices: DeviceType,
    pub clipboard_enabled: bool,
    /// A tela, quando pedida (`share_screen`) e liberada.
    pub capture: Option<super::screen::Capture>,
}

impl PortalSession {
    /// `share_screen`: pede também a tela (o diálogo de permissão inclui a tela).
    pub async fn open(share_screen: bool) -> Result<Self> {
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

        let token = read_token(share_screen);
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

        // A tela também: mesma sessão, mesmo diálogo.
        let screencast = if share_screen {
            match Screencast::new().await {
                Ok(sc) => {
                    let selected = sc
                        .select_sources(
                            &session,
                            SelectSourcesOptions::default()
                                .set_sources(SourceType::MONITOR)
                                .set_cursor_mode(CursorMode::EMBEDDED)
                                .set_multiple(false),
                        )
                        .await
                        .and_then(|r| r.response());
                    match selected {
                        Ok(()) => Some(sc),
                        Err(err) => {
                            warn!(%err, "o portal não deixou escolher a tela; segue sem ela");
                            None
                        }
                    }
                }
                Err(err) => {
                    warn!(%err, "portal ScreenCast indisponível; segue sem a tela");
                    None
                }
            }
        } else {
            None
        };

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
            Some(new) => save_token(share_screen, new)?,
            None => warn!("o portal não devolveu token; o diálogo vai aparecer de novo"),
        }

        let session = Arc::new(session);
        let capture = match (screencast, started.streams().first()) {
            (Some(sc), Some(stream)) => {
                let size = stream
                    .size()
                    .map(|(w, h)| (w.max(1) as u32, h.max(1) as u32))
                    .unwrap_or((1920, 1080));
                info!(node = stream.pipe_wire_node_id(), ?size, "tela liberada");
                Some(super::screen::Capture::portal(
                    sc,
                    session.clone(),
                    stream.pipe_wire_node_id(),
                    size,
                ))
            }
            (Some(_), None) => {
                warn!("o portal não liberou nenhuma tela");
                None
            }
            _ => None,
        };

        Ok(Self {
            capture,
            devices: started.devices(),
            clipboard_enabled: started.is_clipboard_enabled(),
            remote,
            clipboard,
            session,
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

/// Com a tela, outro token (a permissão é outra: o diálogo aparece uma vez para incluir a
/// tela).
fn token_path(share_screen: bool) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join(if share_screen {
        "crab/portal-token-tela"
    } else {
        "crab/portal-token"
    }))
}

fn read_token(share_screen: bool) -> Option<String> {
    let text = std::fs::read_to_string(token_path(share_screen)?).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn save_token(share_screen: bool, token: &str) -> Result<()> {
    let path = token_path(share_screen).context("sem HOME para salvar o token")?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, token)?;
    Ok(())
}

/// Apaga o token salvo, para forçar o diálogo de novo.
pub fn forget_token() -> Result<()> {
    for share in [false, true] {
        if let Some(path) = token_path(share) {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
    }
    Ok(())
}
