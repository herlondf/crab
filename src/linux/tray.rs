//! Ícone na bandeja do Fedora (StatusNotifierItem, nativo do KDE; o GNOME precisa da extensão
//! AppIndicator). Mostra o estado e deixa pausar, esquecer o servidor e ligar o início com a
//! sessão.

use std::sync::Arc;

use ksni::{
    TrayMethods,
    menu::{CheckmarkItem, MenuItem, StandardItem},
};
use tokio::sync::mpsc;
use tracing::warn;

use super::client::Control;
use crate::{
    autostart,
    brand::{self, Status},
    config::{self, Peers},
};

enum Action {
    Open,
    SendFiles,
    Update,
    CheckUpdate,
    TogglePause,
    Forget,
    ToggleAutostart,
    OpenLog,
    Quit,
}

struct Tray {
    status: Status,
    paused: bool,
    /// Nome do servidor pareado.
    paired: Option<String>,
    /// `None`: serviço não instalado.
    autostart: Option<bool>,
    update: crate::update::UpdateState,
    actions: mpsc::UnboundedSender<Action>,
}

/// O SVG do caranguejo em disco, para notificações (`notify-send --icon=caminho`).
pub fn icon_path() -> Option<String> {
    let path = config::data_dir().ok()?.join("crab.svg");
    if !path.exists() {
        std::fs::write(&path, brand::SVG).ok()?;
    }
    Some(path.to_string_lossy().into_owned())
}

