//! Servidor no Linux sem tela (concentrador): o teclado e o mouse ligados neste computador vão
//! para os clientes.
//!
//! Lê direto dos dispositivos de entrada (`/dev/input/event*`, o usuário precisa estar no grupo
//! `input`) e os segura (`EVIOCGRAB`) enquanto houver cliente conectado: nada chega ao próprio
//! computador. Sem cliente, solta (o console local volta a funcionar). Dispositivos ligados
//! depois são achados sozinhos (a cada 2 s).
//!
//! O pareamento não tem janela aqui: `crab parear`, pelo SSH, mostra o código e aceita.

use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use evdev::{EventSummary, KeyCode, RelativeAxisCode};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use super::{ClientId, Place, Platform, hubfocus::Hub};
use crate::{
    config::ServerConfig,
    keymap,
    proto::{Msg, Rect},
};

/// O que a captura gera: cada mensagem com o cliente de destino.
pub type Events = mpsc::UnboundedReceiver<(ClientId, Msg)>;

/// Um evento cru de um dispositivo.
enum Input {
    Key(u32, i32),
    Button(u32, bool),
    /// Movimento relativo acumulado até o fim do pacote (`SYN_REPORT`).
    Motion(f64, f64),
    Wheel(i32, i32),
}

struct Shared {
    hub: Mutex<Hub>,
    tx: mpsc::UnboundedSender<(ClientId, Msg)>,
    /// Segurar os dispositivos (há cliente conectado).
    grab: watch::Sender<bool>,
}

static PAIRING_ANSWERED: AtomicBool = AtomicBool::new(false);

pub fn start(cfg: &ServerConfig) -> Result<(Arc<dyn Platform>, Events)> {
    let switch_key = keymap::switch_key(&cfg.switch_key).with_context(|| {
        format!(
            "tecla de troca desconhecida: \"{}\" (use ScrollLock, Pause, PrintScreen, Insert, RightCtrl, F13 ou F24)",
            cfg.switch_key
        )
    })?;
    let (tx, rx) = mpsc::unbounded_channel();
    crate::files::set_outbox_many(tx.clone());
    crate::screen::set_outbox(tx.clone());
    let shared = Arc::new(Shared {
        hub: Mutex::new(Hub::new(switch_key, cfg.ordem.clone())),
        tx,
        grab: watch::Sender::new(false),
    });
    let (in_tx, in_rx) = mpsc::unbounded_channel();
    tokio::spawn(process(shared.clone(), in_rx));
    tokio::spawn(watch_devices(shared.clone(), in_tx));
    info!(tecla = %cfg.switch_key, ordem = ?cfg.ordem, "servidor sem tela: teclado e mouse deste computador vão para os clientes");
    Ok((Arc::new(LinuxPlatform(shared)), rx))
}

/// Aplica os eventos na lógica de foco e manda o resultado aos clientes.
async fn process(shared: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<Input>) {
    while let Some(input) = rx.recv().await {
        let out = {
            let mut hub = shared.hub.lock().unwrap();
            match input {
                Input::Key(code, value) => hub.key(code, value),
                Input::Button(code, pressed) => hub.button(code, pressed),
                Input::Motion(dx, dy) => hub.motion(dx, dy),
                Input::Wheel(dx, dy) => hub.wheel(dx, dy),
            }
        };
        for m in out {
            let _ = shared.tx.send(m);
        }
    }
}

/// É teclado (tem letras) ou mouse (tem movimento relativo)? O resto (botão de energia, tampa,
/// tomadas de áudio) fica de fora.
fn wanted(dev: &evdev::Device) -> bool {
    let keyboard = dev
        .supported_keys()
        .is_some_and(|k| k.contains(KeyCode::KEY_A) && k.contains(KeyCode::KEY_Z));
    let mouse = dev.supported_relative_axes().is_some_and(|r| {
        r.contains(RelativeAxisCode::REL_X) && r.contains(RelativeAxisCode::REL_Y)
    });
    keyboard || mouse
}

