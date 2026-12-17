//! Servidor: onde ficam o teclado e o mouse físicos.
//!
//! A parte de rede é igual em todo sistema. O que muda por sistema fica atrás de [`Platform`]:
//! a captura (que manda eventos pelo canal), o clipboard e a pergunta de pareamento.

#[cfg_attr(not(windows), allow(dead_code))] // usado pelo hook do Windows
pub mod focus;

#[cfg(windows)]
pub mod admin;
#[cfg(not(windows))]
pub mod demo;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod windows;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot, watch},
    time::timeout,
};
use tracing::{debug, info, warn};

use crate::{
    brand::Status,
    config::{self, Peer, Peers, ServerConfig, Side},
    discovery,
    ipc::{self, Cmd},
    netif,
    proto::{self, Msg, Rect},
    tls::{self, Identity},
};

/// Tela usada quando o cliente não informa a sua.
const DEFAULT_SCREEN: Rect = Rect {
    x: 0,
    y: 0,
    width: 1920,
    height: 1080,
};
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);
const PING_EVERY: Duration = Duration::from_secs(2);
const DEAD_AFTER: Duration = Duration::from_secs(7);
/// Um envio que demora mais que isso derruba a sessão: com a rede empacada, o foco não pode
/// ficar preso no cliente (o teclado do Windows ficaria engolido).
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// No máximo um envio de movimento a cada 4 ms (250 por segundo): um mouse de 1000 Hz não vira
/// 1000 pacotes por segundo no Wi-Fi. Teclas e cliques não esperam.
const MOTION_EVERY: Duration = Duration::from_millis(4);
/// Buffer de envio pequeno: com a rede lenta, os movimentos velhos ficam no canal (onde se
/// juntam) em vez de fazer fila no kernel.
const SEND_BUFFER: usize = 32 * 1024;

pub trait Platform: Send + Sync + 'static {
    /// Um cliente começou a sessão (`Some`, com a tela dele) ou saiu (`None`).
    fn set_client(&self, screen: Option<Rect>);
    /// Texto do clipboard que veio do cliente.
    fn set_clipboard(&self, text: String);
    /// Pergunta ao usuário se aceita o pareamento. Pode bloquear.
    fn confirm_pairing(&self, name: &str, code: &str) -> bool;
    /// A janela respondeu ao pareamento: fecha a pergunta de [`Self::confirm_pairing`].
    fn dismiss_pairing(&self, _accept: bool) {}
}

/// O que a interface (bandeja e janela) vê e faz com o servidor em execução.
pub struct Control {
    status: watch::Sender<Status>,
    /// Onde o servidor escuta, para o texto "esperando".
    addr: Mutex<String>,
    /// Placa de rede usada.
    interface: Mutex<String>,
    name: Mutex<String>,
    /// Lado do cliente e tecla de troca em uso (a interface muda na hora).
    side: Mutex<Side>,
    switch_key: Mutex<String>,
    /// Sessão atual: id, nome e impressão digital do cliente, e como encerrá-la.
    current: Mutex<Option<Current>>,
    /// Resposta da janela ao pareamento em andamento.
    pair_answer: Mutex<Option<oneshot::Sender<bool>>>,
    /// Tempo de ida e volta até o cliente.
    latency: proto::Latency,
    /// Histórico e teste da rede.
    net: crate::net::NetStats,
}

struct Current {
    id: u64,
    name: String,
    fingerprint: String,
    screen: Rect,
    cancel: oneshot::Sender<()>,
}

