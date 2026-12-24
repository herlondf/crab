//! Tela de senha (login, bloqueio, troca de usuário) no cliente Windows.
//!
//! A tela de senha roda numa área de trabalho à parte (`winsta0\winlogon`), e nenhum programa da
//! sessão de um usuário consegue mandar teclado e mouse para ela, nem como administrador. Quem
//! consegue é um processo do SYSTEM aberto nessa área de trabalho. Por isso:
//!
//! - o serviço `CrabLogon` (SYSTEM, `crab logon-service`) olha a sessão da tela a cada segundo;
//! - quando a tela de senha está à frente (sessão bloqueada ou sem ninguém logado) e este
//!   computador é cliente, ele abre o ajudante (`crab client --logon`) nessa área de trabalho;
//! - o ajudante é o cliente normal, com o mesmo certificado (pasta comum, instalação para todos
//!   os usuários), sem bandeja, sem clipboard e sem parear de novo;
//! - quando alguém entra (sessão desbloqueada e com usuário), o serviço fecha o ajudante e o
//!   Crab daquela conta volta a conectar (ele se afasta enquanto a sessão está bloqueada).

use std::{ffi::OsString, path::Path, sync::mpsc, time::Duration, time::Instant};

use anyhow::{Context, Result};
use tracing::{info, warn};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{
            DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TOKEN_ALL_ACCESS,
            TokenPrimary, TokenSessionId,
        },
        System::Threading::{
            CREATE_NO_WINDOW, CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess,
            OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess,
        },
    },
    core::{PCWSTR, PWSTR},
};
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};

use super::session;

pub const SERVICE: &str = "CrabLogon";

// ---------------------------------------------------------------------------- instalação

