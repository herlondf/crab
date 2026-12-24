//! Injeção no Windows por `SendInput`: teclas por scancode (o layout do Windows decide o
//! caractere, como no Linux), mouse em posição absoluta sobre todas as telas, botões e rolagem.

use std::{
    collections::{BTreeSet, HashMap},
    sync::{OnceLock, mpsc},
    time::{Duration, Instant},
};

use anyhow::Result;
use tracing::{info, warn};
use windows::Win32::UI::{
    HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
    Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSE_EVENT_FLAGS,
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
        MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY,
    },
    WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN, SPI_GETKEYBOARDDELAY, SPI_GETKEYBOARDSPEED,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    },
};

use crate::{
    keymap::{self, ev},
    proto::Rect,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Input {
    Key {
        code: u32,
        pressed: bool,
    },
    Button {
        code: u32,
        pressed: bool,
    },
    /// Cursor para a posição, em pixels das telas (todas juntas).
    MoveTo {
        x: f64,
        y: f64,
    },
    /// Rolagem em 1/120 de dente da roda; `dy` positivo rola para baixo.
    Scroll {
        dx: i32,
        dy: i32,
    },
    /// Solta toda tecla e botão que o Crab apertou e ainda não soltou.
    ReleaseAll,
}

#[derive(Clone)]
pub struct Injector {
    tx: mpsc::Sender<Input>,
    dry: bool,
}

/// Área de todas as telas, em pixels físicos.
fn virtual_screen() -> Rect {
    // SAFETY: GetSystemMetrics não tem pré-condições.
    unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32,
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32,
        }
    }
}

/// Keycode do evdev para scancode do Windows (o contrário de `keymap::scancode_to_evdev`).
fn scancode_of(code: u32) -> Option<(u16, bool)> {
    static MAP: OnceLock<HashMap<u32, (u16, bool)>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::new();
        for extended in [false, true] {
            for scan in 0..0x80u32 {
                if let Some(c) = keymap::scancode_to_evdev(scan, extended) {
                    m.entry(c).or_insert((scan as u16, extended));
                }
            }
        }
        m
    })
    .get(&code)
    .copied()
}

/// Teclas que vão pela tecla virtual (o scancode delas se confunde com outra).
fn virtual_key_of(code: u32) -> Option<u16> {
    match code {
        ev::KEY_PAUSE => Some(0x13),   // VK_PAUSE (scancode igual ao do NumLock)
        ev::KEY_NUMLOCK => Some(0x90), // VK_NUMLOCK
        _ => None,
    }
}

/// Prende esta thread à área de trabalho que recebe a entrada agora. O `SendInput` só chega à
/// área de trabalho da própria thread: na tela de senha (`Winlogon`) o ajudante precisa estar
/// nela, e ela troca com o bloqueio e o desbloqueio. Para um processo comum a tela de senha não
/// abre (sem permissão) e nada muda.
fn follow_input_desktop(force: bool) {
    use std::cell::Cell;
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_CONTROL_FLAGS, OpenInputDesktop, SetThreadDesktop,
    };
    const GENERIC_ALL: u32 = 0x1000_0000;
    thread_local!(static LAST: Cell<Option<Instant>> = const { Cell::new(None) });
    // No máximo a cada 200 ms (o movimento do mouse chama isto a cada evento), a não ser
    // forçado (a entrada foi recusada: a área de trabalho acabou de trocar).
    if !force
        && LAST
            .get()
            .is_some_and(|t| t.elapsed() < Duration::from_millis(200))
    {
        return;
    }
    LAST.set(Some(Instant::now()));
    thread_local!(static CURRENT: Cell<Option<isize>> = const { Cell::new(None) });
    // SAFETY: a área de trabalho aberta fica com a thread; a anterior (aberta aqui) é fechada
    // depois da troca. A inicial do processo nunca é fechada.
    unsafe {
        let Ok(desk) = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            windows::Win32::System::StationsAndDesktops::DESKTOP_ACCESS_FLAGS(GENERIC_ALL),
        ) else {
            return;
        };
        if SetThreadDesktop(desk).is_ok() {
            if let Some(old) = CURRENT.replace(Some(desk.0 as isize)) {
                let _ = CloseDesktop(windows::Win32::System::StationsAndDesktops::HDESK(
                    old as *mut _,
                ));
            }
        } else {
            let _ = CloseDesktop(desk);
        }
    }
}

