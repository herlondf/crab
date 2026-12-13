//! Cliente no Fedora: recebe os eventos do servidor e injeta no Wayland.
//!
//! A sessão do portal abre uma vez e vale enquanto o processo viver. A conexão com o servidor
//! cai e volta (RF09): a cada queda o cliente solta toda tecla e procura o servidor de novo.

use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use tokio::{net::TcpStream, sync::mpsc, time::timeout};
use tracing::{debug, info, warn};

use super::{
    clipboard::TextClipboard,
    inject::{Injector, Input},
    portal::PortalSession,
};
use crate::{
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

pub async fn run(cfg: &ClientConfig) -> Result<()> {
    let identity = Identity::load_or_create(&config::data_dir()?)?;
    let name = cfg.name.clone().unwrap_or_else(config::hostname);

    let portal = PortalSession::open().await?;
    let mut injector = Injector::start(portal.connect_eis().await?).await?;
    timeout(Duration::from_secs(5), injector.wait_ready())
        .await
        .context("nenhum teclado do EIS ficou pronto")??;
    info!(screens = ?injector.screens(), "injeção pronta");

    let clipboard = if portal.clipboard_enabled {
        Some(Arc::new(
            TextClipboard::start(portal.clipboard, portal.session.clone()).await?,
        ))
    } else {
        warn!("o portal não liberou o clipboard; só teclado e mouse");
        None
    };
    let mut clip_changes = clipboard.as_ref().and_then(|c| c.take_changes());

    let mut backoff = Duration::from_millis(500);
    loop {
        let started = Instant::now();
        let result = connect_once(
            cfg,
            &identity,
            &name,
            &injector,
            clipboard.as_deref(),
            &mut clip_changes,
        )
        .await;
        injector.send(Input::ReleaseAll)?;
        match result {
            Ok(()) => info!("o servidor encerrou a conexão"),
            Err(err) => warn!("{err:#}"),
        }
        // Uma sessão que durou não conta como falha seguida.
        if started.elapsed() > Duration::from_secs(10) {
            backoff = Duration::from_millis(500);
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

async fn find_server(cfg: &ClientConfig, pinned: Option<&Peer>) -> Result<SocketAddr> {
    if cfg.server != "auto" {
        return config::parse_addr(&cfg.server);
    }
    let found = discovery::find(
        Duration::from_secs(3),
        pinned.map(|p| p.fingerprint.clone()),
    )
    .await?;
    let Some(first) = found.first() else {
        bail!("nenhum servidor achado por mDNS; o servidor está rodando? (ou defina `server` no config.toml)");
    };
    if pinned.is_none() && found.len() > 1 {
        let names: Vec<_> = found.iter().map(|f| f.name.as_str()).collect();
        warn!(?names, "mais de um servidor na rede; usando o primeiro");
    }
    debug!(name = %first.name, addr = %first.addr, "servidor achado");
    Ok(first.addr)
}

async fn connect_once(
    cfg: &ClientConfig,
    identity: &Identity,
    name: &str,
    injector: &Injector,
    clipboard: Option<&TextClipboard>,
    clip_changes: &mut Option<mpsc::UnboundedReceiver<()>>,
) -> Result<()> {
    let peers = Peers::load()?;
    let addr = find_server(cfg, peers.server.as_ref()).await?;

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
        reply = timeout(PAIRING_TIMEOUT, proto::read_msg(&mut rd))
            .await
            .context("o pareamento não foi confirmado a tempo")??;
    }
    let server_name = match reply {
        Some(Msg::Welcome { name, .. }) => name,
        Some(Msg::Rejected { reason }) => bail!("o servidor recusou: {reason}"),
        other => bail!("resposta inesperada do servidor: {other:?}"),
    };
    if peers.server.is_none() {
        let mut peers = peers;
        peers.server = Some(Peer {
            name: server_name.clone(),
            fingerprint: server_fp,
            mac: None,
        });
        peers.save()?;
        info!(server = %server_name, "pareado");
    }
    info!(server = %server_name, %addr, "conectado");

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
                msg = incoming.recv() => {
                    last_seen = Instant::now();
                    let msg = match msg {
                        Some(Ok(Some(msg))) => msg,
                        Some(Ok(None)) | None => return Ok(()),
                        Some(Err(err)) => return Err(err),
                    };
                    match msg {
                        Msg::Ping => proto::write_msg(&mut wr, &Msg::Pong).await?,
                        Msg::Clipboard { text } => {
                            if let Some(clipboard) = clipboard {
                                debug!(bytes = text.len(), "clipboard do servidor");
                                clipboard.write(text).await?;
                            }
                        }
                        other => apply(injector, other)?,
                    }
                }
                Some(()) = async {
                    match clip_changes.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(clipboard) = clipboard {
                        match clipboard.read().await {
                            Ok(Some(text)) if !text.is_empty() => {
                                let text = proto::clip_text(&text).to_owned();
                                debug!(bytes = text.len(), "clipboard para o servidor");
                                proto::write_msg(&mut wr, &Msg::Clipboard { text }).await?;
                            }
                            Ok(_) => {}
                            Err(err) => warn!(%err, "não deu para ler o clipboard"),
                        }
                    }
                }
                _ = ping.tick() => {
                    if last_seen.elapsed() > DEAD_AFTER {
                        bail!("o servidor parou de responder");
                    }
                    proto::write_msg(&mut wr, &Msg::Ping).await?;
                }
            }
        }
    }
    .await;
    reader.abort();
    result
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
        Msg::Key { code, pressed } => Input::Key { code, pressed },
        Msg::Button { code, pressed } => Input::Button { code, pressed },
        Msg::Motion { x, y } => Input::MoveTo { x, y },
        Msg::Scroll { dx, dy } => Input::Scroll { dx, dy },
        Msg::Pong => return Ok(()),
        other => {
            debug!(?other, "mensagem ignorada");
            return Ok(());
        }
    };
    injector.send(input)
}
