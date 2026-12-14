use anyhow::Result;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

mod autostart;
mod brand;
mod config;
mod discovery;
mod gui;
mod ipc;
#[cfg_attr(not(windows), allow(dead_code))] // usado pelo hook do Windows
mod keymap;
mod logbuf;
mod netif;
mod proto;
mod server;
mod service;
mod tls;
mod update;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod probe;

use config::{Config, Side};

/// Um teclado e um mouse para dois computadores, pela rede.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Sem comando: abre o Crab (como o atalho do menu).
    #[command(subcommand)]
    command: Option<Command>,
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
    /// Abre a janela do Crab.
    Gui,
    /// Mostra a placa de rede escolhida, o certificado e os pares.
    Info,
    /// Esquece os pareamentos desta máquina.
    Unpair,
    /// Liga o início automático (Windows: com o login; Linux: serviço do systemd).
    Install,
    /// Desliga o início automático.
    Uninstall,
    /// Abre o Crab: liga o serviço se preciso e abre a janela (o que os atalhos fazem).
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
    // Duplo clique no crab.exe: sem comando, abre o Crab em vez de piscar a ajuda num console.
    let command = cli.command.unwrap_or(Command::Open);
    // A janela precisa da thread principal (exigência do winit); o canal dela roda à parte.
    match command {
        Command::Gui => {
            hide_own_console();
            return gui::run();
        }
        Command::Open => {
            hide_own_console();
            autostart::ensure_running();
            return gui::run();
        }
        _ => {}
    }
    let background = matches!(&command, Command::Server(a) if a.background);
    init_log(background)?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(command))
}

fn init_log(background: bool) -> Result<()> {
    use tracing_subscriber::{fmt, layer::SubscriberExt, util::SubscriberInitExt};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // Cópia em memória, sem cores, para a janela mostrar ao vivo.
    let memory = fmt::layer()
        .with_ansi(false)
        .with_target(false)
        .with_timer(fmt::time::ChronoLocal::new("%H:%M:%S".into()))
        .with_writer(logbuf::MakeWriter);
    let registry = tracing_subscriber::registry().with(filter).with(memory);
    if background {
        let path = config::data_dir()?.join("crab.log");
        // Mantém só o log da última execução e da anterior.
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
        let file = std::fs::File::create(&path)?;
        registry
            .with(
                fmt::layer()
                    .with_ansi(false)
                    .with_writer(std::sync::Mutex::new(file)),
            )
            .init();
        #[cfg(windows)]
        server::windows::detach_console();
    } else {
        registry.with(fmt::layer()).init();
    }
    Ok(())
}

/// Solta o console que o Windows criou só para o Crab (duplo clique no Explorer). Aberto de um
/// terminal, o console é do terminal e fica.
fn hide_own_console() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
        let mut ids = [0u32; 4];
        // SAFETY: buffer local; a função só escreve nele.
        let attached = unsafe { GetConsoleProcessList(&mut ids) };
        if attached == 1 {
            // SAFETY: sem pré-condições.
            unsafe {
                let _ = FreeConsole();
            }
        }
    }
}

async fn run(command: Command) -> Result<()> {
    let mut cfg = Config::load()?;
    match command {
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
            run_client(&cfg).await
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
        Command::Uninstall => autostart::uninstall(),
        Command::Gui | Command::Open => unreachable!("tratados em main"),
        #[cfg(target_os = "linux")]
        Command::Probe(args) => probe::run(args).await,
    }
}

#[cfg(target_os = "linux")]
async fn run_client(cfg: &Config) -> Result<()> {
    let control = linux::client::Control::new(&cfg.client);
    linux::tray::spawn(control.clone()).await;
    service::spawn(control.clone(), control.status.subscribe());
    update::spawn_checker();
    linux::client::run(control).await
}

#[cfg(windows)]
async fn run_server(cfg: Config, _args: ServerArgs) -> Result<()> {
    let (platform, events) = server::windows::start(&cfg.server)?;
    let control = server::Control::new(&cfg.server);
    server::tray::spawn(control.clone())?;
    service::spawn(control.clone(), control.status());
    update::spawn_checker();
    server::serve(&cfg.server, platform, events, control).await
}

#[cfg(not(windows))]
async fn run_server(cfg: Config, args: ServerArgs) -> Result<()> {
    tracing::warn!("fora do Windows o servidor é só uma demonstração para testar o cliente");
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let platform = std::sync::Arc::new(server::demo::Demo::new(tx, args.text, args.yes));
    let control = server::Control::new(&cfg.server);
    service::spawn(control.clone(), control.status());
    server::serve(&cfg.server, platform, rx, control).await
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
