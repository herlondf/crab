//! Atualização com um clique, no molde do Spider.
//!
//! O serviço procura uma release nova no GitHub ao iniciar e a cada 4 horas. A janela e a
//! bandeja mostram "versão nova"; quando o usuário pede, o serviço baixa o arquivo do sistema,
//! confere com o `SHA256SUMS` da release e instala:
//! - Windows: roda o instalador em silêncio (`/VERYSILENT /RELAUNCH=1`); ele fecha o Crab, troca
//!   o programa e abre tudo de novo.
//! - Linux: troca `~/.local/bin/crab` (o binário em execução) e reinicia o serviço.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};

pub const REPO: &str = "herlondf/crab";
const CHECKSUMS: &str = "SHA256SUMS";
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// Espera depois de iniciar, para não disputar a rede com a conexão.
const FIRST_CHECK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Sem o `v`, ex.: `0.5.0`.
    pub version: String,
    pub url: String,
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
}

/// O que a janela e a bandeja mostram sobre atualização.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateState {
    /// Versão nova publicada, se houver.
    pub available: Option<String>,
    /// Andamento ("Baixando…", "Instalando…") ou o erro da última tentativa.
    pub status: Option<String>,
    /// Resultado de "Procurar atualização" (a busca pedida pelo usuário).
    pub note: Option<String>,
}

static STATE: Mutex<UpdateState> = Mutex::new(UpdateState {
    available: None,
    status: None,
    note: None,
});
static LATEST: Mutex<Option<Release>> = Mutex::new(None);

pub fn state() -> UpdateState {
    STATE.lock().unwrap().clone()
}

fn set_status(status: Option<String>) {
    STATE.lock().unwrap().status = status;
}

fn agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(crate::tls::provider())
        .build();
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .user_agent(concat!("crab/", env!("CARGO_PKG_VERSION")))
        .tls_config(tls)
        .build()
        .into()
}

/// A release mais nova do Crab.
pub fn latest_release() -> Result<Release> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let body: Value = agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("sem resposta do GitHub")?
        .body_mut()
        .read_json()
        .context("resposta inesperada do GitHub")?;
    parse_release(&body).context("resposta inesperada do GitHub")
}

fn parse_release(body: &Value) -> Option<Release> {
    let tag = body.get("tag_name")?.as_str()?;
    let assets = body
        .get("assets")?
        .as_array()?
        .iter()
        .filter_map(|a| {
            Some(Asset {
                name: a.get("name")?.as_str()?.to_owned(),
                url: a.get("browser_download_url")?.as_str()?.to_owned(),
            })
        })
        .collect();
    Some(Release {
        version: tag.trim_start_matches('v').to_owned(),
        url: body.get("html_url")?.as_str()?.to_owned(),
        assets,
    })
}

/// `a` é mais nova que `b`? (`0.10.0` > `0.9.3`)
pub fn is_newer(a: &str, b: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.split(['.', '-'])
            .take(3)
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    parse(a) > parse(b)
}

/// O arquivo da release para este sistema.
pub fn asset_name() -> &'static str {
    if cfg!(windows) {
        "crab-windows-x86_64-setup.exe"
    } else {
        "crab-linux-x86_64.tar.gz"
    }
}

/// O SHA-256 de `name` numa lista no formato do `sha256sum`.
pub fn checksum_for(list: &str, name: &str) -> Option<String> {
    list.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        let file = file.trim().trim_start_matches('*');
        (file == name).then(|| hash.to_ascii_lowercase())
    })
}

/// Procura versão nova agora. Guarda o resultado para a janela e a bandeja.
pub fn check() -> Result<Option<String>> {
    let release = latest_release()?;
    let newer = is_newer(&release.version, env!("CARGO_PKG_VERSION"));
    let mut st = STATE.lock().unwrap();
    let before = st.available.clone();
    st.available = newer.then(|| release.version.clone());
    let found = st.available.clone();
    drop(st);
    if newer && before.as_deref() != Some(&release.version) {
        info!(version = %release.version, "versão nova do Crab disponível");
        #[cfg(target_os = "linux")]
        crate::linux::client::notify(
            "Crab: versão nova",
            &format!(
                "O Crab {} está disponível. Atualize pela janela ou pela bandeja.",
                release.version
            ),
        );
    }
    *LATEST.lock().unwrap() = Some(release);
    Ok(found)
}

