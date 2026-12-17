//! Injeção de teclado e mouse pelo EIS (libei), usando o `reis`.
//!
//! Uma task dona da conexão lê os eventos do servidor EIS (o que também responde aos pings) e
//! aplica os comandos que chegam pelo canal. Quem usa só fala com [`Injector`].

use std::collections::BTreeSet;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use reis::{
    ei,
    event::{Connection, Device, DeviceCapability, EiEvent},
};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};

use crate::proto::Rect;

/// Um evento de entrada. Códigos de tecla e botão são do evdev (`linux/input-event-codes.h`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Input {
    Key {
        code: u32,
        pressed: bool,
    },
    Button {
        code: u32,
        pressed: bool,
    },
    /// Movimento relativo.
    Motion {
        dx: f64,
        dy: f64,
    },
    /// Cursor para a posição, em pixels lógicos. Usa o dispositivo absoluto; sem ele, move
    /// pela diferença desde a última posição.
    MoveTo {
        x: f64,
        y: f64,
    },
    /// Rolagem em 1/120 de dente da roda; `dy` positivo rola para baixo.
    Scroll {
        dx: i32,
        dy: i32,
    },
    /// Solta toda tecla e botão que o Crab apertou e ainda não soltou (RF05).
    ReleaseAll,
}

#[derive(Clone)]
pub struct Injector {
    tx: mpsc::UnboundedSender<Input>,
    ready: watch::Receiver<bool>,
    screens: watch::Receiver<Vec<Rect>>,
}

impl Injector {
    /// Faz o handshake no EIS e inicia a injeção numa thread própria.
    ///
    /// O stream de eventos do `reis` não é `Send`, então ele roda num runtime de uma thread só.
    /// Isso também deixa a injeção longe do resto do trabalho do processo.
    pub async fn start(context: ei::Context) -> Result<Self> {
        let (tx, rx) = mpsc::unbounded_channel();
        let (ready_tx, ready) = watch::channel(false);
        let (screens_tx, screens) = watch::channel(Vec::new());
        let (started_tx, started) = oneshot::channel::<Result<()>>();
        std::thread::Builder::new()
            .name("crab-eis".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = started_tx.send(Err(err.into()));
                        return;
                    }
                };
                rt.block_on(async move {
                    let handshake = context
                        .handshake_tokio("crab", ei::handshake::ContextType::Sender)
                        .await;
                    match handshake {
                        Ok((connection, events)) => {
                            let _ = started_tx.send(Ok(()));
                            run(connection, events, rx, ready_tx, screens_tx).await;
                        }
                        Err(err) => {
                            let _ = started_tx.send(Err(anyhow!("handshake do EIS falhou: {err}")));
                        }
                    }
                });
            })?;
        started.await.context("a thread do EIS morreu")??;
        Ok(Self { tx, ready, screens })
    }

    /// Injetor de diagnóstico (`crab client --dry-run`): não toca no sistema, só registra no
    /// log o que seria injetado. Tela de 1920x1080.
    pub fn dry_run() -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<Input>();
        let (_ready_tx, ready) = watch::channel(true);
        // Tela de faz de conta (`CRAB_DRY_SCREEN=1366x768` para testar outra).
        let (width, height) = std::env::var("CRAB_DRY_SCREEN")
            .ok()
            .and_then(|v| {
                let (w, h) = v.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?))
            })
            .unwrap_or((1920, 1080));
        let (_screens_tx, screens) = watch::channel(vec![Rect {
            x: 0,
            y: 0,
            width,
            height,
        }]);
        tokio::spawn(async move {
            let mut moves = 0u64;
            while let Some(input) = rx.recv().await {
                match input {
                    Input::MoveTo { .. } | Input::Motion { .. } => {
                        moves += 1;
                        if moves.is_multiple_of(200) {
                            info!(moves, "dry-run: movimentos recebidos");
                        }
                    }
                    other => info!(?other, "dry-run"),
                }
            }
        });
        std::mem::forget(_ready_tx);
        std::mem::forget(_screens_tx);
        Self { tx, ready, screens }
    }

    pub fn send(&self, input: Input) -> Result<()> {
        if self.tx.send(input).is_err() {
            bail!("a conexão com o EIS foi encerrada");
        }
        Ok(())
    }

    /// Espera até existir um teclado pronto para receber teclas.
    pub async fn wait_ready(&mut self) -> Result<()> {
        if self.ready.wait_for(|r| *r).await.is_err() {
            bail!("a conexão com o EIS caiu antes de o teclado ficar pronto");
        }
        Ok(())
    }

    /// As telas do sistema, pelas regiões do dispositivo absoluto. Vazio se não houver.
    pub fn screens(&self) -> Vec<Rect> {
        self.screens.borrow().clone()
    }

    /// Aperta e solta uma tecla.
    pub fn tap(&self, code: u32) -> Result<()> {
        self.send(Input::Key {
            code,
            pressed: true,
        })?;
        self.send(Input::Key {
            code,
            pressed: false,
        })
    }
}

