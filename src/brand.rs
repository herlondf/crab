//! Identidade visual: o caranguejo de `assets/crab.svg` e os ícones da bandeja.
//!
//! Os ícones saem de `scripts/icons.sh` (RGBA cru, sem precisar decodificar nada aqui).

/// Como o Crab está, para o ícone e o texto da bandeja.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // alguns estados são só do cliente
pub enum Status {
    /// Abrindo (portal, rede).
    Starting,
    /// Servidor: escutando, sem cliente. `addr` é `IP:porta`.
    Waiting { addr: String },
    /// Cliente: procurando o servidor.
    Searching,
    /// Cliente: pausado pelo usuário.
    Paused,
    /// Pareamento esperando confirmação.
    Pairing { peer: String, code: String },
    /// Conectado ao outro lado.
    Connected { peer: String },
    /// Algo impede de seguir (recusado, erro de rede...).
    Problem(String),
}

impl Status {
    /// Texto curto para o menu e a dica da bandeja.
    pub fn text(&self) -> String {
        match self {
            Status::Starting => "Iniciando…".into(),
            Status::Waiting { addr } => format!("Esperando o Fedora em {addr}"),
            Status::Searching => "Procurando o servidor…".into(),
            Status::Paused => "Pausado".into(),
            Status::Pairing { peer, code } => format!("Pareando com {peer}: código {code}"),
            Status::Connected { peer } => format!("Conectado a {peer}"),
            Status::Problem(why) => why.clone(),
        }
    }

    pub fn icon(&self) -> Icon {
        match self {
            Status::Connected { .. } => Icon::On,
            Status::Pairing { .. } => Icon::Pair,
            _ => Icon::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    On,
    Off,
    Pair,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const SIZES: [u32; 5] = [16, 24, 32, 48, 64];

impl Icon {
    /// RGBA, `size` x `size`, para um dos [`SIZES`].
    pub fn rgba(self, size: u32) -> &'static [u8] {
        macro_rules! pick {
            ($state:literal) => {
                match size {
                    16 => include_bytes!(concat!("../assets/icons/", $state, "-16.rgba")),
                    24 => include_bytes!(concat!("../assets/icons/", $state, "-24.rgba")),
                    32 => include_bytes!(concat!("../assets/icons/", $state, "-32.rgba")),
                    48 => include_bytes!(concat!("../assets/icons/", $state, "-48.rgba")),
                    _ => include_bytes!(concat!("../assets/icons/", $state, "-64.rgba")),
                }
            };
        }
        match self {
            Icon::On => pick!("on"),
            Icon::Off => pick!("off"),
            Icon::Pair => pick!("pair"),
        }
    }
}

/// O SVG original, para notificações e para o tema de ícones.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const SVG: &[u8] = include_bytes!("../assets/crab.svg");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todo_icone_tem_o_tamanho_certo() {
        for icon in [Icon::On, Icon::Off, Icon::Pair] {
            for n in SIZES {
                assert_eq!(icon.rgba(n).len(), (n * n * 4) as usize, "{icon:?} {n}");
            }
        }
    }

    #[test]
    fn icone_segue_o_estado() {
        assert_eq!(Status::Connected { peer: "x".into() }.icon(), Icon::On);
        assert_eq!(Status::Searching.icon(), Icon::Off);
        assert_eq!(
            Status::Pairing {
                peer: "x".into(),
                code: "1".into()
            }
            .icon(),
            Icon::Pair
        );
    }
}
