//! Escolha da placa da rede local (RF08).
//!
//! O Deskflow mostrava o IP da VPN porque pegava a primeira placa. Aqui cada placa ganha
//! pontos: rota padrão, placa física, endereço privado. VPN, WSL, Hyper-V, Docker,
//! `169.254.x.x` e CGNAT (Tailscale) ficam de fora.

use std::net::Ipv4Addr;

use anyhow::{Result, bail};

#[derive(Debug, Clone)]
pub struct Candidate {
    pub name: String,
    /// Nome amigável e descrição (Windows), para reconhecer placas virtuais.
    pub label: String,
    pub ip: Ipv4Addr,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))] // usado pelo cliente
    pub mac: Option<[u8; 6]>,
    pub up: bool,
    pub loopback: bool,
    pub tun: bool,
    pub physical: bool,
    pub gateway: bool,
    pub wireless: bool,
    /// Velocidade do link em bit/s, quando o sistema informa.
    pub speed: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Chosen {
    pub name: String,
    pub ip: Ipv4Addr,
}

const VIRTUAL: &[&str] = &[
    "vpn",
    "wsl",
    "vethernet",
    "hyper-v",
    "virtual",
    "docker",
    "virbr",
    "veth",
    "br-",
    "tailscale",
    "zerotier",
    "wireguard",
    "nordlynx",
    "openvpn",
    "anyconnect",
    "fortinet",
    "forticlient",
    "vmware",
    "vbox",
    "virtualbox",
    "npcap",
    "loopback",
    "bluetooth",
    "tun",
    "tap",
    "utun",
    "wg",
];

/// Lê as placas do sistema.
pub fn candidates() -> Vec<Candidate> {
    let mut out = Vec::new();
    for iface in netdev::get_interfaces() {
        // No Windows `name` é um GUID; o nome amigável ("Ethernet", "Wi-Fi") é o que se vê.
        let name = iface
            .friendly_name
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| iface.name.clone());
        let label = iface.description.clone().unwrap_or_default();
        for net in &iface.ipv4 {
            out.push(Candidate {
                name: name.clone(),
                label: label.clone(),
                ip: net.addr(),
                mac: iface.mac_addr.map(|m| m.octets()),
                up: iface.is_up(),
                loopback: iface.is_loopback(),
                tun: iface.is_tun(),
                physical: iface.is_physical(),
                gateway: iface.gateway.is_some(),
                wireless: iface.if_type == netdev::interface::types::InterfaceType::Wireless80211
                    || std::path::Path::new("/sys/class/net")
                        .join(&iface.name)
                        .join("wireless")
                        .exists(),
                speed: iface.transmit_speed,
            });
        }
    }
    out
}

fn looks_virtual(c: &Candidate) -> bool {
    let text = format!("{} {}", c.name, c.label).to_lowercase();
    VIRTUAL.iter().any(|v| {
        // Palavras curtas só valem no começo de uma palavra (evita "tap" em "adaptador").
        if v.len() <= 3 {
            text.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
                .any(|word| word.starts_with(v))
        } else {
            text.contains(v)
        }
    })
}

/// Pontos da placa, ou `None` se ela não serve.
pub fn score(c: &Candidate) -> Option<u32> {
    let o = c.ip.octets();
    if !c.up || c.loopback || c.tun || c.ip.is_loopback() || c.ip.is_link_local() {
        return None;
    }
    // 100.64.0.0/10: CGNAT, usado por Tailscale e outras VPNs.
    if o[0] == 100 && (64..128).contains(&o[1]) {
        return None;
    }
    if looks_virtual(c) {
        return None;
    }
    let mut s = 1;
    if c.gateway {
        s += 8;
    }
    if c.physical {
        s += 4;
    }
    if o[0] == 192 && o[1] == 168 {
        s += 2;
    } else if c.ip.is_private() {
        s += 1;
    }
    Some(s)
}

