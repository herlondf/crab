//! Lado Fedora (Wayland): sessão do portal RemoteDesktop, injeção pelo EIS e clipboard.

/// O cliente é comum aos sistemas (`crate::client`); o nome antigo continua valendo aqui.
pub(crate) use crate::client;
pub mod clipboard;
pub mod inject;
pub mod portal;
pub mod screen;
pub mod tray;
