//! Ícone na bandeja do Windows: estado e configuração do servidor.
//!
//! O ícone e o menu vivem numa thread com laço de mensagens própria, como o Windows exige.
//! Um timer de 250 ms acorda o laço para olhar o estado do servidor e os cliques no menu.

use std::sync::Arc;

use anyhow::Result;
use tracing::{info, warn};
use tray_icon::{
    Icon as TrayImage, TrayIcon, TrayIconBuilder,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu},
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, SetTimer, TranslateMessage,
};

use super::Control;
use crate::{
    autostart,
    brand::{Icon, Status},
    config::{self, Peers, Side},
    tls,
};

const SIDES: [(Side, &str); 4] = [
    (Side::Left, "Esquerda"),
    (Side::Right, "Direita"),
    (Side::Top, "Em cima"),
    (Side::Bottom, "Embaixo"),
];

const KEYS: [&str; 7] = [
    "ScrollLock",
    "Pause",
    "PrintScreen",
    "Insert",
    "RightCtrl",
    "F13",
    "F24",
];

/// Inicia a bandeja numa thread própria.
pub fn spawn(control: Arc<Control>) -> Result<()> {
    std::thread::Builder::new()
        .name("crab-tray".into())
        .spawn(move || {
            if let Err(err) = run(control) {
                warn!("bandeja indisponível: {err:#}");
            }
        })?;
    Ok(())
}

struct Ui {
    tray: TrayIcon,
    status: MenuItem,
    sides: Vec<(Side, CheckMenuItem)>,
    keys: Vec<(String, CheckMenuItem)>,
    peers: Submenu,
    autostart: CheckMenuItem,
    update: MenuItem,
}

fn image(icon: Icon) -> Option<TrayImage> {
    TrayImage::from_rgba(icon.rgba(32).to_vec(), 32, 32).ok()
}

fn run(control: Arc<Control>) -> Result<()> {
    let side = control.side();
    let switch_key = control.switch_key();
    let mut status_rx = control.status();
    let status = status_rx.borrow_and_update().clone();

    let menu = Menu::new();
    let status_item = MenuItem::new(status.text(), false, None);

    let side_menu = Submenu::new("Lado do primeiro computador", true);
    let sides: Vec<_> = SIDES
        .iter()
        .map(|(s, label)| {
            let id = format!("side:{s:?}");
            (
                *s,
                CheckMenuItem::with_id(id, *label, true, *s == side, None),
            )
        })
        .collect();
    for (_, item) in &sides {
        side_menu.append(item)?;
    }

    let key_menu = Submenu::new("Tecla de troca", true);
    let keys: Vec<_> = KEYS
        .iter()
        .map(|k| {
            let checked = k.eq_ignore_ascii_case(&switch_key);
            (
                k.to_string(),
                CheckMenuItem::with_id(format!("key:{k}"), *k, true, checked, None),
            )
        })
        .collect();
    for (_, item) in &keys {
        key_menu.append(item)?;
    }

    let peers = Submenu::new("Computadores pareados", true);
    let autostart_item = CheckMenuItem::with_id(
        "autostart",
        "Iniciar com o Windows",
        true,
        autostart::is_enabled(),
        None,
    );
    let open_item = MenuItem::with_id("open", "Abrir o Crab", true, None);
    let send_item = MenuItem::with_id("send", "Enviar arquivos…", true, None);
    // Aparece com texto quando há versão nova; sem ela fica desabilitado.
    let update_item = MenuItem::with_id("update", "Procurar atualização", true, None);
    let log = MenuItem::with_id("log", "Abrir o log", true, None);
    let folder = MenuItem::with_id("folder", "Abrir a pasta de configuração", true, None);
    let quit = MenuItem::with_id("quit", "Sair do Crab", true, None);

    menu.append_items(&[
        &open_item,
        &update_item,
        &status_item,
        &send_item,
        &PredefinedMenuItem::separator(),
        &side_menu,
        &key_menu,
        &peers,
        &PredefinedMenuItem::separator(),
        &autostart_item,
        &log,
        &folder,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;

    let mut builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        // Clique esquerdo abre a janela; o direito, o menu.
        .with_menu_on_left_click(false)
        .with_tooltip(format!("Crab: {}", status.text()));
    if let Some(img) = image(status.icon()) {
        builder = builder.with_icon(img);
    }
    let tray = builder.build()?;

    let ui = Ui {
        tray,
        status: status_item,
        sides,
        keys,
        peers,
        autostart: autostart_item,
        update: update_item,
    };
    ui.fill_peers();

    // SAFETY: timer da thread (sem janela); o WM_TIMER chega no GetMessage abaixo.
    unsafe { SetTimer(None, 0, 250, None) };
    let mut msg = MSG::default();
    // SAFETY: laço de mensagens padrão desta thread.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if status_rx.has_changed().unwrap_or(false) {
            let status = status_rx.borrow_and_update().clone();
            ui.show(&status);
            ui.fill_peers();
        }
        while let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
            if let tray_icon::TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            } = event
            {
                crate::gui::spawn_window();
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            ui.handle(&control, event.id.0.as_str());
        }
        // A janela também muda essas opções: as marcas seguem o que está valendo.
        ui.sync_checks(&control);
        ui.sync_update();
        super::windows::guard_elevated_foreground();
    }
    Ok(())
}