pub fn best(cands: &[Candidate]) -> Option<&Candidate> {
    cands
        .iter()
        .filter_map(|c| score(c).map(|s| (s, c)))
        .max_by_key(|(s, _)| *s)
        .map(|(_, c)| c)
}

/// Resolve o `bind` da configuração: `auto`, um IP ou o nome de uma placa.
pub fn choose(bind: &str) -> Result<Chosen> {
    let cands = candidates();
    let pick = |c: &Candidate| Chosen {
        name: c.name.clone(),
        ip: c.ip,
    };
    if bind == "auto" {
        return match best(&cands) {
            Some(c) => Ok(pick(c)),
            None => bail!(
                "nenhuma placa de rede local encontrada; defina `bind` no config.toml. Placas: {}",
                describe(&cands)
            ),
        };
    }
    if let Ok(ip) = bind.parse::<Ipv4Addr>() {
        let found = cands.iter().find(|c| c.ip == ip);
        return Ok(Chosen {
            name: found.map(|c| c.name.clone()).unwrap_or_default(),
            ip,
        });
    }
    match cands.iter().find(|c| c.name.eq_ignore_ascii_case(bind)) {
        Some(c) => Ok(pick(c)),
        None => bail!(
            "placa \"{bind}\" não encontrada. Placas: {}",
            describe(&cands)
        ),
    }
}

fn describe(cands: &[Candidate]) -> String {
    cands
        .iter()
        .map(|c| format!("{} ({})", c.name, c.ip))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A placa por onde sai a conexão para `peer`, para descobrir o MAC usado.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // usado pelo cliente
pub fn mac_for_local_ip(ip: Ipv4Addr) -> Option<[u8; 6]> {
    candidates().into_iter().find(|c| c.ip == ip)?.mac
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, label: &str, ip: &str, gateway: bool, physical: bool) -> Candidate {
        Candidate {
            name: name.into(),
            label: label.into(),
            ip: ip.parse().unwrap(),
            mac: None,
            up: true,
            loopback: false,
            tun: false,
            physical,
            gateway,
            wireless: false,
            speed: None,
        }
    }

    #[test]
    fn prefere_a_lan_a_vpn_wsl_e_hyper_v() {
        let cands = vec![
            c("vpn0", "FortiClient VPN", "10.212.134.5", true, false),
            c("eth1", "vEthernet (WSL)", "172.28.80.1", false, false),
            c(
                "eth2",
                "vEthernet (Default Switch)",
                "172.17.0.1",
                false,
                false,
            ),
            c("lo", "Loopback", "127.0.0.1", false, false),
            c("eth3", "Ethernet 2", "169.254.10.3", false, true),
            c(
                "eth0",
                "Ethernet Intel(R) I219-V",
                "192.168.0.42",
                true,
                true,
            ),
        ];
        assert_eq!(best(&cands).unwrap().ip.to_string(), "192.168.0.42");
    }

    #[test]
    fn tailscale_cgnat_fica_de_fora() {
        let cands = vec![
            c("tailscale0", "", "100.101.102.103", false, false),
            c("Wi-Fi", "Intel Wi-Fi 6 AX201", "10.0.0.7", true, true),
        ];
        assert_eq!(best(&cands).unwrap().name, "Wi-Fi");
        assert!(score(&c("x", "", "100.64.0.1", true, true)).is_none());
    }

    #[test]
    fn palavra_curta_nao_pega_dentro_de_outra() {
        // "Adaptador" contém "tap", mas não é TAP.
        assert!(score(&c("eth0", "Adaptador Ethernet", "192.168.1.2", true, true)).is_some());
        assert!(score(&c("tap0", "", "192.168.1.2", false, false)).is_none());
        assert!(score(&c("wg0", "", "10.6.0.2", false, false)).is_none());
    }

    #[test]
    fn sem_lan_nao_escolhe_nada() {
        let cands = vec![c("vpn0", "OpenVPN TAP", "10.8.0.2", true, false)];
        assert!(best(&cands).is_none());
    }
}