fn pixmaps(icon: brand::Icon) -> Vec<ksni::Icon> {
    brand::SIZES
        .iter()
        .map(|&n| {
            let mut data = icon.rgba(n).to_vec();
            for px in data.as_chunks_mut::<4>().0 {
                px.rotate_right(1); // RGBA -> ARGB
            }
            ksni::Icon {
                width: n as i32,
                height: n as i32,
                data,
            }
        })
        .collect()
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "crab".into()
    }

    fn title(&self) -> String {
        "Crab".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Hardware
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.actions.send(Action::Open);
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        pixmaps(self.status.icon())
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Crab".into(),
            description: self.status.text(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let send = |action: fn() -> Action| -> Box<dyn Fn(&mut Self) + Send> {
            Box::new(move |t: &mut Self| {
                let _ = t.actions.send(action());
            })
        };
        let mut items: Vec<MenuItem<Self>> = vec![
            StandardItem {
                label: "Abrir o Crab".into(),
                icon_name: "crab".into(),
                activate: send(|| Action::Open),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: self.status.text(),
                enabled: false,
                ..Default::default()
            }
            .into(),
        ];
        match (&self.update.available, &self.update.status) {
            (_, Some(status)) if !status.starts_with("A atualização falhou") => items.push(
                StandardItem {
                    label: status.clone(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            ),
            (Some(v), _) => items.push(
                StandardItem {
                    label: format!("Atualizar para o Crab {v}"),
                    icon_name: "system-software-update".into(),
                    activate: send(|| Action::Update),
                    ..Default::default()
                }
                .into(),
            ),
            _ => items.push(
                StandardItem {
                    label: "Procurar atualização".into(),
                    icon_name: "system-software-update".into(),
                    activate: send(|| Action::CheckUpdate),
                    ..Default::default()
                }
                .into(),
            ),
        }
        items.push(
            StandardItem {
                label: "Enviar arquivos…".into(),
                icon_name: "document-send".into(),
                enabled: crate::files::peer_supports(),
                activate: send(|| Action::SendFiles),
                ..Default::default()
            }
            .into(),
        );
        items.extend([
            MenuItem::Separator,
            CheckmarkItem {
                label: "Pausar".into(),
                checked: self.paused,
                activate: send(|| Action::TogglePause),
                ..Default::default()
            }
            .into(),
        ]);
        items.push(
            StandardItem {
                label: match &self.paired {
                    Some(name) => format!("Esquecer o servidor {name}"),
                    None => "Nenhum servidor pareado".into(),
                },
                enabled: self.paired.is_some(),
                activate: send(|| Action::Forget),
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);
        items.push(match self.autostart {
            Some(on) => CheckmarkItem {
                label: "Iniciar com a sessão".into(),
                checked: on,
                activate: send(|| Action::ToggleAutostart),
                ..Default::default()
            }
            .into(),
            None => StandardItem {
                label: "Iniciar com a sessão: rode crab install".into(),
                enabled: false,
                ..Default::default()
            }
            .into(),
        });
        items.push(
            StandardItem {
                label: "Abrir o log".into(),
                icon_name: "text-x-log".into(),
                activate: send(|| Action::OpenLog),
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Sair do Crab".into(),
                icon_name: "application-exit".into(),
                activate: send(|| Action::Quit),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

fn paired_name() -> Option<String> {
    Peers::load().ok()?.server.map(|s| s.name)
}

/// Rodando como serviço do systemd?
pub fn under_systemd() -> bool {
    std::env::var_os("INVOCATION_ID").is_some()
}

/// Inicia a bandeja. Sem bandeja no ambiente (GNOME sem a extensão), segue sem ela.
pub async fn spawn(control: Arc<Control>) {
    let (tx, mut actions) = mpsc::unbounded_channel();
    let tray = Tray {
        status: control.status.borrow().clone(),
        paused: *control.paused.borrow(),
        paired: paired_name(),
        autostart: autostart::is_enabled(),
        update: crate::update::state(),
        actions: tx,
    };
    let handle = match tray.spawn().await {
        Ok(handle) => handle,
        Err(err) => {
            warn!("sem ícone na bandeja: {err}");
            return;
        }
    };

    let mut status = control.status.subscribe();
    let mut refresh = tokio::time::interval(std::time::Duration::from_secs(5));
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = refresh.tick() => {
                    let up = crate::update::state();
                    handle.update(|t| if t.update != up { t.update = up; }).await;
                }
                changed = status.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let s = status.borrow_and_update().clone();
                    let paired = paired_name();
                    handle.update(|t| {
                        t.status = s;
                        t.paired = paired;
                    }).await;
                }
                Some(action) = actions.recv() => match action {
                    Action::Open => crate::gui::spawn_window(),
                    Action::SendFiles => crate::files::spawn(crate::files::pick_and_send()),
                    Action::Update => crate::update::start_update(),
                    Action::CheckUpdate => crate::update::check_now(),
                    Action::TogglePause => {
                        let now = !*control.paused.borrow();
                        control.paused.send_replace(now);
                        handle.update(|t| t.paused = now).await;
                    }
                    Action::Forget => {
                        control.forget_server();
                        handle.update(|t| t.paired = None).await;
                    }
                    Action::ToggleAutostart => {
                        if let Some(on) = autostart::is_enabled()
                            && let Err(err) = autostart::set_enabled(!on)
                        {
                            warn!("início automático: {err:#}");
                        }
                        let now = autostart::is_enabled();
                        handle.update(|t| t.autostart = now).await;
                    }
                    Action::OpenLog => open_log(),
                    Action::Quit => control.quit(),
                },
            }
        }
    });
}

/// Abre um terminal com o log do serviço.
fn open_log() {
    if !under_systemd() {
        super::client::notify(
            "Crab",
            "O log está no terminal onde o `crab client` está rodando.",
        );
        return;
    }
    let cmd = "journalctl --user -u crab -f -n 200";
    let terminals: [(&str, &[&str]); 5] = [
        ("xdg-terminal-exec", &[]),
        ("konsole", &["-e"]),
        ("kgx", &["--"]),
        ("gnome-terminal", &["--"]),
        ("xterm", &["-e"]),
    ];
    for (term, args) in terminals {
        let ok = std::process::Command::new(term)
            .args(args)
            .args(["sh", "-c", cmd])
            .spawn()
            .is_ok();
        if ok {
            return;
        }
    }
    warn!("nenhum terminal achado para abrir o log");
}
