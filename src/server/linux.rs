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

use super::{
    ClientId, Place, Platform,
    hubfocus::{Hub, LOCAL},
};
use crate::{
    config::ServerConfig,
    keymap,
    proto::{HubClient, HubLayout, Msg, Rect},
};

/// O que a captura gera: cada mensagem com o cliente de destino.
pub type Events = mpsc::UnboundedReceiver<(ClientId, Msg)>;

/// Um evento cru de um dispositivo.
enum Input {
    Key(u32, i32),
    Button(u32, bool),
    /// Movimento relativo acumulado até o fim do pacote (`SYN_REPORT`).
    /// Com o horário da leitura, em ms (para a aceleração).
    Motion(f64, f64, f64),
    Wheel(i32, i32),
}

struct Shared {
    hub: Mutex<Hub>,
    tx: mpsc::UnboundedSender<(ClientId, Msg)>,
    /// Segurar os dispositivos (há cliente conectado).
    grab: watch::Sender<bool>,
    /// Clientes com a janela da disposição aberta (pediram `LayoutWanted`).
    watchers: Mutex<BTreeSet<ClientId>>,
    /// A tecla de troca, pelo nome (como no config.toml).
    switch_key: Mutex<String>,
    /// Teclados e mouses abertos agora: caminho → (nome, `teclado` ou `mouse`).
    devices: Mutex<std::collections::BTreeMap<PathBuf, (String, &'static str)>>,
    /// Os que ficam só aqui (pelo nome).
    disabled: Mutex<BTreeSet<String>>,
    /// Teclado virtual para digitar no terminal da tela deste computador.
    local: LocalKeys,
}

/// Nome do teclado virtual (fora da procura de dispositivos: senão o Crab leria o que digita).
const VIRTUAL_NAME: &str = "Crab: teclado deste computador";

/// Digita no terminal da tela deste computador por um teclado virtual (`/dev/uinput`).
struct LocalKeys {
    dev: Mutex<Option<evdev::uinput::VirtualDevice>>,
    down: Mutex<BTreeSet<u16>>,
}

impl LocalKeys {
    fn open() -> Self {
        let dev = (|| -> std::io::Result<evdev::uinput::VirtualDevice> {
            let mut keys = evdev::AttributeSet::<KeyCode>::new();
            for code in 1..=248u16 {
                keys.insert(KeyCode::new(code));
            }
            evdev::uinput::VirtualDevice::builder()?
                .name(VIRTUAL_NAME)
                .with_keys(&keys)?
                .build()
        })();
        let dev = match dev {
            Ok(d) => Some(d),
            Err(err) => {
                warn!(
                    "sem teclado virtual ({err}): este computador não aparece no mapa para digitar nele. Falta permissão no /dev/uinput (regra do udev para o grupo input)"
                );
                None
            }
        };
        Self {
            dev: Mutex::new(dev),
            down: Mutex::default(),
        }
    }

    fn available(&self) -> bool {
        self.dev.lock().unwrap().is_some()
    }

    fn emit(&self, code: u16, value: i32) {
        if let Some(dev) = self.dev.lock().unwrap().as_mut() {
            let ev = evdev::InputEvent::new_now(evdev::EventType::KEY.0, code, value);
            if let Err(err) = dev.emit(&[ev]) {
                debug!("teclado virtual: {err}");
            }
        }
    }

    /// Tecla para o terminal daqui: apertada de novo vira repetição (o terminal repete).
    fn key(&self, code: u32, pressed: bool) {
        let code = code as u16;
        let value = {
            let mut down = self.down.lock().unwrap();
            match pressed {
                true if !down.insert(code) => 2,
                true => 1,
                false => {
                    down.remove(&code);
                    0
                }
            }
        };
        self.emit(code, value);
    }

