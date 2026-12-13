//! Conversão das teclas do Windows para keycodes do evdev (Linux).
//!
//! O hook do Windows entrega o scancode (conjunto 1 do PC/AT) e a flag de tecla estendida
//! (prefixo E0). Para as teclas sem prefixo, o keycode do evdev é o próprio scancode, como faz
//! o driver `atkbd` do Linux. As estendidas e as do ABNT2 usam a tabela abaixo.
//!
//! O Crab manda a tecla física; o layout do Fedora decide o caractere (RF11).

/// Códigos do evdev usados pelo Crab (`linux/input-event-codes.h`).
#[allow(dead_code)]
pub mod ev {
    pub const KEY_ESC: u32 = 1;
    pub const KEY_1: u32 = 2;
    pub const KEY_2: u32 = 3;
    pub const KEY_6: u32 = 7;
    pub const KEY_BACKSPACE: u32 = 14;
    pub const KEY_Q: u32 = 16;
    pub const KEY_LEFTBRACE: u32 = 26;
    pub const KEY_ENTER: u32 = 28;
    pub const KEY_LEFTCTRL: u32 = 29;
    pub const KEY_A: u32 = 30;
    pub const KEY_SEMICOLON: u32 = 39;
    pub const KEY_APOSTROPHE: u32 = 40;
    pub const KEY_GRAVE: u32 = 41;
    pub const KEY_LEFTSHIFT: u32 = 42;
    pub const KEY_BACKSLASH: u32 = 43;
    pub const KEY_Z: u32 = 44;
    pub const KEY_COMMA: u32 = 51;
    pub const KEY_DOT: u32 = 52;
    pub const KEY_SLASH: u32 = 53;
    pub const KEY_RIGHTSHIFT: u32 = 54;
    pub const KEY_KPASTERISK: u32 = 55;
    pub const KEY_LEFTALT: u32 = 56;
    pub const KEY_SPACE: u32 = 57;
    pub const KEY_NUMLOCK: u32 = 69;
    pub const KEY_SCROLLLOCK: u32 = 70;
    pub const KEY_102ND: u32 = 86;
    pub const KEY_F11: u32 = 87;
    pub const KEY_F12: u32 = 88;
    pub const KEY_RO: u32 = 89;
    pub const KEY_KPENTER: u32 = 96;
    pub const KEY_RIGHTCTRL: u32 = 97;
    pub const KEY_KPSLASH: u32 = 98;
    pub const KEY_SYSRQ: u32 = 99;
    pub const KEY_RIGHTALT: u32 = 100;
    pub const KEY_HOME: u32 = 102;
    pub const KEY_UP: u32 = 103;
    pub const KEY_PAGEUP: u32 = 104;
    pub const KEY_LEFT: u32 = 105;
    pub const KEY_RIGHT: u32 = 106;
    pub const KEY_END: u32 = 107;
    pub const KEY_DOWN: u32 = 108;
    pub const KEY_PAGEDOWN: u32 = 109;
    pub const KEY_INSERT: u32 = 110;
    pub const KEY_DELETE: u32 = 111;
    pub const KEY_MUTE: u32 = 113;
    pub const KEY_VOLUMEDOWN: u32 = 114;
    pub const KEY_VOLUMEUP: u32 = 115;
    pub const KEY_PAUSE: u32 = 119;
    pub const KEY_KPCOMMA: u32 = 121;
    pub const KEY_LEFTMETA: u32 = 125;
    pub const KEY_RIGHTMETA: u32 = 126;
    pub const KEY_COMPOSE: u32 = 127;
    pub const KEY_CALC: u32 = 140;
    pub const KEY_MAIL: u32 = 155;
    pub const KEY_BACK: u32 = 158;
    pub const KEY_FORWARD: u32 = 159;
    pub const KEY_NEXTSONG: u32 = 163;
    pub const KEY_PLAYPAUSE: u32 = 164;
    pub const KEY_PREVIOUSSONG: u32 = 165;
    pub const KEY_STOPCD: u32 = 166;
    pub const KEY_REFRESH: u32 = 173;
    pub const KEY_HOMEPAGE: u32 = 172;
    pub const KEY_SEARCH: u32 = 217;
    pub const KEY_BOOKMARKS: u32 = 156;
    pub const KEY_COMPUTER: u32 = 157;
    pub const KEY_F13: u32 = 183;
    pub const KEY_F24: u32 = 194;

    pub const BTN_LEFT: u32 = 0x110;
    pub const BTN_RIGHT: u32 = 0x111;
    pub const BTN_MIDDLE: u32 = 0x112;
    pub const BTN_SIDE: u32 = 0x113;
    pub const BTN_EXTRA: u32 = 0x114;
}

use ev::*;

