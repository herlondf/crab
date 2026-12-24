//! Cliente no Windows: recebe o teclado e o mouse de um servidor (por exemplo, um
//! concentrador Linux sem tela) e os injeta com `SendInput`.
//!
//! Para alcançar programas abertos como administrador (ex.: Delphi), o cliente precisa rodar
//! elevado (a mesma tarefa agendada do servidor): o Windows não deixa um processo comum
//! injetar entrada numa janela elevada.

pub mod clipboard;
pub mod inject;
pub mod logon;
pub mod screen;
pub mod session;
pub mod tray;
