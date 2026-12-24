//! O que exige administrador no Windows, feito de uma vez só (um aviso do UAC).
//!
//! O servidor precisa rodar **elevado**: um programa comum não recebe o teclado nem o mouse
//! quando uma janela aberta como administrador está em foco (UIPI). Com o Delphi aberto como
//! administrador, por exemplo, o Crab ficava cego e o foco preso. Por isso o início com o
//! Windows é uma tarefa agendada "com privilégios mais altos": sobe elevado a cada login, sem
//! perguntar nada.
//!
//! `crab setup-admin install` (rodado elevado pelo instalador, por `crab install` ou pelo botão
//! "Corrigir" da janela) cria a tarefa e acerta o firewall; `uninstall` desfaz.

use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
use tracing::{debug, info, warn};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{
            GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken, WaitForSingleObject,
        },
        UI::{
            Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_HIDE,
        },
    },
    core::{HSTRING, PCWSTR},
};

pub const TASK: &str = "Crab";
const RULE: &str = "Crab";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Este processo está elevado?
pub fn is_elevated() -> bool {
    // SAFETY: token do próprio processo; o buffer é um TOKEN_ELEVATION local.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// A conta de quem está rodando, pelo SID (exato; `DOMÍNIO\usuário` varia conforme a sessão).
/// O UAC eleva a mesma conta, então o `setup-admin` elevado usa o próprio SID.
pub fn current_user() -> String {
    crate::ipc::user_sid().unwrap_or_else(|_| std::env::var("USERNAME").unwrap_or_default())
}

fn quiet(program: &str) -> Command {
    let mut c = Command::new(program);
    c.creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    c
}

/// A tarefa de início existe?
pub fn task_exists() -> bool {
    quiet("schtasks")
        .args(["/query", "/tn", TASK])
        .status()
        .is_ok_and(|s| s.success())
}

/// Sobe o servidor pela tarefa (elevado, sem UAC). `false` se não houver tarefa.
pub fn run_task() -> bool {
    task_exists()
        && quiet("schtasks")
            .args(["/run", "/tn", TASK])
            .status()
            .is_ok_and(|s| s.success())
}

/// Liga ou desliga a tarefa (o "Iniciar com o Windows" da janela).
pub fn set_task_enabled(on: bool) -> Result<()> {
    let ok = quiet("schtasks")
        .args([
            "/change",
            "/tn",
            TASK,
            if on { "/enable" } else { "/disable" },
        ])
        .status()?
        .success();
    anyhow::ensure!(ok, "não deu para mudar a tarefa {TASK}");
    Ok(())
}

/// A tarefa está ligada?
pub fn task_enabled() -> bool {
    let Ok(out) = quiet("schtasks")
        .args(["/query", "/tn", TASK, "/fo", "csv", "/nh"])
        .stdout(std::process::Stdio::piped())
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
    // "Desabilitado"/"Disabled" na coluna de status.
    out.status.success() && !text.contains("desabilit") && !text.contains("disabled")
}

/// Grupo "Usuários" (todas as contas): a tarefa de quem instalou para todos sobe o Crab em
/// qualquer conta que entrar (elevado nas contas de administrador).
pub const ALL_USERS: &str = "S-1-5-32-545";

fn task_xml(user: &str, exe: &Path) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let args = crate::config::Papel::current().background_args();
    let all = user == ALL_USERS;
    let user = esc(user);
    let exe = esc(&exe.display().to_string());
    let (trigger_user, principal) = if all {
        (
            String::new(),
            format!("<GroupId>{user}</GroupId>\n      <RunLevel>HighestAvailable</RunLevel>"),
        )
    } else {
        (
            format!("\n      <UserId>{user}</UserId>"),
            format!(
                "<UserId>{user}</UserId>\n      <LogonType>InteractiveToken</LogonType>\n      <RunLevel>HighestAvailable</RunLevel>"
            ),
        )
    };
    // conhost --headless: o programa de console roda sem janela. Bateria: num notebook a tarefa
    // padrão não sobe (ou para) fora da tomada; aqui não.
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Crab: teclado e mouse deste Windows no outro computador (servidor, elevado)</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>{trigger_user}
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      {principal}
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>%SystemRoot%\System32\conhost.exe</Command>
      <Arguments>--headless "{exe}" {args}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// Rodado elevado: cria a tarefa de início e acerta o firewall.
pub fn install(user: &str, exe: &Path) -> Result<()> {
    if !is_elevated() {
        bail!("precisa rodar como administrador");
    }
    firewall(exe)?;

    let xml = task_xml(user, exe);
    let path = std::env::temp_dir().join("crab-task.xml");
    // O schtasks lê o XML em UTF-16 com BOM.
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&path, bytes)?;
    let out = quiet("schtasks")
        .args(["/create", "/tn", TASK, "/xml"])
        .arg(&path)
        .arg("/f")
        .stderr(std::process::Stdio::piped())
        .output()?;
    let _ = std::fs::remove_file(&path);
    if !out.status.success() {
        bail!(
            "schtasks falhou: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    info!(%user, "tarefa de início elevado criada");
    allow_users_to_run();

    // O início automático antigo (chave Run, sem elevação) sai, para não subirem dois.
    crate::autostart::remove_run_key();
    // A tela de senha (cliente instalado para todos): o serviço só age com este computador
    // como cliente, então fica instalado nos dois papéis.
    if user == ALL_USERS
        && let Err(err) = crate::winclient::logon::install(exe)
    {
        warn!("serviço da tela de senha: {err:#}");
    }
    Ok(())
}

/// Deixa qualquer conta rodar a tarefa (o "Iniciar o Crab" da janela e o atalho do menu rodam
/// sem elevação). Sem isso o Windows nega ("Acesso negado") e o Crab subia sem privilégios. A
/// tarefa continua subindo o Crab elevado para quem é administrador. O `schtasks` não aplica
/// a permissão do XML; vai pela API do Agendador.
fn allow_users_to_run() {
    let script = format!(
        "$s = New-Object -ComObject Schedule.Service; $s.Connect(); \
         $t = $s.GetFolder('\\').GetTask('{TASK}'); \
         $t.SetSecurityDescriptor('D:(A;;FA;;;BA)(A;;FA;;;SY)(A;;GRGX;;;AU)', 0)"
    );
    let ok = quiet("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        info!("a tarefa pode ser rodada por qualquer conta");
    } else {
        warn!("não deu para liberar a tarefa para as contas sem administrador");
    }
}

/// Regras do firewall: apaga tudo que cita o crab.exe (inclusive os bloqueios que o Windows
/// cria sozinho quando o aviso do firewall é fechado sem permitir) e cria a do Crab.
fn firewall(exe: &Path) -> Result<()> {
    let program = format!("program={}", exe.display());
    let _ = quiet("netsh")
        .args(["advfirewall", "firewall", "delete", "rule", "name=all"])
        .arg(&program)
        .status();
    let ok = quiet("netsh")
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={RULE}"),
            "dir=in",
            "action=allow",
            "enable=yes",
            // Qualquer perfil: muita rede de casa fica como "Pública". A conexão já exige TLS
            // e pareamento.
            "profile=any",
        ])
        .arg(&program)
        .status()?
        .success();
    anyhow::ensure!(ok, "netsh não criou a regra do firewall");
    info!("regra do firewall criada");
    Ok(())
}

