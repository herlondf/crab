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
#[cfg(target_os = "linux")]
pub mod hubfocus;
#[cfg(target_os = "linux")]
pub mod linux;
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

pub use focus::{ALL, ClientId, Place};

pub trait Platform: Send + Sync + 'static {
    /// Um cliente começou a sessão (`Some`, com a tela e o lado dele) ou saiu (`None`).
    /// O cliente `name` conectou (`Some`, com a tela e a posição) ou saiu (`None`).
    fn set_client(&self, id: ClientId, name: &str, client: Option<(Rect, Place)>);
    /// Texto do clipboard que veio do cliente.
    /// Texto copiado no cliente `from`.
    fn set_clipboard(&self, from: ClientId, text: String);
    /// O cliente quer ver a disposição (servidor sem tela; os outros não têm).
    fn want_layout(&self, _id: ClientId) {}
    /// Disposição nova vinda de um cliente (servidor sem tela).
    fn set_layout(&self, _layout: crate::proto::HubLayout) {}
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
    place: Place,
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
    fn first_client(&self) -> Option<(String, Place)> {
        if let Some(c) = self.clients.lock().unwrap().values().next() {
            return Some((c.fingerprint.clone(), c.place));
        }
        let peers = Peers::load().ok()?;
        let p = peers.clients.first()?;
        Some((
            p.fingerprint.clone(),
            stored_place(p).unwrap_or(Place::new(self.default_side)),
        ))
    }

    /// Lado do primeiro cliente (a bandeja mostra só esse).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn side(&self) -> Side {
        self.first_client()
            .map_or(self.default_side, |(_, p)| p.side)
    }

    /// Onde um cliente encosta: o guardado no pareamento ou o primeiro lado livre (e guarda).
    fn place_for(&self, fingerprint: &str) -> Place {
        let mut peers = Peers::load().unwrap_or_default();
        if let Some(place) = peers.client(fingerprint).and_then(stored_place) {
            return place;
        }
        let used: Vec<Place> = self
            .clients
            .lock()
            .unwrap()
            .values()
            .map(|c| c.place)
            .chain(
                peers
                    .clients
                    .iter()
                    .filter(|p| p.fingerprint != fingerprint)
                    .filter_map(stored_place),
            )
            .collect();
        let place = [
            self.default_side,
            Side::Right,
            Side::Left,
            Side::Top,
            Side::Bottom,
        ]
        .into_iter()
        .map(Place::new)
        .find(|p| !used.iter().any(|u| overlaps(u, p)))
        .unwrap_or(Place::new(self.default_side));
        if let Some(p) = peers
            .clients
            .iter_mut()
            .find(|p| p.fingerprint == fingerprint)
        {
            store_place(p, place);
            let _ = peers.save();
        }
        place
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn switch_key(&self) -> String {
        self.switch_key.lock().unwrap().clone()
    }

    /// Muda o lado do primeiro cliente (bandeja e janela antiga): a borda toda.
    pub fn set_side(&self, side: Side) {
        if let Some((fp, _)) = self.first_client() {
            self.set_peer_place(&fp, Place::new(side));
        }
    }

    /// Muda onde um cliente encosta, na hora, e grava no pareamento dele. Quem estava no
    /// mesmo trecho vai para o lugar antigo dele (os dois trocam).
    pub fn set_peer_place(&self, fingerprint: &str, place: Place) {
        let place = place.normalized();
        let Ok(mut peers) = Peers::load() else { return };
        let old = peers
            .client(fingerprint)
            .and_then(stored_place)
            .unwrap_or(Place::new(self.default_side));
        let mut changes = vec![(fingerprint.to_owned(), place)];
        for p in &peers.clients {
            if p.fingerprint != fingerprint
                && let Some(other) = stored_place(p)
                && overlaps(&other, &place)
            {
                changes.push((p.fingerprint.clone(), old));
            }
        }
        for (fp, pl) in &changes {
            if let Some(p) = peers.clients.iter_mut().find(|p| &p.fingerprint == fp) {
                store_place(p, *pl);
            }
        }
        if let Err(err) = peers.save() {
            warn!("não deu para gravar a disposição: {err:#}");
            return;
        }
        let mut clients = self.clients.lock().unwrap();
        for (fp, pl) in changes {
            for (&id, c) in clients.iter_mut().filter(|(_, c)| c.fingerprint == fp) {
                c.place = pl;
                #[cfg(windows)]
                windows::set_place(id, pl);
                #[cfg(not(windows))]
                let _ = id;
                info!(name = %c.name, side = ?pl.side, start = pl.start, end = pl.end, "disposição mudada");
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
    /// Movimento do mouse por UDP (na mesma porta); `None` se a porta UDP não abriu.
    udp: Option<Arc<crate::udp::Server>>,
}

/// Escuta na placa da LAN, anuncia por mDNS e atende os clientes (um por computador).
pub async fn serve(
    cfg: &ServerConfig,
    platform: Arc<dyn Platform>,
    mut events: mpsc::UnboundedReceiver<(ClientId, Msg)>,
    control: Arc<Control>,
) -> Result<()> {
    let mut iface = netif::choose(&cfg.bind)?;
    let identity = Identity::load_or_create(&config::data_dir()?)?;
    let name = cfg.name.clone().unwrap_or_else(config::hostname);
    let fingerprint = identity.fingerprint();

    *control.addr.lock().unwrap() = format!("{}:{}", iface.ip, cfg.port);
    *control.interface.lock().unwrap() = iface.name.clone();
    *control.name.lock().unwrap() = name.clone();

    let acceptor = tokio_rustls::TlsAcceptor::from(identity.server_config()?);
    // Em todas as placas: se o IP da placa mudar, o UDP continua valendo sem reabrir.
    let udp =
        match crate::udp::Server::bind((std::net::Ipv4Addr::UNSPECIFIED, cfg.port).into()).await {
            Ok(u) => Some(u),
            Err(err) => {
                warn!("movimento do mouse por UDP indisponível (só TCP): {err:#}");
                None
            }
        };
    let server = Arc::new(Server {
        platform,
        control: control.clone(),
        outs: Mutex::new(BTreeMap::new()),
        identity,
        name: name.clone(),
        pairing: tokio::sync::Mutex::new(()),
        session: AtomicU64::new(0),
        udp,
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
        // O IP da placa pode ter mudado (o roteador deu outro endereço).
        if let Ok(now) = netif::choose(&cfg.bind) {
            iface = now;
        }
        *control.addr.lock().unwrap() = format!("{}:{}", iface.ip, cfg.port);
        *control.interface.lock().unwrap() = iface.name.clone();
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

        let mut ip_check = Instant::now();
        let mut ip_changed = false;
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
                    // A cada 5 s: o IP da placa mudou? Escuta e anuncia no novo.
                    if ip_check.elapsed() > Duration::from_secs(5) {
                        ip_check = Instant::now();
                        if let Ok(now) = netif::choose(&cfg.bind)
                            && now.ip != iface.ip
                        {
                            info!(antes = %iface.ip, agora = %now.ip, "o IP desta placa mudou: escutando no novo");
                            ip_changed = true;
                            break;
                        }
                    }
                }
            }
        }
        if ip_changed {
            // Os clientes reconectam no endereço novo (anunciado por mDNS).
        } else {
            // Esta conta saiu da tela: larga a porta e o Fedora (que reconecta na conta nova).
            info!("esta conta do Windows saiu da tela; o Crab dela solta os outros computadores");
        }
        drop(listener);
        drop(announce);
        for (_, c) in std::mem::take(&mut *control.clients.lock().unwrap()) {
            let _ = c.cancel.send(());
        }
    }
}

/// A conta deste processo é a que está na tela (console)?
#[cfg(windows)]
pub(crate) fn session_active() -> bool {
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
pub(crate) fn session_active() -> bool {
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
        // Conexão de áudio: o som do cliente vem; o microfone daqui vai.
        if let Some(Msg::AudioOpen) = hello {
            let (id, name) = self
                .control
                .clients
                .lock()
                .unwrap()
                .iter()
                .find(|(_, c)| c.fingerprint == fingerprint)
                .map(|(&id, c)| (id, c.name.clone()))
                .context("conexão de áudio de um computador sem sessão")?;
            let audio = match crate::audio::server::register(id, &name) {
                Ok(a) => a,
                Err(err) => {
                    // O cliente para de tentar nesta sessão (os antigos tentam de novo).
                    let _ = proto::write_msg(&mut tls, &Msg::AudioUnavailable).await;
                    let _ = tokio::io::AsyncWriteExt::shutdown(&mut tls).await;
                    return Err(err);
                }
            };
            let mut mic = audio.mic.resubscribe();
            info!(%peer_addr, %name, "conexão de áudio aberta");
            let (mut rd, mut wr) = tokio::io::split(tls);
            let reader = async {
                loop {
                    match timeout(Duration::from_secs(30), proto::read_msg(&mut rd)).await {
                        Ok(Ok(Some(Msg::Audio { data }))) => audio.push(&data),
                        Ok(Ok(Some(_))) => {}
                        Ok(Ok(None)) => return Ok(()),
                        Ok(Err(err)) => return Err(err),
                        Err(_) => bail!("a conexão de áudio parou"),
                    }
                }
            };
            let writer = async {
                loop {
                    match mic.recv().await {
                        Ok(pcm) => {
                            timeout(
                                WRITE_TIMEOUT,
                                proto::write_msg(&mut wr, &Msg::Audio { data: pcm.to_vec() }),
                            )
                            .await
                            .context("o cliente parou de receber o microfone")??;
                        }
                        // Ficou para trás: segue com os mais novos.
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(_) => return Ok::<(), anyhow::Error>(()),
                    }
                }
            };
            let result = tokio::select! {
                r = reader => r,
                r = writer => r,
            };
            info!(%name, "conexão de áudio fechada");
            return result;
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
            info!(%peer_addr, "conexão da tela aberta");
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
        let place = self.control.place_for(&fingerprint);
        info!(%name, %peer_addr, ?screen, side = ?place.side, "cliente conectado");
        // A tela dele fica guardada, para a disposição mostrar o tamanho certo desconectado.
        if let Ok(mut peers) = Peers::load()
            && let Some(p) = peers
                .clients
                .iter_mut()
                .find(|p| p.fingerprint == fingerprint)
            && p.screen != Some(screen)
        {
            p.screen = Some(screen);
            let _ = peers.save();
        }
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
                place,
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
                (screen, place),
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
            start: None,
            end: None,
            screen: None,
            addr: None,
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
        place: (Rect, Place),
        mut cancel: oneshot::Receiver<()>,
        mut events: mpsc::UnboundedReceiver<Msg>,
        latency: Arc<proto::Latency>,
    ) -> Result<()>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin,
    {
        self.platform.set_client(id, peer, Some(place));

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
        // Movimento por UDP (o cliente pede com `UdpWanted`): o número da sessão e o estado.
        let mut udp_peer: Option<(u64, Arc<std::sync::Mutex<crate::udp::Peer>>)> = None;
        // Última posição que foi só pelo UDP: vai também pelo TCP antes de um clique ou tecla.
        let mut udp_unsynced: Option<(f64, f64)> = None;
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
                            // Movimento por UDP: o resto (e a última posição antes dele) pelo TCP.
                            if let (Some((token, p)), Some(udp)) = (&udp_peer, &self.udp) {
                                let mut tcp = Vec::with_capacity(batch.len());
                                for m in batch {
                                    match m {
                                        Msg::Motion { x, y } if udp.send_motion(*token, p, x, y) => {
                                            udp_unsynced = Some((x, y));
                                        }
                                        Msg::Motion { .. } => {
                                            udp_unsynced = None;
                                            tcp.push(m);
                                        }
                                        other => {
                                            if let Some((x, y)) = udp_unsynced.take() {
                                                tcp.push(Msg::Motion { x, y });
                                            }
                                            tcp.push(other);
                                        }
                                    }
                                }
                                batch = tcp;
                            }
                            if !batch.is_empty() {
                                timeout(WRITE_TIMEOUT, proto::write_batch(&mut wr, &batch))
                                    .await
                                    .context("o cliente parou de receber (envio travado)")??;
                            }
                        }
                        None => bail!("a captura parou"),
                    },
                    msg = incoming.recv() => {
                        last_seen = Instant::now();
                        match msg {
                            Some(Ok(Some(Msg::Clipboard { text }))) => {
                                debug!(bytes = text.len(), "clipboard do cliente");
                                crate::files::note_text();
                                self.platform.set_clipboard(id, text);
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
                            Some(Ok(Some(Msg::LayoutWanted))) => self.platform.want_layout(id),
                            Some(Ok(Some(Msg::UdpWanted))) => {
                                if let Some(udp) = &self.udp
                                    && udp_peer.is_none()
                                {
                                    let (key, token, p) = udp.register()?;
                                    udp_peer = Some((token, p));
                                    let port = udp.port();
                                    timeout(WRITE_TIMEOUT, proto::write_msg(&mut wr, &Msg::UdpSetup { port, key, token }))
                                        .await
                                        .context("o cliente parou de receber (envio travado)")??;
                                    debug!("movimento por UDP combinado com o cliente");
                                }
                            }
                            Some(Ok(Some(Msg::SetLayout(layout)))) => {
                                info!(%peer, "disposição nova vinda do cliente");
                                self.platform.set_layout(layout);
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
        if let (Some((token, _)), Some(udp)) = (&udp_peer, &self.udp) {
            udp.unregister(*token);
        }
        self.control.net.cancel_test();
        self.platform.set_client(id, peer, None);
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
        let mut peers: Vec<ipc::PeerInfo> = Peers::load()
            .map(|p| p.clients)
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                let live = clients.values().find(|c| c.fingerprint == p.fingerprint);
                let place = live.map(|c| c.place).or_else(|| stored_place(&p));
                ipc::PeerInfo {
                    connected: live.is_some(),
                    side: place.map(|pl| pl.side),
                    start: place.map_or(0.0, |pl| pl.start),
                    end: place.map_or(1.0, |pl| pl.end),
                    screen: live.map(|c| c.screen).or(p.screen),
                    latency_ms: live.and_then(|c| c.latency.ms()),
                    stream: p.stream.unwrap_or(true),
                    name: p.name,
                    fingerprint: p.fingerprint,
                }
            })
            .collect();
        // Pareados sem lugar guardado (nunca conectaram nesta versão): o primeiro lado livre,
        // para não aparecerem um em cima do outro. Os conectados primeiro.
        peers.sort_by_key(|p| !p.connected);
        let mut used: Vec<Place> = Vec::new();
        for p in &mut peers {
            let mine = p.side.map(|side| Place {
                side,
                start: p.start,
                end: p.end,
            });
            let place = mine
                .filter(|m| !used.iter().any(|u| overlaps(u, m)))
                .or_else(|| {
                    [
                        default_side,
                        Side::Right,
                        Side::Left,
                        Side::Top,
                        Side::Bottom,
                    ]
                    .into_iter()
                    .map(Place::new)
                    .find(|c| !used.iter().any(|u| overlaps(u, c)))
                });
            if let Some(pl) = place {
                used.push(pl);
                p.side = Some(pl.side);
                p.start = pl.start;
                p.end = pl.end;
            }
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
            // Sem `self.side()`: ele trava `clients` de novo (já travado aqui) e a janela
            // ficava sem resposta para sempre enquanto nenhum computador estava conectado.
            side: first.map_or_else(
                || peers.first().and_then(|p| p.side).unwrap_or(default_side),
                |c| c.place.side,
            ),
            switch_key: self.switch_key(),
            peers,
            paused: false,
            autostart: autostart_state(),
            latency_ms: first.and_then(|c| c.latency.ms()),
            net: Some(ipc::NetView::now(&self.net)),
            files: Some(crate::files::ipc_view()),
            share_screen: None,
            share_audio: None,
            screen: crate::screen::view(),
            elevated: elevated_state(),
            update_available: crate::update::state().available,
            update_status: crate::update::state().status,
            update_note: crate::update::state().note,
            server_layout: None,
            focus_here: None,
            server_audio: None,
            mouse_udp: None,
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
            Cmd::CheckUpdate => crate::update::check_now(),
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
            Cmd::SetPeerSide(fp, side) => self.set_peer_place(&fp, Place::new(side)),
            Cmd::SetPeerPlace(fp, side, start, end) => {
                self.set_peer_place(&fp, Place { side, start, end })
            }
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
            Cmd::SetShareScreen(_)
            | Cmd::WatchScreen
            | Cmd::SetShareAudio(_)
            | Cmd::SetServerLayout(_)
            | Cmd::SetMouseUdp(_) => {}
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
    crate::autostart::enabled_cached()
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

/// O lugar guardado no pareamento (sem lado: nunca foi posto).
fn stored_place(p: &Peer) -> Option<Place> {
    Some(
        Place {
            side: p.side?,
            start: p.start.unwrap_or(0.0),
            end: p.end.unwrap_or(1.0),
        }
        .normalized(),
    )
}

fn store_place(p: &mut Peer, place: Place) {
    p.side = Some(place.side);
    // A borda toda é o padrão: não precisa ir para o arquivo.
    let full = place.start <= 0.0 && place.end >= 1.0;
    p.start = (!full).then_some(place.start);
    p.end = (!full).then_some(place.end);
}

/// Dois trechos no mesmo lado que se cruzam.
fn overlaps(a: &Place, b: &Place) -> bool {
    a.side == b.side && a.start < b.end && b.start < a.end
}

#[cfg(test)]
mod tests {
    use crate::service::Backend;

    /// A janela pede o estado sem nenhum computador conectado: não pode travar (a v0.10 a
    /// v0.12 travavam aqui e o canal local parava de responder).
    #[test]
    fn estado_sem_clientes_nao_trava() {
        let control = super::Control::new(&Default::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let c = control.clone();
        std::thread::spawn(move || {
            let _ = c.state();
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(10)).is_ok(),
            "state() travou"
        );
        // E de novo (o travamento antigo segurava a lista de clientes para sempre).
        let _ = control.state();
    }
}
