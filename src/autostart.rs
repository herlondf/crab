//! Instalação e início automático (RNF05).
//!
//! `crab install` copia o binário para um lugar fixo e liga o início automático:
//! - Windows: `%LOCALAPPDATA%\Programs\crab\crab.exe`, chave `Run` do usuário (sobe com o
//!   login, sem janela) e regra no firewall para a porta do Crab.
//! - Linux: `~/.local/bin/crab` e um serviço de usuário do systemd (`crab.service`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Copia o binário em execução para `dest`, se ele já não estiver lá.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
fn copy_self(dest: &Path) -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let same = match (exe.canonicalize(), dest.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if !same {
        std::fs::create_dir_all(dest.parent().context("destino sem pasta")?)?;
        // Copia para um nome temporário e troca, para não esbarrar num binário em uso.
        let tmp = dest.with_extension("new");
        std::fs::copy(&exe, &tmp).with_context(|| format!("copiando para {}", tmp.display()))?;
        std::fs::rename(&tmp, dest).with_context(|| {
            format!(
                "não deu para substituir {} (o Crab está rodando? Feche-o e tente de novo)",
                dest.display()
            )
        })?;
        println!("Binário copiado para {}", dest.display());
    }
    Ok(dest.to_path_buf())
}

#[cfg(windows)]
mod imp {
    use std::{os::windows::process::CommandExt, process::Command};

    use anyhow::{Context, Result};
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

    pub fn install(_server: bool) -> Result<()> {
        let dest = dirs::data_local_dir()
            .context("pasta LOCALAPPDATA desconhecida")?
            .join("Programs")
            .join("crab")
            .join("crab.exe");
        let exe = super::copy_self(&dest)?;
        start_menu_shortcut(&exe);

        // Elevado: tarefa de início com privilégios (funciona com programas abertos como
        // administrador) e firewall. Comum: chave Run, e a janela oferece "Corrigir" depois.
        let _ = Command::new("taskkill")
            .args([
                "/F",
                "/IM",
                "crab.exe",
                "/FI",
                &format!("PID ne {}", std::process::id()),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if crate::server::admin::is_elevated() {
            crate::server::admin::install(&crate::server::admin::current_user(), &exe)?;
            println!(
                "O servidor vai subir elevado com o login do Windows (tarefa agendada \"Crab\")."
            );
            if crate::server::admin::run_task() {
                println!("Servidor iniciado.");
                return Ok(());
            }
        } else {
            firewall_rule(&exe);
            let cmd = run_command(&exe);
            let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?;
            key.set_value("Crab", &cmd)?;
            println!("O servidor vai subir com o login do Windows.");
            println!(
                "Atenção: sem administrador, programas abertos como administrador (ex.: Delphi) \
                 ficam sem o teclado e o mouse compartilhados. Rode `crab install` num terminal \
                 de administrador, ou use \"Corrigir\" na janela do Crab."
            );
        }

        // Agora: um programa de console aberto com CREATE_NO_WINDOW roda sem janela, sem
        // precisar do conhost (que com a saída nula encerraria na hora). Tenta sair do job
        // de quem chamou, para não morrer junto; nem todo job deixa.
        let spawn = |flags: u32| {
            Command::new(&exe)
                .args(crate::config::Papel::current().background_args().split(' '))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(flags)
                .spawn()
        };
        spawn(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
            .or_else(|_| spawn(CREATE_NO_WINDOW))
            .context("não deu para iniciar o servidor agora")?;
        println!("Servidor iniciado em segundo plano.");
        if let Some(log) = dirs::data_local_dir() {
            println!("Log: {}", log.join("crab").join("crab.log").display());
        }
        Ok(())
    }

    fn firewall_rule(exe: &std::path::Path) {
        // Tudo que cita o crab.exe sai, inclusive os bloqueios que o Windows cria sozinho.
        let _ = Command::new("netsh")
            .args(["advfirewall", "firewall", "delete", "rule", "name=all"])
            .arg(format!("program={}", exe.display()))
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let added = Command::new("netsh")
            .args([
                "advfirewall",
                "firewall",
                "add",
                "rule",
                "name=Crab",
                "dir=in",
                "action=allow",
                "enable=yes",
                // Qualquer perfil: muita rede de casa fica como "Pública". A conexão já exige
                // TLS e pareamento.
                "profile=any",
            ])
            .arg(format!("program={}", exe.display()))
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match added {
            Ok(out) if out.status.success() => {
                println!("Regra do firewall criada.")
            }
            _ => println!(
                "Não deu para criar a regra do firewall (precisa de administrador).\n\
                 Na primeira conexão o Windows vai perguntar: permita em \"Redes privadas\".\n\
                 Ou rode `crab install` uma vez num terminal de administrador."
            ),
        }
    }

    fn run_command(exe: &std::path::Path) -> String {
        // conhost --headless roda o programa de console sem abrir janela nenhuma.
        format!(
            "conhost.exe --headless \"{}\" {}",
            exe.display(),
            crate::config::Papel::current().background_args()
        )
    }

    fn run_key_set() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|k| k.get_value::<String, _>("Crab"))
            .is_ok()
    }

    /// Tira o início antigo pela chave Run (sem elevação).
    pub fn remove_run_key() {
        if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_SET_VALUE)
        {
            let _ = key.delete_value("Crab");
        }
    }

