//! A placa de rede deste computador: o que ela é, o que atrapalha o Crab e como otimizar.
//!
//! O que mais trava o mouse no Wi-Fi é a economia de energia da placa: ela cochila entre os
//! sinais do roteador e os pacotes esperam (picos de 50 a 200 ms em dente de serra). Otimizar
//! desliga isso (e, no Windows, o "desligar este dispositivo para economizar energia" e a
//! agressividade de roaming das placas Intel). Os valores originais ficam guardados para o
//! "Restaurar padrão".

use std::{
    process::Command,
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{config, netif};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkKind {
    Wifi,
    Cable,
    Unknown,
}

/// A placa da LAN, para a janela.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkInfo {
    pub kind: LinkKind,
    /// Nome da placa (`wlp6s0`, `Wi-Fi`).
    pub name: String,
    /// "Wi-Fi 5 GHz, sinal −23 dBm (ótimo)", "Cabo, 1000 Mbit/s".
    pub detail: String,
    /// Wi-Fi em economia de energia agora? `None` se não se aplica ou não deu para saber.
    pub power_save: Option<bool>,
    /// O que o "Otimizar" mudaria, em frases curtas. Vazio: nada a fazer.
    pub issues: Vec<String>,
    /// Há valores originais guardados (dá para restaurar).
    pub can_restore: bool,
    /// Linux: a mudança já está gravada mas só vale depois de reconectar o Wi-Fi.
    pub needs_reconnect: bool,
}

const REFRESH: Duration = Duration::from_secs(20);
static CACHE: Mutex<Option<(Instant, LinkInfo)>> = Mutex::new(None);
static REFRESHING: Mutex<bool> = Mutex::new(false);

/// A informação da placa, de no máximo 20 s atrás (atualiza em segundo plano: consultar o
/// sistema leva tempo e a janela pede o estado duas vezes por segundo).
pub fn cached() -> Option<LinkInfo> {
    let cache = CACHE.lock().unwrap().clone();
    let stale = cache.as_ref().is_none_or(|(t, _)| t.elapsed() > REFRESH);
    if stale {
        refresh_in_background();
    }
    cache.map(|(_, info)| info)
}

pub fn refresh_in_background() {
    {
        let mut busy = REFRESHING.lock().unwrap();
        if *busy {
            return;
        }
        *busy = true;
    }
    std::thread::spawn(|| {
        let info = info();
        *CACHE.lock().unwrap() = Some((Instant::now(), info));
        *REFRESHING.lock().unwrap() = false;
    });
}

/// A placa da LAN (a mesma que o Crab usa).
fn lan() -> Option<netif::Candidate> {
    let cands = netif::candidates();
    netif::best(&cands).cloned()
}

fn run(program: &str, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn signal_word_dbm(dbm: i32) -> &'static str {
    match dbm {
        d if d >= -55 => "ótimo",
        d if d >= -67 => "bom",
        d if d >= -75 => "fraco",
        _ => "ruim",
    }
}

fn cable_detail(c: &netif::Candidate) -> String {
    match c.speed {
        Some(bps) if bps > 0 => format!("Cabo, {} Mbit/s", bps / 1_000_000),
        _ => "Cabo".into(),
    }
}

// ---------------------------------------------------------------- backup dos valores originais

fn backup_path() -> Result<std::path::PathBuf> {
    Ok(config::data_dir()?.join("rede-original.toml"))
}

fn load_backup() -> Option<toml::Table> {
    toml::from_str(&std::fs::read_to_string(backup_path().ok()?).ok()?).ok()
}

/// Guarda os originais só na primeira otimização (otimizar de novo não perde o original).
fn save_backup_once(values: toml::Table) -> Result<()> {
    let path = backup_path()?;
    if path.exists() {
        return Ok(());
    }
    std::fs::write(&path, toml::to_string(&values)?)?;
    Ok(())
}

fn drop_backup() {
    if let Ok(p) = backup_path() {
        let _ = std::fs::remove_file(p);
    }
}