impl Control {
    pub fn new(cfg: &ServerConfig) -> Arc<Self> {
        Arc::new(Self {
            status: watch::Sender::new(Status::Starting),
            addr: Mutex::new(String::new()),
            interface: Mutex::new(String::new()),
            name: Mutex::new(cfg.name.clone().unwrap_or_else(config::hostname)),
            side: Mutex::new(cfg.client_side),
            switch_key: Mutex::new(cfg.switch_key.clone()),
            current: Mutex::new(None),
            pair_answer: Mutex::new(None),
            latency: Default::default(),
            net: Default::default(),
        })
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    #[cfg_attr(not(windows), allow(dead_code))] // a bandeja do servidor é só do Windows
    pub fn side(&self) -> Side {
        *self.side.lock().unwrap()
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn switch_key(&self) -> String {
        self.switch_key.lock().unwrap().clone()
    }

    /// Muda o lado do cliente na hora e grava no config.toml.
    pub fn set_side(&self, side: Side) {
        *self.side.lock().unwrap() = side;
        #[cfg(windows)]
        windows::set_side(side);
        config::update(|c| c.server.client_side = side);
        info!(?side, "lado do cliente mudado");
    }

    /// Muda a tecla de troca na hora e grava no config.toml. `false` se o nome não existir.
    pub fn set_switch_key(&self, name: &str) -> bool {
        if crate::keymap::switch_key(name).is_none() {
            return false;
        }
        #[cfg(windows)]
        windows::set_switch_key(name);
        *self.switch_key.lock().unwrap() = name.to_owned();
        config::update(|c| c.server.switch_key = name.to_owned());
        info!(key = %name, "tecla de troca mudada");
        true
    }

    /// Esquece um cliente pareado. Se ele estiver conectado, a sessão cai na hora.
    pub fn forget(&self, fingerprint: &str) -> Result<()> {
        let mut peers = Peers::load()?;
        peers.clients.retain(|p| p.fingerprint != fingerprint);
        peers.save()?;
        let mut current = self.current.lock().unwrap();
        if current
            .as_ref()
            .is_some_and(|c| c.fingerprint == fingerprint)
            && let Some(c) = current.take()
        {
            info!(name = %c.name, "pareamento esquecido; encerrando a sessão");
            let _ = c.cancel.send(());
        }
        drop(current);
        self.idle();
        Ok(())
    }

    /// Mostra "conectado" se houver sessão, senão "esperando".
    fn idle(&self) {
        let status = match self.current.lock().unwrap().as_ref() {
            Some(c) => Status::Connected {
                peer: c.name.clone(),
            },
            None => Status::Waiting {
                addr: self.addr.lock().unwrap().clone(),
            },
        };
        self.status.send_replace(status);
    }
}

struct Server {
    platform: Arc<dyn Platform>,
    control: Arc<Control>,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<Msg>>,
    identity: Identity,
    name: String,
    pairing: tokio::sync::Mutex<()>,
    session: AtomicU64,
}

/// Escuta na placa da LAN, anuncia por mDNS e atende um cliente por vez.
pub async fn serve(
    cfg: &ServerConfig,
    platform: Arc<dyn Platform>,
    events: mpsc::UnboundedReceiver<Msg>,
    control: Arc<Control>,
) -> Result<()> {
    let iface = netif::choose(&cfg.bind)?;
    let identity = Identity::load_or_create(&config::data_dir()?)?;
    let name = cfg.name.clone().unwrap_or_else(config::hostname);
    let fingerprint = identity.fingerprint();

    *control.addr.lock().unwrap() = format!("{}:{}", iface.ip, cfg.port);
    *control.interface.lock().unwrap() = iface.name.clone();
    *control.name.lock().unwrap() = name.clone();

    let acceptor = tokio_rustls::TlsAcceptor::from(identity.server_config()?);
    let server = Arc::new(Server {
        platform,
        control: control.clone(),
        events: tokio::sync::Mutex::new(events),
        identity,
        name: name.clone(),
        pairing: tokio::sync::Mutex::new(()),
        session: AtomicU64::new(0),
    });

    // Com mais de uma conta do Windows aberta (troca rápida de usuário), só o Crab da conta que
    // está na tela atende o Fedora; o das outras solta a porta e espera a vez.
    let mut waiting_logged = false;
    let mut bind_failures = 0u32;
    loop {
        if !session_active() {
            if !waiting_logged {
                info!("outra conta do Windows está na tela; o Crab desta espera a vez");
                waiting_logged = true;
            }
            control.status.send_replace(Status::Paused);
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        waiting_logged = false;
        // A conta que saiu da tela pode demorar um instante para soltar a porta.
        let listener = match TcpListener::bind((iface.ip, cfg.port)).await {
            Ok(l) => l,
            Err(err) => {
                if session_active() && !other_sessions_possible() {
                    return Err(err).with_context(|| {
                        format!("não deu para escutar em {}:{}", iface.ip, cfg.port)
                    });
                }
                bind_failures += 1;
                if bind_failures == 10 {
                    warn!(
                        "não deu para escutar em {}:{} ({err}); o Crab de outra conta do Windows ainda está com a porta? Tentando de novo",
                        iface.ip, cfg.port
                    );
                } else {
                    debug!(%err, "porta ainda ocupada; tentando de novo");
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        bind_failures = 0;
        info!(
            "servidor \"{name}\" em {}:{} (placa {}), certificado {}",
            iface.ip,
            cfg.port,
            iface.name,
            tls::short(&fingerprint)
        );
        let announce = discovery::announce(&name, iface.ip, cfg.port, &fingerprint)
            .inspect_err(|err| warn!(%err, "sem mDNS; o cliente vai precisar do IP no config.toml"))
            .ok();
        control.idle();

        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (tcp, peer) = accepted?;
                    let server = server.clone();
                    let acceptor = acceptor.clone();
                    tokio::spawn(async move {
                        if let Err(err) = server.handle(tcp, acceptor).await {
                            warn!(%peer, "conexão encerrada: {err:#}");
                        }
                    });
                }
                _ = tokio::time::sleep(Duration::from_secs(1)) => {
                    if !session_active() {
                        break;
                    }
                }
            }
        }
        // Esta conta saiu da tela: larga a porta e o Fedora (que reconecta na conta nova).
        info!("esta conta do Windows saiu da tela; o Crab dela solta o Fedora");
        drop(listener);
        drop(announce);
        if let Some(current) = control.current.lock().unwrap().take() {
            let _ = current.cancel.send(());
        }
    }
}

/// A conta deste processo é a que está na tela (console)?
#[cfg(windows)]
fn session_active() -> bool {
    use ::windows::Win32::System::{
        RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId},
        Threading::GetCurrentProcessId,
    };
    // SAFETY: consultas simples sobre este processo e a sessão do console.
    unsafe {
        let mut mine = 0u32;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut mine).is_err() {
            return true;
        }
        let console = WTSGetActiveConsoleSessionId();
        // 0xFFFFFFFF: trocando de sessão agora; por acesso remoto também conta como ativa.
        console == u32::MAX
            || console == mine
            || std::env::var_os("SESSIONNAME")
                .is_some_and(|n| n.to_string_lossy().starts_with("RDP"))
    }
}

#[cfg(not(windows))]
fn session_active() -> bool {
    true
}

/// A porta pode estar com o Crab de outra conta (só no Windows).
fn other_sessions_possible() -> bool {
    cfg!(windows)
}

impl Server {
    async fn handle(&self, tcp: TcpStream, acceptor: tokio_rustls::TlsAcceptor) -> Result<()> {
        tcp.set_nodelay(true)?;
        let peer_addr = tcp.peer_addr()?;
        let mut tls = timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp))
            .await
            .context("TLS demorou demais")??;
        let fingerprint = tls::peer_fingerprint(tls.get_ref().1)?;

