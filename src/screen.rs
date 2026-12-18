//! A tela dos clientes vista no servidor: miniatura ao entrar num computador e tela cheia
//! por atalho.
//!
//! - O cliente que pode mostrar a tela avisa (`ScreenShare`). Quando o foco entra nele, o
//!   servidor pede a miniatura (`StreamWanted { quality: 1 }`); quando sai, pede para parar.
//! - Os quadros (JPEG) vêm por uma conexão separada (`StreamOpen`), para não atrasar o teclado.
//! - A janela `crab tela` mostra o quadro mais novo: pequena num canto, ou grande com
//!   `Ctrl+Alt+M` (o atalho é pego no servidor, não vai ao cliente).

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::proto::Msg;

pub type ClientId = u64;

/// Qualidade pedida ao cliente.
pub const OFF: u8 = 0;
pub const THUMB: u8 = 1;
pub const FULL: u8 = 2;

/// O que a janela da tela mostra agora (vai no estado da janela).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenView {
    /// Nome do computador.
    pub name: String,
    pub maximized: bool,
    /// Quadros recebidos desde que o foco entrou nele (0: ainda nenhum).
    pub frames: u64,
}

/// Um quadro, para a janela.
#[derive(Debug, Clone)]
pub struct FrameEvent {
    pub jpeg: Arc<Vec<u8>>,
}

#[derive(Default)]
struct Inner {
    /// Clientes que podem mostrar a tela: nome e impressão digital.
    sharing: BTreeMap<ClientId, (String, String)>,
    /// Cliente com o foco (e mostrando a tela).
    active: Option<ClientId>,
    /// Clientes vistos em tela cheia.
    maximized: BTreeSet<ClientId>,
    /// Quadros recebidos do cliente ativo.
    frames: u64,
}

static STATE: Mutex<Option<Inner>> = Mutex::new(None);
static OUTBOX: Mutex<Option<mpsc::UnboundedSender<(ClientId, Msg)>>> = Mutex::new(None);
static FRAMES: std::sync::OnceLock<watch::Sender<Option<FrameEvent>>> = std::sync::OnceLock::new();

fn with<T>(f: impl FnOnce(&mut Inner) -> T) -> T {
    f(STATE.lock().unwrap().get_or_insert_with(Default::default))
}

fn frames() -> &'static watch::Sender<Option<FrameEvent>> {
    FRAMES.get_or_init(|| watch::Sender::new(None))
}

/// Servidor: o canal da captura, para pedir a tela fora da sessão (o atalho de maximizar).
pub fn set_outbox(tx: mpsc::UnboundedSender<(ClientId, Msg)>) {
    *OUTBOX.lock().unwrap() = Some(tx);
}

/// O cliente `id` pode mostrar a tela.
pub fn register(id: ClientId, name: &str, fingerprint: &str) {
    info!(%name, "este computador pode mostrar a tela");
    with(|s| {
        s.sharing
            .insert(id, (name.to_owned(), fingerprint.to_owned()))
    });
}

/// O cliente saiu.
pub fn unregister(id: ClientId) {
    with(|s| {
        s.sharing.remove(&id);
        s.maximized.remove(&id);
        if s.active == Some(id) {
            s.active = None;
        }
    });
}

/// A miniatura deste computador está ligada (no pareamento; padrão: ligada).
fn enabled(fingerprint: &str) -> bool {
    crate::config::Peers::load()
        .ok()
        .and_then(|p| p.client(fingerprint).and_then(|c| c.stream))
        .unwrap_or(true)
}

/// O foco entrou (`true`) ou saiu do cliente `id`. Devolve o pedido a mandar a ele.
pub fn on_focus(id: ClientId, entered: bool) -> Option<Msg> {
    let quality = with(|s| {
        let (_, fp) = s.sharing.get(&id)?.clone();
        if !entered {
            if s.active == Some(id) {
                s.active = None;
            }
            return Some(OFF);
        }
        if !enabled(&fp) {
            return None;
        }
        s.active = Some(id);
        s.frames = 0;
        Some(if s.maximized.contains(&id) {
            FULL
        } else {
            THUMB
        })
    })?;
    if quality != OFF {
        ensure_viewer();
    }
    debug!(id, quality, "tela pedida");
    Some(Msg::StreamWanted { quality })
}

/// `Ctrl+Alt+M` com o foco num cliente que mostra a tela: alterna miniatura e tela cheia.
/// `false` se não há tela para alternar (o atalho segue para o cliente).
#[cfg_attr(not(windows), allow(dead_code))] // o atalho é pego no hook do Windows
pub fn toggle_maximize(active: ClientId) -> bool {
    let quality = with(|s| {
        if s.active != Some(active) {
            return None;
        }
        if !s.maximized.remove(&active) {
            s.maximized.insert(active);
            Some(FULL)
        } else {
            Some(THUMB)
        }
    });
    let Some(quality) = quality else {
        return false;
    };
    info!(
        quality = if quality == FULL {
            "tela cheia"
        } else {
            "miniatura"
        },
        "tela alternada"
    );
    if let Some(tx) = OUTBOX.lock().unwrap().as_ref() {
        let _ = tx.send((active, Msg::StreamWanted { quality }));
    }
    true
}

/// Um quadro chegou do cliente `id`.
pub fn publish(id: ClientId, jpeg: Vec<u8>) {
    let first = with(|s| {
        if s.active != Some(id) {
            return None;
        }
        s.frames += 1;
        Some(s.frames == 1)
    });
    if let Some(first) = first {
        if first {
            info!(bytes = jpeg.len(), "primeiro quadro da tela chegou");
        }
        frames().send_replace(Some(FrameEvent {
            jpeg: Arc::new(jpeg),
        }));
    }
}

/// Para a janela da tela: os quadros novos.
pub fn subscribe() -> watch::Receiver<Option<FrameEvent>> {
    frames().subscribe()
}

/// O que a janela da tela deve mostrar agora.
pub fn view() -> Option<ScreenView> {
    with(|s| {
        let id = s.active?;
        let (name, _) = s.sharing.get(&id)?;
        Some(ScreenView {
            name: name.clone(),
            maximized: s.maximized.contains(&id),
            frames: s.frames,
        })
    })
}

/// Abre a janela da tela (`crab tela`), se não estiver aberta. Ela mesma garante uma só.
fn ensure_viewer() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static STARTED: AtomicBool = AtomicBool::new(false);
    // A janela fica aberta (escondida quando não há tela); se fechar, abre de novo.
    if STARTED.swap(true, Ordering::SeqCst) && viewer_alive() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("tela")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // sem console
    }
    match cmd.spawn() {
        Ok(child) => {
            info!(pid = child.id(), "janela da tela aberta");
            *VIEWER.lock().unwrap() = Some(child);
        }
        Err(err) => warn!("não deu para abrir a janela da tela: {err}"),
    }
}

static VIEWER: Mutex<Option<std::process::Child>> = Mutex::new(None);

fn viewer_alive() -> bool {
    VIEWER
        .lock()
        .unwrap()
        .as_mut()
        .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
}
