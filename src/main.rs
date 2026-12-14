use anyhow::Result;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

mod autostart;
mod brand;
mod config;
mod discovery;
#[cfg_attr(not(windows), allow(dead_code))] // usado pelo hook do Windows
mod keymap;
mod netif;
mod proto;
mod server;
mod tls;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod probe;

use config::{Config, Side};

/// Um teclado e um mouse para dois computadores, pela rede.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Servidor: onde ficam o teclado e o mouse (Windows).
    Server(ServerArgs),
    /// Cliente: recebe teclado e mouse (Fedora com Wayland).
    #[cfg(target_os = "linux")]
    Client {
        /// Endereço do servidor (`IP` ou `IP:porta`), sem procurar por mDNS.
        #[arg(long)]
        server: Option<String>,
    },
    /// Mostra a placa de rede escolhida, o certificado e os pares.
    Info,
    /// Esquece os pareamentos desta máquina.
    Unpair,
    /// Liga o início automático (Windows: com o login; Linux: serviço do systemd).
    Install,
    /// Desliga o início automático.
    Uninstall,
    /// Abre o Crab (o que o atalho do menu de aplicativos faz).
    #[cfg(target_os = "linux")]
    Open,
    /// Fase 0: abre a sessão do portal, digita uma tecla e testa o clipboard.
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Probe(probe::Args),
}

#[derive(clap::Args)]
struct ServerArgs {
    /// De que lado fica o cliente. Sobrepõe o config.toml.
    #[arg(long, value_enum)]
    client_side: Option<Side>,
    /// Onde escutar: `auto`, um IP ou o nome de uma placa. Sobrepõe o config.toml.
    #[arg(long)]
    bind: Option<String>,
    /// Roda sem janela e grava o log num arquivo (usado pelo início automático).
    #[arg(long)]
    background: bool,
    /// Demonstração (fora do Windows): aceita o pareamento sem perguntar.
    #[cfg(not(windows))]
    #[arg(long)]
    yes: bool,
    /// Demonstração (fora do Windows): texto digitado no cliente.
    #[cfg(not(windows))]
    #[arg(long, default_value = server::demo::ABNT2_TEST)]
    text: String,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let background = matches!(&cli.command, Command::Server(a) if a.background);
    init_log(background)?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(cli))
}

fn init_log(background: bool) -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if background {
        let path = config::data_dir()?.join("crab.log");
        // Mantém só o log da última execução e da anterior.
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
        let file = std::fs::File::create(&path)?;
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .init();
        #[cfg(windows)]
        server::windows::detach_console();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
    Ok(())
}

async fn run(cli: Cli) -> Result<()> {
    let mut cfg = Config::load()?;
    match cli.command {
        Command::Server(args) => {
            if let Some(side) = args.client_side {
                cfg.server.client_side = side;
            }
            if let Some(bind) = &args.bind {
                cfg.server.bind = bind.clone();
            }
            run_server(cfg, args).await
        }
        #[cfg(target_os = "linux")]
        Command::Client { server } => {
            if let Some(server) = server {
                cfg.client.server = server;
            }
            let control = linux::client::Control::new();
            linux::tray::spawn(control.clone()).await;
            linux::client::run(&cfg.client, control).await
        }
        Command::Info => info(&cfg),
        Command::Unpair => {
            let mut peers = config::Peers::load()?;
            let n = peers.clients.len() + peers.server.is_some() as usize;
            peers.clients.clear();
            peers.server = None;
            peers.save()?;
            println!("{n} pareamento(s) removido(s).");
            Ok(())
        }
        Command::Install => autostart::install(),
        #[cfg(target_os = "linux")]
        Command::Open => {
            if autostart::open()? {
                return Ok(());
            }
            // Sem serviço instalado: o atalho vira o próprio cliente.
            let control = linux::client::Control::new();
            linux::tray::spawn(control.clone()).await;
            linux::client::run(&cfg.client, control).await
        }
        Command::Uninstall => autostart::uninstall(),
        #[cfg(target_os = "linux")]
        Command::Probe(args) => probe::run(args).await,
    }
}

#[cfg(windows)]
async fn run_server(cfg: Config, _args: ServerArgs) -> Result<()> {
    let (platform, events) = server::windows::start(&cfg.server)?;
    let control = server::Control::new();
    server::tray::spawn(
        control.clone(),
        cfg.server.client_side,
        cfg.server.switch_key.clone(),
    )?;
    server::serve(&cfg.server, platform, events, control).await
}

#[cfg(not(windows))]
async fn run_server(cfg: Config, args: ServerArgs) -> Result<()> {
    tracing::warn!("fora do Windows o servidor é só uma demonstração para testar o cliente");
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let platform = std::sync::Arc::new(server::demo::Demo::new(tx, args.text, args.yes));
    server::serve(&cfg.server, platform, rx, server::Control::new()).await
}

fn info(cfg: &Config) -> Result<()> {
    let path = config::config_path()?;
    println!(
        "Configuração: {} ({})",
        path.display(),
        if path.exists() {
            "existe"
        } else {
            "não existe; usando padrões"
        }
    );
    println!("Dados:        {}", config::data_dir()?.display());

    let id = tls::Identity::load_or_create(&config::data_dir()?)?;
    println!("Certificado:  {}", id.fingerprint());

    println!("\nPlacas de rede:");
    let cands = netif::candidates();
    let best = netif::best(&cands).map(|c| (c.name.clone(), c.ip));
    for c in &cands {
        let mark = if Some((c.name.clone(), c.ip)) == best {
            "*"
        } else {
            " "
        };
        let why = match netif::score(c) {
            Some(s) => format!("{s} pontos"),
            None => "ignorada".into(),
        };
        println!(
            "  {mark} {:<16} {:<15} {why:<10} {}",
            c.name,
            c.ip,
            c.label.trim()
        );
    }
    match netif::choose(&cfg.server.bind) {
        Ok(c) => println!(
            "O servidor escutaria em {}:{} ({})",
            c.ip, cfg.server.port, c.name
        ),
        Err(e) => println!("O servidor não tem placa: {e}"),
    }

    let peers = config::Peers::load()?;
    println!("\nPareamentos:");
    if let Some(s) = &peers.server {
        println!("  servidor {} ({})", s.name, tls::short(&s.fingerprint));
    }
    for c in &peers.clients {
        println!("  cliente  {} ({})", c.name, tls::short(&c.fingerprint));
    }
    if peers.server.is_none() && peers.clients.is_empty() {
        println!("  nenhum");
    }
    Ok(())
}
