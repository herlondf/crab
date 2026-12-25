use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

mod audio;
#[cfg(any(target_os = "linux", windows))]
mod client;
/// As peças do cliente que mudam por sistema (injeção, clipboard, tela).
#[cfg(target_os = "linux")]
use linux as plat;
#[cfg(windows)]
mod winclient;
#[cfg(windows)]
use winclient as plat;
mod autostart;
mod brand;
mod config;
mod discovery;
mod files;
mod gui;
mod ipc;
#[cfg_attr(not(windows), allow(dead_code))] // usado pelo hook do Windows
mod keymap;
mod logbuf;
mod net;
mod netif;
mod netopt;
mod proto;
mod screen;
mod server;
mod service;
mod tls;
mod udp;
mod update;
mod viewer;
#[cfg(windows)]
mod winui;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod probe;

use config::{Config, Side};

/// Um teclado e um mouse para vários computadores, pela rede.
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
    /// Cliente: recebe o teclado e o mouse do servidor (Linux com Wayland ou Windows).
    #[cfg(any(target_os = "linux", windows))]
    Client {
        /// Endereço do servidor (`IP` ou `IP:porta`), sem procurar por mDNS.
        #[arg(long)]
        server: Option<String>,
        /// Diagnóstico: conecta e registra no log o que chegaria, sem injetar nada.
        #[arg(long, hide = true)]
        dry_run: bool,
        /// Roda sem janela e grava o log num arquivo (usado pelo início automático).
        #[arg(long)]
        background: bool,
        /// Windows: o ajudante da tela de senha (aberto pelo serviço `CrabLogon`, como SYSTEM).
        #[arg(long, hide = true)]
        logon: bool,
    },
    /// Windows: o serviço da tela de senha (só o gerenciador de serviços chama).
    #[cfg(windows)]
    #[command(hide = true)]
    LogonService,
    /// Abre a janela do Crab.
    Gui,
    /// A tela do computador com o foco (aberta pelo servidor).
    #[command(hide = true)]
    Tela,
    /// Diagnóstico: captura a tela deste computador e grava um quadro (com o Crab parado).
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    TelaTeste {
        /// Arquivo do quadro.
        #[arg(default_value = "/tmp/crab-tela.jpg")]
        saida: std::path::PathBuf,
        /// Tela cheia (padrão: miniatura).
        #[arg(long)]
        cheia: bool,
    },
    /// Mostra a placa de rede escolhida, o certificado e os pares.
    Info,
    /// Envia arquivos ou pastas ao outro computador (ele pergunta onde salvar).
    Enviar {
        #[arg(required = true)]
        caminhos: Vec<std::path::PathBuf>,
    },
    /// A rede deste computador e a qualidade da conexão (pelo Crab que está rodando).
    Rede {
        /// Roda o teste de 30 s.
        #[arg(long)]
        testar: bool,
        /// Aplica a otimização da placa de rede deste computador.
        #[arg(long)]
        otimizar: bool,
    },
    /// Esquece os pareamentos desta máquina.
    Unpair,
    /// Liga o início automático (Windows: com o login; Linux: serviço do systemd).
    Install {
        /// Linux: instala como servidor (o teclado e o mouse ligados aqui vão para os outros
        /// computadores; sem tela). Padrão: cliente.
        #[cfg(target_os = "linux")]
        #[arg(long)]
        servidor: bool,
    },
    /// Servidor sem tela: a posição dos clientes, da esquerda para a direita, pelo nome (como
    /// `crab info` mostra). Sem nomes, mostra a ordem atual. Reinicia o serviço.
    #[cfg(target_os = "linux")]
    Ordem { nomes: Vec<String> },
    /// Muda o papel deste computador: `servidor` (o teclado e o mouse ficam aqui) ou
    /// `cliente` (recebe de um servidor). Refaz o início automático (no Windows pede o UAC).
    Papel {
        #[arg(value_enum)]
        papel: config::Papel,
    },
    /// Mostra o pedido de pareamento em andamento e aceita (ou recusa) pelo terminal. Para o
    /// servidor sem tela.
    Parear {
        /// Aceita sem perguntar.
        #[arg(long)]
        sim: bool,
    },
    /// Desliga o início automático.
    Uninstall,
    /// Abre o Crab: liga o serviço se preciso e abre a janela (o que os atalhos fazem).
    Open,
    /// Windows, como administrador: cria a tarefa de início elevado e acerta o firewall
    /// (`install`), ou desfaz (`uninstall`). Usado pelo instalador e pela janela.
    #[cfg(windows)]
    #[command(hide = true)]
    SetupAdmin {
        #[arg(value_parser = ["install", "uninstall"])]
        action: String,
        /// Conta que roda o Crab (`DOMÍNIO\usuário`). Padrão: a atual.
        #[arg(long)]
        user: Option<String>,
        /// O crab.exe instalado. Padrão: este.
        #[arg(long)]
        exe: Option<std::path::PathBuf>,
        /// Cria a tarefa desligada (sem "Iniciar com o Windows").
        #[arg(long)]
        disabled: bool,
        /// Para todas as contas do Windows (instalação "para todos os usuários").
        #[arg(long)]
        all_users: bool,
    },
    /// Sobe o Crab em segundo plano, se não estiver rodando (sem abrir a janela).
    #[command(hide = true)]
    Start,
    /// Pede ao Crab que está rodando que saia (as janelas fecham junto).
    #[command(hide = true)]
    Stop,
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
    /// Linux: em vez do servidor de verdade (teclado e mouse deste computador), a
    /// demonstração, que digita um texto no cliente (para testes).
    #[cfg(not(windows))]
    #[arg(long)]
    demo: bool,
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
        Command::Start => {
            autostart::ensure_running();
            return Ok(());
        }
        Command::Tela => {
            hide_own_console();
            return viewer::run();
        }
        #[cfg(windows)]
        Command::LogonService => {
            init_log(true, Some("crab-servico-tela-de-senha.log"))?;
            return winclient::logon::run_service();
        }
        _ => {}
    }
    #[cfg(any(target_os = "linux", windows))]
    let client_background = matches!(
        &command,
        Command::Client {
            background: true,
            ..
        } | Command::Client { logon: true, .. }
    );
    #[cfg(any(target_os = "linux", windows))]
    let log_name =
        matches!(&command, Command::Client { logon: true, .. }).then_some("crab-tela-de-senha.log");
    #[cfg(not(any(target_os = "linux", windows)))]
    let (client_background, log_name) = (false, None);
    let background = matches!(&command, Command::Server(a) if a.background) || client_background;
    init_log(background, log_name)?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(command))
}

