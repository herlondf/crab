//! Injeção no Windows por `SendInput`: teclas por scancode (o layout do Windows decide o
//! caractere, como no Linux), mouse em posição absoluta sobre todas as telas, botões e rolagem.

use std::{
    collections::{BTreeSet, HashMap},
    sync::OnceLock,
};

use anyhow::Result;
use tokio::sync::mpsc;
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
        SM_YVIRTUALSCREEN,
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
    tx: mpsc::UnboundedSender<Input>,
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

fn send(inputs: &[INPUT]) {
    // SAFETY: os INPUT são montados aqui e o tamanho é o da struct.
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if (sent as usize) < inputs.len() {
        // Janela elevada em foco com o Crab sem privilégios (o Windows bloqueia), ou a tela
        // protegida do UAC/bloqueio.
        tracing::debug!("SendInput entregou {sent} de {}", inputs.len());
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
        let mut flags = KEYEVENTF_SCANCODE | up;
        if ext {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        KEYBDINPUT {
            wVk: VIRTUAL_KEY(0),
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

/// Aplica as entradas numa thread própria (o `SendInput` pode demorar com o sistema ocupado).
fn worker(mut rx: mpsc::UnboundedReceiver<Input>) {
    let mut keys: BTreeSet<u32> = BTreeSet::new();
    let mut buttons: BTreeSet<u32> = BTreeSet::new();
    while let Some(input) = rx.blocking_recv() {
        match input {
            Input::Key { code, pressed } => {
                if let Some(i) = key_input(code, pressed) {
                    send(&[i]);
                    if pressed {
                        keys.insert(code);
                    } else {
                        keys.remove(&code);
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
        let (tx, rx) = mpsc::unbounded_channel();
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
        let (tx, mut rx) = mpsc::unbounded_channel::<Input>();
        tokio::spawn(async move {
            while let Some(i) = rx.recv().await {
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
