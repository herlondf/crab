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

use std::collections::BTreeMap;

use crate::{
    config::Side,
    proto::{Msg, Rect},
};

/// Identifica a sessão de um cliente (a partir de 1).
pub type ClientId = u64;
/// Destino "todos os clientes" (clipboard).
pub const ALL: ClientId = 0;
/// Dono das teclas que só devem ser engolidas (a tecla de troca).
const SWALLOW: ClientId = u64::MAX;

#[derive(Debug, Default, PartialEq)]
pub struct Out {
    /// Não deixar o evento chegar ao Windows.
    pub block: bool,
    /// Mensagens para os clientes, cada uma com o destino.
    pub msgs: Vec<(ClientId, Msg)>,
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

/// Onde um cliente encosta no servidor: o lado e o trecho da borda.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub side: Side,
    /// Começo e fim do trecho da borda que leva a ele, como fração da borda do servidor (0: no
    /// topo ou na esquerda; 1: embaixo ou na direita). Padrão: a borda toda.
    pub start: f64,
    pub end: f64,
}

impl Place {
    pub fn new(side: Side) -> Self {
        Self {
            side,
            start: 0.0,
            end: 1.0,
        }
    }

    /// Trecho válido: dentro da borda e com pelo menos 10% dela.
    pub fn normalized(self) -> Self {
        let start = self.start.clamp(0.0, 0.9);
        let end = self.end.clamp(start + 0.1, 1.0);
        Self { start, end, ..self }
    }
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    id: ClientId,
    place: Place,
    screen: Rect,
}

pub struct Focus {
    switch_key: u32,
    /// Área da tela do servidor (todas as telas).
    local: Rect,
    /// Clientes conectados, na ordem em que chegaram (a tecla de troca percorre nessa ordem).
    clients: Vec<Slot>,
    /// Cliente com o foco (`None`: o Windows).
    active: Option<ClientId>,
    /// Posição do cursor no cliente.
    cursor: (f64, f64),
    /// Onde o cursor do Windows fica parado enquanto o foco está num cliente.
    park: (i32, i32),
    local_keys: std::collections::BTreeSet<u32>,
    /// Teclas apertadas fora do Windows e para quem foram.
    remote_keys: BTreeMap<u32, ClientId>,
    local_buttons: std::collections::BTreeSet<u32>,
    remote_buttons: BTreeMap<u32, ClientId>,
}

impl Focus {
    pub fn new(switch_key: u32, local: Rect) -> Self {
        let park = (
            local.x + local.width as i32 / 2,
            local.y + local.height as i32 / 2,
        );
        Self {
            switch_key,
            local,
            clients: Vec::new(),
            active: None,
            cursor: (0.0, 0.0),
            park,
            local_keys: Default::default(),
            remote_keys: BTreeMap::new(),
            local_buttons: Default::default(),
            remote_buttons: BTreeMap::new(),
        }
    }

    pub fn is_remote(&self) -> bool {
        self.active.is_some()
    }

    /// O cliente com o foco.
    pub fn active(&self) -> Option<ClientId> {
        self.active
    }

    fn slot(&self, id: ClientId) -> Option<Slot> {
        self.clients.iter().find(|s| s.id == id).copied()
    }

    /// Muda onde um cliente encosta (pela interface). Se o foco estiver nele, volta antes.
    pub fn set_place(&mut self, id: ClientId, place: Place) -> Out {
        let out = if self.active == Some(id) {
            self.leave()
        } else {
            Out::pass()
        };
        if let Some(s) = self.clients.iter_mut().find(|s| s.id == id) {
            s.place = place;
        }
        out
    }

    /// O trecho da borda do servidor que leva ao cliente: (início, fim) em pixels do servidor,
    /// ao longo da borda (y nas laterais, x em cima e embaixo).
    fn span(&self, slot: &Slot) -> (f64, f64) {
        let l = self.local;
        let (start, len) = match slot.place.side {
            Side::Left | Side::Right => (l.y as f64, l.height as f64),
            Side::Top | Side::Bottom => (l.x as f64, l.width as f64),
        };
        let p = slot.place.normalized();
        (start + p.start * len, start + p.end * len)
    }

