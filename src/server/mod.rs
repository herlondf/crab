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
    collections::BTreeMap,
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

pub use focus::{ALL, ClientId};

pub trait Platform: Send + Sync + 'static {
    /// Um cliente começou a sessão (`Some`, com a tela e o lado dele) ou saiu (`None`).
    fn set_client(&self, id: ClientId, client: Option<(Rect, Side)>);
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
    /// Lado do primeiro cliente (padrão do config.toml) e tecla de troca em uso.
    default_side: Side,
    switch_key: Mutex<String>,
    /// Clientes conectados: nome, impressão digital, tela, lado e como encerrar a sessão.
    clients: Mutex<BTreeMap<ClientId, Current>>,
    /// Resposta da janela ao pareamento em andamento.
    pair_answer: Mutex<Option<oneshot::Sender<bool>>>,
    /// Histórico e teste da rede.
    net: crate::net::NetStats,
}

struct Current {
    name: String,
    fingerprint: String,
    screen: Rect,
    side: Side,
    /// Tempo de ida e volta até este cliente.
    latency: Arc<proto::Latency>,
    cancel: oneshot::Sender<()>,
}

impl Control {
    pub fn new(cfg: &ServerConfig) -> Arc<Self> {
        Arc::new(Self {
            status: watch::Sender::new(Status::Starting),
            addr: Mutex::new(String::new()),
            interface: Mutex::new(String::new()),
            name: Mutex::new(cfg.name.clone().unwrap_or_else(config::hostname)),
            default_side: cfg.client_side,
            switch_key: Mutex::new(cfg.switch_key.clone()),
            clients: Mutex::new(BTreeMap::new()),
            pair_answer: Mutex::new(None),
            net: Default::default(),
        })
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    /// O primeiro cliente (o conectado há mais tempo, senão o primeiro pareado).
    fn first_client(&self) -> Option<(String, Side)> {
        if let Some(c) = self.clients.lock().unwrap().values().next() {
            return Some((c.fingerprint.clone(), c.side));
        }
        let peers = Peers::load().ok()?;
        let p = peers.clients.first()?;
        Some((p.fingerprint.clone(), p.side.unwrap_or(self.default_side)))
    }

    /// Lado do primeiro cliente (a bandeja mostra só esse).
    pub fn side(&self) -> Side {
        self.first_client().map_or(self.default_side, |(_, s)| s)
    }

    /// O lado de um cliente: o guardado no pareamento ou o primeiro livre (e guarda).
    fn side_for(&self, fingerprint: &str) -> Side {
        let mut peers = Peers::load().unwrap_or_default();
        if let Some(side) = peers.client(fingerprint).and_then(|p| p.side) {
            return side;
        }
        let used: Vec<Side> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .map(|c| c.side)
            .chain(
                peers
                    .clients
                    .iter()
                    .filter(|p| p.fingerprint != fingerprint)
                    .filter_map(|p| p.side),
            )
            .collect();
        let side = [
            self.default_side,
            Side::Right,
            Side::Left,
            Side::Top,
            Side::Bottom,
        ]
        .into_iter()
        .find(|s| !used.contains(s))
        .unwrap_or(self.default_side);
        if let Some(p) = peers
            .clients
            .iter_mut()
            .find(|p| p.fingerprint == fingerprint)
        {
            p.side = Some(side);
            let _ = peers.save();
        }
        side
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn switch_key(&self) -> String {
        self.switch_key.lock().unwrap().clone()
    }

    /// Muda o lado do primeiro cliente (bandeja e janela antiga).
    pub fn set_side(&self, side: Side) {
        if let Some((fp, _)) = self.first_client() {
            self.set_peer_side(&fp, side);
        }
    }

    /// Muda o lado de um cliente na hora e grava no pareamento dele. Se outro cliente estava
    /// nesse lado, os dois trocam de lugar.
    pub fn set_peer_side(&self, fingerprint: &str, side: Side) {
        let Ok(mut peers) = Peers::load() else { return };
        let old = peers
            .client(fingerprint)
            .and_then(|p| p.side)
            .unwrap_or(self.default_side);
        let mut changes = vec![(fingerprint.to_owned(), side)];
        for p in &peers.clients {
            if p.fingerprint != fingerprint && p.side == Some(side) {
                changes.push((p.fingerprint.clone(), old));
            }
        }
        for (fp, s) in &changes {
            if let Some(p) = peers.clients.iter_mut().find(|p| &p.fingerprint == fp) {
                p.side = Some(*s);
            }
        }
        if let Err(err) = peers.save() {
            warn!("não deu para gravar o lado: {err:#}");
            return;
        }
        let mut clients = self.clients.lock().unwrap();
        for (fp, s) in changes {
            for (&id, c) in clients.iter_mut().filter(|(_, c)| c.fingerprint == fp) {
                c.side = s;
                #[cfg(windows)]
                windows::set_side(id, s);
                #[cfg(not(windows))]
                let _ = id;
                info!(name = %c.name, side = ?s, "lado do cliente mudado");
            }
        }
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
        let mut clients = self.clients.lock().unwrap();
        let ids: Vec<ClientId> = clients
            .iter()
            .filter(|(_, c)| c.fingerprint == fingerprint)
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            if let Some(c) = clients.remove(&id) {
                info!(name = %c.name, "pareamento esquecido; encerrando a sessão");
                let _ = c.cancel.send(());
            }
        }
        drop(clients);
        self.idle();
        Ok(())
    }

    /// Mostra "conectado" se houver sessão, senão "esperando".
    fn idle(&self) {
        let names: Vec<String> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .map(|c| c.name.clone())
            .collect();
        let status = if names.is_empty() {
            Status::Waiting {
                addr: self.addr.lock().unwrap().clone(),
            }
        } else {
            Status::Connected {
                peer: names.join(" e "),
            }
        };
        self.status.send_replace(status);
    }
}

struct Server {
    platform: Arc<dyn Platform>,
    control: Arc<Control>,
    /// Canal de cada sessão (o distribuidor manda a ela o que a captura gerou para ela).
    outs: Mutex<BTreeMap<ClientId, mpsc::UnboundedSender<Msg>>>,
    identity: Identity,
    name: String,
    pairing: tokio::sync::Mutex<()>,
    session: AtomicU64,
}

/// Escuta na placa da LAN, anuncia por mDNS e atende os clientes (um por computador).
pub async fn serve(
    cfg: &ServerConfig,
    platform: Arc<dyn Platform>,
    mut events: mpsc::UnboundedReceiver<(ClientId, Msg)>,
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
        outs: Mutex::new(BTreeMap::new()),
        identity,
        name: name.clone(),
        pairing: tokio::sync::Mutex::new(()),
        session: AtomicU64::new(0),
    });

    // Distribui o que a captura gera: para um cliente ou para todos (`ALL`).
    {
        let server = server.clone();
        tokio::spawn(async move {
            while let Some((to, msg)) = events.recv().await {
                let outs = server.outs.lock().unwrap();
                if to == ALL {
                    for tx in outs.values() {
                        let _ = tx.send(msg.clone());
                    }
                } else if let Some(tx) = outs.get(&to) {
                    let _ = tx.send(msg);
                }
            }
        });
    }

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
        for (_, c) in std::mem::take(&mut *control.clients.lock().unwrap()) {
            let _ = c.cancel.send(());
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
        // Conexão da tela: quadros de um cliente conectado.
        if let Some(Msg::StreamOpen) = hello {
            let id = self
                .control
                .clients
                .lock()
                .unwrap()
                .iter()
                .find(|(_, c)| c.fingerprint == fingerprint)
                .map(|(&id, _)| id)
                .context("conexão de tela de um computador sem sessão")?;
            debug!(%peer_addr, "conexão da tela");
            loop {
                match timeout(Duration::from_secs(30), proto::read_msg(&mut tls)).await {
                    Ok(Ok(Some(Msg::Frame { jpeg }))) => crate::screen::publish(id, jpeg),
                    Ok(Ok(Some(other))) => debug!(?other, "mensagem ignorada na conexão da tela"),
                    Ok(Ok(None)) => return Ok(()),
                    Ok(Err(err)) => return Err(err),
                    // Tela parada: o GStreamer manda o último quadro a cada segundo; 30 s sem
                    // nada é conexão morta.
                    Err(_) => bail!("a conexão da tela parou"),
                }
            }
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
        let id = self.session.fetch_add(1, Ordering::SeqCst) + 1;
        // O mesmo computador conectando de novo (queda): a sessão velha sai.
        {
            let mut clients = self.control.clients.lock().unwrap();
            let old: Vec<ClientId> = clients
                .iter()
                .filter(|(_, c)| c.fingerprint == fingerprint)
                .map(|(&id, _)| id)
                .collect();
            for old in old {
                if let Some(c) = clients.remove(&old) {
                    debug!(name = %c.name, "encerrando a sessão anterior deste computador");
                    let _ = c.cancel.send(());
                }
            }
        }
        let side = self.control.side_for(&fingerprint);
        info!(%name, %peer_addr, ?screen, ?side, "cliente conectado");
        let latency = Arc::new(proto::Latency::default());
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        self.outs.lock().unwrap().insert(id, out_tx);
        self.control.clients.lock().unwrap().insert(
            id,
            Current {
                name: name.clone(),
                fingerprint,
                screen,
                side,
                latency: latency.clone(),
                cancel: cancel_tx,
            },
        );
        self.control.idle();

        let result = self
            .session(
                id,
                &name,
                rd,
                wr,
                (screen, side),
                cancel_rx,
                out_rx,
                latency,
            )
            .await;
        info!(%name, "cliente saiu");
        self.outs.lock().unwrap().remove(&id);
        self.control.clients.lock().unwrap().remove(&id);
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
            side: None,
            stream: None,
        });
        peers.save()?;
        info!(%name, "pareado");
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn session<R, W>(
        &self,
        id: ClientId,
        peer: &str,
        mut rd: R,
        mut wr: W,
        place: (Rect, Side),
        mut cancel: oneshot::Receiver<()>,
        mut events: mpsc::UnboundedReceiver<Msg>,
        latency: Arc<proto::Latency>,
    ) -> Result<()>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin,
    {
        self.platform.set_client(id, Some(place));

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
        latency.clear();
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
                            let mut batch = proto::coalesce(batch);
                            if batch.iter().any(|m| matches!(m, Msg::Motion { .. })) {
                                last_motion = Instant::now();
                            }
                            // O foco entrou ou saiu: pede a tela (ou para de pedir).
                            let focus = batch.iter().rev().find_map(|m| match m {
                                Msg::Enter { .. } => Some(true),
                                Msg::Leave => Some(false),
                                _ => None,
                            });
                            if let Some(entered) = focus
                                && let Some(msg) = crate::screen::on_focus(id, entered)
                            {
                                batch.push(msg);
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
                                crate::files::set_peer(id, Some(peer));
                            }
                            Some(Ok(Some(Msg::FilesOffer { id: offer_id, names, total }))) => {
                                crate::files::offer_remote(id, offer_id, names, total);
                            }
                            Some(Ok(Some(Msg::ScreenShare { width, height }))) => {
                                debug!(width, height, "o cliente pode mostrar a tela");
                                let fp = self
                                    .control
                                    .clients
                                    .lock()
                                    .unwrap()
                                    .get(&id)
                                    .map(|c| c.fingerprint.clone())
                                    .unwrap_or_default();
                                crate::screen::register(id, peer, &fp);
                            }
                            Some(Ok(Some(Msg::PasteFiles { id: offer_id }))) => {
                                crate::files::spawn(crate::files::receive_here(offer_id));
                            }
                            Some(Ok(Some(Msg::Ping))) => timeout(WRITE_TIMEOUT, proto::write_msg(&mut wr, &Msg::Pong))
                                .await
                                .context("o cliente parou de receber (envio travado)")??,
                            Some(Ok(Some(Msg::Pong))) => {
                                if let Some(sent) = ping_sent.take() {
                                    latency.record(sent.elapsed());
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
        self.platform.set_client(id, None);
        crate::files::set_peer(id, None);
        crate::screen::unregister(id);
        result
    }
}

/// O servidor visto pela janela.
impl crate::service::Backend for Control {
    fn state(&self) -> ipc::State {
        let clients = self.clients.lock().unwrap();
        let default_side = self.default_side;
        let peers: Vec<ipc::PeerInfo> = Peers::load()
            .map(|p| p.clients)
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                let live = clients.values().find(|c| c.fingerprint == p.fingerprint);
                ipc::PeerInfo {
                    connected: live.is_some(),
                    side: Some(live.map_or(p.side.unwrap_or(default_side), |c| c.side)),
                    screen: live.map(|c| c.screen),
                    latency_ms: live.and_then(|c| c.latency.ms()),
                    stream: p.stream.unwrap_or(true),
                    name: p.name,
                    fingerprint: p.fingerprint,
                }
            })
            .collect();
        // Pareados sem lado guardado (nunca conectaram nesta versão): o primeiro lado livre,
        // para não aparecerem um em cima do outro.
        let mut peers = peers;
        let mut used: Vec<Side> = Vec::new();
        // Os conectados primeiro: o lado deles é o que vale de verdade.
        peers.sort_by_key(|p| !p.connected);
        for p in &mut peers {
            let side = p.side.filter(|s| !used.contains(s)).or_else(|| {
                [
                    default_side,
                    Side::Right,
                    Side::Left,
                    Side::Top,
                    Side::Bottom,
                ]
                .into_iter()
                .find(|s| !used.contains(s))
            });
            if let Some(side) = side {
                used.push(side);
            }
            p.side = side;
        }
        let first = clients.values().next();
        ipc::State {
            role: ipc::Role::Server,
            version: env!("CARGO_PKG_VERSION").into(),
            name: self.name.lock().unwrap().clone(),
            status: self.status.borrow().clone(),
            address: self.addr.lock().unwrap().clone(),
            interface: self.interface.lock().unwrap().clone(),
            local_screen: local_screen(),
            peer_screen: first.map(|c| c.screen),
            side: first.map_or_else(|| self.side(), |c| c.side),
            switch_key: self.switch_key(),
            peers,
            paused: false,
            autostart: autostart_state(),
            latency_ms: first.and_then(|c| c.latency.ms()),
            net: Some(ipc::NetView::now(&self.net)),
            files: Some(crate::files::ipc_view()),
            share_screen: None,
            screen: crate::screen::view(),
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
            Cmd::SetPeerSide(fp, side) => self.set_peer_side(&fp, side),
            Cmd::SetPeerStream(fp, on) => {
                let result = Peers::load().and_then(|mut peers| {
                    if let Some(p) = peers.clients.iter_mut().find(|p| p.fingerprint == fp) {
                        p.stream = Some(on);
                    }
                    peers.save()
                });
                match result {
                    Ok(()) => info!(on, "tela do computador ligada/desligada"),
                    Err(err) => warn!("não deu para gravar: {err:#}"),
                }
            }
            Cmd::SetShareScreen(_) | Cmd::WatchScreen => {}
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
