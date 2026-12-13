//! Início automático (RNF05).
//!
//! - Windows: o servidor entra na chave `Run` do usuário e sobe com o login.
//! - Linux: o cliente vira um serviço de usuário do systemd (`crab.service`).

use anyhow::{Context, Result};

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
pub fn install() -> Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let exe = std::env::current_exe()?;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?;
    let cmd = format!("\"{}\" server --background", exe.display());
    key.set_value("Crab", &cmd)?;
    println!("O servidor vai subir com o login do Windows:\n  {cmd}");
    println!("Para começar agora sem reiniciar: crab server --background");
    Ok(())
}

#[cfg(windows)]
pub fn uninstall() -> Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(
        RUN_KEY,
        winreg::enums::KEY_SET_VALUE,
    )?;
    match key.delete_value("Crab") {
        Ok(()) => println!("Início automático removido."),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("Não estava instalado."),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn unit_path() -> Result<std::path::PathBuf> {
    Ok(dirs::config_dir()
        .context("pasta de configuração desconhecida")?
        .join("systemd/user/crab.service"))
}

#[cfg(target_os = "linux")]
pub fn install() -> Result<()> {
    let exe = std::env::current_exe()?;
    let path = unit_path()?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    let unit = format!(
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
    );
    std::fs::write(&path, unit).with_context(|| format!("{}", path.display()))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", "crab.service"])?;
    println!("Serviço instalado e ligado: {}", path.display());
    println!("Log: journalctl --user -u crab -f");
    Ok(())
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
fn systemctl(args: &[&str]) -> Result<()> {
    let status = std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .context("systemctl não encontrado")?;
    anyhow::ensure!(status.success(), "systemctl --user {} falhou", args.join(" "));
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn install() -> Result<()> {
    anyhow::bail!("início automático só existe no Windows e no Linux")
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn uninstall() -> Result<()> {
    install()
}