    /// Solta tudo (o foco saiu daqui).
    fn release_all(&self) {
        let down: Vec<u16> = std::mem::take(&mut *self.down.lock().unwrap())
            .into_iter()
            .collect();
        for code in down {
            self.emit(code, 0);
        }
    }
}

/// O tamanho da tela deste computador (a do terminal), para o mapa.
fn local_screen() -> Rect {
    let (width, height) = std::fs::read_to_string("/sys/class/graphics/fb0/virtual_size")
        .ok()
        .and_then(|s| {
            let (w, h) = s.trim().split_once(',')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1366, 768));
    Rect {
        x: 0,
        y: 0,
        width,
        height,
    }
}

impl Shared {
    /// A disposição: os conectados onde estão; os pareados fora do ar na posição gravada (ou à
    /// direita de todos).
    fn layout(&self) -> HubLayout {
        let placed = self.hub.lock().unwrap().placed();
        let fixed = crate::config::Config::load()
            .map(|c| c.server.posicoes)
            .unwrap_or_default();
        let mut clients: Vec<HubClient> = placed
            .iter()
            .map(|(name, r)| HubClient {
                name: name.clone(),
                connected: true,
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            })
            .collect();
        let peers = crate::config::Peers::load()
            .map(|p| p.clients)
            .unwrap_or_default();
        let mut right = clients
            .iter()
            .map(|c| c.x + c.width as i32)
            .max()
            .unwrap_or(0);
        for p in peers {
            if clients.iter().any(|c| c.name == p.name) {
                continue;
            }
            let (width, height) = p
                .screen
                .map_or((1920, 1080), |r| (r.width.max(1), r.height.max(1)));
            let (x, y) = match fixed.get(&p.name) {
                Some(&[x, y]) => (x, y),
                None => {
                    let x = right;
                    right += width as i32;
                    (x, 0)
                }
            };
            clients.push(HubClient {
                name: p.name,
                connected: false,
                x,
                y,
                width,
                height,
            });
        }
        let disabled = self.disabled.lock().unwrap().clone();
        let mut devices: Vec<crate::proto::HubDevice> = Vec::new();
        for (name, kind) in self.devices.lock().unwrap().values() {
            // Dois dispositivos com o mesmo nome (receptor com duas interfaces) contam uma vez.
            if !devices.iter().any(|d| d.name == *name && d.kind == *kind) {
                devices.push(crate::proto::HubDevice {
                    name: name.clone(),
                    kind: (*kind).to_owned(),
                    enabled: !disabled.contains(name),
                });
            }
        }
        // Desligados que não estão ligados agora continuam na lista (para religar).
        for name in &disabled {
            if !devices.iter().any(|d| d.name == *name) {
                devices.push(crate::proto::HubDevice {
                    name: name.clone(),
                    kind: "desconectado".to_owned(),
                    enabled: false,
                });
            }
        }
        devices.sort_by(|a, b| (&a.kind, &a.name).cmp(&(&b.kind, &b.name)));
        HubLayout {
            switch_key: self.switch_key.lock().unwrap().clone(),
            active: self.hub.lock().unwrap().active_name(),
            clients,
            devices,
        }
    }

    /// Manda a disposição a quem está com a janela aberta.
    fn send_layout(&self) {
        let ids: Vec<ClientId> = self.watchers.lock().unwrap().iter().copied().collect();
        if ids.is_empty() {
            return;
        }
        let layout = self.layout();
        for id in ids {
            let _ = self.tx.send((id, Msg::Layout(layout.clone())));
        }
    }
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
        hub: Mutex::new(Hub::new(
            switch_key,
            cfg.ordem.clone(),
            cfg.posicoes.clone(),
        )),
        tx,
        grab: watch::Sender::new(false),
        watchers: Mutex::default(),
        switch_key: Mutex::new(cfg.switch_key.clone()),
        devices: Mutex::default(),
        disabled: Mutex::new(cfg.dispositivos_desligados.iter().cloned().collect()),
        local: LocalKeys::open(),
    });
    if shared.local.available() {
        let name = cfg.name.clone().unwrap_or_else(crate::config::hostname);
        let screen = local_screen();
        info!(%name, ?screen, "este computador também aparece no mapa (para digitar no terminal dele)");
        shared.hub.lock().unwrap().set_local(&name, screen);
    }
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
                Input::Motion(dx, dy, t) => hub.motion_at(dx, dy, t),
                Input::Wheel(dx, dy) => hub.wheel(dx, dy),
            }
        };
        // O foco mudou de computador: a janela mostra onde está.
        let moved = out.iter().any(|(_, m)| matches!(m, Msg::Enter { .. }));
        for (id, m) in out {
            if id != LOCAL {
                let _ = shared.tx.send((id, m));
                continue;
            }
            // Para o terminal da tela deste computador: só as teclas (sem mouse no terminal).
            match m {
                Msg::Key { code, pressed } => shared.local.key(code, pressed),
                Msg::Leave => shared.local.release_all(),
                Msg::Enter { .. } => info!("teclado neste computador (terminal da tela dele)"),
                _ => {}
            }
        }
        if moved {
            shared.send_layout();
        }
    }
}

/// É teclado (tem letras) ou mouse (tem movimento relativo)? O resto (botão de energia, tampa,
/// tomadas de áudio) fica de fora.
fn wanted(dev: &evdev::Device) -> bool {
    if dev.name() == Some(VIRTUAL_NAME) {
        return false; // o teclado virtual do próprio Crab
    }
    let keyboard = is_keyboard(dev);
    let mouse = dev.supported_relative_axes().is_some_and(|r| {
        r.contains(RelativeAxisCode::REL_X) && r.contains(RelativeAxisCode::REL_Y)
    });
    keyboard || mouse
}

