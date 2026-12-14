//! Máquina de foco do servidor: quem fica com o teclado e o mouse.
//!
//! Recebe os eventos crus do hook (já em códigos do evdev e coordenadas da tela do servidor)
//! e devolve o que fazer: deixar o evento chegar ao Windows ou não, o que mandar ao cliente e
//! se o cursor do Windows deve ser reposicionado.
//!
//! Regras que evitam tecla presa (RF05) e tecla duplicada (RNF01):
//! - Uma tecla apertada de um lado é solta do mesmo lado, mesmo se o foco trocar no meio.
//! - Auto-repeat do Windows não é enviado: o cliente repete sozinho.
//! - Ao devolver o foco, o servidor manda `Leave` e o cliente solta tudo que estiver apertado.

use std::collections::BTreeSet;

use crate::{
    config::Side,
    proto::{Msg, Rect},
};

#[derive(Debug, Default, PartialEq)]
pub struct Out {
    /// Não deixar o evento chegar ao Windows.
    pub block: bool,
    /// Mensagens para o cliente.
    pub msgs: Vec<Msg>,
    /// Pôr o cursor do Windows neste ponto.
    pub warp: Option<(i32, i32)>,
}

impl Out {
    fn pass() -> Self {
        Self::default()
    }

    fn block() -> Self {
        Self {
            block: true,
            ..Self::default()
        }
    }
}

pub struct Focus {
    side: Side,
    switch_key: u32,
    /// Área da tela do servidor (todas as telas).
    local: Rect,
    /// Área da tela do cliente, se houver um conectado.
    client: Option<Rect>,
    remote: bool,
    /// Posição do cursor no cliente.
    cursor: (f64, f64),
    /// Onde o cursor do Windows fica parado enquanto o foco está no cliente.
    park: (i32, i32),
    local_keys: BTreeSet<u32>,
    remote_keys: BTreeSet<u32>,
    local_buttons: BTreeSet<u32>,
    remote_buttons: BTreeSet<u32>,
}

impl Focus {
    pub fn new(side: Side, switch_key: u32, local: Rect) -> Self {
        let park = (
            local.x + local.width as i32 / 2,
            local.y + local.height as i32 / 2,
        );
        Self {
            side,
            switch_key,
            local,
            client: None,
            remote: false,
            cursor: (0.0, 0.0),
            park,
            local_keys: BTreeSet::new(),
            remote_keys: BTreeSet::new(),
            local_buttons: BTreeSet::new(),
            remote_buttons: BTreeSet::new(),
        }
    }

    pub fn is_remote(&self) -> bool {
        self.remote
    }

    /// Muda o lado do cliente (pela interface). Se o foco estiver no cliente, volta antes.
    pub fn set_side(&mut self, side: Side) -> Out {
        let out = if self.remote {
            self.leave()
        } else {
            Out::pass()
        };
        self.side = side;
        out
    }

    /// Devolve o foco ao servidor agora, se estiver no cliente (proteção: o servidor ficou
    /// sem ver o teclado).
    pub fn release(&mut self) -> Out {
        if self.remote {
            self.leave()
        } else {
            Out::pass()
        }
    }

    /// Muda a tecla de troca (pela interface).
    pub fn set_switch_key(&mut self, code: u32) {
        self.switch_key = code;
    }

    /// Esquece teclas e botões que o servidor acha apertados mas que o sistema diz que não
    /// estão. Acontece quando o soltar ocorre numa tela protegida (UAC, bloqueio), onde o hook
    /// não vê nada: sem isso, a borda pararia de trocar ("arrastando") ou a tecla iria para o
    /// lado errado.
    pub fn prune_local(&mut self, key_down: impl Fn(u32) -> bool, any_button_down: bool) {
        self.local_keys.retain(|&code| key_down(code));
        if !any_button_down {
            self.local_buttons.clear();
        }
    }

    /// A tela do servidor mudou (monitor ligado, resolução).
    pub fn set_local(&mut self, local: Rect) {
        self.local = local;
        self.park = (
            local.x + local.width as i32 / 2,
            local.y + local.height as i32 / 2,
        );
    }

    /// Um cliente conectou (`Some`) ou caiu (`None`). Se cair com o foco nele, o foco volta.
    pub fn set_client(&mut self, client: Option<Rect>) -> Out {
        self.client = client;
        if client.is_none() && self.remote {
            let mut out = self.leave();
            out.msgs.clear(); // não há para quem mandar
            return out;
        }
        Out::pass()
    }