        let hello = timeout(HANDSHAKE_TIMEOUT, proto::read_msg(&mut tls))
            .await
            .context("o cliente não mandou Hello")??;
        // Conexão de dados (arquivos): só de quem já está pareado.
        if let Some(Msg::DataOpen {
            offer,
            client_sends,
        }) = hello
        {
            if Peers::load()?.client(&fingerprint).is_none() {
                bail!("conexão de dados de um computador não pareado");
            }
            debug!(%peer_addr, client_sends, "conexão de dados");
            return crate::files::serve_data(&mut tls, offer, client_sends).await;
        }
        // Buffer de envio pequeno só na conexão do teclado e do mouse.
        let _ = socket2::SockRef::from(tls.get_ref().0).set_send_buffer_size(SEND_BUFFER);
        let (rd, mut wr) = tokio::io::split(tls);
        let Some(Msg::Hello {
            version,
            name,
            screens,
            mac,
        }) = hello
        else {
            bail!("a primeira mensagem não foi Hello");
        };
        if version != proto::VERSION {
            let reason = format!(
                "versão do protocolo diferente: servidor {}, cliente {version}",
                proto::VERSION
            );
            proto::write_msg(
                &mut wr,
                &Msg::Rejected {
                    reason: reason.clone(),
                },
            )
            .await?;
            bail!(reason);
        }

