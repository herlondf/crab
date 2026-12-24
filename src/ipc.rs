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
    /// Servidor: de que lado fica este cliente.
    pub side: Option<Side>,
    /// Servidor: o trecho da borda que leva a ele (fração da borda).
    pub start: f64,
    pub end: f64,
    /// Servidor: a tela dele, quando conectado.
    pub screen: Option<Rect>,
    /// Servidor: tempo de ida e volta até ele, quando conectado.
    pub latency_ms: Option<u32>,
    /// Servidor: mostrar a tela dele quando o foco entrar (se ele compartilhar).
    pub stream: bool,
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
    /// A rede deste computador e a qualidade da conexão.
    pub net: Option<NetView>,
    /// Arquivos: se dá para enviar, a cópia em andamento e a pasta fixa.
    pub files: Option<FilesView>,
    /// Cliente: mostrar a tela deste computador no servidor.
    pub share_screen: Option<ShareScreen>,
    /// Cliente: usar o som e o microfone do servidor (mesmo formato: ligado e funcionando).
    pub share_audio: Option<ShareScreen>,
    /// Servidor: a tela que a janela da tela mostra agora.
    pub screen: Option<crate::screen::ScreenView>,
    /// Servidor no Windows: roda como administrador? (Sem isso, programas elevados ficam
    /// sem teclado e mouse compartilhados.) `None` fora do Windows.
    pub elevated: Option<bool>,
    /// Versão nova publicada, se houver.
    pub update_available: Option<String>,
    /// Andamento ou erro da atualização.
    pub update_status: Option<String>,
    /// Resultado de "Procurar atualização".
    pub update_note: Option<String>,
    /// Cliente conectado a um servidor sem tela: a disposição dos computadores, editável.
    pub server_layout: Option<crate::proto::HubLayout>,
    /// Cliente conectado: o teclado e o mouse do servidor estão aqui agora?
    pub focus_here: Option<bool>,
    /// Cliente: `Some(false)` quando o servidor não tem som.
    pub server_audio: Option<bool>,
    /// Cliente: movimento do mouse por UDP (ligado nas preferências; chegando por UDP agora).
    pub mouse_udp: Option<ShareScreen>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShareScreen {
    /// Ligado nas preferências.
    pub on: bool,
    /// Funcionando (portal liberou a tela e o GStreamer está instalado).
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilesView {
    /// O outro computador está conectado e entende arquivos.
    pub available: bool,
    pub transfer: Option<crate::files::TransferView>,
    /// "Usar sempre esta pasta"; `None`: perguntar a cada vez.
    pub save_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetView {
    /// A placa da LAN deste computador.
    pub link: Option<crate::netopt::LinkInfo>,
    /// Medidas da última hora.
    pub hour: crate::net::Summary,
    pub test: Option<crate::net::TestView>,
    /// Resultado da última ação (otimizar, restaurar, reconectar).
    pub action: Option<String>,
}

impl NetView {
    pub fn now(stats: &crate::net::NetStats) -> Self {
        Self {
            link: crate::netopt::cached(),
            hour: stats.hour(),
            test: stats.test_view(),
            action: crate::netopt::last_action(),
        }
    }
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
    /// Windows: pedir administrador (UAC) e reiniciar o servidor elevado.
    Elevate,
    /// Testar a rede por 30 s.
    NetTest,
    /// Otimizar a placa de rede deste computador.
    NetOptimize,
    /// Desfazer a otimização.
    NetRestore,
    /// Linux: reconectar o Wi-Fi para valer a mudança.
    NetReconnect,
    Quit,
    // Novos comandos sempre no fim: a posição é o número no fio (versões diferentes da
    // janela e do serviço continuam se entendendo).
    /// Escolher arquivos e mandar ao outro computador.
    SendFiles,
    /// Mandar estes arquivos (caminhos absolutos; `crab enviar`).
    SendPaths(Vec<String>),
    CancelTransfer,
    /// Pasta fixa para os arquivos recebidos (`None`: perguntar sempre).
    SetSaveDir(Option<String>),
    /// Escolher a pasta fixa pelo seletor.
    ChooseSaveDir,
    /// Servidor: muda o lado de um cliente (impressão digital).
    SetPeerSide(String, Side),
    /// Servidor: mostrar ou não a tela de um cliente (impressão digital).
    SetPeerStream(String, bool),
    /// Cliente: mostrar a tela deste computador no servidor (reinicia o Crab).
    SetShareScreen(bool),
    /// A janela da tela quer receber os quadros (`Event::Frame`).
    WatchScreen,
    /// Servidor: onde um cliente encosta (impressão digital, lado, começo e fim do trecho).
    SetPeerPlace(String, Side, f64, f64),
    /// Procurar atualização agora.
    CheckUpdate,
    /// Cliente: usar o som e o microfone do servidor (reinicia o Crab).
    SetShareAudio(bool),
    /// Cliente: grava a disposição do servidor sem tela.
    SetServerLayout(crate::proto::HubLayout),
    /// Cliente: movimento do mouse por UDP (`true`) ou pelo TCP (reconecta).
    SetMouseUdp(bool),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    State(Box<State>),
    Log(Vec<String>),
    /// O Crab vai sair (atualização, desinstalação): a janela fecha junto.
    Closing,
    /// Um quadro da tela vista (só para quem pediu `WatchScreen`).
    Frame(Vec<u8>),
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

/// Já há um serviço do Crab atendendo esta conta? (Ocupado também conta: ele está lá.)
#[cfg_attr(not(windows), allow(dead_code))] // no Linux quem sobe é o systemd
pub fn service_present() -> bool {
    #[cfg(unix)]
    {
        socket_path().is_ok_and(|p| std::os::unix::net::UnixStream::connect(p).is_ok())
    }
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        // Abrir e soltar na hora pode quebrar a instância do outro lado: aqui só se olha se o
        // pipe existe (ocupado = 231 também é existir).
        let name = pipe_name();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let Ok(rt) = rt else { return false };
        rt.block_on(async {
            match ClientOptions::new().open(&name) {
                Ok(_) => true,
                Err(e) => e.raw_os_error() == Some(231),
            }
        })
    }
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
    #[cfg(windows)]
    sa: pipe_security::Attributes,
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
            let sa = pipe_security::new()?;
            // SAFETY: `sa` vive até o fim da chamada.
            let first = unsafe {
                ServerOptions::new()
                    .first_pipe_instance(true)
                    .reject_remote_clients(true)
                    .create_with_security_attributes_raw(pipe_name(), sa.as_ptr())
            };
            match first {
                Ok(next) => Ok(Some(Self { next, sa })),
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
            let connected = self.next.connect().await;
            // A próxima instância nasce antes de soltar esta: o pipe nunca fica sem nenhuma.
            // SAFETY: `self.sa` vive tanto quanto o Listener.
            let next = unsafe {
                ServerOptions::new()
                    .reject_remote_clients(true)
                    .create_with_security_attributes_raw(pipe_name(), self.sa.as_ptr())?
            };
            let this = std::mem::replace(&mut self.next, next);
            // Um cliente que abriu e fechou rápido (quem só olha se o Crab está rodando) deixa
            // esta instância inútil: ela sai e a nova fica esperando. Antes, a instância
            // quebrada ficava e todo mundo recebia "ocupado" dali em diante.
            connected?;
            Ok(Box::new(this))
        }
    }
}

/// O pipe aceita só o usuário (e o sistema e os administradores), com rótulo de integridade
/// média: o servidor elevado cria o pipe e a janela comum ainda consegue conectar.
#[cfg(windows)]
mod pipe_security {
    use anyhow::{Context, Result};
    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree},
            Security::{
                Authorization::{
                    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                    SDDL_REVISION_1,
                },
                GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
                TOKEN_USER, TokenUser,
            },
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        },
        core::{HSTRING, PWSTR},
    };

    pub struct Attributes {
        sa: Box<SECURITY_ATTRIBUTES>,
        sd: PSECURITY_DESCRIPTOR,
    }

    // O descritor é só lido pelo sistema ao criar cada instância do pipe.
    unsafe impl Send for Attributes {}
    unsafe impl Sync for Attributes {}

    impl Attributes {
        pub fn as_ptr(&self) -> *mut std::ffi::c_void {
            &*self.sa as *const SECURITY_ATTRIBUTES as *mut std::ffi::c_void
        }
    }

    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: alocado por ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.sd.0)));
            }
        }
    }

    pub fn user_sid() -> Result<String> {
        // SAFETY: token do próprio processo; buffer do tamanho pedido pelo sistema.
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
            let mut len = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
            let mut buf = vec![0u8; len as usize];
            let r = GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                len,
                &mut len,
            );
            let _ = CloseHandle(token);
            r?;
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut s = PWSTR::null();
            ConvertSidToStringSidW(user.User.Sid, &mut s)?;
            let sid = s.to_string()?;
            let _ = LocalFree(Some(HLOCAL(s.0.cast())));
            Ok(sid)
        }
    }

    pub fn new() -> Result<Attributes> {
        let sid = user_sid().context("SID do usuário")?;
        let sddl = HSTRING::from(format!(
            "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{sid})S:(ML;;NW;;;ME)"
        ));
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: a string vive até o fim; o descritor é liberado no Drop.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut sd,
                None,
            )?;
        }
        Ok(Attributes {
            sa: Box::new(SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            }),
            sd,
        })
    }
}

#[cfg(windows)]
pub use pipe_security::user_sid;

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
                side: None,
                start: 0.0,
                end: 1.0,
                screen: None,
                latency_ms: None,
                stream: true,
            }],
            paused: false,
            autostart: Some(true),
            latency_ms: Some(4),
            net: None,
            files: None,
            share_screen: None,
            share_audio: None,
            screen: None,
            elevated: Some(true),
            update_available: Some("0.5.0".into()),
            update_status: None,
            update_note: None,
            server_layout: None,
            focus_here: None,
            server_audio: None,
            mouse_udp: None,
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