    pub fn key(&mut self, code: u32, pressed: bool) -> Out {
        if code == self.switch_key && self.client.is_some() {
            if pressed && !self.local_keys.contains(&code) && !self.remote_keys.contains(&code) {
                // Marca para engolir o auto-repeat e o soltar desta tecla.
                self.remote_keys.insert(code);
                let mut out = if self.remote {
                    self.leave()
                } else {
                    self.enter_center()
                };
                out.block = true;
                return out;
            }
            if !pressed {
                self.remote_keys.remove(&code);
            }
            return Out::block();
        }

        if self.local_keys.contains(&code) {
            // Apertada antes de o foco ir para o cliente: fica com o Windows até soltar.
            if !pressed {
                self.local_keys.remove(&code);
            }
            return Out::pass();
        }

        if self.remote {
            let mut out = Out::block();
            if pressed {
                if self.remote_keys.insert(code) {
                    out.msgs.push(Msg::Key { code, pressed });
                }
            } else if self.remote_keys.remove(&code) {
                out.msgs.push(Msg::Key { code, pressed });
            }
            return out;
        }

        if !pressed && self.remote_keys.remove(&code) {
            // Apertada no cliente e solta depois de o foco voltar: o cliente já soltou.
            return Out::block();
        }
        if pressed {
            self.local_keys.insert(code);
        }
        Out::pass()
    }

    pub fn button(&mut self, code: u32, pressed: bool) -> Out {
        if self.local_buttons.contains(&code) {
            if !pressed {
                self.local_buttons.remove(&code);
            }
            return Out::pass();
        }
        if self.remote {
            let mut out = Out::block();
            let changed = if pressed {
                self.remote_buttons.insert(code)
            } else {
                self.remote_buttons.remove(&code)
            };
            if changed {
                out.msgs.push(Msg::Button { code, pressed });
            }
            return out;
        }
        if !pressed && self.remote_buttons.remove(&code) {
            return Out::block();
        }
        if pressed {
            self.local_buttons.insert(code);
        }
        Out::pass()
    }

    pub fn wheel(&mut self, dx: i32, dy: i32) -> Out {
        if !self.remote {
            return Out::pass();
        }
        let mut out = Out::block();
        out.msgs.push(Msg::Scroll { dx, dy });
        out
    }

    /// Movimento do mouse: `(x, y)` é para onde o cursor do Windows iria.
    pub fn motion(&mut self, x: i32, y: i32) -> Out {
        if self.remote {
            return self.motion_remote(x, y);
        }
        let Some(client) = self.client else {
            return Out::pass();
        };
        // Arrastando algo: não troca de máquina.
        if !self.local_buttons.is_empty() {
            return Out::pass();
        }
        let l = self.local;
        let at_edge = match self.side {
            Side::Right => x >= l.right() - 1,
            Side::Left => x <= l.x,
            Side::Bottom => y >= l.bottom() - 1,
            Side::Top => y <= l.y,
        };
        if !at_edge {
            return Out::pass();
        }
        // Mesma fração ao longo da borda, do outro lado.
        let fx = frac(x, l.x, l.width);
        let fy = frac(y, l.y, l.height);
        let c = client;
        let (cx, cy) = match self.side {
            Side::Right => (c.x as f64 + 1.0, c.y as f64 + fy * c.height as f64),
            Side::Left => (c.right() as f64 - 2.0, c.y as f64 + fy * c.height as f64),
            Side::Bottom => (c.x as f64 + fx * c.width as f64, c.y as f64 + 1.0),
            Side::Top => (c.x as f64 + fx * c.width as f64, c.bottom() as f64 - 2.0),
        };
        let mut out = self.enter(cx, cy);
        out.block = true;
        out
    }

    fn motion_remote(&mut self, x: i32, y: i32) -> Out {
        let mut out = Out::block();
        let Some(c) = self.client else {
            return out;
        };
        let dx = (x - self.park.0) as f64;
        let dy = (y - self.park.1) as f64;
        if dx == 0.0 && dy == 0.0 {
            return out;
        }
        let nx = self.cursor.0 + dx;
        let ny = self.cursor.1 + dy;

        // Passou da borda de volta?
        let back = match self.side {
            Side::Right => nx < c.x as f64,
            Side::Left => nx >= c.right() as f64,
            Side::Bottom => ny < c.y as f64,
            Side::Top => ny >= c.bottom() as f64,
        };
        if back {
            let fx = frac_f(self.cursor.0, c.x, c.width);
            let fy = frac_f(self.cursor.1, c.y, c.height);
            let l = self.local;
            let pos = match self.side {
                Side::Right => (l.right() - 2, l.y + (fy * l.height as f64) as i32),
                Side::Left => (l.x + 1, l.y + (fy * l.height as f64) as i32),
                Side::Bottom => (l.x + (fx * l.width as f64) as i32, l.bottom() - 2),
                Side::Top => (l.x + (fx * l.width as f64) as i32, l.y + 1),
            };
            let mut out = self.leave_to(pos);
            out.block = true;
            return out;
        }

        self.cursor = (
            nx.clamp(c.x as f64, (c.right() - 1) as f64),
            ny.clamp(c.y as f64, (c.bottom() - 1) as f64),
        );
        out.msgs.push(Msg::Motion {
            x: self.cursor.0,
            y: self.cursor.1,
        });
        out.warp = Some(self.park);
        out
    }