    /// O início com o Windows está ligado (pela tarefa elevada ou pela chave Run)?
    pub fn is_enabled() -> bool {
        if crate::server::admin::task_exists() {
            crate::server::admin::task_enabled()
        } else {
            run_key_set()
        }
    }

    /// Liga ou desliga o início com o Windows (pela bandeja e pela janela).
    pub fn set_enabled(on: bool) -> Result<()> {
        if crate::server::admin::task_exists() {
            return crate::server::admin::set_task_enabled(on);
        }
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?;
        if on {
            key.set_value("Crab", &run_command(&std::env::current_exe()?))?;
        } else {
            match key.delete_value("Crab") {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Garante o servidor rodando (para `crab open`): se o canal da janela não responde,
    /// inicia o servidor em segundo plano.
    pub fn ensure_running() {
        if crate::ipc::service_present() {
            return;
        }
        // A tarefa sobe o servidor elevado; sem ela, sobe comum.
        if crate::server::admin::run_task() {
            return;
        }
        if let Ok(exe) = std::env::current_exe() {
            let _ = Command::new(exe)
                .args(crate::config::Papel::current().background_args().split(' '))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
    }

    fn shortcut_path() -> Option<std::path::PathBuf> {
        Some(dirs::data_dir()?.join(r"Microsoft\Windows\Start Menu\Programs\Crab.lnk"))
    }

    /// Atalho no menu Iniciar que abre a janela (sem console, pelo conhost --headless).
    fn start_menu_shortcut(exe: &std::path::Path) {
        let Some(lnk) = shortcut_path() else { return };
        // O ícone ao lado do programa: vale mesmo se o crab.exe saiu sem recursos.
        let ico = exe.with_file_name("crab.ico");
        let _ = std::fs::write(&ico, include_bytes!("../assets/crab.ico"));
        let ico = ico.display().to_string().replace('\'', "''");
        let exe = exe.display().to_string().replace('\'', "''");
        let lnk = lnk.display().to_string().replace('\'', "''");
        let script = format!(
            "$s = (New-Object -ComObject WScript.Shell).CreateShortcut('{lnk}'); \
             $s.TargetPath = \"$env:WINDIR\\System32\\conhost.exe\"; \
             $s.Arguments = '--headless \"{exe}\" open'; \
             $s.IconLocation = '{ico},0'; \
             $s.Description = 'Um teclado e um mouse para vários computadores'; \
             $s.Save()"
        );
        let ok = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            println!("Atalho no menu Iniciar: Crab");
        } else {
            println!("Sem atalho no menu Iniciar (o PowerShell falhou).");
        }
    }

    pub fn uninstall() -> Result<()> {
        if let Some(lnk) = shortcut_path() {
            let _ = std::fs::remove_file(lnk);
        }
        if crate::server::admin::task_exists() {
            if crate::server::admin::is_elevated() {
                crate::server::admin::uninstall(&std::env::current_exe()?)?;
                println!("Tarefa de início e regras do firewall removidas.");
            } else {
                println!(
                    "A tarefa de início elevado continua: rode `crab uninstall` num terminal de administrador para tirá-la."
                );
            }
        }
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_SET_VALUE)?;
        match key.delete_value("Crab") {
            Ok(()) => println!("Início automático removido."),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                println!("O início automático não estava ligado.")
            }
            Err(e) => return Err(e.into()),
        }
        let _ = Command::new("netsh")
            .args(["advfirewall", "firewall", "delete", "rule", "name=Crab"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        println!("Se o servidor estiver rodando: taskkill /im crab.exe /f");
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::path::{Path, PathBuf};

    use anyhow::{Context, Result};

    fn unit_path() -> Result<PathBuf> {
        Ok(dirs::config_dir()
            .context("pasta de configuração desconhecida")?
            .join("systemd/user/crab.service"))
    }

    pub fn unit(exe: &Path) -> String {
        format!(
            "[Unit]
Description=Crab: teclado e mouse do Windows neste computador
After=graphical-session.target
PartOf=graphical-session.target

[Service]
ExecStart={exe} client
Restart=always
RestartSec=3
Environment=RUST_LOG=info

[Install]
WantedBy=graphical-session.target
",
            exe = exe.display()
        )
    }

    /// Serviço do servidor sem tela: sobe com o computador (com `loginctl enable-linger`), sem
    /// sessão gráfica.
    pub fn server_unit(exe: &Path) -> String {
        format!(
            "[Unit]
Description=Crab: servidor (teclado e mouse deste computador nos outros)
After=network-online.target
Wants=network-online.target

[Service]
ExecStart={exe} server
Restart=always
RestartSec=3
Environment=RUST_LOG=info

[Install]
WantedBy=default.target
",
            exe = exe.display()
        )
    }

    /// Entrada do menu de aplicativos: abre (ou mostra que já está aberto) o Crab.
    pub fn desktop_entry(exe: &Path) -> String {
        format!(
            "[Desktop Entry]
Type=Application
Name=Crab
GenericName=Teclado e mouse compartilhados
Comment=Use o teclado e o mouse do Windows neste computador
Exec={exe} open
Icon=crab
Terminal=false
Categories=Utility;
Keywords=teclado;mouse;keyboard;kvm;deskflow;synergy;windows;
StartupNotify=false
",
            exe = exe.display()
        )
    }

    fn desktop_path() -> Result<PathBuf> {
        Ok(dirs::data_dir()
            .context("pasta de dados desconhecida")?
            .join("applications/crab.desktop"))
    }

    fn icon_path() -> Result<PathBuf> {
        Ok(dirs::data_dir()
            .context("pasta de dados desconhecida")?
            .join("icons/hicolor/scalable/apps/crab.svg"))
    }

    /// Põe o Crab no menu de aplicativos (busca por "crab", "teclado", "mouse").
    fn install_menu_entry(exe: &Path) -> Result<()> {
        let icon = icon_path()?;
        std::fs::create_dir_all(icon.parent().unwrap())?;
        std::fs::write(&icon, crate::brand::SVG)?;
        let desktop = desktop_path()?;
        std::fs::create_dir_all(desktop.parent().unwrap())?;
        std::fs::write(&desktop, desktop_entry(exe))?;
        refresh_menu();
        println!("Atalho no menu de aplicativos: {}", desktop.display());
        Ok(())
    }

    /// Avisa o menu do KDE (e os outros) que há entrada nova. Falhar aqui não importa.
    fn refresh_menu() {
        for cmd in [
            &["kbuildsycoca6", "--noincremental"][..],
            &["update-desktop-database", "-q"][..],
        ] {
            let mut c = std::process::Command::new(cmd[0]);
            c.args(&cmd[1..]);
            if cmd[0] == "update-desktop-database"
                && let Ok(p) = desktop_path()
                && let Some(dir) = p.parent()
            {
                c.arg(dir);
            }
            let _ = c
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }

    /// Garante o serviço rodando (para `crab open`). Sem serviço instalado, roda o cliente
    /// em segundo plano.
    pub fn ensure_running() {
        if unit_path().is_ok_and(|p| p.exists()) {
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "start", "crab.service"])
                .status();
        } else if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe)
                .arg("client")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }

    pub fn install(server: bool) -> Result<()> {
        let dest = dirs::home_dir()
            .context("HOME desconhecida")?
            .join(".local/bin/crab");
        let exe = super::copy_self(&dest)?;
        if !server && let Err(err) = install_menu_entry(&exe) {
            println!("Sem atalho no menu de aplicativos: {err:#}");
        }
        let path = unit_path()?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let text = if server {
            server_unit(&exe)
        } else {
            unit(&exe)
        };
        std::fs::write(&path, text).with_context(|| format!("{}", path.display()))?;
        systemctl(&["daemon-reload"])?;
        // Trocar de papel: o serviço novo sobe com o papel novo.
        let _ = systemctl(&["stop", "crab.service"]);
        systemctl(&["enable", "--now", "crab.service"])?;
        println!("Serviço instalado e ligado: {}", path.display());
        println!("Log: journalctl --user -u crab -f");
        if server {
            println!(
                "Servidor: o teclado e o mouse ligados aqui vão para os outros computadores. \
                 Para subir sem login: sudo loginctl enable-linger $USER. Para ler o teclado e o \
                 mouse: o usuário no grupo input (sudo usermod -aG input $USER). Para digitar \
                 no terminal deste computador pelo Crab (teclado virtual): a regra \
                 KERNEL==\"uinput\", GROUP=\"input\", MODE=\"0660\", OPTIONS+=\"static_node=uinput\" \
                 em /etc/udev/rules.d/60-crab-uinput.rules e reiniciar. Para parear: crab parear."
            );
        }
        Ok(())
    }

    /// `None` se o serviço não estiver instalado; senão, se ele sobe com a sessão.
    pub fn is_enabled() -> Option<bool> {
        if !unit_path().ok()?.exists() {
            return None;
        }
        let out = std::process::Command::new("systemctl")
            .args(["--user", "is-enabled", "crab.service"])
            .output()
            .ok()?;
        Some(out.status.success())
    }

    /// Liga ou desliga o serviço com a sessão, sem parar nem iniciar o que está rodando.
    pub fn set_enabled(on: bool) -> Result<()> {
        systemctl(&[if on { "enable" } else { "disable" }, "crab.service"])
    }

    pub fn uninstall() -> Result<()> {
        let path = unit_path()?;
        let _ = systemctl(&["disable", "--now", "crab.service"]);
        for extra in [desktop_path(), icon_path()].into_iter().flatten() {
            let _ = std::fs::remove_file(extra);
        }
        refresh_menu();
        match std::fs::remove_file(&path) {
            Ok(()) => println!("Serviço removido."),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("Não estava instalado."),
            Err(e) => return Err(e.into()),
        }
        systemctl(&["daemon-reload"])?;
        Ok(())
    }

    fn systemctl(args: &[&str]) -> Result<()> {
        let status = std::process::Command::new("systemctl")
            .arg("--user")
            .args(args)
            .status()
            .context("systemctl não encontrado")?;
        anyhow::ensure!(
            status.success(),
            "systemctl --user {} falhou",
            args.join(" ")
        );
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn atalho_do_menu_abre_o_crab() {
            let d = super::desktop_entry(std::path::Path::new("/home/x/.local/bin/crab"));
            assert!(d.contains("Exec=/home/x/.local/bin/crab open"));
            assert!(d.contains("Icon=crab"));
            assert!(d.contains("Name=Crab"));
        }

        #[test]
        fn unit_roda_o_cliente_e_reinicia() {
            let u = super::unit(std::path::Path::new("/home/x/.local/bin/crab"));
            assert!(u.contains("ExecStart=/home/x/.local/bin/crab client"));
            assert!(u.contains("Restart=always"));
            assert!(u.contains("WantedBy=graphical-session.target"));
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    pub fn ensure_running() {}

    pub fn install(_server: bool) -> anyhow::Result<()> {
        anyhow::bail!("início automático só existe no Windows e no Linux")
    }

    pub fn uninstall() -> anyhow::Result<()> {
        install()
    }
}

pub use imp::ensure_running;
#[cfg(any(windows, target_os = "linux"))]
pub use imp::is_enabled;
#[cfg(windows)]
pub use imp::remove_run_key;
pub use imp::{install, uninstall};

/// Liga ou desliga o início automático (e atualiza o valor guardado da janela).
#[cfg(any(windows, target_os = "linux"))]
pub fn set_enabled(on: bool) -> Result<()> {
    let r = imp::set_enabled(on);
    refresh_cached();
    r
}

/// O início automático para a janela, sem esperar: o último valor lido por uma thread à parte
/// (a cada 30 s, e logo depois de mudar). Ler na hora roda o `schtasks` (Windows) ou o
/// `systemctl` (Linux), e a janela pede o estado a cada meio segundo: no Windows isso travava a
/// entrega do teclado e do mouse por dezenas de milissegundos a cada vez.
#[cfg(any(windows, target_os = "linux"))]
pub fn enabled_cached() -> Option<bool> {
    let (value, _) = cache();
    *value.lock().unwrap()
}

#[cfg(any(windows, target_os = "linux"))]
fn refresh_cached() {
    let (_, thread) = cache();
    thread.unpark();
}

#[cfg(any(windows, target_os = "linux"))]
type Cache = (std::sync::Mutex<Option<bool>>, std::thread::Thread);

#[cfg(any(windows, target_os = "linux"))]
fn cache() -> &'static Cache {
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let handle = std::thread::Builder::new()
            .name("crab-inicio-automatico".into())
            .spawn(|| {
                // Espera o `get_or_init` terminar de guardar (é ele que cria esta thread).
                while CACHE.get().is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                loop {
                    #[cfg(windows)]
                    let now = Some(imp::is_enabled());
                    #[cfg(target_os = "linux")]
                    let now = imp::is_enabled();
                    if let Some(c) = CACHE.get() {
                        *c.0.lock().unwrap() = now;
                    }
                    std::thread::park_timeout(std::time::Duration::from_secs(30));
                }
            })
            .expect("thread do início automático");
        (std::sync::Mutex::new(None), handle.thread().clone())
    })
}
