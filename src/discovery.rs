//! Descoberta do servidor por mDNS (RF07).
//!
//! O servidor anuncia `_crab._tcp.local.` só na placa da LAN, com o IP dela e o começo da
//! impressão digital do certificado. O cliente procura e, se já pareou, fica com o servidor
//! cuja impressão bate. Assim uma troca de IP pelo DHCP não quebra nada (RF07).

use std::{
    net::{Ipv4Addr, SocketAddr},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};
use tracing::{debug, info};

use crate::tls;

const SERVICE: &str = "_crab._tcp.local.";

/// Mantém o anúncio enquanto existir.
pub struct Announcement {
    daemon: ServiceDaemon,
}

impl Drop for Announcement {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

pub fn announce(name: &str, ip: Ipv4Addr, port: u16, fingerprint: &str) -> Result<Announcement> {
    let daemon = ServiceDaemon::new().context("mDNS indisponível")?;
    daemon.disable_interface(IfKind::All)?;
    daemon.enable_interface(IfKind::Addr(ip.into()))?;
    let host = format!("{}.local.", sanitize(name));
    let props = [("fp", tls::short(fingerprint)), ("v", "1")];
    let info = ServiceInfo::new(
        SERVICE,
        name,
        &host,
        ip.to_string().as_str(),
        port,
        &props[..],
    )?;
    daemon.register(info)?;
    info!(%ip, port, "anunciado por mDNS");
    Ok(Announcement { daemon })
}

#[derive(Debug, Clone)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // usado pelo cliente
pub struct Found {
    pub name: String,
    pub addr: SocketAddr,
    pub fingerprint: Option<String>,
}

/// Procura servidores por até `wait`. Se `fingerprint` vier, para no primeiro que bater.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // usado pelo cliente
pub async fn find(wait: Duration, fingerprint: Option<String>) -> Result<Vec<Found>> {
    tokio::task::spawn_blocking(move || find_blocking(wait, fingerprint.as_deref())).await?
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // usado pelo cliente
fn find_blocking(wait: Duration, fingerprint: Option<&str>) -> Result<Vec<Found>> {
    let daemon = ServiceDaemon::new().context("mDNS indisponível")?;
    let rx = daemon.browse(SERVICE)?;
    let deadline = Instant::now() + wait;
    let mut found: Vec<Found> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(event) = rx.recv_timeout(left) else {
            break;
        };
        let ServiceEvent::ServiceResolved(svc) = event else {
            continue;
        };
        let fp = svc.get_property_val_str("fp").map(str::to_owned);
        let name = svc
            .fullname
            .strip_suffix(&format!(".{SERVICE}"))
            .unwrap_or(&svc.fullname)
            .replace("\\.", ".");
        // Prefere endereço privado, se o anúncio tiver mais de um.
        let mut ips: Vec<Ipv4Addr> = svc.get_addresses_v4().into_iter().collect();
        ips.sort_by_key(|ip| !ip.is_private());
        let Some(ip) = ips.first().copied() else {
            continue;
        };
        debug!(%name, %ip, ?fp, "servidor visto");
        let item = Found {
            name,
            addr: (ip, svc.port).into(),
            fingerprint: fp,
        };
        let matches = match (fingerprint, &item.fingerprint) {
            (Some(want), Some(got)) => want.starts_with(got.as_str()),
            _ => false,
        };
        found.retain(|f| f.name != item.name);
        found.push(item);
        if matches {
            break;
        }
    }
    let _ = daemon.shutdown();
    if let Some(want) = fingerprint {
        // O pareado primeiro.
        found.sort_by_key(|f| {
            !f.fingerprint
                .as_deref()
                .is_some_and(|got| want.starts_with(got))
        });
    }
    Ok(found)
}

fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    if s.is_empty() { "crab".into() } else { s }
}
