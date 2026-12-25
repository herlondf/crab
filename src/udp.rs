//! Movimento do mouse por UDP (opcional, escolhido no cliente).
//!
//! No TCP, um pacote perdido segura tudo o que vem atrás até a retransmissão (no Linux, no
//! mínimo uns 200 ms): no Wi-Fi isso vira engasgo. Por UDP, um pacote perdido é só uma posição
//! pulada. Só o movimento vai por aqui; teclas, cliques e rolagem continuam no TCP (com TLS),
//! que garante a ordem e a entrega, e antes de cada um deles o servidor repete no TCP a última
//! posição (o clique nunca sai numa posição velha).
//!
//! Segurança: a chave de cada sessão é combinada pela conexão TLS (`UdpSetup`); cada pacote leva
//! o número da sessão (`token`), um número de sequência e a assinatura HMAC-SHA256 de tudo.
//! Pacote sem assinatura válida, repetido ou atrasado é descartado.
//!
//! Firewall: quem manda primeiro é o cliente (o "olá", a cada segundo, com quantos movimentos
//! recebeu); a resposta volta pelo mesmo caminho, sem abrir porta no cliente. Se o cliente diz
//! que não está recebendo nada, o servidor volta ao TCP nesta sessão.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ring::{hmac, rand::SecureRandom};
use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

const MAGIC: [u8; 4] = *b"CRBU";
const HEADER: usize = 4 + 8 + 8 + 1;
const PAYLOAD: usize = 16;
const TAG: usize = 32;
pub const PACKET: usize = HEADER + PAYLOAD + TAG;

pub const KIND_HELLO: u8 = 0;
pub const KIND_MOTION: u8 = 1;

/// Um pacote aberto (assinatura conferida).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Packet {
    pub token: u64,
    pub seq: u64,
    pub kind: u8,
    pub payload: [u8; PAYLOAD],
}

impl Packet {
    pub fn motion(token: u64, seq: u64, x: f64, y: f64) -> Self {
        let mut payload = [0u8; PAYLOAD];
        payload[..8].copy_from_slice(&x.to_le_bytes());
        payload[8..].copy_from_slice(&y.to_le_bytes());
        Self {
            token,
            seq,
            kind: KIND_MOTION,
            payload,
        }
    }

    /// O "olá" do cliente, com quantos movimentos ele recebeu até agora.
    pub fn hello(token: u64, seq: u64, received: u64) -> Self {
        let mut payload = [0u8; PAYLOAD];
        payload[..8].copy_from_slice(&received.to_le_bytes());
        Self {
            token,
            seq,
            kind: KIND_HELLO,
            payload,
        }
    }

    pub fn xy(&self) -> (f64, f64) {
        let x = f64::from_le_bytes(self.payload[..8].try_into().unwrap());
        let y = f64::from_le_bytes(self.payload[8..].try_into().unwrap());
        (x, y)
    }

    pub fn received(&self) -> u64 {
        u64::from_le_bytes(self.payload[..8].try_into().unwrap())
    }

    pub fn seal(&self, key: &hmac::Key) -> Vec<u8> {
        let mut buf = Vec::with_capacity(PACKET);
        buf.extend_from_slice(&MAGIC);
        buf.extend_from_slice(&self.token.to_le_bytes());
        buf.extend_from_slice(&self.seq.to_le_bytes());
        buf.push(self.kind);
        buf.extend_from_slice(&self.payload);
        let tag = hmac::sign(key, &buf);
        buf.extend_from_slice(tag.as_ref());
        buf
    }
}

/// O número da sessão do pacote, sem conferir nada (para achar a chave).
pub fn token_of(data: &[u8]) -> Option<u64> {
    (data.len() == PACKET && data[..4] == MAGIC)
        .then(|| u64::from_le_bytes(data[4..12].try_into().unwrap()))
}

/// Confere a assinatura e abre o pacote.
pub fn open(data: &[u8], key: &hmac::Key) -> Option<Packet> {
    let token = token_of(data)?;
    let (body, tag) = data.split_at(HEADER + PAYLOAD);
    hmac::verify(key, body, tag).ok()?;
    Some(Packet {
        token,
        seq: u64::from_le_bytes(data[12..20].try_into().unwrap()),
        kind: data[20],
        payload: data[HEADER..HEADER + PAYLOAD].try_into().unwrap(),
    })
}

pub fn key(bytes: &[u8]) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, bytes)
}

/// Uma chave nova (32 bytes aleatórios) e um número de sessão.
pub fn new_secret() -> anyhow::Result<(Vec<u8>, u64)> {
    let rng = ring::rand::SystemRandom::new();
    let mut key = vec![0u8; 32];
    let mut token = [0u8; 8];
    rng.fill(&mut key)
        .map_err(|_| anyhow::anyhow!("sem números aleatórios"))?;
    rng.fill(&mut token)
        .map_err(|_| anyhow::anyhow!("sem números aleatórios"))?;
    Ok((key, u64::from_le_bytes(token)))
}