fn send(inputs: &[INPUT]) {
    follow_input_desktop(false);
    // SAFETY: os INPUT são montados aqui e o tamanho é o da struct.
    let mut sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if (sent as usize) < inputs.len() {
        // Talvez a tela de senha tenha acabado de abrir ou fechar: segue e tenta de novo.
        follow_input_desktop(true);
        // SAFETY: como acima.
        sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    }
    if (sent as usize) < inputs.len() {
        // Janela elevada em foco com o Crab sem privilégios (o Windows bloqueia), ou a tela
        // protegida do UAC/bloqueio. No máximo um aviso a cada 10 s.
        use std::cell::Cell;
        thread_local!(static WARNED: Cell<Option<Instant>> = const { Cell::new(None) });
        if WARNED
            .get()
            .is_none_or(|t| t.elapsed() > Duration::from_secs(10))
        {
            WARNED.set(Some(Instant::now()));
            tracing::warn!(
                "o Windows recusou a entrada ({sent} de {}): {}",
                inputs.len(),
                windows::core::Error::from_thread()
            );
        }
    }
}

/// A tecla virtual do scancode no layout de teclado da janela em foco (0 se não houver).
fn virtual_key_for(scan: u16, ext: bool) -> u16 {
    use windows::Win32::UI::{
        Input::KeyboardAndMouse::{GetKeyboardLayout, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW},
        WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    };
    // SAFETY: consultas sem pré-condições; a janela pode não existir (layout do sistema).
    unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let layout = GetKeyboardLayout(thread);
        let code = scan as u32 | if ext { 0xE000 } else { 0 };
        MapVirtualKeyExW(code, MAPVK_VSC_TO_VK_EX, Some(layout)) as u16
    }
}

fn key_input(code: u32, pressed: bool) -> Option<INPUT> {
    let up = if pressed {
        KEYBD_EVENT_FLAGS(0)
    } else {
        KEYEVENTF_KEYUP
    };
    let ki = if let Some(vk) = virtual_key_of(code) {
        KEYBDINPUT {
            wVk: VIRTUAL_KEY(vk),
            wScan: 0,
            dwFlags: up,
            time: 0,
            dwExtraInfo: 0,
        }
    } else {
        let (scan, ext) = scancode_of(code)?;
        // A tecla física (scancode) e também a tecla virtual pelo layout da janela em foco: só
        // com o scancode, o Windows Terminal perde as letras e os atalhos (Ctrl+C) e só aceita
        // teclas como o Enter.
        let vk = virtual_key_for(scan, ext);
        let mut flags = up;
        if vk == 0 {
            flags |= KEYEVENTF_SCANCODE;
        }
        if ext {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        KEYBDINPUT {
            wVk: VIRTUAL_KEY(vk),
            wScan: scan,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
        }
    };
    Some(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki },
    })
}