        // Lido do disco a cada conexão: a interface pode ter esquecido alguém.
        let known = Peers::load()?.client(&fingerprint).is_some();
        if !known {
            self.pair(&mut wr, &name, &fingerprint, mac).await?;
        }
        proto::write_msg(
            &mut wr,
            &Msg::Welcome {
                version: proto::FEATURES,
                name: self.name.clone(),
            },
        )
        .await?;

        let screen = Rect::bounds(&screens).unwrap_or(DEFAULT_SCREEN);
        info!(%name, %peer_addr, ?screen, "cliente conectado");
        let id = self.session.fetch_add(1, Ordering::SeqCst) + 1;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let old = self.control.current.lock().unwrap().replace(Current {
            id,
            name: name.clone(),
            fingerprint,
            screen,
            cancel: cancel_tx,
        });
        if let Some(old) = old {
            debug!("encerrando a sessão anterior");
            let _ = old.cancel.send(());
        }
        self.control.idle();

        let result = self.session(id, &name, rd, wr, screen, cancel_rx).await;
        info!(%name, "cliente saiu");
        {
            let mut current = self.control.current.lock().unwrap();
            if current.as_ref().is_some_and(|c| c.id == id) {
                *current = None;
            }
        }
        self.control.idle();
        result
    }

    async fn pair<W: tokio::io::AsyncWrite + Unpin>(
        &self,
        wr: &mut W,
        name: &str,
        fingerprint: &str,
        mac: Option<[u8; 6]>,
    ) -> Result<()> {
        let Ok(_guard) = self.pairing.try_lock() else {
            let reason = "outro pareamento em andamento".to_owned();
            proto::write_msg(
                wr,
                &Msg::Rejected {
                    reason: reason.clone(),
                },
            )
            .await?;
            bail!(reason);
        };
        proto::write_msg(wr, &Msg::PairPending).await?;
        let code = tls::pairing_code(&self.identity.fingerprint(), fingerprint);
        info!(%name, %code, "pedido de pareamento");
        self.control.status.send_replace(Status::Pairing {
            peer: name.to_owned(),
            code: code.clone(),
        });

        // Responde quem vier primeiro: a pergunta do sistema ou a janela do Crab.
        let (answer_tx, answer_rx) = oneshot::channel();
        *self.control.pair_answer.lock().unwrap() = Some(answer_tx);
        let platform = self.platform.clone();
        let (n, c) = (name.to_owned(), code.clone());
        let dialog = tokio::task::spawn_blocking(move || platform.confirm_pairing(&n, &c));
        let accepted = timeout(PAIRING_TIMEOUT, async {
            tokio::select! {
                r = dialog => r.unwrap_or(false),
                a = answer_rx => {
                    let a = a.unwrap_or(false);
                    self.platform.dismiss_pairing(a);
                    a
                }
            }
        })
        .await
        .unwrap_or(false);
        self.control.pair_answer.lock().unwrap().take();
        self.control.idle();

        if !accepted {
            let reason = "pareamento recusado no servidor".to_owned();
            proto::write_msg(
                wr,
                &Msg::Rejected {
                    reason: reason.clone(),
                },
            )
            .await?;
            bail!(reason);
        }
        let mut peers = Peers::load()?;
        peers.add_client(Peer {
            name: name.to_owned(),
            fingerprint: fingerprint.to_owned(),
            mac: mac.map(|m| {
                m.iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(":")
            }),
        });
        peers.save()?;
        info!(%name, "pareado");
        Ok(())
    }

    async fn session<R, W>(
        &self,
        id: u64,
        peer: &str,
        mut rd: R,
        mut wr: W,
        screen: Rect,
        mut cancel: oneshot::Receiver<()>,
    ) -> Result<()>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin,
    {
        // A sessão anterior solta o canal ao terminar.
        let mut events = self.events.lock().await;
        if self.session.load(Ordering::SeqCst) != id {
            return Ok(()); // uma sessão mais nova já chegou
        }
        while events.try_recv().is_ok() {} // descarta o que ficou da sessão anterior
        // Se o foco estava no cliente anterior, volta para o servidor antes.
        self.platform.set_client(None);
        self.platform.set_client(Some(screen));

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

        let mut ping = tokio::time::interval(PING_EVERY);
        let mut last_seen = Instant::now();
        let mut last_motion = Instant::now() - MOTION_EVERY;
        let mut ping_sent: Option<Instant> = None;
        let mut probe = tokio::time::interval(crate::net::TEST_PING_EVERY);
        // Fora do teste o ramo fica desligado: sem isso os tiques perdidos viram rajada.
        probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        self.control.latency.clear();
        let result: Result<()> = async {
            loop {
                tokio::select! {
                    ev = events.recv() => match ev {
                        Some(first) => {
                            let mut batch = vec![first];
                            drain(&mut events, &mut batch);
                            // Só movimento e o último envio foi agora há pouco: espera o resto
                            // dos 4 ms juntando mais (fica só a posição mais nova).
                            let only_motion = batch.iter().all(|m| matches!(m, Msg::Motion { .. }));
                            let since = last_motion.elapsed();
                            if only_motion && since < MOTION_EVERY {
                                tokio::time::sleep(MOTION_EVERY - since).await;
                                drain(&mut events, &mut batch);
                            }
                            let batch = proto::coalesce(batch);
                            if batch.iter().any(|m| matches!(m, Msg::Motion { .. })) {
                                last_motion = Instant::now();
                            }
                            timeout(WRITE_TIMEOUT, proto::write_batch(&mut wr, &batch))
                                .await
                                .context("o cliente parou de receber (envio travado)")??;
                        }
                        None => bail!("a captura parou"),
                    },
                    msg = incoming.recv() => {
                        last_seen = Instant::now();
                        match msg {
                            Some(Ok(Some(Msg::Clipboard { text }))) => {
                                debug!(bytes = text.len(), "clipboard do cliente");
                                crate::files::note_text();
                                self.platform.set_clipboard(text);
                            }
                            Some(Ok(Some(Msg::Features))) => {
                                debug!("o cliente entende arquivos");
                                crate::files::set_peer(Some(peer));
                            }
                            Some(Ok(Some(Msg::FilesOffer { id, names, total }))) => {
                                crate::files::offer_remote(id, names, total);
                            }
                            Some(Ok(Some(Msg::PasteFiles { id }))) => {
                                crate::files::spawn(crate::files::receive_here(id));
                            }
                            Some(Ok(Some(Msg::Ping))) => timeout(WRITE_TIMEOUT, proto::write_msg(&mut wr, &Msg::Pong))
                                .await
                                .context("o cliente parou de receber (envio travado)")??,
                            Some(Ok(Some(Msg::Pong))) => {
                                if let Some(sent) = ping_sent.take() {
                                    self.control.latency.record(sent.elapsed());
                                    self.control.net.record(sent.elapsed());
                                }
                            }
                            Some(Ok(Some(other))) => debug!(?other, "mensagem ignorada"),
                            Some(Ok(None)) | None => return Ok(()),
                            Some(Err(err)) => return Err(err),
                        }
                    }
                    _ = ping.tick() => {
                        if last_seen.elapsed() > DEAD_AFTER {
                            bail!("o cliente parou de responder");
                        }
                        if ping_sent.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
                            timeout(WRITE_TIMEOUT, proto::write_msg(&mut wr, &Msg::Ping))
                                .await
                                .context("o cliente parou de receber (envio travado)")??;
                            ping_sent = Some(Instant::now());
                        }
                    }
                    // Teste de rede: um ping a cada 50 ms (um por vez).
                    _ = probe.tick(), if self.control.net.testing() && ping_sent.is_none() => {
                        timeout(WRITE_TIMEOUT, proto::write_msg(&mut wr, &Msg::Ping))
                            .await
                            .context("o cliente parou de receber (envio travado)")??;
                        ping_sent = Some(Instant::now());
                    }
                    _ = &mut cancel => {
                        debug!("sessão encerrada (nova conexão ou pareamento esquecido)");
                        return Ok(());
                    }
                }
            }
        }
        .await;

        reader.abort();
        self.control.net.cancel_test();
        if self.session.load(Ordering::SeqCst) == id {
            self.platform.set_client(None);
            crate::files::set_peer(None);
        }
        result
    }
}

