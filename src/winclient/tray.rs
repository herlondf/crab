//! Ícone na bandeja do Windows para o cliente: o estado da conexão e o básico (abrir a janela,
//! pausar, atualizar, sair). Fechar a janela não fecha o Crab: ele continua aqui.
//!
//! Como a bandeja do servidor, vive numa thread com laço de mensagens própria e um timer de
//! 250 ms que acorda o laço para olhar o estado e os cliques no menu.

use std::sync::Arc;

use anyhow::Result;
use tracing::{info, warn};
use tray_icon::{
    Icon as TrayImage, TrayIcon, TrayIconBuilder,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, SetTimer, TranslateMessage,
};

use crate::{
    autostart,
    brand::{Icon, Status},
    client::Control,
    config,
};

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

fn image(icon: Icon) -> Option<TrayImage> {
    TrayImage::from_rgba(icon.rgba(32).to_vec(), 32, 32).ok()
}

struct Ui {
    tray: TrayIcon,
    status: MenuItem,
    paused: CheckMenuItem,
    autostart: CheckMenuItem,
    update: MenuItem,
}

fn run(control: Arc<Control>) -> Result<()> {
    let mut status_rx = control.status.subscribe();
    let status = status_rx.borrow_and_update().clone();

    let menu = Menu::new();
    let open_item = MenuItem::with_id("open", "Abrir o Crab", true, None);
    let update_item = MenuItem::with_id("update", "Procurar atualização", true, None);
    let status_item = MenuItem::new(status.text(), false, None);
    let paused_item = CheckMenuItem::with_id(
        "pause",
        "Pausar (o teclado e o mouse do servidor não chegam aqui)",
        true,
        *control.paused.borrow(),
        None,
    );
    let autostart_item = CheckMenuItem::with_id(
        "autostart",
        "Iniciar com o Windows",
        true,
        autostart::enabled_cached().unwrap_or(false),
        None,
    );
    let log = MenuItem::with_id("log", "Abrir o log", true, None);
    let quit = MenuItem::with_id("quit", "Sair do Crab", true, None);
    menu.append_items(&[
        &open_item,
        &update_item,
        &status_item,
        &PredefinedMenuItem::separator(),
        &paused_item,
        &autostart_item,
        &log,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;

    let mut builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        // Clique esquerdo abre a janela; o direito, o menu.
        .with_menu_on_left_click(false)
        .with_tooltip(tooltip(&status));
    if let Some(img) = image(status.icon()) {
        builder = builder.with_icon(img);
    }
    let ui = Ui {
        tray: builder.build()?,
        status: status_item,
        paused: paused_item,
        autostart: autostart_item,
        update: update_item,
    };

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
        ui.sync(&control);
    }
    Ok(())
}

fn tooltip(status: &Status) -> String {
    format!("Crab (cliente): {}", status.text())
}

impl Ui {
    fn show(&self, status: &Status) {
        self.status.set_text(status.text());
        let _ = self.tray.set_tooltip(Some(tooltip(status)));
        let _ = self.tray.set_icon(image(status.icon()));
    }

    fn sync(&self, control: &Control) {
        let paused = *control.paused.borrow();
        if self.paused.is_checked() != paused {
            self.paused.set_checked(paused);
        }
        if let Some(on) = autostart::enabled_cached()
            && self.autostart.is_checked() != on
        {
            self.autostart.set_checked(on);
        }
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

    fn handle(&self, control: &Control, id: &str) {
        match id {
            "open" => crate::gui::spawn_window(),
            "pause" => {
                let now = !*control.paused.borrow();
                control.paused.send_replace(now);
                self.paused.set_checked(now);
            }
            "autostart" => {
                let want = !self.autostart.is_checked();
                if let Err(err) = autostart::set_enabled(want) {
                    warn!("início automático: {err:#}");
                }
                self.autostart.set_checked(want);
            }
            "update" => {
                if crate::update::state().available.is_some() {
                    crate::update::start_update()
                } else {
                    crate::update::check_now()
                }
            }
            "log" => {
                if let Ok(dir) = config::log_dir() {
                    let log = dir.join("crab.log");
                    let target = if log.exists() { log } else { dir };
                    let _ = std::process::Command::new("explorer.exe")
                        .arg(target)
                        .spawn();
                }
            }
            "quit" => {
                info!("saindo pela bandeja");
                control.quit();
            }
            _ => {}
        }
    }
}
