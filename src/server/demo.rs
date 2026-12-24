//! Servidor de demonstração, para testar o cliente sem o Windows.
//!
//! Quando um cliente entra, digita um texto pelas teclas físicas de um teclado ABNT2 (com
//! teclas mortas e Shift), faz um quadrado com o mouse, manda um texto para o clipboard e
//! devolve o foco. É o teste fixo do RF11 visto do lado do cliente.

use std::{
    io::{BufRead, Write},
    sync::Mutex,
    time::Duration,
};

use tokio::sync::mpsc;
use tracing::{info, warn};

use super::{ClientId, Place, Platform};
use crate::{
    keymap::ev::*,
    proto::{Msg, Rect},
};

pub const ABNT2_TEST: &str = "ação, pão, über, à, 1/2?";

pub struct Demo {
    tx: mpsc::UnboundedSender<(ClientId, Msg)>,
    text: String,
    auto_accept: bool,
    scripts: Mutex<std::collections::BTreeMap<ClientId, tokio::task::JoinHandle<()>>>,
}

impl Demo {
    pub fn new(
        tx: mpsc::UnboundedSender<(ClientId, Msg)>,
        text: String,
        auto_accept: bool,
    ) -> Self {
        Self {
            tx,
            text,
            auto_accept,
            scripts: Mutex::new(Default::default()),
        }
    }
}

impl Platform for Demo {
    fn set_client(&self, id: ClientId, _name: &str, client: Option<(Rect, Place)>) {
        let mut scripts = self.scripts.lock().unwrap();
        if let Some(old) = scripts.remove(&id) {
            old.abort();
        }
        if let Some((screen, _)) = client {
            let tx = self.tx.clone();
            let text = self.text.clone();
            scripts.insert(id, tokio::spawn(run_script(tx, id, screen, text)));
        }
    }

    fn set_clipboard(&self, _from: ClientId, text: String) {
        info!(%text, "clipboard recebido do cliente");
    }

    fn confirm_pairing(&self, name: &str, code: &str) -> bool {
        if self.auto_accept {
            info!(%name, %code, "pareamento aceito (--yes)");
            return true;
        }
        print!("Parear com \"{name}\"? Confira se o cliente mostra o código {code}. [s/N] ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        matches!(line.trim(), "s" | "S" | "sim" | "y")
    }
}

async fn run_script(
    tx: mpsc::UnboundedSender<(ClientId, Msg)>,
    id: ClientId,
    screen: Rect,
    text: String,
) {
    let send = |m: Msg| {
        let _ = tx.send((id, m));
    };
    let pause = |ms| tokio::time::sleep(Duration::from_millis(ms));

    pause(1500).await;
    let (cx, cy) = (
        screen.x as f64 + screen.width as f64 / 2.0,
        screen.y as f64 + screen.height as f64 / 2.0,
    );
    info!("foco no cliente");
    send(Msg::Enter { x: cx, y: cy });
    pause(300).await;

    info!(%text, "digitando");
    for ch in text.chars() {
        // `^C` no texto (o caractere 0x03): espera 3 s e aperta Ctrl+C (testa atalhos).
        if ch == '\u{3}' {
            pause(3000).await;
            info!("Ctrl+C");
            for (code, pressed) in [
                (KEY_LEFTCTRL, true),
                (46, true), // C
                (46, false),
                (KEY_LEFTCTRL, false),
            ] {
                send(Msg::Key { code, pressed });
                pause(40).await;
            }
            continue;
        }
        let Some(strokes) = abnt2_strokes(ch) else {
            warn!(%ch, "caractere sem tecla no ABNT2; pulado");
            continue;
        };
        for (code, shift) in strokes {
            if shift {
                send(Msg::Key {
                    code: KEY_LEFTSHIFT,
                    pressed: true,
                });
            }
            send(Msg::Key {
                code,
                pressed: true,
            });
            send(Msg::Key {
                code,
                pressed: false,
            });
            if shift {
                send(Msg::Key {
                    code: KEY_LEFTSHIFT,
                    pressed: false,
                });
            }
            pause(15).await;
        }
    }

    info!("mouse: quadrado de 200 px");
    let (mut x, mut y) = (cx, cy);
    for (dx, dy) in [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)] {
        for _ in 0..40 {
            x += dx * 5.0;
            y += dy * 5.0;
            send(Msg::Motion { x, y });
            pause(8).await;
        }
    }

