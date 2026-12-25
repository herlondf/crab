//! Foco do servidor sem tela (concentrador): o teclado e o mouse ligados nele vão sempre para
//! algum cliente.
//!
//! Os clientes ficam numa área só, como os monitores nas configurações de tela do sistema:
//! cada um com o canto de cima à esquerda numa posição (gravada pela janela de um cliente, em
//! `[server] posicoes`). Quem não tem posição vai à direita dos outros, na `[server] ordem` (os
//! nomes; `crab ordem`) e depois na ordem em que conectou. O cursor passa de um para outro onde
//! as telas se encostam, na mesma posição da área (como entre dois monitores); onde não
//! encostam, a borda é parede. A tecla de troca passa para o próximo (da esquerda para a
//! direita; do último volta ao primeiro). O mouse chega em movimento relativo (direto do
//! dispositivo), com uma aceleração leve.
//!
//! Como na [`super::focus::Focus`], cada tecla e botão lembra para quem foi: o soltar vai para
//! o mesmo cliente mesmo se o foco trocar no meio (os outros já soltaram tudo no `Leave`).

use std::collections::BTreeMap;

use crate::proto::{Msg, Rect};

pub type ClientId = u64;

/// O próprio servidor como destino (a tela dele, pelo teclado virtual do Linux): o cursor
/// entra nele como num cliente e as teclas vão para o terminal da tela dele.
pub const LOCAL: ClientId = u64::MAX - 1;

/// Aceleração do mouse, como a do sistema: o ganho vem da velocidade da mão (contagens do
/// mouse por milissegundo), suavizada no tempo. Calcular o ganho por leitura, sem suavizar,
/// fazia o cursor andar aos trancos (num círculo, cada leitura tem uma contagem um pouco
/// diferente e o ganho pulava).
///
/// Abaixo de `ACCEL_FROM` o ganho é 1 (pixel por pixel); acima, sobe `ACCEL` por contagem/ms,
/// até `MAX_GAIN`.
const ACCEL_FROM: f64 = 0.4;
const ACCEL: f64 = 0.6;
const MAX_GAIN: f64 = 3.0;
/// Constante de tempo da suavização da velocidade.
const SMOOTH_MS: f64 = 40.0;
/// Intervalo usado quando não há horário (testes) e o limite de uma leitura para outra (o mouse
/// parou: a velocidade recomeça).
const DEFAULT_DT_MS: f64 = 8.0;
const STOPPED_MS: f64 = 100.0;

#[derive(Debug, Clone)]
struct Slot {
    id: ClientId,
    name: String,
    /// As telas do cliente, nas coordenadas dele.
    screen: Rect,
    /// Posição na ordem configurada (`usize::MAX`: fora dela, vai para o fim).
    rank: usize,
    /// Canto de cima à esquerda na área de todos.
    at: (i32, i32),
}

impl Slot {
    /// O retângulo do cliente na área de todos.
    fn area(&self) -> Rect {
        Rect {
            x: self.at.0,
            y: self.at.1,
            width: self.screen.width,
            height: self.screen.height,
        }
    }
}

pub struct Hub {
    switch_key: u32,
    /// Nomes dos clientes, da esquerda para a direita (para quem não tem posição).
    order: Vec<String>,
    /// Posições gravadas, pelo nome.
    fixed: BTreeMap<String, [i32; 2]>,
    /// Pela ordem (`rank`) e, entre iguais, pela chegada.
    clients: Vec<Slot>,
    active: Option<ClientId>,
    cursor: (f64, f64),
    /// Velocidade suavizada (contagens/ms) e o horário da última leitura (ms).
    velocity: f64,
    last_motion_ms: Option<f64>,
    keys: BTreeMap<u32, ClientId>,
    buttons: BTreeMap<u32, ClientId>,
}

/// Mensagens para os clientes, cada uma com o destino.
pub type Out = Vec<(ClientId, Msg)>;

fn contains(r: Rect, x: f64, y: f64) -> bool {
    x >= r.x as f64 && x < r.right() as f64 && y >= r.y as f64 && y < r.bottom() as f64
}

