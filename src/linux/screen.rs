//! A tela deste computador para o servidor: portal ScreenCast (na mesma sessão do controle
//! remoto) e GStreamer (`pipewiresrc` → JPEG).
//!
//! O `gst-launch-1.0` roda como processo filho e escreve os quadros em `multipart` na saída
//! padrão; só o mais novo interessa (com a rede lenta, os velhos são descartados). Com
//! `CRAB_SCREEN_TEST=1` a fonte é uma imagem de teste animada, sem portal (para testar o
//! caminho todo sem pedir permissão de tela).

use std::{
    io::{BufRead, BufReader, Read},
    os::fd::{AsRawFd, OwnedFd},
    process::{Child, Command, Stdio},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use ashpd::desktop::{
    Session,
    remote_desktop::RemoteDesktop,
    screencast::{OpenPipeWireRemoteOptions, Screencast},
};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::screen::{FULL, THUMB};

enum Source {
    Portal {
        screencast: Screencast,
        session: Arc<Session<RemoteDesktop>>,
        node: u32,
    },
    Test,
}

/// A tela deste computador, pronta para virar quadros.
pub struct Capture {
    source: Source,
    /// Tamanho da tela em pixels.
    pub size: (u32, u32),
}

/// Quadros saindo do GStreamer. Parar = soltar (o processo é encerrado).
pub struct Running {
    child: Child,
    pub frames: watch::Receiver<Option<Arc<Vec<u8>>>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// O GStreamer com o `pipewiresrc` está instalado?
pub fn gstreamer_ok() -> bool {
    let ok = Command::new("gst-inspect-1.0")
        .arg("pipewiresrc")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        warn!(
            "para mostrar a tela, instale o GStreamer do PipeWire: Debian/Ubuntu `sudo apt install gstreamer1.0-pipewire gstreamer1.0-plugins-good`; Fedora `sudo dnf install pipewire-gstreamer`"
        );
    }
    ok
}

/// Fonte de teste (`CRAB_SCREEN_TEST=1`).
pub fn test_requested() -> bool {
    std::env::var_os("CRAB_SCREEN_TEST").is_some_and(|v| v == "1")
}

impl Capture {
    pub fn portal(
        screencast: Screencast,
        session: Arc<Session<RemoteDesktop>>,
        node: u32,
        size: (u32, u32),
    ) -> Self {
        Self {
            source: Source::Portal {
                screencast,
                session,
                node,
            },
            size,
        }
    }

    pub fn test() -> Self {
        Self {
            source: Source::Test,
            size: (1366, 768),
        }
    }

    /// Começa a gerar quadros na qualidade pedida.
    pub async fn start(&self, quality: u8) -> Result<Running> {
        let (max_w, fps, q) = match quality {
            FULL => (1920, 12, 70),
            THUMB => (480, 4, 60),
            other => bail!("qualidade desconhecida: {other}"),
        };
        let (sw, sh) = self.size;
        let w = sw.min(max_w).max(2) & !1;
        let h = ((w as u64 * sh as u64 / sw.max(1) as u64) as u32).max(2) & !1;

        let mut cmd = Command::new("gst-launch-1.0");
        cmd.arg("-q");
        // O fd do PipeWire tem que viver até o processo nascer.
        let _fd: Option<OwnedFd> = match &self.source {
            Source::Portal {
                screencast,
                session,
                node,
            } => {
                let fd = screencast
                    .open_pipe_wire_remote(session, OpenPipeWireRemoteOptions::default())
                    .await
                    .context("OpenPipeWireRemote falhou")?;
                let raw = fd.as_raw_fd();
                // SAFETY: entre o fork e o exec só chama dup2, que é seguro aí. O fd 3 do
                // filho é o do PipeWire (o dup2 tira o "fechar no exec").
                unsafe {
                    use std::os::unix::process::CommandExt;
                    cmd.pre_exec(move || {
                        if libc::dup2(raw, 3) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                cmd.args([
                    "pipewiresrc",
                    "fd=3",
                    &format!("path={node}"),
                    "do-timestamp=true",
                    "keepalive-time=1000",
                    "always-copy=true",
                ]);
                Some(fd)
            }
            Source::Test => {
                cmd.args([
                    "videotestsrc",
                    "is-live=true",
                    "pattern=ball",
                    "!",
                    &format!("video/x-raw,width={sw},height={sh},framerate=30/1"),
                ]);
                None
            }
        };
        cmd.args([
            "!",
            "videorate",
            "drop-only=true",
            &format!("max-rate={fps}"),
            "!",
            "videoconvert",
            "!",
            "videoscale",
            "!",
            // I420 (YCbCr 4:2:0): o JPEG comum, que qualquer decodificador lê e bem menor. Sem
            // isso o jpegenc recebia RGB e gerava JPEG em RGB puro (o servidor não lia).
            &format!("video/x-raw,format=I420,width={w},height={h}"),
            "!",
            "jpegenc",
            &format!("quality={q}"),
            "!",
            "multipartmux",
            "boundary=crabframe",
            "!",
            "fdsink",
            "fd=1",
            "sync=false",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd.spawn().context("não deu para rodar o gst-launch-1.0")?;
        info!(w, h, fps, "tela: começando");

        let stdout = child.stdout.take().context("sem saída do GStreamer")?;
        let stderr = child.stderr.take();
        let (tx, rx) = watch::channel(None);
        std::thread::Builder::new()
            .name("crab-tela".into())
            .spawn(move || {
                if let Err(err) = read_multipart(stdout, &tx) {
                    debug!("tela: leitura terminou: {err:#}");
                }
                if let Some(mut e) = stderr {
                    let mut text = String::new();
                    let _ = e.read_to_string(&mut text);
                    let text = text.trim();
                    if !text.is_empty() {
                        warn!("GStreamer: {}", text.lines().last().unwrap_or(text));
                    }
                }
            })?;
        Ok(Running { child, frames: rx })
    }
}

/// Lê `--crabframe` / cabeçalhos / `Content-Length` / bytes, quadro a quadro.
fn read_multipart(out: impl Read, tx: &watch::Sender<Option<Arc<Vec<u8>>>>) -> Result<()> {
    let mut r = BufReader::with_capacity(256 * 1024, out);
    let mut line = String::new();
    loop {
        let mut len: Option<usize> = None;
        // Cabeçalhos até a linha vazia (pula a linha da fronteira e linhas em branco antes).
        let mut saw_header = false;
        loop {
            line.clear();
            if r.read_line(&mut line)? == 0 {
                return Ok(());
            }
            let l = line.trim_end();
            if l.is_empty() {
                if saw_header {
                    break;
                }
                continue;
            }
            saw_header = true;
            if let Some(v) = l
                .split_once(':')
                .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .map(|(_, v)| v.trim())
            {
                len = v.parse().ok();
            }
        }
        let len = len.context("quadro sem Content-Length")?;
        anyhow::ensure!(len <= crate::proto::MAX_FRAME / 2, "quadro grande demais");
        let mut buf = vec![0u8; len];
        r.read_exact(&mut buf)?;
        tx.send_replace(Some(Arc::new(buf)));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn le_o_multipart_do_gstreamer() {
        let mut data = Vec::new();
        for body in [&b"\xff\xd8um\xff\xd9"[..], &b"\xff\xd8dois\xff\xd9"[..]] {
            data.extend_from_slice(b"\r\n--crabframe\r\nContent-Type: image/jpeg\r\n");
            data.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
            data.extend_from_slice(body);
        }
        let (tx, rx) = tokio::sync::watch::channel(None);
        super::read_multipart(&data[..], &tx).unwrap();
        assert_eq!(rx.borrow().as_deref().unwrap(), b"\xff\xd8dois\xff\xd9");
    }
}