// ----------------------------------------------------------------------------- servidor

/// Uma sessão com movimento por UDP.
pub struct Peer {
    key: hmac::Key,
    /// Endereço do cliente (do último "olá" válido).
    addr: Option<SocketAddr>,
    seq: u64,
    last_hello: u64,
    /// Movimentos mandados e quantos o cliente disse ter recebido.
    sent: u64,
    received: u64,
    first_sent: Option<Instant>,
    /// Desligado: o UDP não chega ao cliente; volta ao TCP.
    disabled: bool,
}

pub struct Server {
    socket: Arc<UdpSocket>,
    peers: Mutex<HashMap<u64, Arc<Mutex<Peer>>>>,
}

impl Server {
    /// Abre a porta UDP (a mesma do TCP) e passa a ouvir os "olá".
    pub async fn bind(addr: SocketAddr) -> anyhow::Result<Arc<Self>> {
        let socket = Arc::new(UdpSocket::bind(addr).await?);
        let server = Arc::new(Self {
            socket: socket.clone(),
            peers: Mutex::default(),
        });
        let s = server.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            loop {
                let Ok((n, from)) = socket.recv_from(&mut buf).await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                s.on_datagram(&buf[..n], from);
            }
        });
        info!(%addr, "movimento do mouse por UDP disponível");
        Ok(server)
    }

    fn on_datagram(&self, data: &[u8], from: SocketAddr) {
        let Some(token) = token_of(data) else { return };
        let Some(peer) = self.peers.lock().unwrap().get(&token).cloned() else {
            return;
        };
        let mut p = peer.lock().unwrap();
        let Some(pkt) = open(data, &p.key) else {
            debug!(%from, "pacote UDP com assinatura inválida");
            return;
        };
        if pkt.kind != KIND_HELLO || pkt.seq <= p.last_hello {
            return;
        }
        p.last_hello = pkt.seq;
        if p.addr != Some(from) {
            info!(%from, "movimento do mouse por UDP: cliente encontrado");
        }
        p.addr = Some(from);
        p.received = pkt.received();
    }

    /// Registra uma sessão: a chave e o número para mandar ao cliente pelo TLS.
    pub fn register(&self) -> anyhow::Result<(Vec<u8>, u64, Arc<Mutex<Peer>>)> {
        let (bytes, token) = new_secret()?;
        let peer = Arc::new(Mutex::new(Peer {
            key: key(&bytes),
            addr: None,
            seq: 0,
            last_hello: 0,
            sent: 0,
            received: 0,
            first_sent: None,
            disabled: false,
        }));
        self.peers.lock().unwrap().insert(token, peer.clone());
        Ok((bytes, token, peer))
    }

    /// A porta UDP (a mesma do TCP).
    pub fn port(&self) -> u16 {
        self.socket.local_addr().map_or(0, |a| a.port())
    }

    pub fn unregister(&self, token: u64) {
        self.peers.lock().unwrap().remove(&token);
    }

    /// Manda a posição por UDP. `false`: não deu (ainda sem "olá" ou desligado): vai pelo TCP.
    pub fn send_motion(&self, token: u64, peer: &Mutex<Peer>, x: f64, y: f64) -> bool {
        let mut p = peer.lock().unwrap();
        let Some(addr) = p.addr else { return false };
        if p.disabled {
            return false;
        }
        let first = *p.first_sent.get_or_insert_with(Instant::now);
        // O cliente diz que não recebe nada: o UDP não está chegando (firewall, rede).
        if p.sent >= 60 && p.received == 0 && first.elapsed() > Duration::from_secs(3) {
            warn!("o movimento por UDP não chega ao cliente; voltando ao TCP nesta conexão");
            p.disabled = true;
            return false;
        }
        p.seq += 1;
        let data = Packet::motion(token, p.seq, x, y).seal(&p.key);
        p.sent += 1;
        let _ = self.socket.try_send_to(&data, addr);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacote_ida_e_volta_e_assinatura() {
        let (bytes, token) = new_secret().unwrap();
        let k = key(&bytes);
        let p = Packet::motion(token, 7, 12.5, -3.0);
        let data = p.seal(&k);
        assert_eq!(data.len(), PACKET);
        assert_eq!(open(&data, &k), Some(p));
        assert_eq!(open(&data, &k).unwrap().xy(), (12.5, -3.0));
        // Outra chave ou um byte trocado: descartado.
        let (other, _) = new_secret().unwrap();
        assert_eq!(open(&data, &key(&other)), None);
        let mut bad = data.clone();
        bad[30] ^= 1;
        assert_eq!(open(&bad, &k), None);
        assert_eq!(Packet::hello(token, 1, 99).received(), 99);
    }
}
