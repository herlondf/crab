//! Windows: detalhes da janela que o eframe não resolve sozinho.
//!
//! - **Uma janela só**: abrir de novo (duplo clique na bandeja, atalho) traz a que já está
//!   aberta para a frente em vez de abrir outra.
//! - **Ícone na barra de tarefas**: o eframe só põe o ícone grande quando a janela já nasce
//!   ativa (usa `GetActiveWindow`); aberta pela bandeja ela nem sempre nasce ativa e a barra
//!   de tarefas fica com o ícone genérico. Aqui o ícone vai direto na janela e na classe dela.

use std::sync::OnceLock;

use windows::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, WPARAM},
        System::Threading::{AttachThreadInput, CreateMutexW, GetCurrentThreadId},
        UI::WindowsAndMessaging::{
            BringWindowToTop, CreateIcon, EnumWindows, GCLP_HICON, GCLP_HICONSM, GetClassNameW,
            GetForegroundWindow, GetSystemMetrics, GetWindowTextW, GetWindowThreadProcessId, HICON,
            ICON_BIG, ICON_SMALL, IsIconic, IsWindowVisible, SM_CXICON, SM_CXSMICON, SW_RESTORE,
            SendMessageW, SetClassLongPtrW, SetForegroundWindow, ShowWindow, WM_SETICON,
        },
    },
    core::{BOOL, HSTRING},
};

use crate::brand::Icon;

/// Põe `hwnd` em primeiro plano. O Windows só deixa quando o processo se junta por um
/// instante à fila de entrada da janela que está na frente.
pub fn force_foreground(hwnd: HWND) {
    // SAFETY: chamadas Win32 com um HWND válido; o AttachThreadInput é desfeito no fim.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached =
            fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        let _ = BringWindowToTop(hwnd);
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
    }
}

/// As janelas com este título de um processo (`Some(pid)`) ou de outros (`None`: menos este).
/// `visible_only`: só as visíveis.
fn windows_titled(of_pid: Option<u32>, title: &str, visible_only: bool) -> Vec<HWND> {
    struct Search {
        of_pid: Option<u32>,
        me: u32,
        title: String,
        visible_only: bool,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam é o &mut Search passado abaixo, vivo durante o EnumWindows.
        let s = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        // SAFETY: leituras de uma janela que o Windows acabou de enumerar.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mine = match s.of_pid {
                Some(p) => pid == p,
                None => pid != s.me,
            };
            if mine && (!s.visible_only || IsWindowVisible(hwnd).as_bool()) {
                let mut title = [0u16; 64];
                let n = GetWindowTextW(hwnd, &mut title) as usize;
                let mut class = [0u16; 32];
                let c = GetClassNameW(hwnd, &mut class) as usize;
                // A caixa de pareamento e a dona do seletor de arquivos não contam.
                if String::from_utf16_lossy(&title[..n]) == s.title
                    && String::from_utf16_lossy(&class[..c]) != "Static"
                    && String::from_utf16_lossy(&class[..c]) != "#32770"
                {
                    s.found.push(hwnd);
                }
            }
        }
        true.into()
    }
    let mut s = Search {
        of_pid,
        me: std::process::id(),
        title: title.to_owned(),
        visible_only,
        found: Vec::new(),
    };
    // SAFETY: o callback só usa `s`, que vive até o fim da chamada.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut s as *mut Search as isize));
    }
    s.found
}