    fn enter_center(&mut self) -> Out {
        let Some(c) = self.client else {
            return Out::pass();
        };
        self.enter(
            c.x as f64 + c.width as f64 / 2.0,
            c.y as f64 + c.height as f64 / 2.0,
        )
    }

    fn enter(&mut self, x: f64, y: f64) -> Out {
        self.remote = true;
        self.cursor = (x, y);
        Out {
            block: false,
            msgs: vec![Msg::Enter { x, y }],
            warp: Some(self.park),
        }
    }

    /// Volta o foco pelo atalho: o cursor do Windows aparece no meio da tela.
    fn leave(&mut self) -> Out {
        self.leave_to(self.park)
    }

    fn leave_to(&mut self, pos: (i32, i32)) -> Out {
        self.remote = false;
        Out {
            block: false,
            msgs: vec![Msg::Leave],
            warp: Some(pos),
        }
    }
}

fn frac(v: i32, start: i32, len: u32) -> f64 {
    ((v - start) as f64 / len.max(1) as f64).clamp(0.0, 1.0)
}

fn frac_f(v: f64, start: i32, len: u32) -> f64 {
    ((v - start as f64) / len.max(1) as f64).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::ev::*;

    const LOCAL: Rect = Rect {
        x: 0,
        y: 0,
        width: 2560,
        height: 1440,
    };
    const CLIENT: Rect = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };

    fn focus() -> Focus {
        let mut f = Focus::new(Side::Right, KEY_SCROLLLOCK, LOCAL);
        f.set_client(Some(CLIENT));
        f
    }

    #[test]
    fn sem_cliente_nada_muda() {
        let mut f = Focus::new(Side::Right, KEY_SCROLLLOCK, LOCAL);
        assert_eq!(f.motion(2559, 100), Out::pass());
        assert_eq!(f.key(KEY_SCROLLLOCK, true), Out::pass());
        assert!(!f.is_remote());
    }

    #[test]
    fn borda_direita_entra_na_mesma_altura() {
        let mut f = focus();
        assert_eq!(f.motion(2000, 720), Out::pass());
        let out = f.motion(2559, 720);
        assert!(f.is_remote());
        assert!(out.block);
        assert_eq!(out.warp, Some((1280, 720)));
        assert_eq!(out.msgs, vec![Msg::Enter { x: 1.0, y: 540.0 }]);
    }

    #[test]
    fn mouse_no_cliente_e_volta_pela_borda() {
        let mut f = focus();
        f.motion(2559, 720);
        // 10 px para a direita a partir do ponto parado.
        let out = f.motion(1290, 720);
        assert!(out.block);
        assert_eq!(out.msgs, vec![Msg::Motion { x: 11.0, y: 540.0 }]);
        assert_eq!(out.warp, Some((1280, 720)));
        // Não passa da borda de baixo do cliente.
        let out = f.motion(1280, 720 + 5000);
        assert_eq!(out.msgs, vec![Msg::Motion { x: 11.0, y: 1079.0 }]);
        // Volta 20 px para a esquerda: sai pela borda.
        let out = f.motion(1260, 720);
        assert!(!f.is_remote());
        assert_eq!(out.msgs, vec![Msg::Leave]);
        assert_eq!(out.warp, Some((2558, 1438)));
    }

    #[test]
    fn arrastando_nao_troca() {
        let mut f = focus();
        f.button(BTN_LEFT, true);
        assert_eq!(f.motion(2559, 500), Out::pass());
        f.button(BTN_LEFT, false);
        assert!(f.motion(2559, 500).block);
    }

    #[test]
    fn auto_repeat_nao_e_enviado() {
        let mut f = focus();
        f.key(KEY_SCROLLLOCK, true);
        f.key(KEY_SCROLLLOCK, false);
        assert!(f.is_remote());
        let first = f.key(KEY_A, true);
        assert_eq!(
            first.msgs,
            vec![Msg::Key {
                code: KEY_A,
                pressed: true
            }]
        );
        assert!(first.block);
        for _ in 0..5 {
            let repeat = f.key(KEY_A, true);
            assert!(repeat.block);
            assert!(repeat.msgs.is_empty());
        }
        assert_eq!(
            f.key(KEY_A, false).msgs,
            vec![Msg::Key {
                code: KEY_A,
                pressed: false
            }]
        );
    }

    #[test]
    fn atalho_alterna_e_nao_chega_ao_windows() {
        let mut f = focus();
        let out = f.key(KEY_SCROLLLOCK, true);
        assert!(out.block);
        assert_eq!(out.msgs, vec![Msg::Enter { x: 960.0, y: 540.0 }]);
        assert!(f.key(KEY_SCROLLLOCK, true).block); // repeat
        assert!(f.key(KEY_SCROLLLOCK, false).block);
        let out = f.key(KEY_SCROLLLOCK, true);
        assert_eq!(out.msgs, vec![Msg::Leave]);
        assert!(!f.is_remote());
        assert!(f.key(KEY_SCROLLLOCK, false).block);
    }

    #[test]
    fn tecla_apertada_antes_da_troca_fica_no_windows() {
        let mut f = focus();
        // Shift apertado no Windows, mouse passa pela borda.
        assert_eq!(f.key(KEY_LEFTSHIFT, true), Out::pass());
        f.motion(2559, 100);
        assert!(f.is_remote());
        // Repeat e soltar do Shift vão para o Windows, nada para o cliente.
        assert_eq!(f.key(KEY_LEFTSHIFT, true), Out::pass());
        assert_eq!(f.key(KEY_LEFTSHIFT, false), Out::pass());
        // Depois disso o Shift já é do cliente.
        assert_eq!(f.key(KEY_LEFTSHIFT, true).msgs.len(), 1);
    }

    #[test]
    fn tecla_apertada_no_cliente_e_solta_depois_nao_chega_ao_windows() {
        let mut f = focus();
        f.key(KEY_SCROLLLOCK, true);
        f.key(KEY_SCROLLLOCK, false);
        f.key(KEY_LEFTCTRL, true);
        // Foco volta com o Ctrl ainda apertado.
        let out = f.key(KEY_SCROLLLOCK, true);
        assert_eq!(out.msgs, vec![Msg::Leave]); // o cliente solta tudo
        f.key(KEY_SCROLLLOCK, false);
        let out = f.key(KEY_LEFTCTRL, false);
        assert!(out.block);
        assert!(out.msgs.is_empty());
    }

    #[test]
    fn cliente_cai_com_o_foco_nele() {
        let mut f = focus();
        f.motion(2559, 100);
        let out = f.set_client(None);
        assert!(!f.is_remote());
        assert!(out.msgs.is_empty());
        assert!(out.warp.is_some());
        assert_eq!(f.key(KEY_A, true), Out::pass());
    }

    #[test]
    fn rolagem_so_vai_com_o_foco_no_cliente() {
        let mut f = focus();
        assert_eq!(f.wheel(0, 120), Out::pass());
        f.key(KEY_SCROLLLOCK, true);
        assert_eq!(f.wheel(0, 120).msgs, vec![Msg::Scroll { dx: 0, dy: 120 }]);
    }

    #[test]
    fn mudar_o_lado_com_o_foco_no_cliente_devolve_o_foco() {
        let mut f = focus();
        f.motion(2559, 100);
        let out = f.set_side(Side::Left);
        assert_eq!(out.msgs, vec![Msg::Leave]);
        assert!(!f.is_remote());
        // Agora a borda direita não leva mais ao cliente; a esquerda leva.
        assert_eq!(f.motion(2559, 100), Out::pass());
        assert!(f.motion(0, 100).block);
    }

    #[test]
    fn botao_solto_sem_o_hook_ver_nao_trava_a_borda() {
        let mut f = focus();
        f.button(BTN_LEFT, true); // o soltar se perdeu (tela do UAC)
        assert_eq!(f.motion(2559, 500), Out::pass());
        f.prune_local(|_| false, false);
        assert!(f.motion(2559, 500).block);
    }

    #[test]
    fn tecla_solta_sem_o_hook_ver_vai_para_o_cliente() {
        let mut f = focus();
        f.key(KEY_LEFTSHIFT, true); // soltar perdido
        f.key(KEY_SCROLLLOCK, true);
        f.key(KEY_SCROLLLOCK, false);
        f.prune_local(|_| false, false);
        assert_eq!(f.key(KEY_LEFTSHIFT, true).msgs.len(), 1);
    }

    #[test]
    fn cliente_a_esquerda() {
        let mut f = Focus::new(Side::Left, KEY_SCROLLLOCK, LOCAL);
        f.set_client(Some(CLIENT));
        let out = f.motion(0, 0);
        assert_eq!(out.msgs, vec![Msg::Enter { x: 1918.0, y: 0.0 }]);
        let out = f.motion(1280 + 5, 720);
        assert_eq!(out.msgs, vec![Msg::Leave]);
        assert_eq!(out.warp, Some((1, 0)));
    }
}