struct Dev {
    device: Device,
    resumed: bool,
}

struct State {
    connection: Connection,
    devices: Vec<Dev>,
    sequence: u32,
    keys_down: BTreeSet<u32>,
    buttons_down: BTreeSet<u32>,
    /// Última posição pedida por `MoveTo`, para o modo relativo.
    last_pos: Option<(f64, f64)>,
}

async fn run(
    connection: Connection,
    mut events: reis::tokio::EiConvertEventStream,
    mut rx: mpsc::UnboundedReceiver<Input>,
    ready: watch::Sender<bool>,
    screens: watch::Sender<Vec<Rect>>,
) {
    let mut state = State {
        connection,
        devices: Vec::new(),
        sequence: 0,
        keys_down: BTreeSet::new(),
        buttons_down: BTreeSet::new(),
        last_pos: None,
    };

    loop {
        tokio::select! {
            event = events.next() => match event {
                Some(Ok(event)) => state.handle_event(event),
                Some(Err(err)) => {
                    warn!(%err, "erro no EIS");
                    break;
                }
                None => {
                    warn!("o servidor EIS fechou a conexão");
                    break;
                }
            },
            input = rx.recv() => match input {
                Some(input) => state.apply(input),
                None => {
                    state.apply(Input::ReleaseAll);
                    break;
                }
            },
        }
        let _ = ready.send(state.find(DeviceCapability::Keyboard).is_some());
        let now = state.screens();
        screens.send_if_modified(|old| {
            let changed = *old != now;
            *old = now;
            changed
        });
    }
    let _ = ready.send(false);
}

impl State {
    fn handle_event(&mut self, event: EiEvent) {
        match event {
            EiEvent::SeatAdded(e) => {
                debug!(seat = ?e.seat.name(), "seat");
                e.seat.bind_capabilities(
                    DeviceCapability::Keyboard
                        | DeviceCapability::Pointer
                        | DeviceCapability::PointerAbsolute
                        | DeviceCapability::Button
                        | DeviceCapability::Scroll,
                );
                let _ = self.connection.flush();
            }
            EiEvent::DeviceAdded(e) => {
                let caps: Vec<_> = [
                    DeviceCapability::Pointer,
                    DeviceCapability::PointerAbsolute,
                    DeviceCapability::Keyboard,
                    DeviceCapability::Button,
                    DeviceCapability::Scroll,
                ]
                .into_iter()
                .filter(|c| e.device.has_capability(*c))
                .collect();
                info!(
                    name = ?e.device.name(),
                    ?caps,
                    regions = ?e.device.regions(),
                    "dispositivo EIS"
                );
                self.devices.push(Dev {
                    device: e.device,
                    resumed: false,
                });
            }
            EiEvent::DeviceRemoved(e) => self.devices.retain(|d| d.device != e.device),
            EiEvent::DeviceResumed(e) => {
                if let Some(d) = self.devices.iter_mut().find(|d| d.device == e.device) {
                    d.resumed = true;
                    // Fica emulando enquanto o dispositivo estiver ativo.
                    d.device.device().start_emulating(e.serial, self.sequence);
                    self.sequence = self.sequence.wrapping_add(1);
                    let _ = self.connection.flush();
                    debug!(name = ?d.device.name(), "dispositivo ativo");
                }
            }
            EiEvent::DevicePaused(e) => {
                if let Some(d) = self.devices.iter_mut().find(|d| d.device == e.device) {
                    d.resumed = false;
                    debug!(name = ?d.device.name(), "dispositivo pausado");
                }
            }
            EiEvent::Disconnected(e) => warn!(reason = ?e.reason, "EIS desconectou"),
            _ => {}
        }
    }