// ----------------------------------------------------------------------------------- Linux

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    fn iw(args: &[&str]) -> Option<String> {
        run("iw", args).or_else(|| run("/usr/sbin/iw", args))
    }

    /// A conexão do NetworkManager ativa nesta placa.
    pub fn connection(dev: &str) -> Option<String> {
        let out = run(
            "nmcli",
            &["-t", "-f", "NAME,DEVICE", "connection", "show", "--active"],
        )?;
        out.lines().find_map(|l| {
            let (name, d) = l.rsplit_once(':')?;
            (d == dev).then(|| name.replace("\\:", ":"))
        })
    }

    fn nm_powersave(conn: &str) -> Option<String> {
        run(
            "nmcli",
            &[
                "-g",
                "802-11-wireless.powersave",
                "connection",
                "show",
                conn,
            ],
        )
        .map(|s| s.trim().to_owned())
    }

    pub fn parse_iw_link(text: &str) -> (Option<i32>, Option<u32>) {
        let mut signal = None;
        let mut freq = None;
        for line in text.lines() {
            let l = line.trim();
            if let Some(v) = l.strip_prefix("signal:") {
                signal = v.split_whitespace().next().and_then(|n| n.parse().ok());
            } else if let Some(v) = l.strip_prefix("freq:") {
                freq = v
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<f32>().ok())
                    .map(|f| f as u32);
            }
        }
        (signal, freq)
    }

    pub fn info() -> LinkInfo {
        let Some(c) = lan() else {
            return unknown();
        };
        let can_restore = load_backup().is_some();
        if !c.wireless {
            return LinkInfo {
                kind: LinkKind::Cable,
                name: c.name.clone(),
                detail: cable_detail(&c),
                power_save: None,
                issues: Vec::new(),
                can_restore,
                needs_reconnect: false,
            };
        }
        let (signal, freq) = iw(&["dev", &c.name, "link"])
            .map(|t| parse_iw_link(&t))
            .unwrap_or_default();
        let band = match freq {
            Some(f) if f >= 5900 => "6 GHz",
            Some(f) if f >= 4900 => "5 GHz",
            Some(_) => "2,4 GHz",
            None => "",
        };
        let mut detail = format!("Wi-Fi {band}").trim().to_owned();
        if let Some(s) = signal {
            detail.push_str(&format!(", sinal {s} dBm ({})", signal_word_dbm(s)));
        }
        let power_save =
            iw(&["dev", &c.name, "get", "power_save"]).map(|t| t.to_lowercase().contains(": on"));
        let nm = connection(&c.name).and_then(|conn| nm_powersave(&conn));
        let nm_disabled = nm.as_deref() == Some("2") || nm.as_deref() == Some("disable");
        let mut issues = Vec::new();
        if power_save == Some(true) && !nm_disabled {
            issues.push("Desligar a economia de energia do Wi-Fi deste computador".into());
        }
        LinkInfo {
            kind: LinkKind::Wifi,
            name: c.name.clone(),
            detail,
            power_save,
            issues,
            can_restore,
            needs_reconnect: power_save == Some(true) && nm_disabled,
        }
    }

    pub fn optimize() -> Result<Vec<String>> {
        let c = lan().context("nenhuma placa de rede local")?;
        anyhow::ensure!(c.wireless, "a placa é de cabo: não há o que otimizar");
        let conn = connection(&c.name).context("conexão do NetworkManager não encontrada")?;
        let mut original = toml::Table::new();
        original.insert("connection".into(), conn.clone().into());
        original.insert(
            "powersave".into(),
            nm_powersave(&conn)
                .unwrap_or_else(|| "default".into())
                .into(),
        );
        save_backup_once(original)?;
        let ok = Command::new("nmcli")
            .args([
                "connection",
                "modify",
                &conn,
                "802-11-wireless.powersave",
                "disable",
            ])
            .status()?
            .success();
        anyhow::ensure!(ok, "o NetworkManager recusou a mudança");
        Ok(vec![format!(
            "Economia de energia do Wi-Fi desligada na conexão \"{conn}\" (vale ao reconectar o Wi-Fi)"
        )])
    }

    pub fn restore() -> Result<Vec<String>> {
        let b = load_backup().context("nada guardado para restaurar")?;
        let conn = b
            .get("connection")
            .and_then(|v| v.as_str())
            .context("backup sem conexão")?;
        let ps = b
            .get("powersave")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        let ok = Command::new("nmcli")
            .args([
                "connection",
                "modify",
                conn,
                "802-11-wireless.powersave",
                ps,
            ])
            .status()?
            .success();
        anyhow::ensure!(ok, "o NetworkManager recusou a mudança");
        drop_backup();
        Ok(vec![format!(
            "Economia de energia do Wi-Fi de volta ao padrão em \"{conn}\" (vale ao reconectar)"
        )])
    }

    /// Reconecta o Wi-Fi para valer a mudança (a rede cai uns 2 s).
    pub fn reconnect() -> Result<()> {
        let c = lan().context("nenhuma placa de rede local")?;
        let conn = connection(&c.name).context("conexão do NetworkManager não encontrada")?;
        let ok = Command::new("nmcli")
            .args(["connection", "up", &conn])
            .status()?
            .success();
        anyhow::ensure!(ok, "não deu para reconectar");
        Ok(())
    }
}

