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

    pub fn install() -> Result<()> {
        let dest = dirs::data_local_dir()
            .context("pasta LOCALAPPDATA desconhecida")?
            .join("Programs")
            .join("crab")
            .join("crab.exe");
        let exe = super::copy_self(&dest)?;

        firewall_rule(&exe);

        let cmd = run_command(&exe);
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?;
        key.set_value("Crab", &cmd)?;
        println!("O servidor vai subir com o login do Windows.");

        // Agora: um programa de console aberto com CREATE_NO_WINDOW roda sem janela, sem
        // precisar do conhost (que com a saída nula encerraria na hora). Tenta sair do job
        // de quem chamou, para não morrer junto; nem todo job deixa.
        let spawn = |flags: u32| {
            Command::new(&exe)
                .args(["server", "--background"])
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
        let _ = Command::new("netsh")
            .args(["advfirewall", "firewall", "delete", "rule", "name=Crab"])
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
                "profile=private,domain",
            ])
            .arg(format!("program={}", exe.display()))
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match added {
            Ok(out) if out.status.success() => {
                println!("Regra do firewall criada (redes privadas e de domínio).")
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
            "conhost.exe --headless \"{}\" server --background",
            exe.display()
        )
    }

    /// O início com o Windows está ligado?
    pub fn is_enabled() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|k| k.get_value::<String, _>("Crab"))
            .is_ok()
    }

    /// Liga ou desliga o início com o Windows para o binário em execução (pela bandeja).
    pub fn set_enabled(on: bool) -> Result<()> {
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

    pub fn uninstall() -> Result<()> {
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

    pub fn install() -> Result<()> {
        let dest = dirs::home_dir()
            .context("HOME desconhecida")?
            .join(".local/bin/crab");
        let exe = super::copy_self(&dest)?;
        let path = unit_path()?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, unit(&exe)).with_context(|| format!("{}", path.display()))?;
        systemctl(&["daemon-reload"])?;
        systemctl(&["enable", "--now", "crab.service"])?;
        println!("Serviço instalado e ligado: {}", path.display());
        println!("Log: journalctl --user -u crab -f");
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
    pub fn install() -> anyhow::Result<()> {
        anyhow::bail!("início automático só existe no Windows e no Linux")
    }

    pub fn uninstall() -> anyhow::Result<()> {
        install()
    }
}

pub use imp::{install, uninstall};
#[cfg(any(windows, target_os = "linux"))]
pub use imp::{is_enabled, set_enabled};
