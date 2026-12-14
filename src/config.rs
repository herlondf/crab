//! Configuração (`config.toml`) e os arquivos que o Crab guarda.
//!
//! - Linux: `~/.config/crab/config.toml`, dados em `~/.local/share/crab/`.
//! - Windows: `%APPDATA%\crab\config.toml`, dados em `%LOCALAPPDATA%\crab\`.
//!
//! Tudo no arquivo é opcional.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::proto;

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))] // usado pelo cliente
    pub client: ClientConfig,
    #[serde(default)]
    pub files: FilesConfig,
}

/// Arquivos recebidos.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct FilesConfig {
    /// Pasta fixa ("usar sempre esta pasta"). Sem ela, o Crab pergunta a cada vez.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_dir: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServerConfig {
    /// Nome mostrado ao cliente. Padrão: nome da máquina.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// De que lado do servidor fica o cliente.
    pub client_side: Side,
    /// Tecla que troca de máquina. Nome do `keymap::switch_key_vk`.
    pub switch_key: String,
    /// Onde escutar: `auto` (placa da rede local), um IP ou o nome de uma placa.
    pub bind: String,
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            name: None,
            client_side: Side::Right,
            switch_key: "ScrollLock".into(),
            bind: "auto".into(),
            port: proto::PORT,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct ClientConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `auto` (procura por mDNS) ou `IP[:porta]`.
    pub server: String,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            name: None,
            server: "auto".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = config_path()?;
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("{}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("{}", path.display())),
        }
    }
}

impl Config {
    /// Grava o arquivo inteiro (as opções mudadas pela interface).
    pub fn save(&self) -> Result<()> {
        let path = config_path()?;
        std::fs::create_dir_all(path.parent().context("caminho sem pasta")?)?;
        let text = format!(
            "# Configuração do Crab. A interface da bandeja também grava aqui.\n\n{}",
            toml::to_string_pretty(self)?
        );
        std::fs::write(&path, text).with_context(|| format!("{}", path.display()))
    }
}

/// Muda e grava o config.toml (pela interface). Falhar aqui só vai para o log.
pub fn update(change: impl FnOnce(&mut Config)) {
    let result = Config::load().and_then(|mut c| {
        change(&mut c);
        c.save()
    });
    if let Err(err) = result {
        tracing::warn!("não deu para gravar a configuração: {err:#}");
    }
}

pub fn config_path() -> Result<PathBuf> {
    Ok(dirs::config_dir()
        .context("pasta de configuração desconhecida")?
        .join("crab")
        .join("config.toml"))
}

/// Pasta dos dados do Crab (certificado, pares), criada se faltar.
pub fn data_dir() -> Result<PathBuf> {
    let dir = dirs::data_local_dir()
        .context("pasta de dados desconhecida")?
        .join("crab");
    std::fs::create_dir_all(&dir).with_context(|| format!("{}", dir.display()))?;
    Ok(dir)
}

pub fn hostname() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

/// As máquinas pareadas, em `peers.toml`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Peers {
    /// Lado servidor: clientes aceitos.
    #[serde(default)]
    pub clients: Vec<Peer>,
    /// Lado cliente: o servidor confiável.
    pub server: Option<Peer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Peer {
    pub name: String,
    /// SHA-256 do certificado, em hexadecimal.
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
}

impl Peers {
    fn path() -> Result<PathBuf> {
        Ok(data_dir()?.join("peers.toml"))
    }

    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("{}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("{}", path.display())),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn client(&self, fingerprint: &str) -> Option<&Peer> {
        self.clients.iter().find(|p| p.fingerprint == fingerprint)
    }

    /// Guarda ou atualiza um cliente.
    pub fn add_client(&mut self, peer: Peer) {
        self.clients.retain(|p| p.fingerprint != peer.fingerprint);
        self.clients.push(peer);
    }
}

/// Lê `IP` ou `IP:porta`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // usado pelo cliente
pub fn parse_addr(text: &str) -> Result<std::net::SocketAddr> {
    if let Ok(addr) = text.parse() {
        return Ok(addr);
    }
    if let Ok(ip) = text.parse::<std::net::IpAddr>() {
        return Ok((ip, proto::PORT).into());
    }
    bail!("endereço inválido: {text} (use IP ou IP:porta)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arquivo_vazio_usa_padroes() {
        let c: Config = toml::from_str("").unwrap();
        assert_eq!(c.server.client_side, Side::Right);
        assert_eq!(c.server.port, proto::PORT);
        assert_eq!(c.client.server, "auto");
    }

    #[test]
    fn le_um_arquivo_completo() {
        let c: Config = toml::from_str(
            r#"
            [server]
            client_side = "left"
            switch_key = "Pause"
            bind = "192.168.0.10"

            [client]
            server = "192.168.0.10:24801"
            "#,
        )
        .unwrap();
        assert_eq!(c.server.client_side, Side::Left);
        assert_eq!(c.server.switch_key, "Pause");
        assert_eq!(parse_addr(&c.client.server).unwrap().port(), 24801);
    }

    #[test]
    fn grava_e_le_de_volta() {
        let mut c = Config::default();
        c.server.client_side = Side::Top;
        c.server.switch_key = "Pause".into();
        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.server.client_side, Side::Top);
        assert_eq!(back.server.switch_key, "Pause");
        assert_eq!(back.client.server, "auto");
    }

    #[test]
    fn campo_desconhecido_da_erro() {
        assert!(toml::from_str::<Config>("[server]\nlado = \"left\"").is_err());
    }

    #[test]
    fn endereco_sem_porta_usa_a_padrao() {
        assert_eq!(parse_addr("10.0.0.2").unwrap().port(), proto::PORT);
        assert!(parse_addr("servidor").is_err());
    }
}