// --------------------------------------------------------------------------------- Windows

#[cfg(windows)]
mod imp {
    use super::*;

    /// Plano de energia: Configurações de Adaptadores Sem Fio → Modo de economia de energia
    /// (0 = Desempenho Máximo; o padrão na bateria é 2, economia média).
    const SUB: &str = "19cbb8fa-5279-450e-9fac-8a3d5fedd0c1";
    const SETTING: &str = "12bbebe6-58d6-4636-95bb-3217ef867c1a";

    /// Os índices atuais na tomada e na bateria: os dois últimos `0x...` da saída do powercfg
    /// (os números não mudam com o idioma).
    pub fn parse_powercfg(text: &str) -> Option<(u32, u32)> {
        let hex: Vec<u32> = text
            .split_whitespace()
            .filter_map(|t| t.strip_prefix("0x"))
            .filter_map(|h| u32::from_str_radix(h, 16).ok())
            .collect();
        let n = hex.len();
        (n >= 2).then(|| (hex[n - 2], hex[n - 1]))
    }

    fn power_mode() -> Option<(u32, u32)> {
        parse_powercfg(&run("powercfg", &["/q", "SCHEME_CURRENT", SUB, SETTING])?)
    }

    fn set_power_mode(ac: u32, dc: u32) -> bool {
        let a = run(
            "powercfg",
            &[
                "/setacvalueindex",
                "SCHEME_CURRENT",
                SUB,
                SETTING,
                &ac.to_string(),
            ],
        )
        .is_some();
        let d = run(
            "powercfg",
            &[
                "/setdcvalueindex",
                "SCHEME_CURRENT",
                SUB,
                SETTING,
                &dc.to_string(),
            ],
        )
        .is_some();
        let _ = run("powercfg", &["/setactive", "SCHEME_CURRENT"]);
        a && d
    }

    fn ps(script: &str) -> Option<String> {
        run(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", script],
        )
    }

    /// "Permitir que o computador desligue este dispositivo" e a agressividade de roaming
    /// (placas Intel), pelos nomes internos (não dependem do idioma).
    fn adapter_props(alias: &str) -> (Option<String>, Option<String>) {
        let a = alias.replace('\'', "''");
        let script = format!(
            "$p = Get-NetAdapterPowerManagement -Name '{a}' -ErrorAction SilentlyContinue; \
             $r = Get-NetAdapterAdvancedProperty -Name '{a}' -RegistryKeyword RoamAggressiveness -ErrorAction SilentlyContinue; \
             'pm=' + $p.AllowComputerToTurnOffDevice; 'roam=' + ($r.RegistryValue -join '')"
        );
        let Some(out) = ps(&script) else {
            return (None, None);
        };
        let get = |k: &str| {
            out.lines()
                .find_map(|l| l.trim().strip_prefix(k))
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        (get("pm="), get("roam="))
    }

    pub fn parse_wlan(text: &str) -> (Option<u32>, Option<String>) {
        let signal = text
            .split_whitespace()
            .find_map(|t| t.strip_suffix('%').and_then(|n| n.parse().ok()));
        let band = text.lines().find_map(|l| {
            let i = l.find("GHz")?;
            let num: String = l[..i]
                .trim_end()
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit() || *c == ',' || *c == '.')
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            (!num.is_empty()).then(|| format!("{} GHz", num.replace('.', ",")))
        });
        (signal, band)
    }

