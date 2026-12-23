//! Foco do servidor sem tela (concentrador): o teclado e o mouse ligados nele vão sempre para
//! algum cliente.
//!
//! Os clientes ficam lado a lado, da esquerda para a direita na ordem de `[server] ordem` (os
//! nomes; `crab ordem`), e os que não estão nela depois, na ordem em que conectaram: o cursor
//! sai pela borda direita
//! de um e entra pela esquerda do próximo (e o contrário), na mesma altura relativa. A tecla de
//! troca passa para o próximo (e do último volta ao primeiro). O mouse chega em movimento
//! relativo (direto do dispositivo), com uma aceleração leve.
//!
//! Como na [`super::focus::Focus`], cada tecla e botão lembra para quem foi: o soltar vai para
//! o mesmo cliente mesmo se o foco trocar no meio (os outros já soltaram tudo no `Leave`).

use std::collections::BTreeMap;

use crate::proto::{Msg, Rect};

pub type ClientId = u64;

/// Ganho do mouse e aceleração: um movimento lento anda pixel por pixel; um rápido anda mais.
const SPEED: f64 = 1.0;
const ACCEL: f64 = 0.08;
const MAX_GAIN: f64 = 3.5;

#[derive(Debug, Clone, Copy)]
struct Slot {
    id: ClientId,
    screen: Rect,
    /// Posição na ordem configurada (`usize::MAX`: fora dela, vai para o fim).
    rank: usize,
}

pub struct Hub {
    switch_key: u32,
    /// Nomes dos clientes, da esquerda para a direita.
    order: Vec<String>,
    clients: Vec<Slot>,
    active: Option<ClientId>,
    cursor: (f64, f64),
    keys: BTreeMap<u32, ClientId>,
    buttons: BTreeMap<u32, ClientId>,
}

/// Mensagens para os clientes, cada uma com o destino.
pub type Out = Vec<(ClientId, Msg)>;

