use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod probe;

/// Um teclado e um mouse para dois computadores, pela rede.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Fase 0: abre a sessão do portal, digita uma tecla e testa o clipboard.
    #[cfg(target_os = "linux")]
    Probe(probe::Args),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    match Cli::parse().command {
        #[cfg(target_os = "linux")]
        Command::Probe(args) => probe::run(args).await,
    }
}
