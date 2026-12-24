//! Cliente (Linux com Wayland ou Windows): recebe os eventos do servidor e injeta.
//!
//! A sessão do portal abre uma vez e vale enquanto o processo viver. A conexão com o servidor
//! cai e volta (RF09): a cada queda o cliente solta toda tecla e procura o servidor de novo.

use std::{
    net::SocketAddr,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use tokio::{
    net::TcpStream,
    sync::{Notify, mpsc, watch},
    time::timeout,
};
use tracing::{debug, info, warn};

#[cfg(target_os = "linux")]
use crate::linux::portal::PortalSession;
use crate::plat::{
    self,
    clipboard::TextClipboard,
    inject::{Injector, Input},
};
use crate::{
    brand::Status,
    config::{self, ClientConfig, Peer, Peers},
    discovery, netif,
    proto::{self, Msg},
    tls::{self, Identity},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PAIRING_TIMEOUT: Duration = Duration::from_secs(130);
const PING_EVERY: Duration = Duration::from_secs(2);
const DEAD_AFTER: Duration = Duration::from_secs(7);
const MAX_BACKOFF: Duration = Duration::from_secs(5);
/// Média acima disso vira aviso no log (no máximo um a cada 5 minutos). A janela mostra o
/// valor sempre.
const SLOW_RTT_MS: f64 = 100.0;
const SLOW_WARN_EVERY: Duration = Duration::from_secs(5 * 60);
/// Espera depois de o servidor recusar, para não encher a tela dele de pedidos.
const AFTER_REJECT: Duration = Duration::from_secs(60);

/// O servidor recusou a conexão (pareamento negado, versão diferente...).
#[derive(Debug)]
struct Rejected(String);

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "o servidor recusou: {}", self.0)
    }
}

impl std::error::Error for Rejected {}

/// Nenhum servidor achado por mDNS.
#[derive(Debug)]
struct NotFound;

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "nenhum servidor achado por mDNS; o servidor está rodando? (ou defina `server` no config.toml)",
        )
    }
}

impl std::error::Error for NotFound {}

/// O que a bandeja vê e faz com o cliente.
pub struct Control {
    pub status: watch::Sender<Status>,
    pub paused: watch::Sender<bool>,
    /// Derruba a conexão atual e procura de novo (depois de esquecer o servidor).
    pub reconnect: Notify,
    /// Servidor a usar: `auto` (mDNS) ou `IP[:porta]`. A janela muda na hora.
    pub server: watch::Sender<String>,
    name: String,
    /// Tempo de ida e volta até o servidor.
    latency: crate::proto::Latency,
    /// Histórico e teste da rede.
    net: crate::net::NetStats,
    /// Telas deste computador, pelo EIS.
    screens: std::sync::Mutex<Vec<crate::proto::Rect>>,
    /// Mostrar a tela deste computador no servidor (config.toml).
    share_screen: bool,
    /// Usar o som e o microfone do servidor (config.toml).
    share_audio: bool,
    /// O som e o microfone estão prontos (pactl e GStreamer).
    audio_ready: std::sync::atomic::AtomicBool,
    /// A tela está pronta para ser mostrada (portal e GStreamer ok).
    screen_ready: std::sync::atomic::AtomicBool,
    /// A disposição do servidor sem tela, quando conectado a um que tem.
    layout: std::sync::Mutex<Option<crate::proto::HubLayout>>,
    /// Disposição mudada na janela, esperando ir ao servidor.
    layout_send: std::sync::Mutex<Option<crate::proto::HubLayout>>,
    layout_notify: Notify,
    /// O teclado e o mouse do servidor estão neste computador agora.
    focus_here: std::sync::atomic::AtomicBool,
    /// O servidor respondeu que não tem som (nesta conexão).
    server_no_audio: Arc<std::sync::atomic::AtomicBool>,
    /// Windows: o ajudante da tela de senha (sem clipboard, sem parear, conecta mesmo com a
    /// sessão bloqueada).
    logon: std::sync::atomic::AtomicBool,
    /// Pedir o movimento do mouse por UDP (config.toml; a janela muda).
    mouse_udp: std::sync::atomic::AtomicBool,
    /// Os movimentos estão chegando por UDP nesta conexão.
    udp_active: Arc<std::sync::atomic::AtomicBool>,
}

impl Control {
    pub fn new(cfg: &ClientConfig) -> Arc<Self> {
        Arc::new(Self {
            status: watch::Sender::new(Status::Starting),
            paused: watch::Sender::new(false),
            reconnect: Notify::new(),
            server: watch::Sender::new(cfg.server.clone()),
            name: cfg.name.clone().unwrap_or_else(config::hostname),
            latency: Default::default(),
            net: Default::default(),
            screens: std::sync::Mutex::new(Vec::new()),
            share_screen: cfg.share_screen,
            share_audio: cfg.share_audio,
            audio_ready: Default::default(),
            screen_ready: Default::default(),
            layout: Default::default(),
            layout_send: Default::default(),
            layout_notify: Notify::new(),
            focus_here: Default::default(),
            server_no_audio: Default::default(),
            logon: Default::default(),
            mouse_udp: std::sync::atomic::AtomicBool::new(cfg.mouse_udp),
            udp_active: Default::default(),
        })
    }

    /// Esquece o servidor pareado e procura de novo.
    pub fn forget_server(&self) {
        match Peers::load().and_then(|mut p| {
            p.server = None;
            p.save()
        }) {
            Ok(()) => {
                info!("servidor esquecido");
                self.reconnect.notify_one();
            }
            Err(err) => warn!("não deu para esquecer: {err:#}"),
        }
    }

    /// Troca o servidor (`auto` ou IP), grava no config.toml e reconecta.
    pub fn set_server(&self, server: String) {
        let server = server.trim().to_owned();
        let server = if server.is_empty() {
            "auto".into()
        } else {
            server
        };
        if server != "auto" && config::parse_addr(&server).is_err() {
            warn!(%server, "endereço inválido; nada mudou");
            return;
        }
        config::update(|c| c.client.server = server.clone());
        info!(%server, "servidor mudado");
        self.server.send_replace(server);
        self.reconnect.notify_one();
    }