/// "Procurar atualização" (janela ou bandeja): busca agora e deixa o resultado em `note`.
pub fn check_now() {
    STATE.lock().unwrap().note = Some("Procurando atualização…".into());
    std::thread::spawn(|| {
        let note = match check() {
            Ok(Some(_)) => None, // a faixa de "versão nova" aparece
            Ok(None) => Some(format!(
                "O Crab está atualizado (versão {})",
                env!("CARGO_PKG_VERSION")
            )),
            Err(err) => Some(format!("Não deu para procurar: {err:#}")),
        };
        STATE.lock().unwrap().note = note;
    });
}

/// Procura atualização ao iniciar e a cada hora, enquanto o serviço viver.
pub fn spawn_checker() {
    tokio::spawn(async {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            match tokio::task::spawn_blocking(check).await {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => debug!("não deu para procurar atualização: {err:#}"),
                Err(err) => debug!("{err}"),
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

/// Baixa e instala a versão nova (pedido da janela ou da bandeja). Roda em segundo plano.
pub fn start_update() {
    {
        let st = STATE.lock().unwrap();
        if st
            .status
            .as_deref()
            .is_some_and(|s| s.starts_with("Baixando") || s.starts_with("Instalando"))
        {
            return; // já em andamento
        }
    }
    std::thread::spawn(|| {
        if let Err(err) = update_now() {
            warn!("atualização falhou: {err:#}");
            set_status(Some(format!("A atualização falhou: {err:#}")));
        }
    });
}

fn update_now() -> Result<()> {
    set_status(Some("Procurando a versão nova…".into()));
    check()?;
    let release = LATEST
        .lock()
        .unwrap()
        .clone()
        .context("nenhuma release encontrada")?;
    if !is_newer(&release.version, env!("CARGO_PKG_VERSION")) {
        set_status(None);
        bail!("o Crab já está na versão mais nova");
    }
    let name = asset_name();
    let asset = find(&release, name)?;
    let sums = find(&release, CHECKSUMS)?;
    let list = fetch_text(&sums.url)?;
    let want = checksum_for(&list, name).with_context(|| format!("{name} fora do {CHECKSUMS}"))?;

    set_status(Some(format!("Baixando o Crab {}…", release.version)));
    let dir = staging_dir()?;
    let dest = dir.join(name);
    download_checked(&asset.url, &want, &dest)?;

    set_status(Some(format!("Instalando o Crab {}…", release.version)));
    info!(version = %release.version, "instalando atualização");
    install(&dest)
}

fn find<'a>(release: &'a Release, name: &str) -> Result<&'a Asset> {
    release
        .assets
        .iter()
        .find(|a| a.name == name)
        .with_context(|| format!("a release {} não tem {name}", release.version))
}

fn fetch_text(url: &str) -> Result<String> {
    Ok(agent()
        .get(url)
        .call()
        .context("download falhou")?
        .body_mut()
        .read_to_string()?)
}

/// Baixa para `dest` e confere o SHA-256. Se não bater, apaga e dá erro.
fn download_checked(url: &str, want: &str, dest: &Path) -> Result<()> {
    let mut resp = agent().get(url).call().context("download falhou")?;
    let mut reader = resp
        .body_mut()
        .with_config()
        .limit(256 * 1024 * 1024)
        .reader();
    let mut file = std::fs::File::create(dest).with_context(|| format!("{}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])?;
    }
    file.flush()?;
    drop(file);
    let got: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != want {
        let _ = std::fs::remove_file(dest);
        bail!("o arquivo baixado não confere com o {CHECKSUMS} (esperado {want}, veio {got})");
    }
    Ok(())
}

/// Onde baixar: no Linux, ao lado do binário (para a troca ser um rename no mesmo disco).
fn staging_dir() -> Result<PathBuf> {
    let dir = if cfg!(windows) {
        std::env::temp_dir().join("crab-update")
    } else {
        std::env::current_exe()?
            .parent()
            .context("binário sem pasta")?
            .join(".crab-update")
    };
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(windows)]
fn install(setup: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    // O instalador fecha o Crab (inclusive este processo), troca o programa e, com /RELAUNCH=1,
    // sobe o servidor e abre a janela de novo.
    let spawn = |flags: u32| {
        std::process::Command::new(setup)
            .args([
                "/VERYSILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                // O servidor elevado roda o instalador elevado: sem dizer o modo ele poderia
                // trocar "só para mim" por "para todos os usuários" (ou o contrário).
                if crate::config::machine_wide() {
                    "/ALLUSERS"
                } else {
                    "/CURRENTUSER"
                },
                "/RELAUNCH=1",
            ])
            .creation_flags(flags)
            .spawn()
    };
    spawn(DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| spawn(DETACHED_PROCESS))
        .context("não deu para rodar o instalador")?;
    Ok(())
}

#[cfg(not(windows))]
fn install(archive: &Path) -> Result<()> {
    let dir = archive.parent().context("download sem pasta")?;
    let status = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(dir)
        .status()
        .context("tar não encontrado")?;
    anyhow::ensure!(status.success(), "não deu para abrir o pacote");
    let new = dir.join("crab");
    let exe = std::env::current_exe()?;
    // O rename troca o arquivo de uma vez; o processo atual segue com o antigo até reiniciar.
    std::fs::rename(&new, &exe).with_context(|| format!("trocando {}", exe.display()))?;
    let _ = std::fs::remove_dir_all(dir);
    info!("binário atualizado; reiniciando");
    restart()
}

#[cfg(not(windows))]
fn restart() -> Result<()> {
    if std::env::var_os("INVOCATION_ID").is_some() {
        // Sob o systemd: ele sobe o binário novo.
        std::process::Command::new("systemctl")
            .args(["--user", "restart", "crab.service"])
            .spawn()?;
    } else {
        let exe = std::env::current_exe()?;
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        std::process::Command::new(exe).args(args).spawn()?;
        std::process::exit(0);
    }
    Ok(())
}

/// A janela abriu com uma versão diferente da do serviço (o serviço se atualizou): para
/// ela também ficar na versão nova, reabre.
pub fn reopen_gui() {
    if let Ok(exe) = std::env::current_exe() {
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("gui");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        if cmd.spawn().is_ok() {
            std::process::exit(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compara_versoes() {
        assert!(is_newer("0.5.0", "0.4.0"));
        assert!(is_newer("0.10.0", "0.9.3"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.4.0", "0.4.0"));
        assert!(!is_newer("0.3.9", "0.4.0"));
    }

    #[test]
    fn le_a_resposta_da_release() {
        let body: Value = serde_json::json!({
            "tag_name": "v0.5.0",
            "html_url": "https://github.com/herlondf/crab/releases/tag/v0.5.0",
            "assets": [
                {"name": "SHA256SUMS", "browser_download_url": "https://x/SHA256SUMS"},
                {"name": "crab-linux-x86_64.tar.gz", "browser_download_url": "https://x/l.tar.gz"}
            ]
        });
        let r = parse_release(&body).unwrap();
        assert_eq!(r.version, "0.5.0");
        assert_eq!(r.assets.len(), 2);
    }

    #[test]
    fn acha_o_checksum_do_arquivo() {
        let list = "abc123  crab-linux-x86_64.tar.gz\nDEF456 *crab-windows-x86_64-setup.exe\n";
        assert_eq!(
            checksum_for(list, "crab-windows-x86_64-setup.exe").as_deref(),
            Some("def456")
        );
        assert_eq!(
            checksum_for(list, "crab-linux-x86_64.tar.gz").as_deref(),
            Some("abc123")
        );
        assert_eq!(checksum_for(list, "outro"), None);
    }

    /// Bate na API de verdade; rode com `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn release_publicada_tem_os_arquivos() {
        let r = latest_release().unwrap();
        assert!(r.assets.iter().any(|a| a.name == asset_name()));
        assert!(r.assets.iter().any(|a| a.name == CHECKSUMS));
    }
}