impl Hub {
    pub fn new(switch_key: u32, order: Vec<String>) -> Self {
        Self {
            switch_key,
            order,
            clients: Vec::new(),
            active: None,
            cursor: (0.0, 0.0),
            keys: BTreeMap::new(),
            buttons: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    pub fn active(&self) -> Option<ClientId> {
        self.active
    }

    /// Os clientes conectados.
    pub fn ids(&self) -> Vec<ClientId> {
        self.clients.iter().map(|c| c.id).collect()
    }

    pub fn has_clients(&self) -> bool {
        !self.clients.is_empty()
    }

    fn slot(&self, id: ClientId) -> Option<Slot> {
        self.clients.iter().find(|s| s.id == id).copied()
    }

    fn index(&self, id: ClientId) -> Option<usize> {
        self.clients.iter().position(|s| s.id == id)
    }

    /// Um cliente conectou (`Some`, com a tela) ou saiu (`None`). O primeiro a chegar ganha o
    /// foco; se o do foco sai, o foco vai para outro.
    pub fn set_client(&mut self, id: ClientId, client: Option<(&str, Rect)>) -> Out {
        match client {
            Some((name, screen)) => {
                match self.clients.iter_mut().find(|s| s.id == id) {
                    Some(s) => s.screen = screen,
                    None => {
                        let rank = self
                            .order
                            .iter()
                            .position(|n| n.eq_ignore_ascii_case(name))
                            .unwrap_or(usize::MAX);
                        // Depois dos de posição menor ou igual: entre iguais, quem chegou antes.
                        let at = self.clients.partition_point(|s| s.rank <= rank);
                        self.clients.insert(at, Slot { id, screen, rank });
                    }
                }
                if self.active.is_none() {
                    return self.enter_center(id);
                }
                Vec::new()
            }
            None => {
                self.clients.retain(|s| s.id != id);
                self.keys.retain(|_, c| *c != id);
                self.buttons.retain(|_, c| *c != id);
                if self.active == Some(id) {
                    self.active = None;
                    if let Some(next) = self.clients.first().map(|s| s.id) {
                        return self.enter_center(next);
                    }
                }
                Vec::new()
            }
        }
    }

    fn enter_center(&mut self, id: ClientId) -> Out {
        let Some(s) = self.slot(id) else {
            return Vec::new();
        };
        let c = s.screen;
        self.enter(
            id,
            c.x as f64 + c.width as f64 / 2.0,
            c.y as f64 + c.height as f64 / 2.0,
        )
    }

    fn enter(&mut self, id: ClientId, x: f64, y: f64) -> Out {
        let mut out = Vec::new();
        if let Some(old) = self.active.take()
            && old != id
        {
            out.push((old, Msg::Leave));
        }
        self.active = Some(id);
        self.cursor = (x, y);
        out.push((id, Msg::Enter { x, y }));
        out
    }

    /// Tecla do teclado: `value` 1 apertou, 0 soltou, 2 auto-repeat (ignorado: o cliente
    /// repete sozinho).
    pub fn key(&mut self, code: u32, value: i32) -> Out {
        if value == 2 {
            return Vec::new();
        }
        let pressed = value == 1;
        if code == self.switch_key {
            if pressed && self.clients.len() > 1 {
                let next = self
                    .active
                    .and_then(|a| self.index(a))
                    .map_or(0, |i| (i + 1) % self.clients.len());
                let id = self.clients[next].id;
                return self.enter_center(id);
            }
            return Vec::new();
        }
        let Some(active) = self.active else {
            return Vec::new();
        };
        if pressed {
            if let std::collections::btree_map::Entry::Vacant(e) = self.keys.entry(code) {
                e.insert(active);
                return vec![(active, Msg::Key { code, pressed })];
            }
            Vec::new()
        } else {
            match self.keys.remove(&code) {
                Some(owner) if owner == active => vec![(active, Msg::Key { code, pressed })],
                _ => Vec::new(),
            }
        }
    }

    pub fn button(&mut self, code: u32, pressed: bool) -> Out {
        let Some(active) = self.active else {
            return Vec::new();
        };
        if pressed {
            if let std::collections::btree_map::Entry::Vacant(e) = self.buttons.entry(code) {
                e.insert(active);
                return vec![(active, Msg::Button { code, pressed })];
            }
            Vec::new()
        } else {
            match self.buttons.remove(&code) {
                Some(owner) if owner == active => vec![(active, Msg::Button { code, pressed })],
                _ => Vec::new(),
            }
        }
    }

    /// Rolagem em 1/120 de dente; `dy` positivo rola para baixo.
    pub fn wheel(&mut self, dx: i32, dy: i32) -> Out {
        match self.active {
            Some(a) if dx != 0 || dy != 0 => vec![(a, Msg::Scroll { dx, dy })],
            _ => Vec::new(),
        }
    }

    /// Movimento relativo do mouse (contagens do dispositivo).
    pub fn motion(&mut self, dx: f64, dy: f64) -> Out {
        let Some(active) = self.active else {
            return Vec::new();
        };
        let Some(i) = self.index(active) else {
            return Vec::new();
        };
        let speed = dx.hypot(dy);
        let gain = (SPEED * (1.0 + ACCEL * (speed - 2.0).max(0.0))).min(MAX_GAIN);
        let c = self.clients[i].screen;
        let nx = self.cursor.0 + dx * gain;
        let ny = (self.cursor.1 + dy * gain).clamp(c.y as f64, (c.bottom() - 1) as f64);
        // Arrastando algo: não troca de computador.
        let dragging = self.buttons.values().any(|&c| c == active);
        let fy = |y: f64, r: Rect| ((y - r.y as f64) / r.height.max(1) as f64).clamp(0.0, 1.0);
        if nx >= c.right() as f64 && !dragging && i + 1 < self.clients.len() {
            let n = self.clients[i + 1].screen;
            let id = self.clients[i + 1].id;
            let y = n.y as f64 + fy(ny, c) * n.height as f64;
            return self.enter(id, n.x as f64 + 1.0, y);
        }
        if nx < c.x as f64 && !dragging && i > 0 {
            let p = self.clients[i - 1].screen;
            let id = self.clients[i - 1].id;
            let y = p.y as f64 + fy(ny, c) * p.height as f64;
            return self.enter(id, p.right() as f64 - 2.0, y);
        }
        let x = nx.clamp(c.x as f64, (c.right() - 1) as f64);
        if (x, ny) == self.cursor {
            return Vec::new();
        }
        self.cursor = (x, ny);
        vec![(active, Msg::Motion { x, y: ny })]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::ev::*;

    const A: ClientId = 1;
    const B: ClientId = 2;
    const SCREEN: Rect = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };

    fn hub() -> Hub {
        let mut h = Hub::new(KEY_SCROLLLOCK, Vec::new());
        h.set_client(A, Some(("x", SCREEN)));
        h.set_client(B, Some(("x", SCREEN)));
        h
    }

    #[test]
    fn primeiro_a_chegar_ganha_o_foco_no_meio() {
        let mut h = Hub::new(KEY_SCROLLLOCK, Vec::new());
        let out = h.set_client(A, Some(("x", SCREEN)));
        assert_eq!(out, vec![(A, Msg::Enter { x: 960.0, y: 540.0 })]);
        assert_eq!(h.active(), Some(A));
    }

    #[test]
    fn borda_direita_passa_ao_proximo_na_mesma_altura() {
        let mut h = hub();
        // Vai até a borda direita de A devagar (sem aceleração: 1 por 1).
        for _ in 0..959 {
            h.motion(1.0, 0.0);
        }
        let out = h.motion(1.0, 0.0);
        assert_eq!(
            out,
            vec![(A, Msg::Leave), (B, Msg::Enter { x: 1.0, y: 540.0 })]
        );
        // E volta pela esquerda de B.
        h.motion(-1.0, 0.0);
        let out = h.motion(-1.0, 0.0);
        assert_eq!(
            out,
            vec![
                (B, Msg::Leave),
                (
                    A,
                    Msg::Enter {
                        x: 1918.0,
                        y: 540.0
                    }
                )
            ]
        );
    }

    #[test]
    fn nas_pontas_o_cursor_para() {
        let mut h = hub();
        let mut last = Vec::new();
        for _ in 0..2000 {
            let o = h.motion(-1.0, 0.0);
            if !o.is_empty() {
                last = o;
            }
        }
        assert_eq!(last, vec![(A, Msg::Motion { x: 0.0, y: 540.0 })]);
        assert_eq!(h.active(), Some(A));
    }

    #[test]
    fn tecla_de_troca_percorre_e_volta_ao_primeiro() {
        let mut h = hub();
        let out = h.key(KEY_SCROLLLOCK, 1);
        assert_eq!(
            out,
            vec![(A, Msg::Leave), (B, Msg::Enter { x: 960.0, y: 540.0 })]
        );
        h.key(KEY_SCROLLLOCK, 0);
        let out = h.key(KEY_SCROLLLOCK, 1);
        assert_eq!(
            out,
            vec![(B, Msg::Leave), (A, Msg::Enter { x: 960.0, y: 540.0 })]
        );
    }

    #[test]
    fn soltar_depois_de_trocar_nao_vai_ao_outro_e_repeat_nao_vai() {
        let mut h = hub();
        assert_eq!(
            h.key(KEY_A, 1),
            vec![(
                A,
                Msg::Key {
                    code: KEY_A,
                    pressed: true
                }
            )]
        );
        assert!(h.key(KEY_A, 2).is_empty());
        h.key(KEY_SCROLLLOCK, 1);
        assert!(h.key(KEY_A, 0).is_empty());
    }

    #[test]
    fn arrastando_nao_troca() {
        let mut h = hub();
        h.button(BTN_LEFT, true);
        for _ in 0..3000 {
            h.motion(1.0, 0.0);
        }
        assert_eq!(h.active(), Some(A));
    }

    #[test]
    fn cliente_do_foco_sai_e_o_foco_vai_ao_outro() {
        let mut h = hub();
        let out = h.set_client(A, None);
        assert_eq!(out, vec![(B, Msg::Enter { x: 960.0, y: 540.0 })]);
        assert!(h.set_client(B, None).is_empty());
        assert_eq!(h.active(), None);
    }

    #[test]
    fn movimento_rapido_anda_mais() {
        let mut h = hub();
        let out = h.motion(20.0, 0.0);
        let Some((_, Msg::Motion { x, .. })) = out.first() else {
            panic!()
        };
        assert!(*x > 960.0 + 20.0, "{x}");
    }

    #[test]
    fn ordem_configurada_vale_em_qualquer_ordem_de_conexao() {
        let mut h = Hub::new(KEY_SCROLLLOCK, vec!["esquerda".into(), "direita".into()]);
        h.set_client(B, Some(("direita", SCREEN)));
        h.set_client(3, Some(("outro", SCREEN)));
        h.set_client(A, Some(("Esquerda", SCREEN)));
        assert_eq!(h.ids(), vec![A, B, 3]);
    }
}