    /// Sai do Crab. Como serviço, para o serviço (senão o systemd o reiniciaria).
    /// Este processo é o ajudante da tela de senha (Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn set_logon(&self) {
        self.logon.store(true, Ordering::Relaxed);
    }

    /// Pode conectar agora? No Windows, só o Crab da conta que está na tela e desbloqueada; o
    /// ajudante da tela de senha, sempre (o serviço o fecha quando não precisa mais dele).
    fn on_screen(&self) -> bool {
        #[cfg(windows)]
        {
            self.logon.load(Ordering::Relaxed) || crate::winclient::session::on_screen()
        }
        #[cfg(not(windows))]
        {
            true
        }
    }

    pub fn quit(&self) -> ! {
        info!("saindo");
        #[cfg(target_os = "linux")]
        crate::audio::client::cleanup_stale();
        if cfg!(target_os = "linux") && std::env::var_os("INVOCATION_ID").is_some() {
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "stop", "crab.service"])
                .spawn();
        }
        std::process::exit(0)
    }
}

/// O cliente visto pela janela.
impl crate::service::Backend for Control {
    fn state(&self) -> crate::ipc::State {
        let server = Peers::load().ok().and_then(|p| p.server);
        let connected = matches!(*self.status.borrow(), Status::Connected { .. });
        crate::ipc::State {
            role: crate::ipc::Role::Client,
            version: env!("CARGO_PKG_VERSION").into(),
            name: self.name.clone(),
            status: self.status.borrow().clone(),
            address: self.server.borrow().clone(),
            interface: String::new(),
            local_screen: crate::proto::Rect::bounds(&self.screens.lock().unwrap()),
            peer_screen: None,
            side: crate::config::Side::Right,
            switch_key: String::new(),
            peers: server
                .into_iter()
                .map(|p| crate::ipc::PeerInfo {
                    name: p.name,
                    fingerprint: p.fingerprint,
                    connected,
                    side: None,
                    start: 0.0,
                    end: 1.0,
                    screen: None,
                    latency_ms: None,
                    stream: false,
                })
                .collect(),
            paused: *self.paused.borrow(),
            autostart: autostart_state(),
            latency_ms: if connected { self.latency.ms() } else { None },
            net: Some(crate::ipc::NetView::now(&self.net)),
            files: Some(crate::files::ipc_view()),
            share_screen: Some(crate::ipc::ShareScreen {
                on: self.share_screen,
                ready: self.screen_ready.load(std::sync::atomic::Ordering::Relaxed),
            }),
            share_audio: Some(crate::ipc::ShareScreen {
                on: self.share_audio,
                ready: self.audio_ready.load(std::sync::atomic::Ordering::Relaxed),
            }),
            screen: None,
            elevated: None,
            update_available: crate::update::state().available,
            update_status: crate::update::state().status,
            update_note: crate::update::state().note,
            server_layout: if connected {
                self.layout.lock().unwrap().clone()
            } else {
                None
            },
            focus_here: connected.then(|| self.focus_here.load(Ordering::Relaxed)),
            server_audio: (connected && self.server_no_audio.load(Ordering::Relaxed))
                .then_some(false),
            mouse_udp: Some(crate::ipc::ShareScreen {
                on: self.mouse_udp.load(Ordering::Relaxed),
                ready: connected && self.udp_active.load(Ordering::Relaxed),
            }),
        }
    }

    fn handle(&self, cmd: crate::ipc::Cmd) {
        use crate::ipc::Cmd;
        if crate::netopt::handle(&cmd, &self.net) || crate::files::handle(&cmd) {
            return;
        }
        match cmd {
            Cmd::SetPaused(p) => {
                self.paused.send_replace(p);
            }
            Cmd::Forget(_) => self.forget_server(),
            Cmd::SetServer(s) => self.set_server(s),
            Cmd::SetAutostart(on) => {
                if let Err(err) = crate::autostart::set_enabled(on) {
                    warn!("início automático: {err:#}");
                }
            }
            Cmd::Quit => self.quit(),
            Cmd::Update => crate::update::start_update(),
            Cmd::CheckUpdate => crate::update::check_now(),
            Cmd::SetMouseUdp(on) => {
                config::update(|c| c.client.mouse_udp = on);
                self.mouse_udp.store(on, Ordering::Relaxed);
                info!(on, "movimento do mouse por UDP: reconectando");
                self.reconnect.notify_one();
            }
            Cmd::SetServerLayout(layout) => {
                *self.layout_send.lock().unwrap() = Some(layout);
                self.layout_notify.notify_one();
            }
            Cmd::SetSide(_)
            | Cmd::SetSwitchKey(_)
            | Cmd::AnswerPairing(_)
            | Cmd::Elevate
            | Cmd::NetTest
            | Cmd::NetOptimize
            | Cmd::NetRestore
            | Cmd::NetReconnect
            | Cmd::SendFiles
            | Cmd::SendPaths(_)
            | Cmd::CancelTransfer
            | Cmd::SetSaveDir(_)
            | Cmd::ChooseSaveDir
            | Cmd::SetPeerSide(..)
            | Cmd::SetPeerStream(..)
            | Cmd::WatchScreen
            | Cmd::SetPeerPlace(..) => {}
            Cmd::SetShareAudio(on) => {
                config::update(|c| c.client.share_audio = on);
                info!(on, "som e microfone do servidor: reiniciando o Crab");
                if std::env::var_os("INVOCATION_ID").is_some() {
                    std::thread::spawn(|| {
                        std::thread::sleep(Duration::from_millis(500));
                        #[cfg(target_os = "linux")]
                        crate::audio::client::cleanup_stale();
                        std::process::exit(0);
                    });
                } else {
                    warn!("feche e abra o Crab para valer");
                }
            }
            Cmd::SetShareScreen(on) => {
                config::update(|c| c.client.share_screen = on);
                info!(on, "mostrar a tela no servidor: reiniciando o Crab");
                if std::env::var_os("INVOCATION_ID").is_some() {
                    // O systemd sobe de novo (Restart=always); a sessão do portal nova pede a
                    // tela (ou deixa de pedir).
                    std::thread::spawn(|| {
                        std::thread::sleep(Duration::from_millis(500));
                        std::process::exit(0);
                    });
                } else {
                    warn!("feche e abra o Crab para valer");
                }
            }
        }
    }
}