    let clip = format!("clipboard do servidor demo: {text}");
    info!(%clip, "clipboard enviado");
    send(Msg::Clipboard { text: clip });

    pause(500).await;
    info!("foco de volta no servidor");
    send(Msg::Leave);
}

/// Teclas (keycode do evdev, com Shift) que produzem `ch` num layout ABNT2.
pub fn abnt2_strokes(ch: char) -> Option<Vec<(u32, bool)>> {
    const DEAD_ACUTE: (u32, bool) = (KEY_LEFTBRACE, false); // ´
    const DEAD_GRAVE: (u32, bool) = (KEY_LEFTBRACE, true); // `
    const DEAD_TILDE: (u32, bool) = (KEY_APOSTROPHE, false); // ~
    const DEAD_CIRC: (u32, bool) = (KEY_APOSTROPHE, true); // ^
    const DEAD_DIAER: (u32, bool) = (KEY_6, true); // ¨

    let plain = |c: char| -> Option<(u32, bool)> {
        let lower = c.to_ascii_lowercase();
        let shift = c.is_ascii_uppercase();
        let code = match lower {
            'q' => 16,
            'w' => 17,
            'e' => 18,
            'r' => 19,
            't' => 20,
            'y' => 21,
            'u' => 22,
            'i' => 23,
            'o' => 24,
            'p' => 25,
            'a' => 30,
            's' => 31,
            'd' => 32,
            'f' => 33,
            'g' => 34,
            'h' => 35,
            'j' => 36,
            'k' => 37,
            'l' => 38,
            'z' => 44,
            'x' => 45,
            'c' => 46,
            'v' => 47,
            'b' => 48,
            'n' => 49,
            'm' => 50,
            '1'..='9' => KEY_1 + (lower as u32 - '1' as u32),
            '0' => 11,
            ' ' => KEY_SPACE,
            ',' => KEY_COMMA,
            '.' => KEY_DOT,
            '\n' => KEY_ENTER,
            '/' => KEY_RO,
            '?' => return Some((KEY_RO, true)),
            '!' => return Some((KEY_1, true)),
            _ => return None,
        };
        Some((code, shift))
    };

    if let Some(k) = plain(ch) {
        return Some(vec![k]);
    }
    let (dead, base) = match ch {
        'ç' => return Some(vec![(KEY_SEMICOLON, false)]),
        'Ç' => return Some(vec![(KEY_SEMICOLON, true)]),
        'á' | 'é' | 'í' | 'ó' | 'ú' | 'Á' | 'É' | 'Í' | 'Ó' | 'Ú' => (DEAD_ACUTE, ch),
        'à' | 'À' => (DEAD_GRAVE, ch),
        'ã' | 'õ' | 'Ã' | 'Õ' => (DEAD_TILDE, ch),
        'â' | 'ê' | 'ô' | 'Â' | 'Ê' | 'Ô' => (DEAD_CIRC, ch),
        'ü' | 'Ü' => (DEAD_DIAER, ch),
        _ => return None,
    };
    let letter = strip_accent(base)?;
    Some(vec![dead, plain(letter)?])
}

fn strip_accent(c: char) -> Option<char> {
    let lower = match c.to_lowercase().next()? {
        'á' | 'à' | 'ã' | 'â' => 'a',
        'é' | 'ê' => 'e',
        'í' => 'i',
        'ó' | 'õ' | 'ô' => 'o',
        'ú' | 'ü' => 'u',
        _ => return None,
    };
    Some(if c.is_uppercase() {
        lower.to_ascii_uppercase()
    } else {
        lower
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texto_de_teste_tem_teclas_para_tudo() {
        for ch in ABNT2_TEST.chars() {
            assert!(abnt2_strokes(ch).is_some(), "sem tecla para {ch:?}");
        }
    }

    #[test]
    fn acentos_usam_tecla_morta() {
        assert_eq!(
            abnt2_strokes('ã'),
            Some(vec![(KEY_APOSTROPHE, false), (KEY_A, false)])
        );
        assert_eq!(
            abnt2_strokes('À'),
            Some(vec![(KEY_LEFTBRACE, true), (KEY_A, true)])
        );
        assert_eq!(abnt2_strokes('?'), Some(vec![(KEY_RO, true)]));
    }
}