/// Scancode do Windows (`scanCode` do hook) mais a flag estendida, para keycode do evdev.
pub fn scancode_to_evdev(scan: u32, extended: bool) -> Option<u32> {
    if extended {
        return Some(match scan {
            0x1C => KEY_KPENTER,
            0x1D => KEY_RIGHTCTRL,
            0x35 => KEY_KPSLASH,
            0x37 => KEY_SYSRQ,    // Print Screen
            0x38 => KEY_RIGHTALT, // AltGr
            0x45 => KEY_NUMLOCK,  // o Windows marca o NumLock como estendido
            0x46 => KEY_PAUSE,    // Ctrl+Break
            0x47 => KEY_HOME,
            0x48 => KEY_UP,
            0x49 => KEY_PAGEUP,
            0x4B => KEY_LEFT,
            0x4D => KEY_RIGHT,
            0x4F => KEY_END,
            0x50 => KEY_DOWN,
            0x51 => KEY_PAGEDOWN,
            0x52 => KEY_INSERT,
            0x53 => KEY_DELETE,
            0x5B => KEY_LEFTMETA,
            0x5C => KEY_RIGHTMETA,
            0x5D => KEY_COMPOSE, // tecla de menu
            0x10 => KEY_PREVIOUSSONG,
            0x19 => KEY_NEXTSONG,
            0x20 => KEY_MUTE,
            0x21 => KEY_CALC,
            0x22 => KEY_PLAYPAUSE,
            0x24 => KEY_STOPCD,
            0x2E => KEY_VOLUMEDOWN,
            0x30 => KEY_VOLUMEUP,
            0x32 => KEY_HOMEPAGE,
            0x65 => KEY_SEARCH,
            0x66 => KEY_BOOKMARKS,
            0x67 => KEY_REFRESH,
            0x68 => KEY_STOPCD,
            0x69 => KEY_FORWARD,
            0x6A => KEY_BACK,
            0x6B => KEY_COMPUTER,
            0x6C => KEY_MAIL,
            _ => return None,
        });
    }
    Some(match scan {
        // Bloco principal, F1 a F10, teclado numérico: o keycode é o scancode.
        0x01..=0x58 => scan,
        // ABNT2: tecla "/ ?" ao lado do Shift direito.
        0x73 => KEY_RO,
        // ABNT2: "." extra do teclado numérico.
        0x7E => KEY_KPCOMMA,
        // F13 a F24.
        0x64..=0x6E => KEY_F13 + (scan - 0x64),
        0x76 => KEY_F24,
        _ => return None,
    })
}

/// Virtual-key do Windows para a Pause, que chega com scancode 0x45 sem flag estendida e
/// se confundiria com o NumLock. O hook trata esse caso pelo vk.
pub const VK_PAUSE: u32 = 0x13;

/// Nome da tecla de troca na configuração, para keycode do evdev.
pub fn switch_key(name: &str) -> Option<u32> {
    let n = name.to_ascii_lowercase().replace(['_', '-', ' '], "");
    Some(match n.as_str() {
        "scrolllock" | "scroll" => KEY_SCROLLLOCK,
        "pause" | "break" => KEY_PAUSE,
        "printscreen" | "print" | "sysrq" => KEY_SYSRQ,
        "insert" => KEY_INSERT,
        "rightctrl" => KEY_RIGHTCTRL,
        "f13" => KEY_F13,
        "f24" => KEY_F24,
        _ => return None,
    })
}

/// Botão do Windows (1 = esquerdo, 2 = direito, 3 = meio, 4 = X1, 5 = X2) para o evdev.
pub fn button_to_evdev(button: u32) -> Option<u32> {
    Some(match button {
        1 => BTN_LEFT,
        2 => BTN_RIGHT,
        3 => BTN_MIDDLE,
        4 => BTN_SIDE,
        5 => BTN_EXTRA,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letras_e_numeros_sao_o_proprio_scancode() {
        assert_eq!(scancode_to_evdev(0x1E, false), Some(KEY_A));
        assert_eq!(scancode_to_evdev(0x02, false), Some(KEY_1));
        assert_eq!(scancode_to_evdev(0x39, false), Some(KEY_SPACE));
    }

    #[test]
    fn teclas_do_abnt2() {
        // ç fica na posição do ";" do US.
        assert_eq!(scancode_to_evdev(0x27, false), Some(KEY_SEMICOLON));
        // ´ e ` (tecla morta) na posição do "[".
        assert_eq!(scancode_to_evdev(0x1A, false), Some(KEY_LEFTBRACE));
        // ~ e ^ na posição do "'".
        assert_eq!(scancode_to_evdev(0x28, false), Some(KEY_APOSTROPHE));
        // "/ ?" do ABNT2.
        assert_eq!(scancode_to_evdev(0x73, false), Some(KEY_RO));
        // "\ |" ao lado do Shift esquerdo.
        assert_eq!(scancode_to_evdev(0x56, false), Some(KEY_102ND));
        // AltGr.
        assert_eq!(scancode_to_evdev(0x38, true), Some(KEY_RIGHTALT));
        // "." extra do teclado numérico.
        assert_eq!(scancode_to_evdev(0x7E, false), Some(KEY_KPCOMMA));
    }

    #[test]
    fn estendidas_nao_viram_teclado_numerico() {
        assert_eq!(scancode_to_evdev(0x48, true), Some(KEY_UP));
        assert_eq!(scancode_to_evdev(0x48, false), Some(0x48)); // KP8
        assert_eq!(scancode_to_evdev(0x1C, true), Some(KEY_KPENTER));
        assert_eq!(scancode_to_evdev(0x5B, true), Some(KEY_LEFTMETA));
    }

    #[test]
    fn nome_da_tecla_de_troca() {
        assert_eq!(switch_key("ScrollLock"), Some(KEY_SCROLLLOCK));
        assert_eq!(switch_key("scroll_lock"), Some(KEY_SCROLLLOCK));
        assert_eq!(switch_key("Pause"), Some(KEY_PAUSE));
        assert_eq!(switch_key("xyz"), None);
    }
}