pub async fn run(control: Arc<Control>, dry_run: bool) -> Result<()> {
    let logon = control.logon.load(Ordering::Relaxed);
    if logon {
        // O ajudante da tela de senha não pareia: ninguém confirmaria o código ali.
        if Peers::load().ok().and_then(|p| p.server).is_none() {
            warn!("tela de senha: este computador não está pareado com um servidor; esperando");
            std::future::pending::<()>().await;
        }
        info!("tela de senha: ajudante conectando ao servidor");
    }
    let identity = Identity::load_or_create(&config::data_dir()?)?;
    let name = control.name.clone();

    let want_screen = control.share_screen || plat::screen::test_requested();
    let gst = want_screen && plat::screen::gstreamer_ok();
    let (injector, clipboard, capture) = if dry_run {
        warn!("dry-run: nada é injetado nem vai para o clipboard; só o log");
        let capture = (gst && plat::screen::test_requested())
            .then(|| Arc::new(plat::screen::Capture::test()));
        (Injector::dry_run(), None, capture)
    } else {
        let (injector, clipboard, capture) = open_platform(gst).await?;
        // Tela de senha: sem clipboard (nada copiado ali vai para fora, nem o contrário).
        let clipboard = if logon { None } else { clipboard };
        (injector, clipboard, capture)
    };
    control
        .screen_ready
        .store(capture.is_some(), std::sync::atomic::Ordering::Relaxed);
    let audio_ok = audio_ready(control.share_audio).await;
    control
        .audio_ready
        .store(audio_ok, std::sync::atomic::Ordering::Relaxed);
    info!(screens = ?injector.screens(), "injeção pronta");
    *control.screens.lock().unwrap() = injector.screens();
    let mut clip_changes = clipboard.as_ref().and_then(|c| c.take_changes());
    // Mensagens de arquivos para o servidor (ofertas, pedidos).
    let (files_tx, mut files_out) = mpsc::unbounded_channel();
    crate::files::set_outbox(files_tx);

    let mut paused = control.paused.subscribe();
    let mut backoff = Duration::from_millis(500);
    // Um erro igual ao anterior não vai de novo para o log (ex.: Windows desligado).
    let mut last_error = String::new();
    loop {
        if *paused.borrow_and_update() {
            info!("pausado");
            control.status.send_replace(Status::Paused);
            injector.send(Input::ReleaseAll)?;
            let _ = paused.wait_for(|p| !*p).await;
            info!("retomado");
        }
        if !matches!(*control.status.borrow(), Status::Problem(_)) {
            control.status.send_replace(Status::Searching);
        }

        // Windows com várias contas logadas: só conecta o Crab da conta que está na tela (os
        // outros derrubariam um ao outro no servidor). Troca de conta: este solta e o outro
        // assume.
        // Bloqueada (tela de senha), quem conecta é o ajudante da tela de senha.
        if !control.on_screen() {
            info!("esta conta não está na tela (ou está bloqueada): esperando");
            control.status.send_replace(Status::Searching);
            while !control.on_screen() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            info!("esta conta voltou para a tela");
        }

        let started = Instant::now();
        let result = tokio::select! {
            r = connect_once(
                &identity,
                &name,
                &injector,
                clipboard.as_deref(),
                &mut clip_changes,
                &mut files_out,
                capture.as_ref(),
                audio_ok,
                &control,
            ) => Some(r),
            _ = paused.wait_for(|p| *p) => None,
            _ = control.reconnect.notified() => None,
            _ = left_screen(&control) => None,
        };
        injector.send(Input::ReleaseAll)?;
        let Some(result) = result else {
            // Pausa ou "esquecer": volta ao começo na hora.
            control.status.send_replace(Status::Searching);
            backoff = Duration::from_millis(500);
            continue;
        };

        let mut wait = None;
        if started.elapsed() > Duration::from_secs(10) {
            last_error.clear(); // houve sessão: o próximo erro é novidade
        }
        match result {
            Ok(()) => {
                info!("o servidor encerrou a conexão");
                control.status.send_replace(Status::Searching);
                last_error.clear();
            }
            Err(err) => {
                let text = format!("{err:#}");
                if text != last_error {
                    warn!("{text}");
                    last_error = text;
                } else {
                    debug!("{text}");
                }
                if let Some(rejected) = err.downcast_ref::<Rejected>() {
                    info!("tentando de novo em {} s", AFTER_REJECT.as_secs());
                    control
                        .status
                        .send_replace(Status::Problem(format!("Recusado: {}", rejected.0)));
                    wait = Some(AFTER_REJECT);
                } else {
                    control.status.send_replace(Status::Searching);
                }
            }
        }
        // Uma sessão que durou não conta como falha seguida.
        if started.elapsed() > Duration::from_secs(10) {
            backoff = Duration::from_millis(500);
        }
        tokio::select! {
            _ = tokio::time::sleep(wait.unwrap_or(backoff)) => {}
            _ = control.reconnect.notified() => {}
            _ = paused.wait_for(|p| *p) => {}
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

type Opened = (
    Injector,
    Option<Arc<TextClipboard>>,
    Option<Arc<plat::screen::Capture>>,
);

/// Linux: a sessão do portal (teclado, mouse, clipboard e, se pedida, a tela).
#[cfg(target_os = "linux")]
async fn open_platform(gst: bool) -> Result<Opened> {
    let mut portal = PortalSession::open(gst && !plat::screen::test_requested()).await?;
    let capture = if plat::screen::test_requested() && gst {
        Some(Arc::new(plat::screen::Capture::test()))
    } else {
        portal.capture.take().map(Arc::new)
    };
    let mut injector = Injector::start(portal.connect_eis().await?).await?;
    timeout(Duration::from_secs(5), injector.wait_ready())
        .await
        .context("nenhum teclado do EIS ficou pronto")??;
    let clipboard = if portal.clipboard_enabled {
        Some(Arc::new(
            TextClipboard::start(portal.clipboard, portal.session.clone()).await?,
        ))
    } else {
        warn!("o portal não liberou o clipboard; só teclado e mouse");
        None
    };
    Ok((injector, clipboard, capture))
}

/// Windows: `SendInput` e o clipboard do sistema (a tela ainda não).
#[cfg(windows)]
async fn open_platform(_gst: bool) -> Result<Opened> {
    let injector = Injector::start_windows()?;
    let clipboard = Some(Arc::new(TextClipboard::start_windows()?));
    Ok((injector, clipboard, None))
}

/// O som e o microfone do servidor estão prontos aqui?
#[cfg(target_os = "linux")]
async fn audio_ready(share_audio: bool) -> bool {
    // Dispositivos que sobraram de uma saída sem limpeza saem sempre.
    crate::audio::client::cleanup_stale();
    (share_audio || crate::audio::client::test_mode())
        && tokio::task::spawn_blocking(crate::audio::client::tools_ok)
            .await
            .unwrap_or(false)
}

#[cfg(windows)]
async fn audio_ready(share_audio: bool) -> bool {
    if share_audio {
        warn!("o som e o microfone do servidor ainda não existem no cliente Windows");
    }
    false
}

/// O endereço do servidor e um nome para mostrar.
async fn find_server(server: &str, pinned: Option<&Peer>) -> Result<(SocketAddr, String)> {
    if server != "auto" {
        let addr = config::parse_addr(server)?;
        let name = pinned.map_or_else(|| addr.ip().to_string(), |p| p.name.clone());
        return Ok((addr, name));
    }
    let found = discovery::find(
        Duration::from_secs(3),
        pinned.map(|p| p.fingerprint.clone()),
    )
    .await?;
    let Some(first) = found.first() else {
        // A busca não achou: tenta onde o servidor pareado estava da última vez.
        if let Some(p) = pinned
            && let Some(addr) = p.addr.as_deref().and_then(|a| config::parse_addr(a).ok())
        {
            debug!(%addr, "a busca na rede não achou o servidor; tentando o último endereço");
            return Ok((addr, p.name.clone()));
        }
        return Err(NotFound.into());
    };
    if pinned.is_none() && found.len() > 1 {
        let names: Vec<_> = found.iter().map(|f| f.name.as_str()).collect();
        warn!(?names, "mais de um servidor na rede; usando o primeiro");
    }
    debug!(name = %first.name, addr = %first.addr, "servidor achado");
    Ok((first.addr, first.name.clone()))
}

#[allow(clippy::too_many_arguments)]
async fn connect_once(
    identity: &Identity,
    name: &str,
    injector: &Injector,
    clipboard: Option<&TextClipboard>,
    clip_changes: &mut Option<mpsc::UnboundedReceiver<()>>,
    files_out: &mut mpsc::UnboundedReceiver<Msg>,
    capture: Option<&Arc<plat::screen::Capture>>,
    audio_ok: bool,
    control: &Control,
) -> Result<()> {
    let peers = Peers::load()?;
    let server = control.server.borrow().clone();
    let (addr, found_name) = find_server(&server, peers.server.as_ref()).await?;

    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
        .await
        .with_context(|| format!("{addr} não respondeu"))?
        .with_context(|| format!("não deu para conectar em {addr}"))?;
    tcp.set_nodelay(true)?;
    let local_ip = match tcp.local_addr()?.ip() {
        std::net::IpAddr::V4(ip) => Some(ip),
        _ => None,
    };
    let connector = tokio_rustls::TlsConnector::from(identity.client_config()?);
    let tls = timeout(CONNECT_TIMEOUT, connector.connect(tls::server_name(), tcp))
        .await
        .context("TLS demorou demais")??;
    let server_fp = tls::peer_fingerprint(tls.get_ref().1)?;
    let link = DataLink {
        addr,
        config: identity.client_config()?,
        fingerprint: server_fp.clone(),
    };
    if let Some(pinned) = &peers.server
        && pinned.fingerprint != server_fp
    {
        bail!(
            "o certificado do servidor em {addr} não é o do pareamento ({}). \
             Se o servidor foi reinstalado, rode `crab unpair` e conecte de novo",
            pinned.name
        );
    }
    let (rd, mut wr) = tokio::io::split(tls);
    let mut rd = rd;

    proto::write_msg(
        &mut wr,
        &Msg::Hello {
            version: proto::VERSION,
            name: name.to_owned(),
            screens: injector.screens(),
            mac: local_ip.and_then(netif::mac_for_local_ip),
        },
    )
    .await?;

    let mut reply = timeout(CONNECT_TIMEOUT, proto::read_msg(&mut rd))
        .await
        .context("o servidor não respondeu ao Hello")??;
    if reply == Some(Msg::PairPending) {
        let code = tls::pairing_code(&server_fp, &identity.fingerprint());
        info!("==============================================");
        info!("  Pareamento: código {code}");
        info!("  Confirme no servidor se o código for o mesmo.");
        info!("==============================================");
        control.status.send_replace(Status::Pairing {
            peer: found_name.clone(),
            code: code.clone(),
        });
        notify(
            "Crab: pareamento",
            &format!("Código {code}. Confirme no servidor se aparecer o mesmo código."),
        );
        reply = timeout(PAIRING_TIMEOUT, proto::read_msg(&mut rd))
            .await
            .context("o pareamento não foi confirmado a tempo")??;
    }
    let (server_name, features) = match reply {
        Some(Msg::Welcome { name, version }) => (name, version),
        Some(Msg::Rejected { reason }) => return Err(Rejected(reason).into()),
        other => bail!("resposta inesperada do servidor: {other:?}"),
    };
    if peers.server.is_none() {
        let mut peers = peers;
        peers.server = Some(Peer {
            name: server_name.clone(),
            fingerprint: server_fp,
            mac: None,
            side: None,
            stream: None,
            start: None,
            end: None,
            screen: None,
            addr: None,
        });
        peers.save()?;
        info!(server = %server_name, "pareado");
    }
    info!(server = %server_name, %addr, "conectado");
    // Guarda onde o servidor estava, para quando a busca na rede falhar.
    if let Ok(mut peers) = Peers::load()
        && let Some(s) = peers.server.as_mut()
        && s.addr.as_deref() != Some(&addr.to_string())
    {
        s.addr = Some(addr.to_string());
        let _ = peers.save();
    }
    // Arquivos só com servidor que entende (Crab antigo derrubaria a conexão).
    while files_out.try_recv().is_ok() {} // pedidos de antes da conexão não valem
    let files_ok = features >= proto::FILES_SINCE;
    if files_ok {
        proto::write_msg(&mut wr, &Msg::Features).await?;
        crate::files::set_peer(1, Some(&server_name));
    }
    // A tela: só com servidor que mostra.
    let capture = capture.filter(|_| features >= proto::SCREEN_SINCE);
    if let Some(c) = capture {
        proto::write_msg(
            &mut wr,
            &Msg::ScreenShare {
                width: c.size.0,
                height: c.size.1,
            },
        )
        .await?;
    }
    // A disposição do servidor sem tela: a janela mostra e muda.
    *control.layout.lock().unwrap() = None;
    control.focus_here.store(false, Ordering::Relaxed);
    control.server_no_audio.store(false, Ordering::Relaxed);
    if features >= proto::LAYOUT_SINCE {
        proto::write_msg(&mut wr, &Msg::LayoutWanted).await?;
    }
    // Movimento do mouse por UDP (escolhido nas preferências).
    control.udp_active.store(false, Ordering::Relaxed);
    if features >= proto::UDP_SINCE && control.mouse_udp.load(Ordering::Relaxed) {
        proto::write_msg(&mut wr, &Msg::UdpWanted).await?;
    }
    let (udp_tx, mut udp_moves) = mpsc::unbounded_channel::<(f64, f64)>();
    let mut udp_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut stream_task: Option<tokio::task::JoinHandle<()>> = None;
    // O som e o microfone: só com servidor que entende.
    let audio_task = (audio_ok && features >= proto::AUDIO_SINCE).then(|| {
        let link = link.clone();
        let no_audio = control.server_no_audio.clone();
        tokio::spawn(async move {
            loop {
                if let Err(err) = run_audio(&link).await {
                    if err.is::<NoAudio>() {
                        no_audio.store(true, Ordering::Relaxed);
                        info!("o servidor não tem som nem microfone: o som fica deste computador");
                        return;
                    }
                    warn!("som e microfone: {err:#}");
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        })
    });
    control.status.send_replace(Status::Connected {
        peer: server_name.clone(),
    });

    // Leitura numa task: `read_msg` não pode ser cancelado no meio.
    let (in_tx, mut incoming) = mpsc::unbounded_channel();
    let reader = tokio::spawn(async move {
        loop {
            let msg = proto::read_msg(&mut rd).await;
            let end = !matches!(msg, Ok(Some(_)));
            if in_tx.send(msg).is_err() || end {
                break;
            }
        }
    });

    // O último texto mandado ao servidor: se ele voltar, não regrava (perderia a formatação).
    let mut clip_sent: Option<String> = None;
    let mut ping = tokio::time::interval(PING_EVERY);
    let mut last_seen = Instant::now();
    let mut ping_sent: Option<Instant> = None;
    let mut pings = 0u32;
    let mut last_slow_warning: Option<Instant> = None;
    let mut last_motion: Option<Instant> = None;
    let mut last_stall_log: Option<Instant> = None;
    let mut probe = tokio::time::interval(crate::net::TEST_PING_EVERY);
    // Fora do teste o ramo fica desligado: sem isso os tiques perdidos viram rajada.
    probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let result: Result<()> = async {
        loop {
            tokio::select! {
                Some((x, y)) = udp_moves.recv() => {
                    // Fora do foco, um movimento atrasado não mexe o cursor daqui.
                    if control.focus_here.load(Ordering::Relaxed) {
                        let mut latest = (x, y);
                        while let Ok(m) = udp_moves.try_recv() {
                            latest = m;
                        }
                        apply(injector, Msg::Motion { x: latest.0, y: latest.1 })?;
                    }
                }
                _ = control.layout_notify.notified() => {
                    let layout = control.layout_send.lock().unwrap().take();
                    if let Some(layout) = layout {
                        info!("disposição nova para o servidor");
                        proto::write_msg(&mut wr, &Msg::SetLayout(layout)).await?;
                    }
                }
                first = incoming.recv() => {
                    last_seen = Instant::now();
                    // Pega também o que já chegou junto e junta os movimentos: só a posição
                    // mais nova é injetada.
                    let mut batch = Vec::new();
                    let mut next = first;
                    let mut ended = None;
                    loop {
                        match next {
                            Some(Ok(Some(msg))) => batch.push(msg),
                            Some(Ok(None)) | None => {
                                ended = Some(Ok(()));
                                break;
                            }
                            Some(Err(err)) => {
                                ended = Some(Err(err));
                                break;
                            }
                        }
                        match incoming.try_recv() {
                            Ok(m) => next = Some(m),
                            Err(_) => break,
                        }
                    }
                    // Diagnóstico: movimentos que chegaram juntos depois de uma pausa (engasgo
                    // no caminho, não no mouse).
                    let motions = batch.iter().filter(|m| matches!(m, Msg::Motion { .. })).count();
                    if motions > 0 {
                        let now = Instant::now();
                        if let Some(prev) = last_motion {
                            let gap = now.duration_since(prev);
                            if motions >= 2
                                && gap > Duration::from_millis(25)
                                && gap < Duration::from_millis(500)
                                && last_stall_log.is_none_or(|t: Instant| t.elapsed() > Duration::from_secs(2))
                            {
                                info!(
                                    pausa_ms = gap.as_millis() as u64,
                                    juntos = motions,
                                    "mouse engasgou: os movimentos chegaram atrasados e juntos"
                                );
                                last_stall_log = Some(now);
                            }
                        }
                        last_motion = Some(now);
                    }
                    for msg in proto::coalesce(batch) {
                        match msg {
                            Msg::Ping => proto::write_msg(&mut wr, &Msg::Pong).await?,
                            Msg::UdpSetup { port, key, token } => {
                                if let Some(t) = udp_task.take() {
                                    t.abort();
                                }
                                let server = SocketAddr::new(addr.ip(), port);
                                udp_task = Some(tokio::spawn(udp_receiver(
                                    server,
                                    key,
                                    token,
                                    udp_tx.clone(),
                                    control.udp_active.clone(),
                                )));
                            }
                            Msg::Layout(layout) => {
                                debug!(?layout, "disposição do servidor");
                                *control.layout.lock().unwrap() = Some(layout);
                            }
                            Msg::Pong => {
                                if let Some(sent) = ping_sent.take() {
                                    control.net.record(sent.elapsed());
                                    let avg = control.latency.record(sent.elapsed());
                                    // A média, não um ping solto; e no máximo um aviso a cada 5 min.
                                    if avg > SLOW_RTT_MS
                                        && last_slow_warning
                                            .is_none_or(|t: Instant| t.elapsed() > SLOW_WARN_EVERY)
                                    {
                                        warn!(
                                            "rede lenta até o servidor ({avg:.0} ms em média); o mouse pode travar. No Wi-Fi, veja a economia de energia da placa"
                                        );
                                        last_slow_warning = Some(Instant::now());
                                    } else if pings % 15 == 1 {
                                        debug!("tempo de ida e volta: {avg:.1} ms em média");
                                    }
                                }
                            }
                            Msg::Clipboard { text } => {
                                if clip_sent.as_deref() == Some(text.as_str()) {
                                    debug!("clipboard do servidor igual ao copiado aqui: ignorado");
                                } else if let Some(clipboard) = clipboard {
                                    debug!(bytes = text.len(), "clipboard do servidor");
                                    clip_sent = None;
                                    clipboard.write(text).await?;
                                }
                            }
                            Msg::FilesOffer { id, names, total } => {
                                crate::files::offer_remote(1, id, names, total);
                            }
                            Msg::PasteFiles { id } => {
                                let link = link.clone();
                                tokio::spawn(async move {
                                    crate::files::fetch(id, |sends| link.open(id, sends)).await;
                                });
                            }
                            Msg::StreamWanted { quality } => {
                                if let Some(old) = stream_task.take() {
                                    old.abort();
                                }
                                if let (Some(c), true) = (capture, quality > 0) {
                                    let (c, link) = (c.clone(), link.clone());
                                    stream_task = Some(tokio::spawn(async move {
                                        if let Err(err) = send_screen(c, link, quality).await {
                                            warn!("tela: {err:#}");
                                        }
                                    }));
                                }
                            }
                            Msg::Pull { id } => {
                                let link = link.clone();
                                tokio::spawn(async move {
                                    crate::files::push(id, |sends| link.open(id, sends)).await;
                                });
                            }
                            other => {
                                match other {
                                    Msg::Enter { .. } => control.focus_here.store(true, Ordering::Relaxed),
                                    Msg::Leave => control.focus_here.store(false, Ordering::Relaxed),
                                    _ => {}
                                }
                                apply(injector, other)?
                            }
                        }
                    }
                    if let Some(end) = ended {
                        return end;
                    }
                }
                Some(()) = async {
                    match clip_changes.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(clipboard) = clipboard {
                        // Arquivos copiados: vai só a oferta (o servidor decide o Ctrl+V).
                        let files = if files_ok {
                            clipboard.read_files().await.unwrap_or_else(|err| {
                                warn!(%err, "não deu para ler os arquivos copiados");
                                Vec::new()
                            })
                        } else {
                            Vec::new()
                        };
                        if !files.is_empty() {
                            let msg = tokio::task::spawn_blocking(move || crate::files::offer_local(files)).await?;
                            proto::write_msg(&mut wr, &msg).await?;
                        } else { match clipboard.read().await {
                            Ok(Some(text)) if !text.is_empty() => {
                                let text = proto::clip_text(&text).to_owned();
                                debug!(bytes = text.len(), "clipboard para o servidor");
                                clip_sent = Some(text.clone());
                                proto::write_msg(&mut wr, &Msg::Clipboard { text }).await?;
                            }
                            Ok(_) => {}
                            Err(err) => warn!(%err, "não deu para ler o clipboard"),
                        } }
                    }
                }
                Some(msg) = files_out.recv() => {
                    proto::write_msg(&mut wr, &msg).await?;
                }
                _ = ping.tick() => {
                    if last_seen.elapsed() > DEAD_AFTER {
                        bail!("o servidor parou de responder");
                    }
                    if ping_sent.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
                        proto::write_msg(&mut wr, &Msg::Ping).await?;
                        ping_sent = Some(Instant::now());
                        pings = pings.wrapping_add(1);
                    }
                }
                // Teste de rede: um ping a cada 50 ms (um por vez).
                _ = probe.tick(), if control.net.testing() && ping_sent.is_none() => {
                    proto::write_msg(&mut wr, &Msg::Ping).await?;
                    ping_sent = Some(Instant::now());
                }
            }
        }
    }
    .await;
    reader.abort();
    if let Some(t) = stream_task.take() {
        t.abort();
    }
    if let Some(t) = udp_task.take() {
        t.abort();
    }
    control.udp_active.store(false, Ordering::Relaxed);
    if let Some(t) = audio_task {
        t.abort();
    }
    control.latency.clear();
    control.net.cancel_test();
    crate::files::set_peer(1, None);
    result
}

/// Como abrir uma conexão de dados (arquivos) com o servidor da sessão.
#[derive(Clone)]
struct DataLink {
    addr: SocketAddr,
    config: Arc<rustls::ClientConfig>,
    fingerprint: String,
}

impl DataLink {
    async fn open(
        &self,
        offer: u64,
        client_sends: bool,
    ) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(self.addr))
            .await
            .context("o servidor não respondeu")??;
        tcp.set_nodelay(true)?;
        let connector = tokio_rustls::TlsConnector::from(self.config.clone());
        let mut tls = timeout(CONNECT_TIMEOUT, connector.connect(tls::server_name(), tcp))
            .await
            .context("TLS demorou demais")??;
        anyhow::ensure!(
            tls::peer_fingerprint(tls.get_ref().1)? == self.fingerprint,
            "o certificado do servidor mudou"
        );
        proto::write_msg(
            &mut tls,
            &Msg::DataOpen {
                offer,
                client_sends,
            },
        )
        .await?;
        Ok(tls)
    }

    /// A conexão de áudio (o som vai, o microfone vem).
    #[cfg_attr(windows, allow(dead_code))] // o áudio do cliente ainda é só Linux
    async fn open_audio(&self) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(self.addr))
            .await
            .context("o servidor não respondeu")??;
        tcp.set_nodelay(true)?;
        let connector = tokio_rustls::TlsConnector::from(self.config.clone());
        let mut tls = timeout(CONNECT_TIMEOUT, connector.connect(tls::server_name(), tcp))
            .await
            .context("TLS demorou demais")??;
        anyhow::ensure!(
            tls::peer_fingerprint(tls.get_ref().1)? == self.fingerprint,
            "o certificado do servidor mudou"
        );
        proto::write_msg(&mut tls, &Msg::AudioOpen).await?;
        Ok(tls)
    }

    /// A conexão da tela (só quadros, deste lado para o servidor).
    async fn open_stream(&self) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(self.addr))
            .await
            .context("o servidor não respondeu")??;
        tcp.set_nodelay(true)?;
        let connector = tokio_rustls::TlsConnector::from(self.config.clone());
        let mut tls = timeout(CONNECT_TIMEOUT, connector.connect(tls::server_name(), tcp))
            .await
            .context("TLS demorou demais")??;
        anyhow::ensure!(
            tls::peer_fingerprint(tls.get_ref().1)? == self.fingerprint,
            "o certificado do servidor mudou"
        );
        proto::write_msg(&mut tls, &Msg::StreamOpen).await?;
        Ok(tls)
    }
}