/// `file`: o nome do log na pasta comum (`%ProgramData%\Crab`), para o serviço e o ajudante da
/// tela de senha (o SYSTEM não tem a pasta de uma conta); `None`: `crab.log` na pasta da conta.
fn init_log(background: bool, file: Option<&str>) -> Result<()> {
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
        let path = match file.and_then(|f| config::shared_dir().map(|d| d.join(f))) {
            Some(p) => p,
            None => config::log_dir()?.join("crab.log"),
        };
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
        // Cores só no terminal (no journal do serviço viram lixo).
        use std::io::IsTerminal;
        registry
            .with(fmt::layer().with_ansi(std::io::stdout().is_terminal()))
            .init();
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
        #[cfg(any(target_os = "linux", windows))]
        Command::Client {
            server,
            dry_run,
            logon,
            ..
        } => {
            if let Some(server) = server {
                cfg.client.server = server;
            }
            #[cfg(windows)]
            if logon {
                let control = client::Control::new(&cfg.client);
                control.set_logon();
                return client::run(control, false).await;
            }
            #[cfg(not(windows))]
            let _ = logon;
            if dry_run {
                let control = client::Control::new(&cfg.client);
                service::spawn(control.clone(), control.status.subscribe());
                return client::run(control, true).await;
            }
            run_client(&cfg).await
        }
        Command::Info => info(&cfg),
        #[cfg(target_os = "linux")]
        Command::TelaTeste { saida, cheia } => {
            let portal = linux::portal::PortalSession::open(true).await?;
            let capture = portal.capture.context("o portal não liberou a tela")?;
            let mut running = capture
                .start(if cheia { screen::FULL } else { screen::THUMB })
                .await?;
            println!("esperando um quadro (10 s)…");
            tokio::time::timeout(std::time::Duration::from_secs(10), running.frames.changed())
                .await
                .context("nenhum quadro em 10 s")??;
            let jpeg = running.frames.borrow().clone().context("quadro vazio")?;
            std::fs::write(&saida, &*jpeg)?;
            println!("quadro de {} bytes em {}", jpeg.len(), saida.display());
            Ok(())
        }
        Command::Rede { testar, otimizar } => rede(testar, otimizar).await,
        Command::Enviar { caminhos } => enviar(caminhos).await,
        Command::Unpair => {
            let mut peers = config::Peers::load()?;
            let n = peers.clients.len() + peers.server.is_some() as usize;
            peers.clients.clear();
            peers.server = None;
            peers.save()?;
            println!("{n} pareamento(s) removido(s).");
            Ok(())
        }
        #[cfg(target_os = "linux")]
        Command::Install { servidor } => autostart::install(servidor),
        #[cfg(not(target_os = "linux"))]
        Command::Install {} => autostart::install(false),
        Command::Parear { sim } => parear(sim).await,
        Command::Papel { papel } => mudar_papel(papel).await,
        #[cfg(target_os = "linux")]
        Command::Ordem { nomes } => ordem(&cfg, nomes),
        Command::Stop => {
            match ipc::connect().await {
                Ok(stream) => {
                    let (_rd, mut wr) = tokio::io::split(stream);
                    proto::write_frame(&mut wr, &ipc::Cmd::Quit).await?;
                    // Espera o Crab sair e soltar o crab.exe.
                    for _ in 0..30 {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        if ipc::connect().await.is_err() {
                            break;
                        }
                    }
                    println!("O Crab saiu.");
                }
                Err(_) => println!("O Crab não está rodando."),
            }
            Ok(())
        }
        #[cfg(windows)]
        Command::SetupAdmin {
            action,
            user,
            exe,
            disabled,
            all_users,
        } => {
            let exe = match exe {
                Some(e) => e,
                None => std::env::current_exe()?,
            };
            if action == "install" {
                let user = if all_users {
                    server::admin::ALL_USERS.to_owned()
                } else {
                    user.unwrap_or_else(server::admin::current_user)
                };
                server::admin::install(&user, &exe)?;
                if disabled {
                    server::admin::set_task_enabled(false)?;
                }
                Ok(())
            } else {
                server::admin::uninstall(&exe)
            }
        }
        Command::Uninstall => autostart::uninstall(),
        #[cfg(windows)]
        Command::LogonService => unreachable!("tratado antes do runtime"),
        Command::Gui | Command::Open | Command::Start | Command::Tela => {
            unreachable!("tratados em main")
        }
        #[cfg(target_os = "linux")]
        Command::Probe(args) => probe::run(args).await,
    }
}