impl Hub {
    pub fn new(switch_key: u32, order: Vec<String>, fixed: BTreeMap<String, [i32; 2]>) -> Self {
        Self {
            switch_key,
            order,
            fixed,
            clients: Vec::new(),
            active: None,
            cursor: (0.0, 0.0),
            velocity: 0.0,
            last_motion_ms: None,
            keys: BTreeMap::new(),
            buttons: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    pub fn active(&self) -> Option<ClientId> {
        self.active
    }

    /// O nome do cliente com o foco.
    pub fn active_name(&self) -> Option<String> {
        self.active
            .and_then(|a| self.slot(a))
            .map(|s| s.name.clone())
    }

    /// Os clientes conectados.
    pub fn ids(&self) -> Vec<ClientId> {
        self.clients
            .iter()
            .map(|c| c.id)
            .filter(|&id| id != LOCAL)
            .collect()
    }

    /// Há algum cliente de verdade (o próprio servidor não conta).
    pub fn has_clients(&self) -> bool {
        self.clients.iter().any(|c| c.id != LOCAL)
    }

    /// Põe o próprio servidor no mapa (com a tela dele), para digitar nele.
    pub fn set_local(&mut self, name: &str, screen: Rect) {
        self.clients.retain(|s| s.id != LOCAL);
        self.clients.push(Slot {
            id: LOCAL,
            name: name.to_owned(),
            screen,
            rank: usize::MAX,
            at: (0, 0),
        });
        self.relayout();
    }

    /// Os clientes conectados e onde estão na área (nome, retângulo).
    pub fn placed(&self) -> Vec<(String, Rect)> {
        self.clients
            .iter()
            .map(|s| (s.name.clone(), s.area()))
            .collect()
    }

    pub fn set_switch_key(&mut self, key: u32) {
        self.switch_key = key;
    }

    /// Posições novas (da janela de um cliente).
    pub fn set_positions(&mut self, fixed: BTreeMap<String, [i32; 2]>) {
        self.fixed = fixed;
        self.relayout();
    }

    /// Recalcula onde cada cliente fica: os com posição gravada nela; os outros à direita.
    fn relayout(&mut self) {
        let mut right: Option<i32> = None;
        for s in &mut self.clients {
            if let Some(&[x, y]) = self.fixed.get(&s.name) {
                s.at = (x, y);
                let r = x + s.screen.width as i32;
                right = Some(right.map_or(r, |old| old.max(r)));
            }
        }
        let mut x = right.unwrap_or(0);
        for s in &mut self.clients {
            if s.id != LOCAL && !self.fixed.contains_key(&s.name) {
                s.at = (x, 0);
                x += s.screen.width as i32;
            }
        }
        // O próprio servidor, sem posição gravada: à esquerda de todos.
        let left = self
            .clients
            .iter()
            .filter(|s| s.id != LOCAL)
            .map(|s| s.at.0)
            .min()
            .unwrap_or(0);
        for s in &mut self.clients {
            if s.id == LOCAL && !self.fixed.contains_key(&s.name) {
                s.at = (left - s.screen.width as i32, 0);
            }
        }
    }

    fn slot(&self, id: ClientId) -> Option<&Slot> {
        self.clients.iter().find(|s| s.id == id)
    }

    fn index(&self, id: ClientId) -> Option<usize> {
        self.clients.iter().position(|s| s.id == id)
    }

    /// Um cliente conectou (`Some`, com o nome e a tela) ou saiu (`None`). O primeiro a chegar
    /// ganha o foco; se o do foco sai, o foco vai para outro.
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
                        self.clients.insert(
                            at,
                            Slot {
                                id,
                                name: name.to_owned(),
                                screen,
                                rank,
                                at: (0, 0),
                            },
                        );
                    }
                }
                self.relayout();
                if self.active.is_none() {
                    return self.enter_center(id);
                }
                Vec::new()
            }
            None => {
                self.clients.retain(|s| s.id != id);
                self.relayout();
                self.keys.retain(|_, c| *c != id);
                self.buttons.retain(|_, c| *c != id);
                if self.active == Some(id) || !self.has_clients() {
                    // Saindo do próprio servidor: solta as teclas do teclado virtual.
                    let was_local = self.active == Some(LOCAL);
                    self.active = None;
                    if was_local && !self.has_clients() {
                        return vec![(LOCAL, Msg::Leave)];
                    }
                    if let Some(next) = self.clients.iter().find(|s| s.id != LOCAL).map(|s| s.id) {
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
            // Os clientes repetem sozinhos; o terminal do próprio servidor (teclado virtual)
            // recebe a repetição do teclado físico.
            return match self.active {
                Some(LOCAL) if self.keys.get(&code) == Some(&LOCAL) => {
                    vec![(
                        LOCAL,
                        Msg::Key {
                            code,
                            pressed: true,
                        },
                    )]
                }
                _ => Vec::new(),
            };
        }
        let pressed = value == 1;
        if code == self.switch_key {
            if pressed && self.clients.len() > 1 {
                // Da esquerda para a direita (e de cima para baixo).
                let mut seq: Vec<&Slot> = self.clients.iter().collect();
                seq.sort_by_key(|s| (s.at.0, s.at.1));
                let next = self
                    .active
                    .and_then(|a| seq.iter().position(|s| s.id == a))
                    .map_or(0, |i| (i + 1) % seq.len());
                let id = seq[next].id;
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

    /// Movimento relativo do mouse (contagens do dispositivo), sem horário (testes): como se as
    /// leituras viessem a cada 8 ms.
    #[cfg(test)]
    pub fn motion(&mut self, dx: f64, dy: f64) -> Out {
        let t = self.last_motion_ms.unwrap_or(0.0) + DEFAULT_DT_MS;
        self.motion_at(dx, dy, t)
    }

    /// O ganho para este movimento, pela velocidade suavizada.
    fn gain(&mut self, dx: f64, dy: f64, t_ms: f64) -> f64 {
        let dt = self
            .last_motion_ms
            .map_or(DEFAULT_DT_MS, |last| t_ms - last)
            .clamp(0.5, STOPPED_MS * 10.0);
        self.last_motion_ms = Some(t_ms);
        let v = dx.hypot(dy) / dt.max(DEFAULT_DT_MS / 4.0);
        if dt >= STOPPED_MS {
            // Parado e voltando a mexer: começa da velocidade de agora.
            self.velocity = dx.hypot(dy) / DEFAULT_DT_MS;
        } else {
            let a = 1.0 - (-dt / SMOOTH_MS).exp();
            self.velocity += a * (v - self.velocity);
        }
        (1.0 + ACCEL * (self.velocity - ACCEL_FROM).max(0.0)).min(MAX_GAIN)
    }

    /// Movimento relativo do mouse (contagens do dispositivo), com o horário da leitura (ms).
    pub fn motion_at(&mut self, dx: f64, dy: f64, t_ms: f64) -> Out {
        let Some(active) = self.active else {
            return Vec::new();
        };
        let Some(i) = self.index(active) else {
            return Vec::new();
        };
        let gain = self.gain(dx, dy, t_ms);
        let me = &self.clients[i];
        let c = me.screen;
        let nx = self.cursor.0 + dx * gain;
        let ny = self.cursor.1 + dy * gain;
        // Arrastando algo: não troca de computador.
        let dragging = self.buttons.values().any(|&c| c == active);
        if !contains(c, nx, ny) && !dragging {
            // O mesmo ponto na área de todos: caiu na tela de outro?
            let gx = me.at.0 as f64 + (nx - c.x as f64);
            let gy = me.at.1 as f64 + (ny - c.y as f64);
            let found = self
                .clients
                .iter()
                .find(|s| s.id != active && contains(s.area(), gx, gy))
                .map(|s| {
                    let t = s.screen;
                    let x =
                        (t.x as f64 + gx - s.at.0 as f64).clamp(t.x as f64, (t.right() - 1) as f64);
                    let y = (t.y as f64 + gy - s.at.1 as f64)
                        .clamp(t.y as f64, (t.bottom() - 1) as f64);
                    (s.id, x, y)
                });
            if let Some((id, x, y)) = found {
                return self.enter(id, x, y);
            }
        }
        let x = nx.clamp(c.x as f64, (c.right() - 1) as f64);
        let y = ny.clamp(c.y as f64, (c.bottom() - 1) as f64);
        if (x, y) == self.cursor {
            return Vec::new();
        }
        self.cursor = (x, y);
        vec![(active, Msg::Motion { x, y })]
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
        let mut h = Hub::new(KEY_SCROLLLOCK, Vec::new(), BTreeMap::new());
        h.set_client(A, Some(("x", SCREEN)));
        h.set_client(B, Some(("x", SCREEN)));
        h
    }

    #[test]
    fn primeiro_a_chegar_ganha_o_foco_no_meio() {
        let mut h = Hub::new(KEY_SCROLLLOCK, Vec::new(), BTreeMap::new());
        let out = h.set_client(A, Some(("x", SCREEN)));
        assert_eq!(out, vec![(A, Msg::Enter { x: 960.0, y: 540.0 })]);
        assert_eq!(h.active(), Some(A));
    }

    #[test]
    fn borda_direita_passa_ao_proximo_no_mesmo_ponto() {
        let mut h = hub();
        // Vai até a borda direita de A devagar (sem aceleração: 1 por 1).
        for _ in 0..959 {
            h.motion(1.0, 0.0);
        }
        let out = h.motion(1.0, 0.0);
        assert_eq!(
            out,
            vec![(A, Msg::Leave), (B, Msg::Enter { x: 0.0, y: 540.0 })]
        );
        // E volta pela esquerda de B.
        let out = h.motion(-1.0, 0.0);
        assert_eq!(
            out,
            vec![
                (B, Msg::Leave),
                (
                    A,
                    Msg::Enter {
                        x: 1919.0,
                        y: 540.0
                    }
                )
            ]
        );
    }

    #[test]
    fn posicao_gravada_embaixo_e_parede_onde_nao_encosta() {
        // B embaixo de A, deslocado para a direita (metade encostando).
        let fixed = BTreeMap::from([("a".to_owned(), [0, 0]), ("b".to_owned(), [960, 1080])]);
        let mut h = Hub::new(KEY_SCROLLLOCK, Vec::new(), fixed);
        h.set_client(A, Some(("a", SCREEN)));
        h.set_client(B, Some(("b", SCREEN)));
        // Do meio de A (x=960) para baixo: cai em B, na borda de cima, x=0.
        for _ in 0..539 {
            h.motion(0.0, 1.0);
        }
        let out = h.motion(0.0, 1.0);
        assert_eq!(
            out,
            vec![(A, Msg::Leave), (B, Msg::Enter { x: 0.0, y: 0.0 })]
        );
        // Volta para A e vai para a esquerda, onde B não encosta: parede.
        h.motion(0.0, -1.0);
        assert_eq!(h.active(), Some(A));
        for _ in 0..1000 {
            h.motion(-1.0, 0.0);
        }
        // Embaixo da metade esquerda de A não há ninguém: o cursor fica na borda.
        for _ in 0..10 {
            assert!(h.motion(0.0, 1.0).is_empty());
        }
        assert_eq!(h.active(), Some(A));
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
    fn ganho_suave_com_velocidade_constante() {
        // Um círculo na mão: a contagem de cada leitura varia (7, 9, 7, 9...), mas a velocidade
        // é a mesma; o ganho não pode pular de uma leitura para outra.
        let mut h = Hub::new(KEY_SCROLLLOCK, Vec::new(), BTreeMap::new());
        let mut gains = Vec::new();
        for i in 0..60 {
            let d = if i % 2 == 0 { 7.0 } else { 9.0 };
            gains.push(h.gain(d, 0.0, i as f64 * 8.0));
        }
        let tail = &gains[30..];
        let (min, max) = tail
            .iter()
            .fold((f64::MAX, f64::MIN), |(a, b), &g| (a.min(g), b.max(g)));
        assert!(max - min < 0.12, "ganho pulando: {min:.2}..{max:.2}");
        assert!(min > 1.2, "acelera um movimento rápido: {min:.2}");
    }

    #[test]
    fn devagar_anda_pixel_por_pixel() {
        let mut h = Hub::new(KEY_SCROLLLOCK, Vec::new(), BTreeMap::new());
        for i in 0..50 {
            assert_eq!(h.gain(1.0, 0.0, i as f64 * 8.0), 1.0);
        }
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
        let mut h = Hub::new(
            KEY_SCROLLLOCK,
            vec!["esquerda".into(), "direita".into()],
            BTreeMap::new(),
        );
        h.set_client(B, Some(("direita", SCREEN)));
        h.set_client(3, Some(("outro", SCREEN)));
        h.set_client(A, Some(("Esquerda", SCREEN)));
        assert_eq!(h.ids(), vec![A, B, 3]);
    }

    #[test]
    fn servidor_a_esquerda_recebe_teclas_e_repeticao() {
        let mut h = hub();
        h.set_local("dell", SCREEN);
        // Sem posição: à esquerda de A. Da borda esquerda de A entra no servidor.
        for _ in 0..1000 {
            if h.active() == Some(LOCAL) {
                break;
            }
            h.motion(-1.0, 0.0);
        }
        assert_eq!(h.active(), Some(LOCAL));
        assert_eq!(
            h.key(KEY_A, 1),
            vec![(
                LOCAL,
                Msg::Key {
                    code: KEY_A,
                    pressed: true
                }
            )]
        );
        assert_eq!(
            h.key(KEY_A, 2),
            vec![(
                LOCAL,
                Msg::Key {
                    code: KEY_A,
                    pressed: true
                }
            )]
        );
        assert_eq!(
            h.key(KEY_A, 0),
            vec![(
                LOCAL,
                Msg::Key {
                    code: KEY_A,
                    pressed: false
                }
            )]
        );
        // O próprio servidor não conta como cliente (nem para o clipboard).
        assert!(!h.ids().contains(&LOCAL));
        h.set_client(A, None);
        h.set_client(B, None);
        assert!(!h.has_clients());
    }
}
