//! Canal local entre a janela (`crab gui`) e o serviço que está rodando.
//!
//! O serviço manda o [`State`] sempre que algo muda e as linhas novas do log; a janela manda
//! [`Cmd`]. Mesmo formato do protocolo de rede (tamanho + postcard), sem TLS: o canal só
//! existe na máquina e só para o usuário.
//!
//! - Linux: socket Unix em `$XDG_RUNTIME_DIR/crab.sock` (pasta 0700 do usuário).
//! - Windows: named pipe `\\.\pipe\crab-<usuário>`, sem clientes remotos.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{brand::Status, config::Side, proto::Rect};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Server,
    Client,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub name: String,
    pub fingerprint: String,
    pub connected: bool,
}

/// Tudo o que a janela mostra.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub role: Role,
    pub version: String,
    /// Nome deste computador.
    pub name: String,
    pub status: Status,
    /// Servidor: onde escuta (`IP:porta`). Cliente: servidor configurado (`auto` ou IP).
    pub address: String,
    /// Servidor: placa de rede usada.
    pub interface: String,
    /// Telas deste computador e do outro, quando conhecidas.
    pub local_screen: Option<Rect>,
    pub peer_screen: Option<Rect>,
    /// Servidor: de que lado fica o cliente e a tecla de troca.
    pub side: Side,
    pub switch_key: String,
    pub peers: Vec<PeerInfo>,
    /// Cliente: pausado pelo usuário.
    pub paused: bool,
    /// `None` se o início automático não estiver instalado.
    pub autostart: Option<bool>,
    /// Tempo de ida e volta até o outro lado (média recente), quando conectado.
    pub latency_ms: Option<u32>,
    /// Versão nova publicada, se houver.
    pub update_available: Option<String>,
    /// Andamento ou erro da atualização.
    pub update_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    SetSide(Side),
    SetSwitchKey(String),
    /// Esquece um pareamento (servidor: um cliente; cliente: o servidor).
    Forget(String),
    SetPaused(bool),
    /// Cliente: `auto` ou `IP[:porta]`.
    SetServer(String),
    SetAutostart(bool),
    /// Servidor: aceitar (`true`) ou recusar o pareamento em andamento.
    AnswerPairing(bool),
    /// Baixar e instalar a versão nova.
    Update,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    State(Box<State>),
    Log(Vec<String>),
}

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

#[cfg(unix)]
fn socket_path() -> Result<std::path::PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .map_or_else(crate::config::data_dir, Ok)?;
    Ok(dir.join("crab.sock"))
}

#[cfg(windows)]
fn pipe_name() -> String {
    let user: String = std::env::var("USERNAME")
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    format!(r"\\.\pipe\crab-{user}")
}

/// Conecta no serviço (pela janela).
pub async fn connect() -> Result<Box<dyn Stream>> {
    #[cfg(unix)]
    {
        let s = tokio::net::UnixStream::connect(socket_path()?)
            .await
            .context("o Crab não está rodando")?;
        Ok(Box::new(s))
    }
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        let name = pipe_name();
        for _ in 0..20 {
            match ClientOptions::new().open(&name) {
                Ok(c) => return Ok(Box::new(c)),
                // Todas as instâncias ocupadas: espera a próxima.
                Err(e) if e.raw_os_error() == Some(231) => {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await
                }
                Err(e) => return Err(e).context("o Crab não está rodando"),
            }
        }
        anyhow::bail!("o Crab está ocupado")
    }
}

/// Lado do serviço: aceita conexões da janela.
pub struct Listener {
    #[cfg(unix)]
    inner: tokio::net::UnixListener,
    #[cfg(windows)]
    next: tokio::net::windows::named_pipe::NamedPipeServer,
}

impl Listener {
    /// `Ok(None)` se outro serviço do Crab já está atendendo.
    pub async fn bind() -> Result<Option<Self>> {
        #[cfg(unix)]
        {
            let path = socket_path()?;
            if tokio::net::UnixStream::connect(&path).await.is_ok() {
                return Ok(None);
            }
            let _ = std::fs::remove_file(&path); // sobra de um serviço que caiu
            let inner = tokio::net::UnixListener::bind(&path)
                .with_context(|| format!("{}", path.display()))?;
            Ok(Some(Self { inner }))
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            match ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(pipe_name())
            {
                Ok(next) => Ok(Some(Self { next })),
                // Acesso negado: o pipe já existe (outro serviço).
                Err(e) if e.raw_os_error() == Some(5) => Ok(None),
                Err(e) => Err(e.into()),
            }
        }
    }

    pub async fn accept(&mut self) -> Result<Box<dyn Stream>> {
        #[cfg(unix)]
        {
            let (s, _) = self.inner.accept().await?;
            Ok(Box::new(s))
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            self.next.connect().await?;
            let next = ServerOptions::new()
                .reject_remote_clients(true)
                .create(pipe_name())?;
            Ok(Box::new(std::mem::replace(&mut self.next, next)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{read_frame, write_frame};

    #[tokio::test]
    async fn estado_e_comando_ida_e_volta() {
        let state = State {
            role: Role::Server,
            version: "0.3.0".into(),
            name: "DEV".into(),
            status: Status::Connected {
                peer: "hd-fedora".into(),
            },
            address: "192.168.0.10:24801".into(),
            interface: "Ethernet".into(),
            local_screen: Some(Rect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            }),
            peer_screen: None,
            side: Side::Left,
            switch_key: "ScrollLock".into(),
            peers: vec![PeerInfo {
                name: "hd-fedora".into(),
                fingerprint: "abc".into(),
                connected: true,
            }],
            paused: false,
            autostart: Some(true),
            latency_ms: Some(4),
            update_available: Some("0.5.0".into()),
            update_status: None,
        };
        let (mut a, mut b) = tokio::io::duplex(1 << 16);
        write_frame(&mut a, &Event::State(Box::new(state.clone())))
            .await
            .unwrap();
        write_frame(&mut a, &Cmd::SetSide(Side::Top)).await.unwrap();
        assert_eq!(
            read_frame::<_, Event>(&mut b).await.unwrap(),
            Some(Event::State(Box::new(state)))
        );
        assert_eq!(
            read_frame::<_, Cmd>(&mut b).await.unwrap(),
            Some(Cmd::SetSide(Side::Top))
        );
    }
}