    pub fn info() -> LinkInfo {
        let Some(c) = lan() else {
            return unknown();
        };
        let can_restore = load_backup().is_some();
        if !c.wireless {
            return LinkInfo {
                kind: LinkKind::Cable,
                name: c.name.clone(),
                detail: cable_detail(&c),
                power_save: None,
                issues: Vec::new(),
                can_restore,
                needs_reconnect: false,
            };
        }
        let (signal, band) = run("netsh", &["wlan", "show", "interfaces"])
            .map(|t| parse_wlan(&t))
            .unwrap_or_default();
        let mut detail = format!("Wi-Fi {}", band.unwrap_or_default())
            .trim()
            .to_owned();
        if let Some(s) = signal {
            let word = match s {
                80.. => "ótimo",
                60.. => "bom",
                40.. => "fraco",
                _ => "ruim",
            };
            detail.push_str(&format!(", sinal {s}% ({word})"));
        }
        let mode = power_mode();
        let (pm, roam) = adapter_props(&c.name);
        let mut issues = Vec::new();
        if mode.is_some_and(|(ac, dc)| ac != 0 || dc != 0) {
            issues.push(
                "Placa Wi-Fi em \"Desempenho Máximo\" no plano de energia (na tomada e na bateria)"
                    .into(),
            );
        }
        if pm.as_deref() == Some("Enabled") {
            issues
                .push("Não deixar o Windows desligar a placa Wi-Fi para economizar energia".into());
        }
        if roam.as_deref().is_some_and(|v| v != "0") {
            issues.push(
                "Agressividade de roaming no mínimo (menos varreduras de rede; a placa reinicia por uns segundos)"
                    .into(),
            );
        }
        LinkInfo {
            kind: LinkKind::Wifi,
            name: c.name.clone(),
            detail,
            power_save: mode.map(|(ac, dc)| ac != 0 || dc != 0),
            issues,
            can_restore,
            needs_reconnect: false,
        }
    }

    pub fn optimize() -> Result<Vec<String>> {
        let c = lan().context("nenhuma placa de rede local")?;
        anyhow::ensure!(c.wireless, "a placa é de cabo: não há o que otimizar");
        let mode = power_mode();
        let (pm, roam) = adapter_props(&c.name);
        let mut original = toml::Table::new();
        original.insert("alias".into(), c.name.clone().into());
        if let Some((ac, dc)) = mode {
            original.insert("ac".into(), (ac as i64).into());
            original.insert("dc".into(), (dc as i64).into());
        }
        if let Some(pm) = &pm {
            original.insert("allow_turn_off".into(), pm.clone().into());
        }
        if let Some(r) = &roam {
            original.insert("roam".into(), r.clone().into());
        }
        save_backup_once(original)?;

        let mut done = Vec::new();
        if set_power_mode(0, 0) {
            done.push("Placa Wi-Fi em \"Desempenho Máximo\" (tomada e bateria)".to_owned());
        }
        let elevated = crate::server::admin::is_elevated();
        let a = c.name.replace('\'', "''");
        if pm.as_deref() == Some("Enabled") {
            if elevated
                && ps(&format!(
                    "Set-NetAdapterPowerManagement -Name '{a}' -AllowComputerToTurnOffDevice Disabled"
                ))
                .is_some()
            {
                done.push("O Windows não desliga mais a placa para economizar energia".into());
            } else {
                done.push("Não deu para mudar o \"desligar para economizar energia\" (precisa do Crab como administrador)".into());
            }
        }
        if roam.as_deref().is_some_and(|v| v != "0") {
            if elevated
                && ps(&format!(
                    "Set-NetAdapterAdvancedProperty -Name '{a}' -RegistryKeyword RoamAggressiveness -RegistryValue 0"
                ))
                .is_some()
            {
                done.push("Agressividade de roaming no mínimo".into());
            } else {
                done.push("Não deu para mudar a agressividade de roaming (precisa do Crab como administrador)".into());
            }
        }
        Ok(done)
    }

