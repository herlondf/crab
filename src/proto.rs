//! Protocolo entre servidor e cliente.
//!
//! Cada mensagem vai como `u32` (little endian) com o tamanho, seguido do `Msg` em `postcard`.
//! O canal por baixo é TLS (ver `tls.rs`).

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Sobe quando uma mudança quebra a compatibilidade entre versões.
pub const VERSION: u16 = 1;

/// Vai no `Welcome`: a partir de 2 o servidor entende arquivos (`FilesOffer` e companhia). O
/// cliente continua mandando `VERSION` no `Hello`, para não ser recusado por servidor antigo.
/// 3: também a tela (miniatura e tela cheia, `ScreenShare` e companhia).
/// 4: também o som e o microfone (`AudioOpen`, `Audio`).
/// 5: a disposição do servidor sem tela editável pelos clientes (`LayoutWanted` e companhia).
/// 6: movimento do mouse por UDP (`UdpWanted`, `UdpSetup`; ver `udp.rs`).
pub const FEATURES: u16 = 6;
/// Versão do `Welcome` a partir da qual o servidor entende arquivos.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // usado pelo cliente
pub const FILES_SINCE: u16 = 2;
/// Versão do `Welcome` a partir da qual o servidor mostra a tela dos clientes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const SCREEN_SINCE: u16 = 3;
/// Versão do `Welcome` a partir da qual o servidor toca o som e manda o microfone.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const AUDIO_SINCE: u16 = 4;
/// Versão do `Welcome` a partir da qual o servidor entende `LayoutWanted` e `SetLayout`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const LAYOUT_SINCE: u16 = 5;
/// Versão do `Welcome` a partir da qual o servidor manda o movimento do mouse por UDP.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub const UDP_SINCE: u16 = 6;

/// A disposição do servidor sem tela: os computadores numa área só, como os monitores nas
/// configurações de tela do sistema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubLayout {
    /// Tecla que troca de computador.
    pub switch_key: String,
    pub clients: Vec<HubClient>,
    /// O computador com o teclado e o mouse agora.
    pub active: Option<String>,
    /// Teclados e mouses ligados no servidor.
    pub devices: Vec<HubDevice>,
}

/// Um teclado ou mouse ligado no servidor sem tela.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubDevice {
    pub name: String,
    /// `teclado` ou `mouse`.
    pub kind: String,
    /// Vai para os clientes (`false`: fica só no servidor).
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubClient {
    pub name: String,
    pub connected: bool,
    /// Canto de cima à esquerda, na área de todos (pixels).
    pub x: i32,
    pub y: i32,
    /// Tamanho das telas do computador (todas juntas).
    pub width: u32,
    pub height: u32,
}

/// Porta TCP padrão.
pub const PORT: u16 = 24801;

/// Limite de uma mensagem. O maior caso é o clipboard.
pub const MAX_FRAME: usize = 4 * 1024 * 1024;

/// Maior texto de clipboard enviado. O que passar disso não atravessa.
pub const MAX_CLIPBOARD: usize = 1024 * 1024;