#[cfg(windows)]
async fn run_client(cfg: &Config) -> Result<()> {
    // Cliente no Windows: o ícone na bandeja fica enquanto o Crab roda (fechar a janela não
    // fecha o Crab).
    let control = client::Control::new(&cfg.client);
    if let Err(err) = winclient::tray::spawn(control.clone()) {
        tracing::warn!("bandeja: {err:#}");
    }
    service::spawn(control.clone(), control.status.subscribe());
    update::spawn_checker();
    client::run(control, false).await
}

#[cfg(target_os = "linux")]
async fn run_client(cfg: &Config) -> Result<()> {
    let control = client::Control::new(&cfg.client);
    linux::tray::spawn(control.clone()).await;
    service::spawn(control.clone(), control.status.subscribe());
    update::spawn_checker();
    client::run(control, false).await
}

#[cfg(windows)]
async fn run_server(cfg: Config, _args: ServerArgs) -> Result<()> {
    // Já há um Crab nesta conta (tarefa de novo, clique duplo em "Iniciar"): este sai em vez de
    // ficar disputando a porta.
    if tokio::task::spawn_blocking(ipc::service_present).await? {
        tracing::info!("o Crab já está rodando nesta conta; esta cópia sai");
        return Ok(());
    }
    // Cópias antigas travadas (de versões com o canal quebrado) saem antes de esta subir.
    server::admin::kill_stale_servers();
    if server::admin::is_elevated() {
        std::thread::spawn(server::admin::remove_firewall_blocks);
    }
    let (platform, events) = server::windows::start(&cfg.server)?;
    let control = server::Control::new(&cfg.server);
    server::tray::spawn(control.clone())?;
    service::spawn(control.clone(), control.status());
    update::spawn_checker();
    server::serve(&cfg.server, platform, events, control).await
}