    /// Devolve o foco ao servidor agora, se estiver num cliente (proteção: o servidor ficou
    /// sem ver o teclado).
    pub fn release(&mut self) -> Out {
        if self.is_remote() {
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

    /// Um cliente conectou (`Some`, com a tela e o lado) ou saiu (`None`). Se sair com o foco
    /// nele, o foco volta ao Windows.
    pub fn set_client(&mut self, id: ClientId, client: Option<(Rect, Place)>) -> Out {
        match client {
            Some((screen, place)) => {
                match self.clients.iter_mut().find(|s| s.id == id) {
                    Some(s) => {
                        s.screen = screen;
                        s.place = place;
                    }
                    None => self.clients.push(Slot { id, place, screen }),
                }
                Out::pass()
            }
            None => {
                self.clients.retain(|s| s.id != id);
                if self.active == Some(id) {
                    let mut out = self.leave();
                    out.msgs.clear(); // não há para quem mandar
                    return out;
                }
                Out::pass()
            }
        }
    }

    /// O próximo na volta da tecla de troca: Windows → clientes na ordem → Windows.
    fn next_after(&self, current: Option<ClientId>) -> Option<ClientId> {
        match current {
            None => self.clients.first().map(|s| s.id),
            Some(id) => {
                let i = self.clients.iter().position(|s| s.id == id)?;
                self.clients.get(i + 1).map(|s| s.id)
            }
        }
    }

    pub fn key(&mut self, code: u32, pressed: bool) -> Out {
        if code == self.switch_key && !self.clients.is_empty() {
            if pressed && !self.local_keys.contains(&code) && !self.remote_keys.contains_key(&code)
            {
                // Marca para engolir o auto-repeat e o soltar desta tecla.
                self.remote_keys.insert(code, SWALLOW);
                let next = self.next_after(self.active);
                let mut out = if self.is_remote() {
                    self.leave()
                } else {
                    Out::pass()
                };
                if let Some(next) = next {
                    let enter = self.enter_center(next);
                    out.msgs.extend(enter.msgs);
                    out.warp = enter.warp;
                }
                out.block = true;
                return out;
            }
            if !pressed {
                self.remote_keys.remove(&code);
            }
            return Out::block();
        }

        if self.local_keys.contains(&code) {
            // Apertada antes de o foco ir para um cliente: fica com o Windows até soltar.
            if !pressed {
                self.local_keys.remove(&code);
            }
            return Out::pass();
        }

        if let Some(active) = self.active {
            let mut out = Out::block();
            if pressed {
                if let std::collections::btree_map::Entry::Vacant(e) = self.remote_keys.entry(code)
                {
                    e.insert(active);
                    out.msgs.push((active, Msg::Key { code, pressed }));
                }
            } else if let Some(owner) = self.remote_keys.remove(&code) {
                // Só quem recebeu o apertar recebe o soltar (os outros já soltaram tudo no
                // `Leave`).
                if owner == active {
                    out.msgs.push((active, Msg::Key { code, pressed }));
                }
            }
            return out;
        }

        if !pressed && self.remote_keys.remove(&code).is_some() {
            // Apertada num cliente e solta depois de o foco voltar: o cliente já soltou.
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
        if let Some(active) = self.active {
            let mut out = Out::block();
            if pressed {
                if let std::collections::btree_map::Entry::Vacant(e) =
                    self.remote_buttons.entry(code)
                {
                    e.insert(active);
                    out.msgs.push((active, Msg::Button { code, pressed }));
                }
            } else if let Some(owner) = self.remote_buttons.remove(&code)
                && owner == active
            {
                out.msgs.push((active, Msg::Button { code, pressed }));
            }
            return out;
        }
        if !pressed && self.remote_buttons.remove(&code).is_some() {
            return Out::block();
        }
        if pressed {
            self.local_buttons.insert(code);
        }
        Out::pass()
    }

    pub fn wheel(&mut self, dx: i32, dy: i32) -> Out {
        let Some(active) = self.active else {
            return Out::pass();
        };
        let mut out = Out::block();
        out.msgs.push((active, Msg::Scroll { dx, dy }));
        out
    }

    /// Movimento do mouse: `(x, y)` é para onde o cursor do Windows iria.
    pub fn motion(&mut self, x: i32, y: i32) -> Out {
        if self.is_remote() {
            return self.motion_remote(x, y);
        }
        if self.clients.is_empty() {
            return Out::pass();
        }
        // Arrastando algo: não troca de máquina.
        if !self.local_buttons.is_empty() {
            return Out::pass();
        }
        let l = self.local;
        let hit = |slot: &Slot| {
            let at_edge = match slot.place.side {
                Side::Right => x >= l.right() - 1,
                Side::Left => x <= l.x,
                Side::Bottom => y >= l.bottom() - 1,
                Side::Top => y <= l.y,
            };
            // Só no trecho da borda onde o cliente encosta.
            let along = match slot.place.side {
                Side::Left | Side::Right => y as f64,
                Side::Top | Side::Bottom => x as f64,
            };
            let (a, b) = self.span(slot);
            at_edge && along >= a.floor() && along < b.ceil()
        };
        let Some(slot) = self.clients.iter().find(|s| hit(s)).copied() else {
            return Out::pass();
        };
        // Mesma fração ao longo do trecho, do outro lado.
        let (a, b) = self.span(&slot);
        let f = |v: i32| ((v as f64 - a) / (b - a).max(1.0)).clamp(0.0, 1.0);
        let c = slot.screen;
        let (cx, cy) = match slot.place.side {
            Side::Right => (c.x as f64 + 1.0, c.y as f64 + f(y) * c.height as f64),
            Side::Left => (c.right() as f64 - 2.0, c.y as f64 + f(y) * c.height as f64),
            Side::Bottom => (c.x as f64 + f(x) * c.width as f64, c.y as f64 + 1.0),
            Side::Top => (c.x as f64 + f(x) * c.width as f64, c.bottom() as f64 - 2.0),
        };
        let mut out = self.enter(slot.id, cx, cy);
        out.block = true;
        out
    }

    fn motion_remote(&mut self, x: i32, y: i32) -> Out {
        let mut out = Out::block();
        let Some(slot) = self.active.and_then(|id| self.slot(id)) else {
            return out;
        };
        let c = slot.screen;
        let dx = (x - self.park.0) as f64;
        let dy = (y - self.park.1) as f64;
        if dx == 0.0 && dy == 0.0 {
            return out;
        }
        let nx = self.cursor.0 + dx;
        let ny = self.cursor.1 + dy;

        // Passou da borda de volta?
        let back = match slot.place.side {
            Side::Right => nx < c.x as f64,
            Side::Left => nx >= c.right() as f64,
            Side::Bottom => ny < c.y as f64,
            Side::Top => ny >= c.bottom() as f64,
        };
        if back {
            let fx = frac_f(self.cursor.0, c.x, c.width);
            let fy = frac_f(self.cursor.1, c.y, c.height);
            let l = self.local;
            // Volta no mesmo ponto do trecho da borda.
            let (a, b) = self.span(&slot);
            let at = |f: f64| (a + f * (b - a)) as i32;
            let pos = match slot.place.side {
                Side::Right => (l.right() - 2, at(fy).min(l.bottom() - 1)),
                Side::Left => (l.x + 1, at(fy).min(l.bottom() - 1)),
                Side::Bottom => (at(fx).min(l.right() - 1), l.bottom() - 2),
                Side::Top => (at(fx).min(l.right() - 1), l.y + 1),
            };
            let mut out = self.leave_to(pos);
            out.block = true;
            return out;
        }

        self.cursor = (
            nx.clamp(c.x as f64, (c.right() - 1) as f64),
            ny.clamp(c.y as f64, (c.bottom() - 1) as f64),
        );
        out.msgs.push((
            slot.id,
            Msg::Motion {
                x: self.cursor.0,
                y: self.cursor.1,
            },
        ));
        out.warp = Some(self.park);
        out
    }

    fn enter_center(&mut self, id: ClientId) -> Out {
        let Some(slot) = self.slot(id) else {
            return Out::pass();
        };
        let c = slot.screen;
        self.enter(
            id,
            c.x as f64 + c.width as f64 / 2.0,
            c.y as f64 + c.height as f64 / 2.0,
        )
    }

    fn enter(&mut self, id: ClientId, x: f64, y: f64) -> Out {
        self.active = Some(id);
        self.cursor = (x, y);
        Out {
            block: false,
            msgs: vec![(id, Msg::Enter { x, y })],
            warp: Some(self.park),
        }
    }

    /// Volta o foco pelo atalho: o cursor do Windows aparece no meio da tela.
    fn leave(&mut self) -> Out {
        self.leave_to(self.park)
    }

    fn leave_to(&mut self, pos: (i32, i32)) -> Out {
        let msgs = self
            .active
            .take()
            .map(|id| vec![(id, Msg::Leave)])
            .unwrap_or_default();
        Out {
            block: false,
            msgs,
            warp: Some(pos),
        }
    }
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

    const A: ClientId = 1;
    const B: ClientId = 2;

    fn focus() -> Focus {
        let mut f = Focus::new(KEY_SCROLLLOCK, LOCAL);
        f.set_client(A, Some((CLIENT, Place::new(Side::Right))));
        f
    }

    /// As mensagens, sem o destino (tudo para o cliente A nestes testes).
    fn m(out: &Out) -> Vec<Msg> {
        out.msgs.iter().map(|(_, m)| m.clone()).collect()
    }

    #[test]
    fn sem_cliente_nada_muda() {
        let mut f = Focus::new(KEY_SCROLLLOCK, LOCAL);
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
        assert_eq!(m(&out), vec![Msg::Enter { x: 1.0, y: 540.0 }]);
    }

    #[test]
    fn mouse_no_cliente_e_volta_pela_borda() {
        let mut f = focus();
        f.motion(2559, 720);
        // 10 px para a direita a partir do ponto parado.
        let out = f.motion(1290, 720);
        assert!(out.block);
        assert_eq!(m(&out), vec![Msg::Motion { x: 11.0, y: 540.0 }]);
        assert_eq!(out.warp, Some((1280, 720)));
        // Não passa da borda de baixo do cliente.
        let out = f.motion(1280, 720 + 5000);
        assert_eq!(m(&out), vec![Msg::Motion { x: 11.0, y: 1079.0 }]);
        // Volta 20 px para a esquerda: sai pela borda.
        let out = f.motion(1260, 720);
        assert!(!f.is_remote());
        assert_eq!(m(&out), vec![Msg::Leave]);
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
            m(&first),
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
            m(&f.key(KEY_A, false)),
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
        assert_eq!(m(&out), vec![Msg::Enter { x: 960.0, y: 540.0 }]);
        assert!(f.key(KEY_SCROLLLOCK, true).block); // repeat
        assert!(f.key(KEY_SCROLLLOCK, false).block);
        let out = f.key(KEY_SCROLLLOCK, true);
        assert_eq!(m(&out), vec![Msg::Leave]);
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
        assert_eq!(m(&out), vec![Msg::Leave]); // o cliente solta tudo
        f.key(KEY_SCROLLLOCK, false);
        let out = f.key(KEY_LEFTCTRL, false);
        assert!(out.block);
        assert!(out.msgs.is_empty());
    }

    #[test]
    fn cliente_cai_com_o_foco_nele() {
        let mut f = focus();
        f.motion(2559, 100);
        let out = f.set_client(A, None);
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
        assert_eq!(m(&f.wheel(0, 120)), vec![Msg::Scroll { dx: 0, dy: 120 }]);
    }

    #[test]
    fn mudar_o_lado_com_o_foco_no_cliente_devolve_o_foco() {
        let mut f = focus();
        f.motion(2559, 100);
        let out = f.set_place(A, Place::new(Side::Left));
        assert_eq!(m(&out), vec![Msg::Leave]);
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
        let mut f = Focus::new(KEY_SCROLLLOCK, LOCAL);
        f.set_client(A, Some((CLIENT, Place::new(Side::Left))));
        let out = f.motion(0, 0);
        assert_eq!(m(&out), vec![Msg::Enter { x: 1918.0, y: 0.0 }]);
        let out = f.motion(1280 + 5, 720);
        assert_eq!(m(&out), vec![Msg::Leave]);
        assert_eq!(out.warp, Some((1, 0)));
    }

    #[test]
    fn dois_clientes_cada_um_numa_borda() {
        let mut f = focus();
        f.set_client(B, Some((CLIENT, Place::new(Side::Left))));
        let out = f.motion(0, 720);
        assert_eq!(
            out.msgs,
            vec![(
                B,
                Msg::Enter {
                    x: 1918.0,
                    y: 540.0
                }
            )]
        );
        assert_eq!(f.active(), Some(B));
        // Volta pela borda direita do B (do lado do Windows).
        let out = f.motion(1280 + 5, 720);
        assert_eq!(out.msgs, vec![(B, Msg::Leave)]);
        // A direita leva ao A.
        let out = f.motion(2559, 720);
        assert_eq!(out.msgs, vec![(A, Msg::Enter { x: 1.0, y: 540.0 })]);
    }

    #[test]
    fn tecla_de_troca_percorre_todos_e_volta_ao_windows() {
        let mut f = focus();
        f.set_client(B, Some((CLIENT, Place::new(Side::Left))));
        let out = f.key(KEY_SCROLLLOCK, true);
        assert_eq!(out.msgs, vec![(A, Msg::Enter { x: 960.0, y: 540.0 })]);
        f.key(KEY_SCROLLLOCK, false);
        let out = f.key(KEY_SCROLLLOCK, true);
        assert_eq!(
            out.msgs,
            vec![(A, Msg::Leave), (B, Msg::Enter { x: 960.0, y: 540.0 })]
        );
        f.key(KEY_SCROLLLOCK, false);
        let out = f.key(KEY_SCROLLLOCK, true);
        assert_eq!(out.msgs, vec![(B, Msg::Leave)]);
        assert!(!f.is_remote());
    }

    #[test]
    fn tecla_solta_depois_de_trocar_de_cliente_nao_vai_ao_outro() {
        let mut f = focus();
        f.set_client(B, Some((CLIENT, Place::new(Side::Left))));
        f.key(KEY_SCROLLLOCK, true);
        f.key(KEY_SCROLLLOCK, false);
        f.key(KEY_LEFTCTRL, true); // no A
        f.key(KEY_SCROLLLOCK, true); // vai ao B com o Ctrl apertado
        f.key(KEY_SCROLLLOCK, false);
        let out = f.key(KEY_LEFTCTRL, false);
        assert!(out.block);
        assert!(out.msgs.is_empty()); // o A já soltou no Leave; o B nunca viu
    }

    #[test]
    fn cliente_que_sai_sem_foco_nao_mexe_no_foco() {
        let mut f = focus();
        f.set_client(B, Some((CLIENT, Place::new(Side::Left))));
        f.motion(2559, 100);
        assert_eq!(f.set_client(B, None), Out::pass());
        assert_eq!(f.active(), Some(A));
    }

    #[test]
    fn cliente_na_metade_de_baixo_so_entra_por_ela() {
        // Servidor 2560x1440; cliente encostado só na metade de baixo da borda direita.
        let mut f = Focus::new(KEY_SCROLLLOCK, LOCAL);
        let netbook = Rect {
            x: 0,
            y: 0,
            width: 1366,
            height: 768,
        };
        f.set_client(
            A,
            Some((
                netbook,
                Place {
                    side: Side::Right,
                    start: 0.5,
                    end: 1.0,
                },
            )),
        );
        // Em cima: a borda não leva a lugar nenhum.
        assert_eq!(f.motion(2559, 100), Out::pass());
        // No começo do trecho (720): entra no topo do cliente.
        let out = f.motion(2559, 720);
        assert_eq!(m(&out), vec![Msg::Enter { x: 1.0, y: 0.0 }]);
        // Volta pela borda no meio do cliente: cai no meio do trecho.
        f.motion(1280, 720 + 384); // desce até o meio do cliente
        let out = f.motion(1280 - 10, 720);
        assert_eq!(m(&out), vec![Msg::Leave]);
        // Meio do cliente (384 de 768) = meio do trecho (720 + 360).
        assert_eq!(out.warp, Some((2558, 720 + 360)));
    }
}