/// O som e o microfone com o servidor, até a conexão cair (ou a task ser abortada: aí os
/// dispositivos "Crab" saem e os padrões de antes voltam).
#[cfg(windows)]
async fn run_audio(_link: &DataLink) -> Result<()> {
    std::future::pending().await
}

/// O servidor respondeu que não tem som (servidor sem tela no Linux): não tenta de novo.
#[derive(Debug)]
struct NoAudio;

impl std::fmt::Display for NoAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("o servidor não tem som")
    }
}

impl std::error::Error for NoAudio {}

#[cfg(target_os = "linux")]
async fn run_audio(link: &DataLink) -> Result<()> {
    use crate::audio::client;
    // A conexão antes dos dispositivos: se o servidor não tiver som, nada é criado (cada
    // saída criada e removida aparece como aviso de dispositivo de som na tela).
    let conn = link.open_audio().await?;
    let (mut rd, mut wr) = tokio::io::split(conn);
    let first = match timeout(Duration::from_millis(400), proto::read_msg(&mut rd)).await {
        Ok(Ok(Some(Msg::AudioUnavailable))) => return Err(NoAudio.into()),
        Ok(Ok(Some(m))) => Some(m),
        Ok(Ok(None)) => bail!("o servidor fechou a conexão de áudio"),
        Ok(Err(err)) => return Err(err),
        Err(_) => None,
    };
    let _devices = if client::test_mode() {
        None
    } else {
        Some(tokio::task::spawn_blocking(client::Devices::create).await??)
    };
    let mut received = 0usize;
    let (_cap, mut chunks) = client::capture()?;
    let (_play, mut mic) = client::playback()?;
    if let Some(Msg::Audio { data }) = first {
        client::write_mic(&mut mic, &data).await?;
    }
    let reader = async {
        loop {
            match timeout(Duration::from_secs(30), proto::read_msg(&mut rd)).await {
                Ok(Ok(Some(Msg::Audio { data }))) => {
                    received += 1;
                    if received == 1 || received.is_multiple_of(250) {
                        // 250 pedaços = 5 s de microfone.
                        info!(pedaços = received, "microfone do servidor chegando");
                    }
                    client::write_mic(&mut mic, &data).await?
                }
                Ok(Ok(Some(_))) => {}
                Ok(Ok(None)) => return Ok(()),
                Ok(Err(err)) => return Err(err),
                Err(_) => bail!("o servidor parou de mandar o microfone"),
            }
        }
    };
    let writer = async {
        while let Some(data) = chunks.recv().await {
            timeout(
                Duration::from_secs(5),
                proto::write_msg(&mut wr, &Msg::Audio { data }),
            )
            .await
            .context("o servidor parou de receber o som")??;
        }
        bail!("a captura do som parou")
    };
    tokio::select! {
        r = reader => r,
        r = writer => r,
    }
}

