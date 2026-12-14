//! Servidor: onde ficam o teclado e o mouse físicos.
//!
//! A parte de rede é igual em todo sistema. O que muda por sistema fica atrás de [`Platform`]:
//! a captura (que manda eventos pelo canal), o clipboard e a pergunta de pareamento.

#[cfg_attr(not(windows), allow(dead_code))] // usado pelo hook do Windows
pub mod focus;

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
    config::{self, Peer, Peers, ServerConfig},
    discovery, netif,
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

pub trait Platform: Send + Sync + 'static {
    /// Um cliente começou a sessão (`Some`, com a tela dele) ou saiu (`None`).
    fn set_client(&self, screen: Option<Rect>);
    /// Texto do clipboard que veio do cliente.
    fn set_clipboard(&self, text: String);
    /// Pergunta ao usuário se aceita o pareamento. Pode bloquear.
    fn confirm_pairing(&self, name: &str, code: &str) -> bool;
}

/// O que a interface vê e faz com o servidor em execução.
pub struct Control {
    status: watch::Sender<Status>,
    /// Onde o servidor escuta, para o texto "esperando".
    addr: Mutex<String>,
    /// Sessão atual: id, nome e impressão digital do cliente, e como encerrá-la.
    current: Mutex<Option<Current>>,
}

struct Current {
    id: u64,
    name: String,
    fingerprint: String,
    cancel: oneshot::Sender<()>,
}

impl Control {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            status: watch::Sender::new(Status::Starting),
            addr: Mutex::new(String::new()),
            current: Mutex::new(None),
        })
    }

    #[cfg_attr(not(windows), allow(dead_code))] // a bandeja do servidor é só do Windows
    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    /// Esquece um cliente pareado. Se ele estiver conectado, a sessão cai na hora.
    #[cfg_attr(not(windows), allow(dead_code))]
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
    let listener = TcpListener::bind((iface.ip, cfg.port))
        .await
        .with_context(|| format!("não deu para escutar em {}:{}", iface.ip, cfg.port))?;
    let identity = Identity::load_or_create(&config::data_dir()?)?;
    let name = cfg.name.clone().unwrap_or_else(config::hostname);
    let fingerprint = identity.fingerprint();

    info!(
        "servidor \"{name}\" em {}:{} (placa {}), certificado {}",
        iface.ip,
        cfg.port,
        iface.name,
        tls::short(&fingerprint)
    );
    let _announce = discovery::announce(&name, iface.ip, cfg.port, &fingerprint)
        .inspect_err(|err| warn!(%err, "sem mDNS; o cliente vai precisar do IP no config.toml"))
        .ok();

    *control.addr.lock().unwrap() = format!("{}:{}", iface.ip, cfg.port);
    control.idle();

    let acceptor = tokio_rustls::TlsAcceptor::from(identity.server_config()?);
    let server = Arc::new(Server {
        platform,
        control,
        events: tokio::sync::Mutex::new(events),
        identity,
        name,
        pairing: tokio::sync::Mutex::new(()),
        session: AtomicU64::new(0),
    });

    loop {
        let (tcp, peer) = listener.accept().await?;
        let server = server.clone();
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            if let Err(err) = server.handle(tcp, acceptor).await {
                warn!(%peer, "conexão encerrada: {err:#}");
            }
        });
    }
}

impl Server {
    async fn handle(&self, tcp: TcpStream, acceptor: tokio_rustls::TlsAcceptor) -> Result<()> {
        tcp.set_nodelay(true)?;
        let peer_addr = tcp.peer_addr()?;
        let tls = timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp))
            .await
            .context("TLS demorou demais")??;
        let fingerprint = tls::peer_fingerprint(tls.get_ref().1)?;
        let (rd, mut wr) = tokio::io::split(tls);
        let mut rd = rd;

        let hello = timeout(HANDSHAKE_TIMEOUT, proto::read_msg(&mut rd))
            .await
            .context("o cliente não mandou Hello")??;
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
                version: proto::VERSION,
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
            cancel: cancel_tx,
        });
        if let Some(old) = old {
            debug!("encerrando a sessão anterior");
            let _ = old.cancel.send(());
        }
        self.control.idle();

        let result = self.session(id, rd, wr, screen, cancel_rx).await;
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

        let platform = self.platform.clone();
        let (n, c) = (name.to_owned(), code.clone());
        let accepted = timeout(
            PAIRING_TIMEOUT,
            tokio::task::spawn_blocking(move || platform.confirm_pairing(&n, &c)),
        )
        .await
        .unwrap_or(Ok(false))
        .unwrap_or(false);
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
        let result: Result<()> = async {
            loop {
                tokio::select! {
                    ev = events.recv() => match ev {
                        Some(msg) => proto::write_msg(&mut wr, &msg).await?,
                        None => bail!("a captura parou"),
                    },
                    msg = incoming.recv() => {
                        last_seen = Instant::now();
                        match msg {
                            Some(Ok(Some(Msg::Clipboard { text }))) => {
                                debug!(bytes = text.len(), "clipboard do cliente");
                                self.platform.set_clipboard(text);
                            }
                            Some(Ok(Some(Msg::Ping))) => proto::write_msg(&mut wr, &Msg::Pong).await?,
                            Some(Ok(Some(Msg::Pong))) => {}
                            Some(Ok(Some(other))) => debug!(?other, "mensagem ignorada"),
                            Some(Ok(None)) | None => return Ok(()),
                            Some(Err(err)) => return Err(err),
                        }
                    }
                    _ = ping.tick() => {
                        if last_seen.elapsed() > DEAD_AFTER {
                            bail!("o cliente parou de responder");
                        }
                        proto::write_msg(&mut wr, &Msg::Ping).await?;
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
        if self.session.load(Ordering::SeqCst) == id {
            self.platform.set_client(None);
        }
        result
    }
}
