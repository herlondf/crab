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
    /// O papel deste computador (padrão: servidor no Windows, cliente no Linux). Muda com
    /// `crab papel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub papel: Option<Papel>,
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
    /// Servidor sem tela (Linux): os clientes da esquerda para a direita, pelo nome
    /// (`crab ordem`). Os que não estão aqui ficam depois, na ordem em que conectaram.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ordem: Vec<String>,
    /// Servidor sem tela: onde fica cada cliente (canto de cima à esquerda, em pixels, na área
    /// de todos), pelo nome. Gravado pela janela de um cliente; quem não está aqui segue a
    /// `ordem`, à direita dos outros.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub posicoes: std::collections::BTreeMap<String, [i32; 2]>,
    /// Servidor sem tela: teclados e mouses (pelo nome) que ficam só nele, fora do Crab.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dispositivos_desligados: Vec<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            name: None,
            client_side: Side::Right,
            switch_key: "ScrollLock".into(),
            bind: "auto".into(),
            port: proto::PORT,
            ordem: Vec::new(),
            posicoes: Default::default(),
            dispositivos_desligados: Vec::new(),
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
    /// Mostrar a tela deste computador no servidor (miniatura e tela cheia).
    pub share_screen: bool,
    /// Usar o som e o microfone do servidor (o som daqui toca nele; o microfone dele aparece
    /// aqui como "Crab").
    pub share_audio: bool,
    /// Movimento do mouse por UDP (mais fluido no Wi-Fi: um pacote perdido não segura os
    /// outros). `false`: tudo pelo TCP.
    pub mouse_udp: bool,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            name: None,
            server: "auto".into(),
            share_screen: false,
            share_audio: false,
            mouse_udp: true,
        }
    }
}

/// Servidor: o teclado e o mouse ficam aqui. Cliente: recebe de um servidor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Papel {
    Servidor,
    Cliente,
}

impl Papel {
    /// O papel valendo (o padrão de cada sistema se não houver no config.toml).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn current() -> Self {
        Config::load()
            .ok()
            .and_then(|c| c.papel)
            .unwrap_or(if cfg!(windows) {
                Papel::Servidor
            } else {
                Papel::Cliente
            })
    }

    /// O comando do serviço em segundo plano.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn background_args(self) -> &'static str {
        match self {
            Papel::Servidor => "server --background",
            Papel::Cliente => "client --background",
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

/// Windows instalado "para todos os usuários": a pasta comum (`%ProgramData%\Crab`, criada pelo
/// instalador com escrita para todos). Com ela, configuração, certificado e pareamentos são os
/// mesmos em qualquer conta do Windows: o Fedora vê sempre o mesmo servidor.
pub fn shared_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let dir = PathBuf::from(std::env::var_os("ProgramData")?).join("Crab");
        dir.is_dir().then_some(dir)
    }
    #[cfg(not(windows))]
    None
}

/// Instalado para todos os usuários (ver [`shared_dir`]).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn machine_wide() -> bool {
    shared_dir().is_some()
}

fn user_config_path() -> Result<PathBuf> {
    Ok(dirs::config_dir()
        .context("pasta de configuração desconhecida")?
        .join("crab")
        .join("config.toml"))
}

pub fn config_path() -> Result<PathBuf> {
    match shared_dir() {
        Some(dir) => {
            migrate_to_shared(&dir);
            Ok(dir.join("config.toml"))
        }
        None => user_config_path(),
    }
}

/// Pasta só desta conta (o log fica sempre aqui), criada se faltar.
pub fn log_dir() -> Result<PathBuf> {
    let dir = dirs::data_local_dir()
        .context("pasta de dados desconhecida")?
        .join("crab");
    std::fs::create_dir_all(&dir).with_context(|| format!("{}", dir.display()))?;
    Ok(dir)
}

/// Pasta dos dados do Crab (certificado, pares), criada se faltar.
pub fn data_dir() -> Result<PathBuf> {
    match shared_dir() {
        Some(dir) => {
            migrate_to_shared(&dir);
            Ok(dir)
        }
        None => log_dir(),
    }
}

/// Arquivos que passam da conta para a pasta comum.
const SHARED_FILES: [&str; 4] = [
    "identity.crt.der",
    "identity.key.der",
    "peers.toml",
    "rede-original.toml",
];

/// Na primeira vez na pasta comum, leva o certificado, os pareamentos e a configuração desta
/// conta (quem já estava pareado continua pareado). Nada é sobrescrito.
fn migrate_to_shared(shared: &std::path::Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if shared.join("identity.crt.der").exists() {
            return;
        }
        let Ok(old) = log_dir() else { return };
        let mut moved = Vec::new();
        for name in SHARED_FILES {
            let (from, to) = (old.join(name), shared.join(name));
            if from.exists() && !to.exists() && std::fs::copy(&from, &to).is_ok() {
                moved.push(name);
            }
        }
        if let Ok(cfg) = user_config_path() {
            let to = shared.join("config.toml");
            if cfg.exists() && !to.exists() && std::fs::copy(&cfg, &to).is_ok() {
                moved.push("config.toml");
            }
        }
        if !moved.is_empty() {
            tracing::info!(
                ?moved,
                dir = %shared.display(),
                "pareamento e configuração desta conta agora valem para todos os usuários"
            );
        }
    });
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
    /// Servidor: de que lado da tela do servidor este cliente fica.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// Servidor: mostrar a tela deste cliente (padrão: sim, se ele compartilhar).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    /// Servidor: o trecho da borda que leva a ele (fração da borda; padrão: a borda toda).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    /// Servidor: a tela dele da última vez que conectou (para a disposição).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<proto::Rect>,
    /// Cliente: onde o servidor estava da última vez (`IP:porta`). Usado quando a busca na
    /// rede (mDNS) não acha ninguém: no Wi-Fi com mesh o anúncio às vezes não chega.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addr: Option<String>,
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