#[cfg(target_os = "linux")]
async fn run_server(cfg: Config, args: ServerArgs) -> Result<()> {
    if args.demo {
        return run_demo(cfg, args).await;
    }
    // Servidor sem tela: o teclado e o mouse ligados aqui vão para os clientes.
    let (platform, events) = server::linux::start(&cfg.server)?;
    let control = server::Control::new(&cfg.server);
    service::spawn(control.clone(), control.status());
    update::spawn_checker();
    server::serve(&cfg.server, platform, events, control).await
}

#[cfg(not(any(windows, target_os = "linux")))]
async fn run_server(cfg: Config, args: ServerArgs) -> Result<()> {
    run_demo(cfg, args).await
}

#[cfg(not(windows))]
async fn run_demo(cfg: Config, args: ServerArgs) -> Result<()> {
    tracing::warn!("servidor de demonstração: digita um texto no cliente (para testes)");
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    files::set_outbox_many(tx.clone());
    screen::set_outbox(tx.clone());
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
    if config::machine_wide() {
        println!("              (comum a todos os usuários do Windows)");
    }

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

/// `crab rede`: mostra a placa e a qualidade da conexão; testa e otimiza pelo Crab rodando.
async fn rede(testar: bool, otimizar: bool) -> Result<()> {
    use crate::{ipc::Event, net::TestView};
    let stream = ipc::connect().await?;
    let (mut rd, mut wr) = tokio::io::split(stream);
    let state = loop {
        match proto::read_frame::<_, Event>(&mut rd).await? {
            Some(Event::State(s)) => break *s,
            Some(_) => continue,
            None => anyhow::bail!("o Crab fechou o canal"),
        }
    };
    let Some(net) = &state.net else {
        anyhow::bail!("este Crab não informa a rede (versão antiga)");
    };
    println!("Estado: {}", state.status.text());
    match &net.link {
        Some(l) => {
            println!("Placa:  {} ({})", l.detail, l.name);
            if let Some(ps) = l.power_save {
                println!(
                    "Economia de energia do Wi-Fi: {}",
                    if ps { "ligada" } else { "desligada" }
                );
            }
            for i in &l.issues {
                println!("  dá para melhorar: {i}");
            }
            if l.needs_reconnect {
                println!("  a mudança vale ao reconectar o Wi-Fi");
            }
        }
        None => println!("Placa:  verificando (rode de novo em alguns segundos)"),
    }
    let h = &net.hour;
    println!(
        "Última hora: {} medidas, média {:.1} ms, máximo {:.0} ms, {} picos acima de 50 ms",
        h.samples, h.avg_ms, h.max_ms, h.spikes
    );
    if otimizar {
        proto::write_frame(&mut wr, &ipc::Cmd::NetOptimize).await?;
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        let msg = loop {
            match proto::read_frame::<_, Event>(&mut rd).await? {
                Some(Event::State(s)) => {
                    if let Some(a) = s.net.and_then(|n| n.action)
                        && !a.ends_with('…')
                    {
                        break a;
                    }
                }
                Some(_) => {}
                None => anyhow::bail!("o Crab fechou o canal"),
            }
        };
        println!("Otimizar: {msg}");
    }
    if testar {
        proto::write_frame(&mut wr, &ipc::Cmd::NetTest).await?;
        println!("Testando por 30 s…");
        let mut started = false;
        loop {
            match proto::read_frame::<_, Event>(&mut rd).await? {
                Some(Event::State(s)) => match s.net.and_then(|n| n.test) {
                    Some(TestView::Running(_)) => started = true,
                    Some(TestView::Done(r)) if started => {
                        println!(
                            "Teste: {} medidas, média {:.1} ms, 95% abaixo de {:.0} ms, máximo {:.0} ms, {} acima de 50 ms",
                            r.samples, r.avg_ms, r.p95_ms, r.max_ms, r.spikes
                        );
                        break;
                    }
                    _ => {}
                },
                Some(_) => {}
                None => anyhow::bail!("o Crab fechou o canal"),
            }
        }
    }
    Ok(())
}

/// `crab enviar`: manda pelo Crab que está rodando e mostra o andamento.
async fn enviar(paths: Vec<std::path::PathBuf>) -> Result<()> {
    use crate::{files::TransferState, ipc::Event};
    let mut abs = Vec::new();
    for p in paths {
        let p = std::fs::canonicalize(&p).with_context(|| format!("{} não existe", p.display()))?;
        abs.push(p.display().to_string());
    }
    let stream = ipc::connect().await?;
    let (mut rd, mut wr) = tokio::io::split(stream);
    let next_state = async |rd: &mut tokio::io::ReadHalf<_>| -> Result<ipc::State> {
        loop {
            match proto::read_frame::<_, Event>(rd).await? {
                Some(Event::State(s)) => return Ok(*s),
                Some(_) => {}
                None => anyhow::bail!("o Crab fechou o canal"),
            }
        }
    };
    let state = next_state(&mut rd).await?;
    let files = state
        .files
        .context("este Crab não envia arquivos (versão antiga)")?;
    anyhow::ensure!(
        files.available,
        "o outro computador não está conectado ou não recebe arquivos (atualize o Crab dele)"
    );
    let before = files.transfer.map_or(0, |t| t.seq);
    proto::write_frame(&mut wr, &ipc::Cmd::SendPaths(abs)).await?;
    println!("Enviado o pedido; o outro computador pergunta onde salvar…");
    let mut last = String::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    loop {
        let s = next_state(&mut rd).await?;
        let Some(t) = s.files.and_then(|f| f.transfer) else {
            continue;
        };
        // Só a cópia que este pedido começou.
        if !t.sending || t.seq <= before {
            if std::time::Instant::now() > deadline {
                anyhow::bail!("o outro computador não buscou os arquivos (cancelou onde salvar?)");
            }
            continue;
        }
        match t.state {
            TransferState::Running => {
                let line = format!(
                    "{} de {} ({} de {} arquivos)",
                    files::human(t.done),
                    files::human(t.total),
                    t.files_done,
                    t.files_total
                );
                if line != last {
                    println!("{line}");
                    last = line;
                }
            }
            TransferState::Done => {
                println!(
                    "Pronto: {} arquivos, {}",
                    t.files_total,
                    files::human(t.total)
                );
                return Ok(());
            }
            TransferState::Failed(e) => anyhow::bail!("falhou: {e}"),
            TransferState::Cancelled => anyhow::bail!("cancelado"),
        }
    }
}

/// `crab parear`: espera um pedido de pareamento no Crab que está rodando, mostra o código e
/// responde.
async fn parear(sim: bool) -> Result<()> {
    use crate::{brand::Status, ipc::Event};
    let stream = ipc::connect().await?;
    let (mut rd, mut wr) = tokio::io::split(stream);
    println!("Esperando um computador pedir para parear (2 min)… abra o Crab nele.");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let (peer, code) = loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let ev = tokio::time::timeout(left, proto::read_frame::<_, Event>(&mut rd))
            .await
            .context("ninguém pediu para parear em 2 min")??;
        match ev {
            Some(Event::State(s)) => {
                if let Status::Pairing { peer, code } = s.status {
                    break (peer, code);
                }
            }
            Some(_) => {}
            None => anyhow::bail!("o Crab fechou o canal"),
        }
    };
    println!("\n\"{peer}\" quer parear. Código: {code}");
    println!("Confira se o mesmo código aparece no outro computador.");
    let accept = if sim {
        true
    } else {
        print!("Aceitar? [s/N] ");
        use std::io::Write;
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        matches!(line.trim(), "s" | "S" | "sim" | "y")
    };
    proto::write_frame(&mut wr, &ipc::Cmd::AnswerPairing(accept)).await?;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    println!("{}", if accept { "Pareado." } else { "Recusado." });
    Ok(())
}