/// Manda a tela ao servidor até ele pedir para parar (a task é abortada).
async fn send_screen(
    capture: Arc<plat::screen::Capture>,
    link: DataLink,
    quality: u8,
) -> Result<()> {
    let mut running = capture.start(quality).await?;
    let mut conn = link.open_stream().await?;
    loop {
        running
            .frames
            .changed()
            .await
            .context("o GStreamer parou")?;
        let Some(jpeg) = running.frames.borrow_and_update().clone() else {
            continue;
        };
        // Um quadro por vez: com a rede lenta, os do meio ficam para trás (só o mais novo vai).
        timeout(
            Duration::from_secs(10),
            proto::write_msg(
                &mut conn,
                &Msg::Frame {
                    jpeg: jpeg.to_vec(),
                },
            ),
        )
        .await
        .context("o servidor parou de receber a tela")??;
    }
}

fn apply(injector: &Injector, msg: Msg) -> Result<()> {
    let input = match msg {
        Msg::Enter { x, y } => {
            debug!(x, y, "foco chegou");
            Input::MoveTo { x, y }
        }
        Msg::Leave => {
            debug!("foco saiu");
            Input::ReleaseAll
        }
        Msg::Key { code, pressed } => {
            tracing::trace!(code, pressed, "tecla");
            Input::Key { code, pressed }
        }
        Msg::Button { code, pressed } => Input::Button { code, pressed },
        Msg::Motion { x, y } => Input::MoveTo { x, y },
        Msg::Scroll { dx, dy } => Input::Scroll { dx, dy },
        other => {
            debug!(?other, "mensagem ignorada");
            return Ok(());
        }
    };
    injector.send(input)
}