fn mouse_input(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn button_flags(code: u32, pressed: bool) -> Option<(MOUSE_EVENT_FLAGS, i32)> {
    Some(match (code, pressed) {
        (ev::BTN_LEFT, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (ev::BTN_LEFT, false) => (MOUSEEVENTF_LEFTUP, 0),
        (ev::BTN_RIGHT, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (ev::BTN_RIGHT, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (ev::BTN_MIDDLE, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (ev::BTN_MIDDLE, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        // Botões laterais: XBUTTON1 (voltar) e XBUTTON2 (avançar).
        (c, p) if c == ev::BTN_SIDE || c == ev::BTN_EXTRA => {
            let x = if c == ev::BTN_SIDE { 1 } else { 2 };
            (
                if p {
                    MOUSEEVENTF_XDOWN
                } else {
                    MOUSEEVENTF_XUP
                },
                x,
            )
        }
        _ => return None,
    })
}

/// O atraso e o intervalo da repetição de tecla configurados no Windows (Painel de Controle >
/// Teclado).
fn repeat_timing() -> (Duration, Duration) {
    let mut delay = 1u32; // 0..3: 250 ms a 1 s
    let mut speed = 31u32; // 0..31: ~2,5 a ~30 por segundo
    // SAFETY: as duas leituras escrevem um u32 no endereço dado.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETKEYBOARDDELAY,
            0,
            Some(&mut delay as *mut u32 as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let _ = SystemParametersInfoW(
            SPI_GETKEYBOARDSPEED,
            0,
            Some(&mut speed as *mut u32 as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    let delay = Duration::from_millis(250 * (delay.min(3) as u64 + 1));
    let per_second = 2.5 + speed.min(31) as f64 * (27.5 / 31.0);
    (delay, Duration::from_secs_f64(1.0 / per_second))
}

/// Teclas que o Windows não precisa repetir (modificadoras e de travar).
fn repeats(code: u32) -> bool {
    const CAPSLOCK: u32 = 58;
    !matches!(
        code,
        ev::KEY_LEFTCTRL
            | ev::KEY_RIGHTCTRL
            | ev::KEY_LEFTSHIFT
            | ev::KEY_RIGHTSHIFT
            | ev::KEY_LEFTALT
            | ev::KEY_RIGHTALT
            | ev::KEY_LEFTMETA
            | ev::KEY_RIGHTMETA
            | ev::KEY_NUMLOCK
            | ev::KEY_SCROLLLOCK
            | CAPSLOCK
    )
}

/// Aplica as entradas numa thread própria (o `SendInput` pode demorar com o sistema ocupado).
///
/// Também repete a tecla segurada: o Windows só repete as do teclado físico, não as que um
/// programa injeta (o servidor não manda a repetição; no Linux quem repete é o compositor).
fn worker(rx: mpsc::Receiver<Input>) {
    let mut keys: BTreeSet<u32> = BTreeSet::new();
    let mut buttons: BTreeSet<u32> = BTreeSet::new();
    let (delay, interval) = repeat_timing();
    // A tecla segurada e quando repetir.
    let mut repeat: Option<(u32, Instant)> = None;
    loop {
        let input = match repeat {
            Some((code, next)) => {
                match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(i) => i,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(i) = key_input(code, true) {
                            send(&[i]);
                        }
                        let now = Instant::now();
                        repeat = Some((code, (next + interval).max(now)));
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            None => match rx.recv() {
                Ok(i) => i,
                Err(_) => return,
            },
        };
        match input {
            Input::Key { code, pressed } => {
                if let Some(i) = key_input(code, pressed) {
                    send(&[i]);
                    if pressed {
                        keys.insert(code);
                        if repeats(code) {
                            repeat = Some((code, Instant::now() + delay));
                        }
                    } else {
                        keys.remove(&code);
                        if repeat.is_some_and(|(c, _)| c == code) {
                            repeat = None;
                        }
                    }
                } else {
                    tracing::debug!(code, "tecla sem scancode no Windows");
                }
            }
            Input::Button { code, pressed } => {
                if let Some((flags, data)) = button_flags(code, pressed) {
                    send(&[mouse_input(0, 0, data, flags)]);
                    if pressed {
                        buttons.insert(code);
                    } else {
                        buttons.remove(&code);
                    }
                }
            }
            Input::MoveTo { x, y } => {
                // Absoluto sobre a área de todas as telas: 0..65535.
                let v = virtual_screen();
                let nx = ((x - v.x as f64) * 65535.0 / (v.width.max(2) - 1) as f64).round();
                let ny = ((y - v.y as f64) * 65535.0 / (v.height.max(2) - 1) as f64).round();
                send(&[mouse_input(
                    nx.clamp(0.0, 65535.0) as i32,
                    ny.clamp(0.0, 65535.0) as i32,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                )]);
            }
            Input::Scroll { dx, dy } => {
                // Windows: positivo é para cima (o contrário do Linux).
                if dy != 0 {
                    send(&[mouse_input(0, 0, -dy, MOUSEEVENTF_WHEEL)]);
                }
                if dx != 0 {
                    send(&[mouse_input(0, 0, dx, MOUSEEVENTF_HWHEEL)]);
                }
            }
            Input::ReleaseAll => {
                repeat = None;
                let mut out = Vec::new();
                for code in std::mem::take(&mut keys) {
                    out.extend(key_input(code, false));
                }
                for code in std::mem::take(&mut buttons) {
                    if let Some((flags, data)) = button_flags(code, false) {
                        out.push(mouse_input(0, 0, data, flags));
                    }
                }
                if !out.is_empty() {
                    send(&out);
                }
            }
        }
    }
}

impl Injector {
    /// Injeção de verdade (`SendInput`).
    pub fn start_windows() -> Result<Self> {
        // Coordenadas físicas em todas as telas.
        // SAFETY: chamada simples, antes de qualquer janela deste processo.
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("crab-injecao".into())
            .spawn(move || worker(rx))?;
        if !crate::server::admin::is_elevated() {
            warn!(
                "o cliente não está rodando como administrador: programas abertos como administrador (ex.: Delphi) não vão receber o teclado e o mouse"
            );
        }
        info!(telas = ?virtual_screen(), "injeção pronta (SendInput)");
        Ok(Self { tx, dry: false })
    }

    /// Só registra no log (testes).
    pub fn dry_run() -> Self {
        let (tx, rx) = mpsc::channel::<Input>();
        std::thread::spawn(move || {
            while let Ok(i) = rx.recv() {
                info!(?i, "dry-run");
            }
        });
        Self { tx, dry: true }
    }

    pub fn send(&self, input: Input) -> Result<()> {
        self.tx
            .send(input)
            .map_err(|_| anyhow::anyhow!("a injeção parou"))
    }

    /// As telas deste computador (todas juntas, como o servidor as vê).
    pub fn screens(&self) -> Vec<Rect> {
        if self.dry {
            return vec![Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }];
        }
        vec![virtual_screen()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scancodes_ida_e_volta() {
        assert_eq!(scancode_of(ev::KEY_A), Some((0x1E, false)));
        assert_eq!(scancode_of(ev::KEY_RIGHTCTRL), Some((0x1D, true)));
        assert_eq!(scancode_of(ev::KEY_LEFT), Some((0x4B, true)));
        assert_eq!(scancode_of(ev::KEY_RO), Some((0x73, false)));
        assert_eq!(virtual_key_of(ev::KEY_PAUSE), Some(0x13));
    }
}