fn sc(args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("sc.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Cria (ou atualiza) o serviço e o liga. Precisa de administrador.
pub fn install(exe: &Path) -> Result<()> {
    let bin = format!("\"{}\" logon-service", exe.display());
    let _ = sc(&["stop", SERVICE]);
    let created = sc(&[
        "create",
        SERVICE,
        "binPath=",
        &bin,
        "start=",
        "auto",
        "DisplayName=",
        "Crab (tela de senha)",
    ]);
    if !created && !sc(&["config", SERVICE, "binPath=", &bin, "start=", "auto"]) {
        anyhow::bail!("não deu para criar o serviço {SERVICE}");
    }
    let _ = sc(&[
        "description",
        SERVICE,
        "Leva o teclado e o mouse do servidor do Crab para a tela de senha do Windows (só com este computador como cliente).",
    ]);
    // Caiu: sobe de novo em 5 s.
    let _ = sc(&[
        "failure",
        SERVICE,
        "reset=",
        "60",
        "actions=",
        "restart/5000/restart/5000/restart/5000",
    ]);
    let _ = sc(&["start", SERVICE]);
    info!("serviço da tela de senha instalado");
    Ok(())
}

/// Para e remove o serviço.
pub fn uninstall() {
    let _ = sc(&["stop", SERVICE]);
    let _ = sc(&["delete", SERVICE]);
}

// ---------------------------------------------------------------------------- serviço

define_windows_service!(ffi_service_main, service_main);

/// `crab logon-service`: só o gerenciador de serviços do Windows chama.
pub fn run_service() -> Result<()> {
    service_dispatcher::start(SERVICE, ffi_service_main).context("rodando como serviço")
}

fn service_main(_args: Vec<OsString>) {
    if let Err(err) = serve() {
        warn!("serviço da tela de senha: {err:#}");
    }
}

fn serve() -> Result<()> {
    let (stop_tx, stop_rx) = mpsc::channel();
    let handler = move |event| match event {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_tx.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = service_control_handler::register(SERVICE, handler)?;
    let state = |s: ServiceState, accept: ServiceControlAccept| ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: s,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    };
    status.set_service_status(state(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
    ))?;
    info!("serviço da tela de senha rodando");

    let exe = std::env::current_exe()?;
    let mut helper: Option<Helper> = None;
    // Ajudante que cai logo: espera antes de abrir de novo.
    let mut retry_at = Instant::now();
    // A cada segundo, até o pedido de parar.
    while let Err(mpsc::RecvTimeoutError::Timeout) = stop_rx.recv_timeout(Duration::from_secs(1)) {
        let want = wanted_session();
        if let Some(h) = &helper
            && (!h.alive() || want != Some(h.session))
        {
            let lived = h.started.elapsed();
            if let Some(h) = helper.take() {
                h.stop();
            }
            if lived < Duration::from_secs(5) {
                retry_at = Instant::now() + Duration::from_secs(10);
            }
        }
        if helper.is_none()
            && let Some(s) = want
            && Instant::now() >= retry_at
        {
            match Helper::launch(&exe, s) {
                Ok(h) => {
                    info!(sessao = s, "tela de senha: ajudante aberto");
                    helper = Some(h);
                }
                Err(err) => {
                    warn!("não deu para abrir o ajudante da tela de senha: {err:#}");
                    retry_at = Instant::now() + Duration::from_secs(10);
                }
            }
        }
    }
    if let Some(h) = helper.take() {
        h.stop();
    }
    status.set_service_status(state(ServiceState::Stopped, ServiceControlAccept::empty()))?;
    Ok(())
}

/// A sessão onde o ajudante deve estar: a da tela, quando ela mostra a tela de senha e este
/// computador é cliente (instalado para todos os usuários, que é onde fica o certificado comum).
fn wanted_session() -> Option<u32> {
    if !crate::config::machine_wide()
        || crate::config::Papel::current() != crate::config::Papel::Cliente
    {
        return None;
    }
    let s = session::console()?;
    (!session::has_user(s) || session::locked(s)).then_some(s)
}

struct Helper {
    process: HANDLE,
    session: u32,
    started: Instant,
}

impl Helper {
    /// Abre `crab client --logon` na sessão `session`, na área de trabalho da tela de senha,
    /// com o token do SYSTEM (o deste serviço).
    fn launch(exe: &Path, session: u32) -> Result<Self> {
        // SAFETY: handles abertos aqui e fechados abaixo; as strings vivem até o fim da chamada.
        unsafe {
            let mut own = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own)?;
            let mut token = HANDLE::default();
            let dup = DuplicateTokenEx(
                own,
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut token,
            );
            let _ = CloseHandle(own);
            dup?;
            let set = SetTokenInformation(
                token,
                TokenSessionId,
                &session as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );
            if let Err(err) = set {
                let _ = CloseHandle(token);
                return Err(err.into());
            }
            let mut desktop: Vec<u16> = "winsta0\\winlogon\0".encode_utf16().collect();
            let si = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(desktop.as_mut_ptr()),
                ..Default::default()
            };
            let mut cmd: Vec<u16> = format!("\"{}\" client --logon\0", exe.display())
                .encode_utf16()
                .collect();
            let mut pi = PROCESS_INFORMATION::default();
            let created = CreateProcessAsUserW(
                Some(token),
                PCWSTR::null(),
                Some(PWSTR(cmd.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW,
                None,
                PCWSTR::null(),
                &si,
                &mut pi,
            );
            let _ = CloseHandle(token);
            created?;
            let _ = CloseHandle(pi.hThread);
            Ok(Self {
                process: pi.hProcess,
                session,
                started: Instant::now(),
            })
        }
    }

    fn alive(&self) -> bool {
        const STILL_ACTIVE: u32 = 259;
        let mut code = 0u32;
        // SAFETY: handle do processo aberto em `launch`.
        unsafe { GetExitCodeProcess(self.process, &mut code) }.is_ok() && code == STILL_ACTIVE
    }

    fn stop(self) {
        // SAFETY: handle do processo aberto em `launch`, fechado aqui.
        unsafe {
            if self.alive() {
                let _ = TerminateProcess(self.process, 0);
            }
            let _ = CloseHandle(self.process);
        }
        info!(sessao = self.session, "tela de senha: ajudante fechado");
    }
}