/// Notificação na área de trabalho. Como serviço, o cliente não tem terminal para mostrar o
/// código de pareamento.
#[cfg(windows)]
pub fn notify(title: &str, body: &str) {
    info!("{title}: {body}");
}

#[cfg(target_os = "linux")]
pub fn notify(title: &str, body: &str) {
    let icon = crate::linux::tray::icon_path().unwrap_or_else(|| "input-keyboard".into());
    let spawned = std::process::Command::new("notify-send")
        .args(["--app-name=Crab", "--expire-time=120000"])
        .arg(format!("--icon={icon}"))
        .arg(title)
        .arg(body)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Ok(mut child) = spawned {
        // Não deixa processo zumbi.
        std::thread::spawn(move || child.wait());
    }
}

/// O início automático, como a janela mostra (`None`: não instalado).
#[cfg(target_os = "linux")]
fn autostart_state() -> Option<bool> {
    crate::autostart::enabled_cached()
}

#[cfg(windows)]
fn autostart_state() -> Option<bool> {
    crate::autostart::enabled_cached()
}

/// Termina quando a conta deste processo sai da tela (outra conta do Windows assumiu, ou a
/// sessão foi bloqueada e a tela de senha está à frente).
async fn left_screen(control: &Control) {
    if cfg!(not(windows)) {
        return std::future::pending().await;
    }
    while control.on_screen() {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    info!("esta conta saiu da tela (outra conta ou tela de senha): desconectando");
}

/// Recebe o movimento do mouse por UDP: manda o "olá" ao servidor a cada segundo (abre o caminho
/// no firewall daqui e diz quantos movimentos chegaram) e entrega só os movimentos novos e com
/// assinatura válida.
async fn udp_receiver(
    server: SocketAddr,
    key: Vec<u8>,
    token: u64,
    out: mpsc::UnboundedSender<(f64, f64)>,
    active: Arc<std::sync::atomic::AtomicBool>,
) {
    let local: SocketAddr = if server.is_ipv4() {
        "0.0.0.0:0".parse().unwrap()
    } else {
        "[::]:0".parse().unwrap()
    };
    let socket = match tokio::net::UdpSocket::bind(local).await {
        Ok(s) => s,
        Err(err) => {
            warn!("movimento por UDP: não deu para abrir a porta ({err}); fica pelo TCP");
            return;
        }
    };
    if let Err(err) = socket.connect(server).await {
        warn!("movimento por UDP: {err}; fica pelo TCP");
        return;
    }
    let key = crate::udp::key(&key);
    let mut hello = tokio::time::interval(Duration::from_secs(1));
    let (mut hello_seq, mut last_seq, mut received) = (0u64, 0u64, 0u64);
    let mut buf = [0u8; 512];
    // Diagnóstico a cada 10 s: movimentos perdidos e a maior pausa no meio de um movimento.
    let (mut lost, mut worst, mut last_at) = (0u64, Duration::ZERO, None::<Instant>);
    let mut report = Instant::now();
    loop {
        tokio::select! {
            _ = hello.tick() => {
                hello_seq += 1;
                let pkt = crate::udp::Packet::hello(token, hello_seq, received).seal(&key);
                let _ = socket.send(&pkt).await;
            }
            r = socket.recv(&mut buf) => {
                let Ok(n) = r else { continue };
                let Some(pkt) = crate::udp::open(&buf[..n], &key) else { continue };
                if pkt.token != token || pkt.kind != crate::udp::KIND_MOTION || pkt.seq <= last_seq {
                    continue; // de outra sessão, repetido ou atrasado
                }
                if last_seq > 0 {
                    lost += pkt.seq - last_seq - 1;
                }
                let now = Instant::now();
                if let Some(prev) = last_at {
                    let gap = now - prev;
                    // Pausa maior que um quarto de segundo é a mão parada, não a rede.
                    if gap < Duration::from_millis(250) {
                        worst = worst.max(gap);
                    }
                }
                last_at = Some(now);
                if report.elapsed() > Duration::from_secs(10) {
                    if lost > 0 || worst > Duration::from_millis(40) {
                        info!(
                            perdidos = lost,
                            maior_pausa_ms = worst.as_millis() as u64,
                            "mouse por UDP nos últimos 10 s"
                        );
                    }
                    (lost, worst, report) = (0, Duration::ZERO, now);
                }
                last_seq = pkt.seq;
                received += 1;
                if received == 1 {
                    info!(%server, "movimento do mouse chegando por UDP");
                    active.store(true, Ordering::Relaxed);
                }
                if out.send(pkt.xy()).is_err() {
                    return;
                }
            }
        }
    }
}