/// Um retângulo de tela, em pixels lógicos do cliente.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// O menor retângulo que cobre todos.
    pub fn bounds(rects: &[Rect]) -> Option<Rect> {
        let first = rects.first()?;
        let (mut x0, mut y0) = (first.x, first.y);
        let (mut x1, mut y1) = (first.right(), first.bottom());
        for r in &rects[1..] {
            x0 = x0.min(r.x);
            y0 = y0.min(r.y);
            x1 = x1.max(r.right());
            y1 = y1.max(r.bottom());
        }
        Some(Rect {
            x: x0,
            y: y0,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        })
    }

    /// Primeira coluna fora do retângulo.
    pub fn right(&self) -> i32 {
        self.x + self.width as i32
    }

    /// Primeira linha fora do retângulo.
    pub fn bottom(&self) -> i32 {
        self.y + self.height as i32
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Msg {
    /// Primeira mensagem do cliente.
    Hello {
        version: u16,
        name: String,
        /// Telas do cliente. Vazio se o cliente não souber.
        screens: Vec<Rect>,
        /// MAC da placa usada na conexão, para o Wake-on-LAN depois do MVP.
        mac: Option<[u8; 6]>,
    },
    /// Resposta do servidor: o cliente está pareado e a sessão começou.
    Welcome {
        version: u16,
        name: String,
    },
    /// O servidor não conhece o cliente e pediu confirmação ao usuário.
    PairPending,
    /// O servidor recusou a conexão.
    Rejected {
        reason: String,
    },

    /// O foco foi para o cliente. Posição absoluta em pixels lógicos do cliente.
    Enter {
        x: f64,
        y: f64,
    },
    /// O foco voltou para o servidor. O cliente solta toda tecla e botão.
    Leave,
    /// Tecla física, em keycode do evdev (já convertida no servidor).
    Key {
        code: u32,
        pressed: bool,
    },
    /// Botão do mouse, em código do evdev (`BTN_LEFT` = 0x110).
    Button {
        code: u32,
        pressed: bool,
    },
    /// Posição absoluta do cursor, em pixels lógicos do cliente.
    Motion {
        x: f64,
        y: f64,
    },
    /// Rolagem em unidades de 1/120 de dente da roda. `y` positivo rola para baixo.
    Scroll {
        dx: i32,
        dy: i32,
    },
    /// Texto do clipboard, nos dois sentidos.
    Clipboard {
        text: String,
    },

    Ping,
    Pong,

    // ---- Arquivos (só entre lados com `FEATURES` >= 2; ver `files.rs`)
    /// O cliente entende arquivos (resposta ao `Welcome` com `FEATURES` >= 2).
    Features,
    /// Arquivos copiados de um lado: só os nomes e o tamanho; o conteúdo vai por outra conexão.
    FilesOffer {
        id: u64,
        names: Vec<String>,
        /// Total em bytes (0: desconhecido).
        total: u64,
    },
    /// Quem recebe pergunta onde salvar e busca a oferta `id` (Ctrl+V ou "Enviar arquivos").
    PasteFiles {
        id: u64,
    },
    /// Servidor → cliente: abra uma conexão de dados e mande a oferta `id`.
    Pull {
        id: u64,
    },
    /// Primeira mensagem de uma conexão de dados, no lugar do `Hello`.
    DataOpen {
        offer: u64,
        client_sends: bool,
    },

    // ---- Tela (só entre lados com `FEATURES` >= 3; ver `screen.rs`)
    /// Cliente → servidor: este computador pode mostrar a tela dele (tamanho em pixels).
    ScreenShare {
        width: u32,
        height: u32,
    },
    /// Servidor → cliente: mande a tela (0: pare; 1: miniatura; 2: tela cheia).
    StreamWanted {
        quality: u8,
    },
    /// Primeira mensagem de uma conexão de tela, no lugar do `Hello`.
    StreamOpen,
    /// Um quadro da tela, em JPEG (na conexão de tela).
    Frame {
        jpeg: Vec<u8>,
    },

    // ---- Som e microfone (só entre lados com `FEATURES` >= 4; ver `audio.rs`)
    /// Primeira mensagem de uma conexão de áudio, no lugar do `Hello`.
    AudioOpen,
    /// 20 ms de áudio (PCM 16 bits, 48 kHz): o som do cliente (estéreo) ou o microfone do
    /// servidor (mono).
    Audio {
        data: Vec<u8>,
    },

    // ---- Disposição do servidor sem tela (só entre lados com `FEATURES` >= 5)
    /// Cliente: quer ver a disposição (recebe `Layout` agora e a cada mudança).
    LayoutWanted,
    /// Servidor: a disposição atual.
    Layout(HubLayout),
    /// Cliente: grava esta disposição (o servidor manda o `Layout` novo a todos que querem ver).
    SetLayout(HubLayout),
    /// Servidor, na conexão de áudio: aqui não tem som nem microfone (o cliente não tenta de
    /// novo nesta sessão).
    AudioUnavailable,

    // ---- Movimento do mouse por UDP (só entre lados com `FEATURES` >= 6; ver `udp.rs`)
    /// Cliente: quer o movimento do mouse por UDP.
    UdpWanted,
    /// Servidor: a porta UDP, a chave desta sessão e o número dela.
    UdpSetup {
        port: u16,
        key: Vec<u8>,
        token: u64,
    },
}

pub async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, msg: &Msg) -> Result<()> {
    write_frame(w, msg).await
}

/// Lê uma mensagem. `Ok(None)` quando o outro lado fechou a conexão entre mensagens.
pub async fn read_msg<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<Msg>> {
    read_frame(r).await
}

/// Escreve qualquer valor no mesmo formato (tamanho + postcard). Usado também pelo canal local
/// entre a janela e o serviço.
pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, msg: &T) -> Result<()> {
    let body = postcard::to_stdvec(msg)?;
    if body.len() > MAX_FRAME {
        bail!("mensagem grande demais: {} bytes", body.len());
    }
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    w.write_all(&frame).await?;
    w.flush().await?;
    Ok(())
}

pub async fn read_frame<R: AsyncRead + Unpin, T: for<'de> Deserialize<'de>>(
    r: &mut R,
) -> Result<Option<T>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        bail!("mensagem grande demais: {len} bytes");
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(Some(postcard::from_bytes(&body)?))
}