/// `true` se esta é a única janela do Crab. Se já houver uma, ela vem para a frente e esta não
/// deve abrir.
pub fn first_window() -> bool {
    let name = HSTRING::from(format!(
        "Local\\crab-gui-{}",
        crate::ipc::user_sid().unwrap_or_default()
    ));
    // SAFETY: ver `mutex_is_new`.
    let first = unsafe { mutex_is_new(&name) };
    if !first {
        // A outra pode estar nascendo ainda: espera um pouco pela janela dela.
        for _ in 0..30 {
            if let Some(&hwnd) = windows_titled(None, "Crab", true).first() {
                force_foreground(hwnd);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    first
}

fn hicon(size: i32) -> Option<HICON> {
    // O maior tamanho pronto que não passa de `size` (ou o menor que houver).
    let px = crate::brand::SIZES
        .iter()
        .copied()
        .filter(|&s| s as i32 <= size)
        .max()
        .unwrap_or(crate::brand::SIZES[0]);
    let rgba = Icon::On.rgba(px);
    // 32 bits por pixel em BGRA, com alfa; a máscara AND fica toda transparente.
    let bgra: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[2], p[1], p[0], p[3]])
        .collect();
    let mask = vec![0u8; (px as usize).div_ceil(8) * px as usize];
    // SAFETY: os buffers têm o tamanho de um ícone px×px de 32 bits.
    unsafe {
        CreateIcon(
            None,
            px as i32,
            px as i32,
            1,
            32,
            mask.as_ptr(),
            bgra.as_ptr(),
        )
        .ok()
    }
}

/// Põe o ícone do caranguejo nas janelas deste processo. Chamado a cada quadro até achar a
/// janela; `true` quando já pôs.
pub fn apply_icon() -> bool {
    static ICONS: OnceLock<Option<(isize, isize)>> = OnceLock::new();
    let Some((big, small)) = *ICONS.get_or_init(|| {
        // SAFETY: GetSystemMetrics não tem pré-condições.
        let (b, s) = unsafe { (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CXSMICON)) };
        Some((hicon(b.max(32))?.0 as isize, hicon(s.max(16))?.0 as isize))
    }) else {
        return true; // sem ícone não adianta tentar de novo
    };
    let windows = windows_titled(Some(std::process::id()), "Crab", true);
    for &hwnd in &windows {
        // SAFETY: HWND desta janela; os ícones ficam vivos até o processo sair.
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big)),
            );
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small)),
            );
            SetClassLongPtrW(hwnd, GCLP_HICON, big);
            SetClassLongPtrW(hwnd, GCLP_HICONSM, small);
        }
    }
    !windows.is_empty()
}

/// `true` se não há outro processo com este nome de mutex (o primeiro fica com ele).
pub fn single(name: &str) -> bool {
    let name = HSTRING::from(format!(
        "Local\\{name}-{}",
        crate::ipc::user_sid().unwrap_or_default()
    ));
    // SAFETY: ver `mutex_is_new`.
    unsafe { mutex_is_new(&name) }
}

/// Cria o mutex nomeado; `true` se este processo é o primeiro. Acesso negado também quer
/// dizer que já existe: um processo elevado (a janela aberta pela bandeja do servidor elevado)
/// criou e uma janela comum não consegue abrir.
///
/// # Safety
/// O handle fica aberto até o processo sair (de propósito).
unsafe fn mutex_is_new(name: &HSTRING) -> bool {
    // SAFETY: chamada simples; o handle não é fechado.
    unsafe {
        match CreateMutexW(None, true, name) {
            Ok(_) => GetLastError() != ERROR_ALREADY_EXISTS,
            Err(e) => {
                // 5 = acesso negado: existe, de outro nível de privilégio.
                e.code() != windows::Win32::Foundation::E_ACCESSDENIED
            }
        }
    }
}

/// A janela da tela (`crab tela`): sem foco, sem barra de tarefas, sempre por cima. Ela fica
/// sempre "visível" (escondida = fora da tela): escondida de verdade ela pararia de desenhar.
/// Tudo aqui roda na thread da própria janela.
pub mod viewer {
    use windows::Win32::{
        Foundation::{HWND, RECT},
        UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetSystemMetrics, GetWindowLongPtrW, HWND_TOPMOST, SM_CXSCREEN,
            SM_CYSCREEN, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_SHOWWINDOW,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetWindowLongPtrW, SetWindowPos,
            SystemParametersInfoW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST,
        },
    };

    pub const TITLE: &str = "Crab: tela";

    /// Põe a janela no retângulo (x, y, largura, altura), ou fora da tela (`None`), sem ativar.
    pub fn place(hwnd: isize, rect: Option<(i32, i32, i32, i32)>) {
        let h = HWND(hwnd as *mut _);
        // SAFETY: HWND desta janela, na thread dela; só estilos e posição.
        unsafe {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            let want = (ex & !(WS_EX_APPWINDOW.0 as isize))
                | (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize;
            if ex != want {
                SetWindowLongPtrW(h, GWL_EXSTYLE, want);
            }
            let (x, y, w, hh) = rect.unwrap_or((-32000, -32000, 320, 180));
            let _ = SetWindowPos(
                h,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                hh,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    /// A área útil da tela principal (sem a barra de tarefas) e a tela inteira.
    pub fn areas() -> ((i32, i32, i32, i32), (i32, i32)) {
        let mut r = RECT::default();
        // SAFETY: SPI_GETWORKAREA escreve um RECT.
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut r as *mut RECT as *mut _),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
        };
        // SAFETY: sem pré-condições.
        let full = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let work = if ok {
            (r.left, r.top, r.right - r.left, r.bottom - r.top)
        } else {
            (0, 0, full.0, full.1)
        };
        (work, full)
    }
}