    fn screens(&self) -> Vec<Rect> {
        self.devices
            .iter()
            .find(|d| d.device.has_capability(DeviceCapability::PointerAbsolute))
            .map(|d| {
                d.device
                    .regions()
                    .iter()
                    .map(|r| Rect {
                        x: r.x as i32,
                        y: r.y as i32,
                        width: r.width,
                        height: r.height,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn find(&self, cap: DeviceCapability) -> Option<&Device> {
        self.devices
            .iter()
            .find(|d| d.resumed && d.device.has_capability(cap))
            .map(|d| &d.device)
    }

    fn apply(&mut self, input: Input) {
        match input {
            Input::Key { code, pressed } => {
                if pressed {
                    self.keys_down.insert(code);
                } else {
                    self.keys_down.remove(&code);
                }
                self.key(code, pressed);
            }
            Input::Button { code, pressed } => {
                if pressed {
                    self.buttons_down.insert(code);
                } else {
                    self.buttons_down.remove(&code);
                }
                self.button(code, pressed);
            }
            Input::Motion { dx, dy } => {
                self.emit(DeviceCapability::Pointer, |dev| {
                    dev.interface::<ei::Pointer>()
                        .map(|p| p.motion_relative(dx as f32, dy as f32))
                });
            }
            Input::MoveTo { x, y } => {
                if self.find(DeviceCapability::PointerAbsolute).is_some() {
                    self.emit(DeviceCapability::PointerAbsolute, |dev| {
                        dev.interface::<ei::PointerAbsolute>()
                            .map(|p| p.motion_absolute(x as f32, y as f32))
                    });
                } else if let Some((lx, ly)) = self.last_pos {
                    self.apply(Input::Motion {
                        dx: x - lx,
                        dy: y - ly,
                    });
                }
                self.last_pos = Some((x, y));
            }
            Input::Scroll { dx, dy } => {
                self.emit(DeviceCapability::Scroll, |dev| {
                    dev.interface::<ei::Scroll>()
                        .map(|s| s.scroll_discrete(dx, dy))
                });
            }
            Input::ReleaseAll => {
                for code in std::mem::take(&mut self.keys_down) {
                    self.key(code, false);
                }
                for code in std::mem::take(&mut self.buttons_down) {
                    self.button(code, false);
                }
            }
        }
    }

    fn key(&self, code: u32, pressed: bool) {
        let state = if pressed {
            ei::keyboard::KeyState::Press
        } else {
            ei::keyboard::KeyState::Released
        };
        self.emit(DeviceCapability::Keyboard, |dev| {
            dev.interface::<ei::Keyboard>().map(|k| k.key(code, state))
        });
    }

    fn button(&self, code: u32, pressed: bool) {
        let state = if pressed {
            ei::button::ButtonState::Press
        } else {
            ei::button::ButtonState::Released
        };
        self.emit(DeviceCapability::Button, |dev| {
            dev.interface::<ei::Button>().map(|b| b.button(code, state))
        });
    }

    /// Envia um evento no primeiro dispositivo ativo com a capacidade, fecha o frame e envia.
    fn emit(&self, cap: DeviceCapability, f: impl FnOnce(&Device) -> Option<()>) {
        let Some(dev) = self.find(cap) else {
            warn!(?cap, "nenhum dispositivo ativo; evento descartado");
            return;
        };
        if f(dev).is_none() {
            warn!(?cap, "o dispositivo não tem a interface");
            return;
        }
        dev.device().frame(self.connection.serial(), now_us());
        if let Err(err) = self.connection.flush() {
            warn!(%err, "falha ao enviar para o EIS");
        }
    }
}

/// Tempo do `CLOCK_MONOTONIC` em microssegundos, como o libei espera nos frames.
fn now_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ponteiro válido para um timespec local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1_000
}