/// Os `/dev/input/event*` existentes (só lê a pasta: não abre nada).
fn event_nodes() -> BTreeSet<PathBuf> {
    std::fs::read_dir("/dev/input")
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("event"))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Acha os dispositivos e abre um leitor para cada um novo.
///
/// Só abre os nós que apareceram desde a última olhada, e fora do runtime: abrir um
/// dispositivo pode levar dezenas de milissegundos (no Dell, abrir todos leva ~0,35 s), e
/// fazer isso a cada 2 s no runtime travava o envio do teclado e do mouse.
async fn watch_devices(shared: Arc<Shared>, tx: mpsc::UnboundedSender<Input>) {
    let open: Arc<Mutex<BTreeSet<PathBuf>>> = Arc::default();
    // Nós já olhados que não são teclado nem mouse (ou sem permissão).
    let mut skipped: BTreeSet<PathBuf> = BTreeSet::new();
    let mut warned = false;
    loop {
        let nodes = event_nodes();
        skipped.retain(|p| nodes.contains(p));
        let new: Vec<PathBuf> = {
            let open = open.lock().unwrap();
            nodes
                .iter()
                .filter(|p| !open.contains(*p) && !skipped.contains(*p))
                .cloned()
                .collect()
        };
        if !new.is_empty() {
            let checked = new.clone();
            let found: Vec<(PathBuf, evdev::Device)> = tokio::task::spawn_blocking(move || {
                checked
                    .into_iter()
                    .filter_map(|p| evdev::Device::open(&p).ok().map(|d| (p, d)))
                    .filter(|(_, d)| wanted(d))
                    .collect()
            })
            .await
            .unwrap_or_default();
            for p in &new {
                if !found.iter().any(|(f, _)| f == p) {
                    skipped.insert(p.clone());
                }
            }
            if found.is_empty() && open.lock().unwrap().is_empty() && !warned {
                warn!(
                    "nenhum teclado ou mouse acessível em /dev/input: o usuário está no grupo `input`? (sudo usermod -aG input $USER e entrar de novo)"
                );
                warned = true;
            }
            for (path, dev) in found {
                if !open.lock().unwrap().insert(path.clone()) {
                    continue;
                }
                let name = dev.name().unwrap_or("?").to_owned();
                info!(%name, path = %path.display(), "dispositivo de entrada");
                let (tx, open, grab) = (tx.clone(), open.clone(), shared.grab.subscribe());
                tokio::spawn(async move {
                    if let Err(err) = read_device(dev, tx, grab).await {
                        debug!(%name, "dispositivo saiu: {err:#}");
                    }
                    open.lock().unwrap().remove(&path);
                });
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn read_device(
    dev: evdev::Device,
    tx: mpsc::UnboundedSender<Input>,
    mut grab: watch::Receiver<bool>,
) -> Result<()> {
    let mut stream = dev.into_event_stream()?;
    let mut grabbed = false;
    let (mut dx, mut dy) = (0f64, 0f64);
    let (mut wx, mut wy) = (0i32, 0i32);
    let mut hi_res = false;
    loop {
        // Segura enquanto houver cliente; solta quando não houver.
        let want = *grab.borrow_and_update();
        if want != grabbed {
            let r = if want {
                stream.device_mut().grab()
            } else {
                stream.device_mut().ungrab()
            };
            match r {
                Ok(()) => grabbed = want,
                Err(err) => warn!("não deu para segurar o dispositivo: {err}"),
            }
        }
        let ev = tokio::select! {
            ev = stream.next_event() => ev?,
            changed = grab.changed() => {
                changed?;
                continue;
            }
        };
        match ev.destructure() {
            EventSummary::Key(_, code, value) => {
                let code = code.code() as u32;
                // Botões do mouse (BTN_LEFT..BTN_TASK) vão como botão; o resto, tecla.
                if (0x110..0x118).contains(&code) {
                    if value != 2 {
                        let _ = tx.send(Input::Button(code, value == 1));
                    }
                } else {
                    let _ = tx.send(Input::Key(code, value));
                }
            }
            EventSummary::RelativeAxis(_, axis, value) => match axis {
                RelativeAxisCode::REL_X => dx += value as f64,
                RelativeAxisCode::REL_Y => dy += value as f64,
                // Rolagem fina (1/120 de dente) quando o mouse tem; senão, o dente inteiro.
                RelativeAxisCode::REL_WHEEL_HI_RES => {
                    hi_res = true;
                    wy -= value;
                }
                RelativeAxisCode::REL_HWHEEL_HI_RES => {
                    hi_res = true;
                    wx += value;
                }
                RelativeAxisCode::REL_WHEEL if !hi_res => wy -= value * 120,
                RelativeAxisCode::REL_HWHEEL if !hi_res => wx += value * 120,
                _ => {}
            },
            EventSummary::Synchronization(..) => {
                if dx != 0.0 || dy != 0.0 {
                    let _ = tx.send(Input::Motion(dx, dy));
                    (dx, dy) = (0.0, 0.0);
                }
                if wx != 0 || wy != 0 {
                    let _ = tx.send(Input::Wheel(wx, wy));
                    (wx, wy) = (0, 0);
                }
            }
            _ => {}
        }
    }
}

struct LinuxPlatform(Arc<Shared>);

impl Platform for LinuxPlatform {
    fn set_client(&self, id: ClientId, name: &str, client: Option<(Rect, Place)>) {
        let (out, any) = {
            let mut hub = self.0.hub.lock().unwrap();
            let out = hub.set_client(id, client.map(|(r, _)| (name, r)));
            (out, hub.has_clients())
        };
        for m in out {
            let _ = self.0.tx.send(m);
        }
        self.0.grab.send_if_modified(|g| {
            let changed = *g != any;
            *g = any;
            changed
        });
        if any {
            info!("teclado e mouse deste computador seguros para os clientes");
        } else {
            info!("nenhum cliente: teclado e mouse soltos para este computador");
        }
    }

    /// Texto copiado num cliente: vai para os outros. Para quem copiou não volta: ele
    /// regravaria o próprio clipboard só com o texto, e a cópia perderia a formatação (HTML,
    /// imagem) que tinha.
    fn set_clipboard(&self, from: ClientId, text: String) {
        let ids = self.0.hub.lock().unwrap().ids();
        for id in ids.into_iter().filter(|&id| id != from) {
            let _ = self.0.tx.send((id, Msg::Clipboard { text: text.clone() }));
        }
    }

    /// Sem janela: espera a resposta pelo `crab parear` (ou desiste no fim do prazo).
    fn confirm_pairing(&self, name: &str, code: &str) -> bool {
        info!(%name, %code, "pedido de pareamento: confirme com `crab parear` neste computador");
        PAIRING_ANSWERED.store(false, Ordering::SeqCst);
        for _ in 0..250 {
            if PAIRING_ANSWERED.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        false
    }

    fn dismiss_pairing(&self, _accept: bool) {
        PAIRING_ANSWERED.store(true, Ordering::SeqCst);
    }
}