    pub fn restore() -> Result<Vec<String>> {
        let b = load_backup().context("nada guardado para restaurar")?;
        let mut done = Vec::new();
        if let (Some(ac), Some(dc)) = (
            b.get("ac").and_then(|v| v.as_integer()),
            b.get("dc").and_then(|v| v.as_integer()),
        ) && set_power_mode(ac as u32, dc as u32)
        {
            done.push("Plano de energia do Wi-Fi de volta ao original".to_owned());
        }
        let alias = b
            .get("alias")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .replace('\'', "''");
        if let Some(pm) = b.get("allow_turn_off").and_then(|v| v.as_str())
            && ps(&format!(
                "Set-NetAdapterPowerManagement -Name '{alias}' -AllowComputerToTurnOffDevice {pm}"
            ))
            .is_some()
        {
            done.push("\"Desligar para economizar energia\" de volta ao original".into());
        }
        if let Some(r) = b.get("roam").and_then(|v| v.as_str())
            && ps(&format!(
                "Set-NetAdapterAdvancedProperty -Name '{alias}' -RegistryKeyword RoamAggressiveness -RegistryValue {r}"
            ))
            .is_some()
        {
            done.push("Agressividade de roaming de volta ao original".into());
        }
        drop_backup();
        Ok(done)
    }

    pub fn reconnect() -> Result<()> {
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use super::*;
    pub fn info() -> LinkInfo {
        unknown()
    }
    pub fn optimize() -> Result<Vec<String>> {
        anyhow::bail!("sem suporte neste sistema")
    }
    pub fn restore() -> Result<Vec<String>> {
        optimize()
    }
    pub fn reconnect() -> Result<()> {
        Ok(())
    }
}

fn unknown() -> LinkInfo {
    LinkInfo {
        kind: LinkKind::Unknown,
        name: String::new(),
        detail: "Placa de rede desconhecida".into(),
        power_save: None,
        issues: Vec::new(),
        can_restore: false,
        needs_reconnect: false,
    }
}

pub use imp::{info, optimize, reconnect, restore};

/// Resultado da última ação (otimizar, restaurar, reconectar), para a janela.
static LAST_ACTION: Mutex<Option<String>> = Mutex::new(None);

pub fn last_action() -> Option<String> {
    LAST_ACTION.lock().unwrap().clone()
}

/// Roda uma ação em segundo plano e guarda o resultado para a janela.
pub fn spawn_action(name: &'static str, action: fn() -> Result<Vec<String>>) {
    *LAST_ACTION.lock().unwrap() = Some(format!("{name}…"));
    std::thread::spawn(move || {
        let msg = match action() {
            Ok(done) if done.is_empty() => format!("{name}: nada a mudar."),
            Ok(done) => done.join(". ") + ".",
            Err(err) => format!("{name} falhou: {err:#}"),
        };
        tracing::info!("{msg}");
        *LAST_ACTION.lock().unwrap() = Some(msg);
        // A informação nova da placa, já.
        let info = info();
        *CACHE.lock().unwrap() = Some((Instant::now(), info));
    });
}

/// Os comandos de rede da janela (iguais no servidor e no cliente). `false` se não for um.
pub fn handle(cmd: &crate::ipc::Cmd, stats: &crate::net::NetStats) -> bool {
    use crate::ipc::Cmd;
    match cmd {
        Cmd::NetTest => stats.start_test(),
        Cmd::NetOptimize => spawn_action("Otimizar", optimize),
        Cmd::NetRestore => spawn_action("Restaurar", restore),
        Cmd::NetReconnect => spawn_action("Reconectar o Wi-Fi", || {
            reconnect()?;
            Ok(vec!["Wi-Fi reconectado".into()])
        }),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    #[test]
    fn le_o_iw_link() {
        let text = "Connected to aa:bb\n\tSSID: Eva\n\tfreq: 5200.0\n\tsignal: -23 dBm\n";
        assert_eq!(super::imp::parse_iw_link(text), (Some(-23), Some(5200)));
    }

    #[cfg(windows)]
    #[test]
    fn le_o_powercfg_e_o_netsh() {
        let pc = "Índice de Configurações de Correntes Alternadas Atuais: 0x00000000\n\
                  Índice de Configurações de Correntes Contínuas Atuais: 0x00000002\n";
        assert_eq!(super::imp::parse_powercfg(pc), Some((0, 2)));
        let wl = "    Tipo de rádio          : 802.11ac\n    Banda                  : 5 GHz\n    Sinal                  : 99%\n";
        assert_eq!(super::imp::parse_wlan(wl), (Some(99), Some("5 GHz".into())));
    }
}
