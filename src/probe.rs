//! Fase 0: prova que o caminho do cliente funciona neste Fedora.
//!
//! 1. Abre a sessão RemoteDesktop pelo portal (com o clipboard).
//! 2. Conecta no EIS e digita "a" onde estiver o foco.
//! 3. Lê o clipboard, escreve um texto novo e fica servindo esse texto para o usuário colar.

use std::time::Duration;

use anyhow::Result;
use tracing::{info, warn};

use crate::linux::{
    clipboard::TextClipboard,
    inject::{Injector, Input},
    portal::{self, PortalSession},
};

/// `KEY_A` em `linux/input-event-codes.h`.
const KEY_A: u32 = 30;

#[derive(clap::Args)]
pub struct Args {
    /// Segundos de espera antes de digitar, para pôr o foco num campo de texto.
    #[arg(long, default_value_t = 5)]
    delay: u64,
    /// Segundos que o Crab fica dono do clipboard depois de escrever, para testar o colar.
    #[arg(long, default_value_t = 20)]
    hold: u64,
    /// Pula o teste de teclado e mouse (só testa o clipboard).
    #[arg(long)]
    no_input: bool,
    /// Apaga o token salvo antes, para o diálogo de permissão aparecer de novo.
    #[arg(long)]
    forget: bool,
}

pub async fn run(args: Args) -> Result<()> {
    if args.forget {
        portal::forget_token()?;
    }

    let portal = PortalSession::open(false).await?;
    info!(
        devices = ?portal.devices,
        clipboard = portal.clipboard_enabled,
        "sessão aberta"
    );

    if !args.no_input {
        // Teclado
        let mut injector = Injector::start(portal.connect_eis().await?).await?;
        tokio::time::timeout(Duration::from_secs(5), injector.wait_ready())
            .await
            .map_err(|_| anyhow::anyhow!("nenhum teclado EIS ficou pronto em 5 s"))??;
        for s in (1..=args.delay).rev() {
            info!("digitando \"a\" em {s} s: ponha o foco num campo de texto");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        injector.tap(KEY_A)?;
        info!("tecla enviada; confira se apareceu um \"a\"");

        // Mouse: um quadrado de 100 px, voltando ao ponto de partida.
        for (dx, dy) in [(100.0, 0.0), (0.0, 100.0), (-100.0, 0.0), (0.0, -100.0)] {
            for _ in 0..20 {
                injector.send(Input::Motion {
                    dx: dx / 20.0,
                    dy: dy / 20.0,
                })?;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        info!("mouse movido num quadrado de 100 px");
    }

    // Clipboard
    if !portal.clipboard_enabled {
        warn!("o portal não ativou o clipboard nesta sessão; teste do clipboard pulado");
        return Ok(());
    }
    info!("abrindo o clipboard");
    let clipboard = tokio::time::timeout(
        Duration::from_secs(5),
        TextClipboard::start(portal.clipboard, portal.session.clone()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("o clipboard não abriu em 5 s"))??;
    info!("clipboard aberto; lendo");

    match clipboard.read().await {
        Ok(Some(text)) => info!(text = %preview(&text), "clipboard lido"),
        Ok(None) => info!("o clipboard não tem texto"),
        Err(err) => warn!(%err, "não deu para ler o clipboard"),
    }

    let marker = format!("crab fase 0 ok, pid {}", std::process::id());
    clipboard.write(marker.clone()).await?;
    info!(
        "escrito no clipboard: \"{marker}\". Cole (Ctrl+V) em algum lugar nos próximos {} s",
        args.hold
    );
    tokio::time::sleep(Duration::from_secs(args.hold)).await;

    Ok(())
}

fn preview(text: &str) -> String {
    let one_line = text.replace('\n', "⏎");
    match one_line.char_indices().nth(80) {
        Some((i, _)) => format!("{}…", &one_line[..i]),
        None => one_line,
    }
}