/// Tem letras (teclado, e não só um mouse com botões).
fn is_keyboard(dev: &evdev::Device) -> bool {
    dev.supported_keys()
        .is_some_and(|k| k.contains(KeyCode::KEY_A) && k.contains(KeyCode::KEY_Z))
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
                let kind = if is_keyboard(&dev) {
                    "teclado"
                } else {
                    "mouse"
                };
                info!(%name, kind, path = %path.display(), "dispositivo de entrada");
                shared
                    .devices
                    .lock()
                    .unwrap()
                    .insert(path.clone(), (name.clone(), kind));
                shared.send_layout();
                let (tx, open, shared) = (tx.clone(), open.clone(), shared.clone());
                tokio::spawn(async move {
                    if let Err(err) = read_device(dev, &name, tx, &shared).await {
                        debug!(%name, "dispositivo saiu: {err:#}");
                    }
                    open.lock().unwrap().remove(&path);
                    shared.devices.lock().unwrap().remove(&path);
                    shared.send_layout();
                });
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn read_device(
    dev: evdev::Device,
    name: &str,
    tx: mpsc::UnboundedSender<Input>,
    shared: &Shared,
) -> Result<()> {
    let mut grab = shared.grab.subscribe();
    let mut stream = dev.into_event_stream()?;
    let mut grabbed = false;
    let (mut dx, mut dy) = (0f64, 0f64);
    let (mut wx, mut wy) = (0i32, 0i32);
    let mut hi_res = false;
    // Diagnóstico: eventos lidos com atraso (do kernel até aqui), por janela de 10 s.
    let mut late = (0u32, Duration::ZERO, std::time::Instant::now());
    // Diagnóstico: buracos entre leituras do mouse em movimento (o receptor perdeu leituras).
    let mut last_move: Option<std::time::SystemTime> = None;
    let mut gaps = (0u32, Duration::ZERO);
    loop {
        // Segura enquanto houver cliente; solta quando não houver ou se ele ficar só aqui.
        let enabled = !shared.disabled.lock().unwrap().contains(name);
        let want = *grab.borrow_and_update() && enabled;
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
        if !enabled {
            continue; // fica só neste computador
        }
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
                if let Ok(lag) = std::time::SystemTime::now().duration_since(ev.timestamp())
                    && lag > Duration::from_millis(15)
                {
                    late.0 += 1;
                    late.1 = late.1.max(lag);
                }
                if dx != 0.0 || dy != 0.0 {
                    let t = ev.timestamp();
                    if let Some(prev) = last_move
                        && let Ok(gap) = t.duration_since(prev)
                        && gap > Duration::from_millis(30)
                        && gap < Duration::from_millis(250)
                    {
                        gaps.0 += 1;
                        gaps.1 = gaps.1.max(gap);
                    }
                    last_move = Some(t);
                }
                if late.2.elapsed() > Duration::from_secs(10) {
                    if gaps.0 > 0 {
                        info!(
                            %name,
                            vezes = gaps.0,
                            maximo_ms = gaps.1.as_millis() as u64,
                            "o mouse ficou sem mandar leitura no meio do movimento (receptor) nos últimos 10 s"
                        );
                        gaps = (0, Duration::ZERO);
                    }
                    if late.0 > 0 {
                        info!(
                            %name,
                            vezes = late.0,
                            maximo_ms = late.1.as_millis() as u64,
                            "eventos lidos com atraso (mais de 15 ms) nos últimos 10 s"
                        );
                    }
                    late = (0, Duration::ZERO, std::time::Instant::now());
                }
                if dx != 0.0 || dy != 0.0 {
                    let t = ev
                        .timestamp()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
                    let _ = tx.send(Input::Motion(dx, dy, t));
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
        if client.is_none() {
            self.0.watchers.lock().unwrap().remove(&id);
        }
        self.0.send_layout();
    }

    fn want_layout(&self, id: ClientId) {
        self.0.watchers.lock().unwrap().insert(id);
        let _ = self.0.tx.send((id, Msg::Layout(self.0.layout())));
    }

    /// Disposição nova vinda da janela de um cliente: grava e vale na hora.
    fn set_layout(&self, layout: HubLayout) {
        let key = match keymap::switch_key(&layout.switch_key) {
            Some(k) => k,
            None => {
                warn!(tecla = %layout.switch_key, "tecla de troca desconhecida: ignorada");
                self.0.send_layout();
                return;
            }
        };
        // Começa em (0, 0): o canto de cima à esquerda de todos.
        let min_x = layout.clients.iter().map(|c| c.x).min().unwrap_or(0);
        let min_y = layout.clients.iter().map(|c| c.y).min().unwrap_or(0);
        let posicoes: std::collections::BTreeMap<String, [i32; 2]> = layout
            .clients
            .iter()
            .map(|c| (c.name.clone(), [c.x - min_x, c.y - min_y]))
            .collect();
        let disabled: BTreeSet<String> = layout
            .devices
            .iter()
            .filter(|d| !d.enabled)
            .map(|d| d.name.clone())
            .collect();
        crate::config::update(|c| {
            c.server.posicoes = posicoes.clone();
            c.server.switch_key = layout.switch_key.clone();
            c.server.dispositivos_desligados = disabled.iter().cloned().collect();
        });
        if *self.0.disabled.lock().unwrap() != disabled {
            info!(?disabled, "dispositivos que ficam só aqui");
            *self.0.disabled.lock().unwrap() = disabled;
            // Acorda os leitores para segurar ou soltar.
            self.0.grab.send_modify(|_| {});
        }
        {
            let mut hub = self.0.hub.lock().unwrap();
            hub.set_positions(posicoes.clone());
            hub.set_switch_key(key);
        }
        *self.0.switch_key.lock().unwrap() = layout.switch_key.clone();
        info!(?posicoes, tecla = %layout.switch_key, "disposição gravada");
        self.0.send_layout();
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