/// O servidor visto pela janela.
impl crate::service::Backend for Control {
    fn state(&self) -> ipc::State {
        let current = self.current.lock().unwrap();
        let peers = Peers::load()
            .map(|p| p.clients)
            .unwrap_or_default()
            .into_iter()
            .map(|p| ipc::PeerInfo {
                connected: current
                    .as_ref()
                    .is_some_and(|c| c.fingerprint == p.fingerprint),
                name: p.name,
                fingerprint: p.fingerprint,
            })
            .collect();
        ipc::State {
            role: ipc::Role::Server,
            version: env!("CARGO_PKG_VERSION").into(),
            name: self.name.lock().unwrap().clone(),
            status: self.status.borrow().clone(),
            address: self.addr.lock().unwrap().clone(),
            interface: self.interface.lock().unwrap().clone(),
            local_screen: local_screen(),
            peer_screen: current.as_ref().map(|c| c.screen),
            side: self.side(),
            switch_key: self.switch_key(),
            peers,
            paused: false,
            autostart: autostart_state(),
            latency_ms: current.as_ref().and(self.latency.ms()),
            net: Some(ipc::NetView::now(&self.net)),
            files: Some(crate::files::ipc_view()),
            elevated: elevated_state(),
            update_available: crate::update::state().available,
            update_status: crate::update::state().status,
        }
    }