/// Rodado elevado: desfaz o `install`.
pub fn uninstall(exe: &Path) -> Result<()> {
    crate::winclient::logon::uninstall();
    let _ = quiet("schtasks")
        .args(["/delete", "/tn", TASK, "/f"])
        .status();
    let _ = quiet("netsh")
        .args(["advfirewall", "firewall", "delete", "rule", "name=all"])
        .arg(format!("program={}", exe.display()))
        .status();
    Ok(())
}

/// Roda `crab setup-admin install` pedindo elevação (UAC) e espera. `Ok(false)` se o usuário
/// recusou.
pub fn elevate_setup(exe: &Path) -> Result<bool> {
    let mut params = format!("setup-admin install --exe \"{}\"", exe.display());
    if crate::config::machine_wide() {
        params.push_str(" --all-users");
    }
    let verb = HSTRING::from("runas");
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: as strings vivem até o fim; o handle do processo é fechado abaixo.
    unsafe {
        if ShellExecuteExW(&mut info).is_err() {
            // ERROR_CANCELLED: o usuário disse não no UAC.
            warn!("elevação recusada ou falhou");
            return Ok(false);
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        Ok(code == 0)
    }
}

/// Reinicia o servidor elevado pela tarefa: este processo sai e a tarefa sobe o novo.
pub fn restart_elevated() -> ! {
    // Um segundo de folga para este processo soltar a porta antes do novo subir.
    let _ = quiet("cmd.exe")
        .args(["/c", "ping -n 2 127.0.0.1 >nul & schtasks /run /tn Crab"])
        .spawn();
    info!("reiniciando o servidor elevado");
    std::process::exit(0)
}

/// Encerra outros servidores do Crab nesta sessão do Windows. Chamado por quem vai ser o
/// servidor (nenhum outro atende o canal local): os que sobraram estão travados (ex.: os que a
/// v0.12.0 deixava a cada "Iniciar o Crab"), segurando a porta e um ícone na bandeja cada.
pub fn kill_stale_servers() {
    let me = std::process::id();
    let script = format!(
        "$s = (Get-Process -Id {me}).SessionId; \
         $p = Get-CimInstance Win32_Process -Filter \"Name='crab.exe'\" | \
           Where-Object {{ $_.ProcessId -ne {me} -and $_.SessionId -eq $s -and $_.CommandLine -match ' server' }}; \
         foreach ($x in $p) {{ Stop-Process -Id $x.ProcessId -Force -ErrorAction SilentlyContinue }}; \
         @($p).Count"
    );
    let out = quiet("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdout(std::process::Stdio::piped())
        .output();
    match out {
        Ok(o) => {
            let n: u32 = String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse()
                .unwrap_or(0);
            if n > 0 {
                warn!(
                    n,
                    "cópias antigas do Crab travadas nesta sessão foram encerradas"
                );
            }
        }
        Err(err) => debug!(%err, "não deu para procurar cópias antigas"),
    }
}

/// Rodando elevado: tira os bloqueios do firewall que o Windows cria para o crab.exe quando
/// alguém fecha o aviso "permitir acesso" com Cancelar. Eles vencem a regra que libera o Crab
/// e o outro computador deixa de conectar.
pub fn remove_firewall_blocks() {
    let Ok(exe) = exe_path() else { return };
    let exe = exe.display().to_string().replace('\'', "''");
    let script = format!(
        "$r = Get-NetFirewallApplicationFilter -Program '{exe}' -ErrorAction SilentlyContinue | \
           Get-NetFirewallRule | Where-Object {{ $_.Action -eq 'Block' }}; \
         $r | Remove-NetFirewallRule; @($r).Count"
    );
    if let Ok(o) = quiet("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdout(std::process::Stdio::piped())
        .output()
    {
        let n: u32 = String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse()
            .unwrap_or(0);
        if n > 0 {
            warn!(n, "bloqueios do firewall para o Crab removidos");
        }
    }
}

/// O crab.exe instalado (para o setup e a tarefa).
pub fn exe_path() -> Result<PathBuf> {
    std::env::current_exe().context("caminho do crab.exe")
}

#[cfg(test)]
mod tests {
    #[test]
    fn xml_da_tarefa_tem_conta_elevacao_e_bateria() {
        let xml = super::task_xml("DEV\\herlon", std::path::Path::new(r"C:\Crab\crab.exe"));
        assert!(xml.contains("<UserId>DEV\\herlon</UserId>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains(r#"--headless "C:\Crab\crab.exe" server --background"#));
    }

    #[test]
    #[cfg(windows)]
    fn xml_para_todos_os_usuarios_usa_o_grupo() {
        let xml = super::task_xml(super::ALL_USERS, std::path::Path::new(r"C:\Crab\crab.exe"));
        assert!(xml.contains("<GroupId>S-1-5-32-545</GroupId>"));
        assert!(!xml.contains("<UserId>"));
        assert!(!xml.contains("<LogonType>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
    }
}