/// Junta movimentos seguidos: de cada sequência de `Motion` fica só o último, porque a posição
/// é absoluta. Teclas, botões e o resto ficam todos, na mesma ordem.
pub fn coalesce(msgs: Vec<Msg>) -> Vec<Msg> {
    let mut out: Vec<Msg> = Vec::with_capacity(msgs.len());
    for m in msgs {
        if matches!(m, Msg::Motion { .. })
            && let Some(last @ Msg::Motion { .. }) = out.last_mut()
        {
            *last = m;
            continue;
        }
        out.push(m);
    }
    out
}

/// Escreve várias mensagens numa escrita só (um registro TLS, um pacote quando cabe).
pub async fn write_batch<W: AsyncWrite + Unpin>(w: &mut W, msgs: &[Msg]) -> Result<()> {
    let mut buf = Vec::with_capacity(msgs.len() * 24);
    for m in msgs {
        let body = postcard::to_stdvec(m)?;
        buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
        buf.extend_from_slice(&body);
    }
    w.write_all(&buf).await?;
    w.flush().await?;
    Ok(())
}

/// Média recente do tempo de ida e volta (cada medida nova pesa 30%).
#[derive(Debug, Default)]
pub struct Latency(std::sync::Mutex<Option<f64>>);

impl Latency {
    pub fn record(&self, rtt: std::time::Duration) -> f64 {
        let ms = rtt.as_secs_f64() * 1000.0;
        let mut v = self.0.lock().unwrap();
        let avg = v.map_or(ms, |old| old * 0.7 + ms * 0.3);
        *v = Some(avg);
        avg
    }

    pub fn clear(&self) {
        *self.0.lock().unwrap() = None;
    }

    pub fn ms(&self) -> Option<u32> {
        self.0.lock().unwrap().map(|v| v.round() as u32)
    }
}

/// Corta o texto em `MAX_CLIPBOARD` bytes, sem partir um caractere.
pub fn clip_text(text: &str) -> &str {
    if text.len() <= MAX_CLIPBOARD {
        return text;
    }
    let mut end = MAX_CLIPBOARD;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ida_e_volta() {
        let msgs = vec![
            Msg::Hello {
                version: VERSION,
                name: "fedora".into(),
                screens: vec![Rect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                }],
                mac: Some([1, 2, 3, 4, 5, 6]),
            },
            Msg::Key {
                code: 30,
                pressed: true,
            },
            Msg::Motion { x: 10.5, y: -3.0 },
            Msg::Scroll { dx: 0, dy: -120 },
            Msg::Clipboard {
                text: "ação, pão, über".into(),
            },
            Msg::Leave,
        ];
        let (mut a, mut b) = tokio::io::duplex(1 << 16);
        for m in &msgs {
            write_msg(&mut a, m).await.unwrap();
        }
        drop(a);
        for m in &msgs {
            assert_eq!(read_msg(&mut b).await.unwrap().as_ref(), Some(m));
        }
        assert_eq!(read_msg(&mut b).await.unwrap(), None);
    }

    #[tokio::test]
    async fn recusa_frame_gigante() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&(u32::MAX).to_le_bytes()).await.unwrap();
        assert!(read_msg(&mut b).await.is_err());
    }

    #[test]
    fn junta_movimentos_mas_preserva_cliques_e_ordem() {
        let m = |x: f64| Msg::Motion { x, y: 0.0 };
        let click = Msg::Button {
            code: 0x110,
            pressed: true,
        };
        let out = coalesce(vec![m(1.0), m(2.0), m(3.0), click.clone(), m(4.0), m(5.0)]);
        assert_eq!(out, vec![m(3.0), click, m(5.0)]);
    }

    #[tokio::test]
    async fn lote_le_igual_a_mensagens_soltas() {
        let msgs = vec![
            Msg::Motion { x: 1.0, y: 2.0 },
            Msg::Key {
                code: 30,
                pressed: true,
            },
            Msg::Ping,
        ];
        let (mut a, mut b) = tokio::io::duplex(1 << 16);
        write_batch(&mut a, &msgs).await.unwrap();
        for m in &msgs {
            assert_eq!(read_msg(&mut b).await.unwrap().as_ref(), Some(m));
        }
    }

    #[test]
    fn bounds_de_duas_telas() {
        let a = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let b = Rect {
            x: 1920,
            y: -200,
            width: 1280,
            height: 1024,
        };
        assert_eq!(
            Rect::bounds(&[a, b]),
            Some(Rect {
                x: 0,
                y: -200,
                width: 3200,
                height: 1280
            })
        );
    }

    #[test]
    fn corta_sem_partir_caractere() {
        let s = "ç".repeat(MAX_CLIPBOARD); // 2 bytes cada
        let cut = clip_text(&s);
        assert!(cut.len() <= MAX_CLIPBOARD);
        assert!(cut.chars().all(|c| c == 'ç'));
    }
}
