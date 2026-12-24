//! Sessões do Windows: qual está na tela, se está bloqueada e se tem alguém logado.

use windows::{
    Win32::System::RemoteDesktop::{
        WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSINFOEXW,
        WTSQuerySessionInformationW, WTSSessionInfoEx, WTSUserName,
    },
    core::PWSTR,
};

/// A sessão que está na tela (console); `None` trocando de sessão.
pub fn console() -> Option<u32> {
    // SAFETY: sem pré-condições.
    let id = unsafe { WTSGetActiveConsoleSessionId() };
    (id != u32::MAX).then_some(id)
}

/// A sessão deste processo.
pub fn own() -> Option<u32> {
    use windows::Win32::System::{
        RemoteDesktop::ProcessIdToSessionId, Threading::GetCurrentProcessId,
    };
    let mut id = 0u32;
    // SAFETY: escreve um u32.
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) }
        .ok()
        .map(|_| id)
}

/// A sessão está bloqueada (tela de senha por cima da conta)?
pub fn locked(session: u32) -> bool {
    let mut buf = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: o Windows aloca o buffer (um WTSINFOEXW) e ele é liberado abaixo.
    unsafe {
        if WTSQuerySessionInformationW(None, session, WTSSessionInfoEx, &mut buf, &mut len).is_err()
            || buf.is_null()
        {
            return false;
        }
        let info = &*(buf.0 as *const WTSINFOEXW);
        let flags = if info.Level == 1 {
            info.Data.WTSInfoExLevel1.SessionFlags
        } else {
            -1
        };
        WTSFreeMemory(buf.0 as _);
        flags as u32 == WTS_SESSIONSTATE_LOCK
    }
}

/// Tem uma conta logada na sessão? (Na tela de login, não.)
pub fn has_user(session: u32) -> bool {
    let mut buf = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: o Windows aloca a string e ela é liberada abaixo.
    unsafe {
        if WTSQuerySessionInformationW(None, session, WTSUserName, &mut buf, &mut len).is_err()
            || buf.is_null()
        {
            return false;
        }
        let name = buf.to_string().unwrap_or_default();
        WTSFreeMemory(buf.0 as _);
        !name.is_empty()
    }
}

/// O Crab desta conta deve estar conectado: a conta está na tela e desbloqueada. Bloqueada (ou
/// na troca de usuário), quem conecta é o ajudante da tela de senha (`logon`).
pub fn on_screen() -> bool {
    crate::server::session_active() && !own().is_some_and(locked)
}