    fn handle(&self, cmd: Cmd) {
        if crate::netopt::handle(&cmd, &self.net) || crate::files::handle(&cmd) {
            return;
        }
        match cmd {
            Cmd::SetSide(side) => self.set_side(side),
            Cmd::SetSwitchKey(key) => {
                self.set_switch_key(&key);
            }
            Cmd::Forget(fp) => {
                if let Err(err) = self.forget(&fp) {
                    warn!("não deu para esquecer: {err:#}");
                }
            }
            Cmd::SetAutostart(on) => {
                #[cfg(windows)]
                if let Err(err) = crate::autostart::set_enabled(on) {
                    warn!("início automático: {err:#}");
                }
                #[cfg(not(windows))]
                let _ = on;
            }
            Cmd::Quit => {
                info!("saindo pela janela");
                std::process::exit(0);
            }
            Cmd::Update => crate::update::start_update(),
            Cmd::Elevate => {
                #[cfg(windows)]
                std::thread::spawn(|| {
                    match admin::exe_path().and_then(|exe| admin::elevate_setup(&exe)) {
                        Ok(true) => admin::restart_elevated(),
                        Ok(false) => warn!("elevação recusada; o Crab segue sem privilégios"),
                        Err(err) => warn!("elevação falhou: {err:#}"),
                    }
                });
            }
            Cmd::AnswerPairing(accept) => {
                if let Some(tx) = self.pair_answer.lock().unwrap().take() {
                    let _ = tx.send(accept);
                }
            }
            Cmd::SetPaused(_)
            | Cmd::SetServer(_)
            | Cmd::NetTest
            | Cmd::NetOptimize
            | Cmd::NetRestore
            | Cmd::NetReconnect
            | Cmd::SendFiles
            | Cmd::SendPaths(_)
            | Cmd::CancelTransfer
            | Cmd::SetSaveDir(_)
            | Cmd::ChooseSaveDir => {}
        }
    }
}

#[cfg(windows)]
fn local_screen() -> Option<Rect> {
    Some(windows::screen())
}

#[cfg(not(windows))]
fn local_screen() -> Option<Rect> {
    None
}

#[cfg(windows)]
fn elevated_state() -> Option<bool> {
    Some(admin::is_elevated())
}

#[cfg(not(windows))]
fn elevated_state() -> Option<bool> {
    None
}

#[cfg(windows)]
fn autostart_state() -> Option<bool> {
    Some(crate::autostart::is_enabled())
}

#[cfg(not(windows))]
fn autostart_state() -> Option<bool> {
    None
}

/// Pega o que já está esperando no canal, sem bloquear.
fn drain(events: &mut mpsc::UnboundedReceiver<Msg>, batch: &mut Vec<Msg>) {
    while batch.len() < 1024
        && let Ok(m) = events.try_recv()
    {
        batch.push(m);
    }
}