impl Ui {
    fn show(&self, status: &Status) {
        self.status.set_text(status.text());
        let _ = self
            .tray
            .set_tooltip(Some(format!("Crab: {}", status.text())));
        let _ = self.tray.set_icon(image(status.icon()));
    }

    fn fill_peers(&self) {
        while self.peers.remove_at(0).is_some() {}
        let clients = Peers::load().map(|p| p.clients).unwrap_or_default();
        if clients.is_empty() {
            let _ = self.peers.append(&MenuItem::new("Nenhum", false, None));
            return;
        }
        for c in clients {
            let label = format!("Esquecer {} ({})", c.name, &tls::short(&c.fingerprint)[..8]);
            let item = MenuItem::with_id(format!("forget:{}", c.fingerprint), label, true, None);
            let _ = self.peers.append(&item);
        }
    }

    fn sync_update(&self) {
        let st = crate::update::state();
        let (text, enabled) = match (&st.available, &st.status) {
            (_, Some(status)) if !status.starts_with("A atualização falhou") => {
                (status.clone(), false)
            }
            (Some(v), _) => (format!("Atualizar para o Crab {v}"), true),
            (None, _) => match &st.note {
                Some(note) if note.starts_with("Procurando") => (note.clone(), false),
                _ => ("Procurar atualização".to_owned(), true),
            },
        };
        if self.update.text() != text {
            self.update.set_text(&text);
        }
        if self.update.is_enabled() != enabled {
            self.update.set_enabled(enabled);
        }
    }

    fn sync_checks(&self, control: &Control) {
        let side = control.side();
        for (s, item) in &self.sides {
            if item.is_checked() != (*s == side) {
                item.set_checked(*s == side);
            }
        }
        let key = control.switch_key();
        for (k, item) in &self.keys {
            let on = k.eq_ignore_ascii_case(&key);
            if item.is_checked() != on {
                item.set_checked(on);
            }
        }
    }

    fn handle(&self, control: &Control, id: &str) {
        if let Some(name) = id.strip_prefix("side:") {
            let Some((side, _)) = SIDES.iter().find(|(s, _)| format!("{s:?}") == name) else {
                return;
            };
            control.set_side(*side);
            self.sync_checks(control);
        } else if let Some(key) = id.strip_prefix("key:") {
            control.set_switch_key(key);
            self.sync_checks(control);
        } else if let Some(fp) = id.strip_prefix("forget:") {
            if let Err(err) = control.forget(fp) {
                warn!("não deu para esquecer: {err:#}");
            }
            self.fill_peers();
        } else {
            match id {
                "autostart" => {
                    let want = !autostart::is_enabled();
                    if let Err(err) = autostart::set_enabled(want) {
                        warn!("início automático: {err:#}");
                    }
                    self.autostart.set_checked(autostart::is_enabled());
                }
                "open" => crate::gui::spawn_window(),
                "send" => crate::files::spawn(crate::files::pick_and_send()),
                "update" => {
                    if crate::update::state().available.is_some() {
                        crate::update::start_update()
                    } else {
                        crate::update::check_now()
                    }
                }
                "log" => open_log(),
                "folder" => {
                    if let Ok(path) = config::config_path()
                        && let Some(dir) = path.parent()
                    {
                        let _ = std::fs::create_dir_all(dir);
                        open(dir);
                    }
                }
                "quit" => {
                    info!("saindo pela bandeja");
                    std::process::exit(0);
                }
                _ => {}
            }
        }
    }
}

fn open_log() {
    match config::log_dir() {
        Ok(dir) => {
            let log = dir.join("crab.log");
            if log.exists() {
                open(&log);
            } else {
                // Rodando num terminal: o log está nele.
                open(&dir);
            }
        }
        Err(err) => warn!("{err:#}"),
    }
}

fn open(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
}