/// `crab papel`: grava o papel e refaz o início automático; o Crab rodando é trocado.
async fn mudar_papel(papel: config::Papel) -> Result<()> {
    config::update(|c| c.papel = Some(papel));
    println!("Papel: {papel:?}.");
    // Fecha o Crab rodando (o do papel antigo).
    if let Ok(stream) = ipc::connect().await {
        let (_rd, mut wr) = tokio::io::split(stream);
        let _ = proto::write_frame(&mut wr, &ipc::Cmd::Quit).await;
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    #[cfg(target_os = "linux")]
    {
        autostart::install(papel == config::Papel::Servidor)?;
    }
    #[cfg(windows)]
    {
        let exe = server::admin::exe_path()?;
        if server::admin::is_elevated() {
            let all = config::machine_wide();
            let user = if all {
                server::admin::ALL_USERS.to_owned()
            } else {
                server::admin::current_user()
            };
            server::admin::install(&user, &exe)?;
        } else if !server::admin::elevate_setup(&exe)? {
            anyhow::bail!("sem permissão de administrador o papel não muda no início automático");
        }
        server::admin::run_task();
        println!("O Crab subiu como {papel:?}.");
    }
    Ok(())
}

/// `crab ordem`: grava a posição dos clientes do servidor sem tela e reinicia o serviço.
#[cfg(target_os = "linux")]
fn ordem(cfg: &Config, nomes: Vec<String>) -> Result<()> {
    let pareados: Vec<String> = config::Peers::load()
        .map(|p| p.clients.into_iter().map(|c| c.name).collect())
        .unwrap_or_default();
    if nomes.is_empty() {
        if cfg.server.ordem.is_empty() {
            println!("Sem ordem: os clientes ficam na ordem em que conectam.");
        } else {
            println!(
                "Da esquerda para a direita: {}",
                cfg.server.ordem.join(", ")
            );
        }
        println!("Pareados: {}", pareados.join(", "));
        println!("Para mudar: crab ordem <nome> <nome> ... (da esquerda para a direita)");
        return Ok(());
    }
    for n in &nomes {
        if !pareados.iter().any(|p| p.eq_ignore_ascii_case(n)) {
            println!(
                "Aviso: \"{n}\" não está pareado (pareados: {}).",
                pareados.join(", ")
            );
        }
    }
    config::update(|c| c.server.ordem = nomes.clone());
    println!("Da esquerda para a direita: {}", nomes.join(", "));
    if std::process::Command::new("systemctl")
        .args(["--user", "try-restart", "crab.service"])
        .status()
        .is_ok_and(|s| s.success())
    {
        println!("Serviço reiniciado: os clientes reconectam em alguns segundos.");
    }
    Ok(())
}
