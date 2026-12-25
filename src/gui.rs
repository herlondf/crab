//! A janela do Crab (`crab gui`), no espírito da do Deskflow.
//!
//! É um processo à parte que conversa com o serviço pelo canal local ([`crate::ipc`]): abre e
//! fecha à vontade sem mexer na conexão. Uma thread cuida do canal (e reconecta sozinha);
//! a interface só lê o [`Model`] e manda [`Cmd`].

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect as ERect, RichText,
    Sense, Stroke, StrokeKind, TextureHandle, Vec2,
};
use tokio::sync::mpsc;

use crate::{
    brand::{Icon, Status},
    config::Side,
    ipc::{self, Cmd, Event, Role, State},
    proto::{Rect, read_frame, write_frame},
    server::Place,
};

const RED: Color32 = Color32::from_rgb(0xDE, 0x51, 0x53);
const RED_LIGHT: Color32 = Color32::from_rgb(0xFC, 0x5B, 0x5D);
const GREEN: Color32 = Color32::from_rgb(0x3F, 0xB9, 0x50);
const AMBER: Color32 = Color32::from_rgb(0xF5, 0xA6, 0x23);
const GRAY: Color32 = Color32::from_rgb(0x8B, 0x94, 0x9E);
const LOG_KEEP: usize = 2000;

const KEYS: [&str; 7] = [
    "ScrollLock",
    "Pause",
    "PrintScreen",
    "Insert",
    "RightCtrl",
    "F13",
    "F24",
];

#[derive(Default)]
struct Model {
    connected: bool,
    state: Option<State>,
    log: VecDeque<String>,
}

pub fn run() -> Result<()> {
    // Uma janela só: se já houver uma, ela vem para a frente e esta sai.
    if !first_window() {
        return Ok(());
    }
    let model = Arc::new(Mutex::new(Model::default()));
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::default();

    {
        let model = model.clone();
        let ctx_slot = ctx_slot.clone();
        std::thread::Builder::new()
            .name("crab-gui-ipc".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                rt.block_on(channel(model, cmd_rx, ctx_slot));
            })?;
    }

    let icon = egui::IconData {
        rgba: Icon::On.rgba(64).to_vec(),
        width: 64,
        height: 64,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Crab")
            .with_app_id("crab")
            .with_inner_size([820.0, 660.0])
            .with_min_inner_size([620.0, 480.0])
            .with_icon(Arc::new(icon)),
        ..Default::default()
    };
    eframe::run_native(
        "Crab",
        options,
        Box::new(move |cc| {
            *ctx_slot.lock().unwrap() = Some(cc.egui_ctx.clone());
            style(&cc.egui_ctx);
            Ok(Box::new(App::new(&cc.egui_ctx, model, cmd_tx)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("não deu para abrir a janela: {e}"))
}

/// Mantém a conexão com o serviço e põe o que chega no modelo.
async fn channel(
    model: Arc<Mutex<Model>>,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
    ctx_slot: Arc<Mutex<Option<egui::Context>>>,
) {
    let repaint = || {
        if let Some(ctx) = ctx_slot.lock().unwrap().as_ref() {
            ctx.request_repaint();
        }
    };
    loop {
        let Ok(stream) = ipc::connect().await else {
            model.lock().unwrap().connected = false;
            repaint();
            // Comandos feitos sem conexão não valem.
            while cmds.try_recv().is_ok() {}
            tokio::time::sleep(Duration::from_millis(800)).await;
            continue;
        };
        let (mut rd, mut wr) = tokio::io::split(stream);
        {
            let mut m = model.lock().unwrap();
            m.connected = true;
            m.log.clear();
        }
        repaint();

        let (ev_tx, mut events) = mpsc::unbounded_channel();
        let reader = tokio::spawn(async move {
            while let Ok(Some(ev)) = read_frame::<_, Event>(&mut rd).await {
                if ev_tx.send(ev).is_err() {
                    break;
                }
            }
        });
        loop {
            tokio::select! {
                ev = events.recv() => match ev {
                    Some(Event::State(s)) => {
                        model.lock().unwrap().state = Some(*s);
                        repaint();
                    }
                    Some(Event::Closing) => std::process::exit(0),
                    Some(Event::Frame(_)) => {} // só a janela da tela pede quadros
                    Some(Event::Log(lines)) => {
                        let mut m = model.lock().unwrap();
                        for l in lines {
                            if m.log.len() == LOG_KEEP {
                                m.log.pop_front();
                            }
                            m.log.push_back(l);
                        }
                        drop(m);
                        repaint();
                    }
                    None => break,
                },
                cmd = cmds.recv() => match cmd {
                    Some(cmd) => {
                        if write_frame(&mut wr, &cmd).await.is_err() {
                            break;
                        }
                    }
                    None => return,
                },
            }
        }
        reader.abort();
        model.lock().unwrap().connected = false;
        repaint();
    }
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::System);
    ctx.all_styles_mut(|s| {
        s.visuals.selection.bg_fill = RED;
        s.visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        s.visuals.hyperlink_color = RED_LIGHT;
        s.spacing.item_spacing = Vec2::new(8.0, 7.0);
        s.spacing.button_padding = Vec2::new(10.0, 5.0);
        s.visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);
        s.visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
        s.visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
        s.visuals.widgets.active.corner_radius = CornerRadius::same(6);
    });
}

struct App {
    model: Arc<Mutex<Model>>,
    cmds: mpsc::UnboundedSender<Cmd>,
    icons: [TextureHandle; 3],
    /// Campo "endereço fixo" do cliente enquanto o usuário edita.
    server_edit: Option<String>,
    log_filter: String,
    /// Computador sendo arrastado no editor de disposição (impressão digital e posição).
    dragging: Option<Drag>,
    /// Servidor sem tela: o computador sendo arrastado (nome e posição na área, em pixels).
    hub_drag: Option<(String, (f32, f32))>,
    confirm_quit: bool,
    /// Windows: quando o ícone foi posto na janela (é reposto de tempos em tempos).
    #[cfg(windows)]
    icon_set: Option<std::time::Instant>,
}

/// Windows: mutex nomeado (e traz a janela aberta para a frente). Linux: trava num arquivo.
#[cfg(windows)]
fn first_window() -> bool {
    crate::winui::first_window()
}

#[cfg(not(windows))]
fn first_window() -> bool {
    use std::os::fd::AsRawFd;
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("crab-gui.lock"))
    else {
        return true;
    };
    // SAFETY: flock num fd aberto; a trava some quando o processo sai.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if locked {
        std::mem::forget(file); // segura a trava até o fim
    } else {
        tracing::info!("a janela do Crab já está aberta");
    }
    locked
}

impl App {
    fn new(
        ctx: &egui::Context,
        model: Arc<Mutex<Model>>,
        cmds: mpsc::UnboundedSender<Cmd>,
    ) -> Self {
        let tex = |icon: Icon, name: &str| {
            let image = egui::ColorImage::from_rgba_unmultiplied([64, 64], icon.rgba(64));
            ctx.load_texture(name, image, egui::TextureOptions::LINEAR)
        };
        Self {
            model,
            cmds,
            icons: [
                tex(Icon::On, "crab-on"),
                tex(Icon::Off, "crab-off"),
                tex(Icon::Pair, "crab-pair"),
            ],
            server_edit: None,
            log_filter: String::new(),
            dragging: None,
            hub_drag: None,
            confirm_quit: false,
            #[cfg(windows)]
            icon_set: None,
        }
    }

    fn send(&self, cmd: Cmd) {
        let _ = self.cmds.send(cmd);
    }

    fn icon(&self, status: Option<&Status>) -> &TextureHandle {
        match status.map(Status::icon) {
            Some(Icon::On) => &self.icons[0],
            Some(Icon::Pair) => &self.icons[2],
            _ => &self.icons[1],
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        #[cfg(windows)]
        if self
            .icon_set
            .is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(10))
            && crate::winui::apply_icon()
        {
            self.icon_set = Some(std::time::Instant::now());
        }
        let (connected, state, log) = {
            let m = self.model.lock().unwrap();
            (m.connected, m.state.clone(), m.log.clone())
        };
        let state = state.filter(|_| connected);

        egui::Panel::top("cabecalho")
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ui, |ui| self.header(ui, state.as_ref()));

        egui::Panel::bottom("status")
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin::symmetric(16, 6)),
            )
            .show(ui, |ui| status_bar(ui, state.as_ref(), connected));

        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin::same(16)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match &state {
                        None => self.not_running(ui),
                        Some(s) => {
                            // O serviço já está numa versão mais nova (atualizou): reabre a
                            // janela com o binário novo.
                            if crate::update::is_newer(&s.version, env!("CARGO_PKG_VERSION")) {
                                crate::update::reopen_gui();
                            }
                            self.update_banner(ui, s);
                            match s.role {
                                Role::Server => self.server_view(ui, s),
                                Role::Client => self.client_view(ui, s),
                            }
                            self.files(ui, s);
                            self.network(ui, s);
                            self.preferences(ui, s);
                            self.log_view(ui, &log);
                        }
                    });
            });
    }
}

impl App {
    fn header(&self, ui: &mut egui::Ui, state: Option<&State>) {
        ui.horizontal(|ui| {
            ui.add(
                egui::Image::new(self.icon(state.map(|s| &s.status)))
                    .fit_to_exact_size(Vec2::splat(44.0)),
            );
            ui.vertical(|ui| {
                ui.label(RichText::new("Crab").size(22.0).strong());
                match state {
                    Some(s) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(format!("Este computador: {}", s.name)).weak());
                            let (mode, tip) = mode_badge(s);
                            badge(ui, &mode, RED_LIGHT).on_hover_text(tip);
                            if let Some((text, color, tip)) = focus_badge(s) {
                                badge(ui, &text, color).on_hover_text(tip);
                            }
                        });
                    }
                    None => {
                        ui.label(
                            RichText::new("Um teclado e um mouse para vários computadores").weak(),
                        );
                    }
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(s) = state {
                    pill(ui, &s.status);
                }
            });
        });
    }

    fn update_banner(&self, ui: &mut egui::Ui, s: &State) {
        if s.update_available.is_none() && s.update_status.is_none() {
            return;
        }
        let failed = s
            .update_status
            .as_deref()
            .is_some_and(|t| t.starts_with("A atualização falhou"));
        let busy = s.update_status.is_some() && !failed;
        let color = if failed { RED_LIGHT } else { GREEN };
        egui::Frame::new()
            .fill(color.gamma_multiply(0.12))
            .stroke(Stroke::new(1.0, color))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if let Some(v) = &s.update_available {
                        ui.label(
                            RichText::new(format!("O Crab {v} está disponível"))
                                .strong()
                                .size(14.0),
                        );
                        ui.label(RichText::new(format!("(você tem a {})", s.version)).weak());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if s.update_available.is_some() {
                            let label = if failed {
                                "Tentar de novo"
                            } else {
                                "Atualizar agora"
                            };
                            let button = egui::Button::new(
                                RichText::new(label).color(Color32::WHITE).strong(),
                            )
                            .fill(RED);
                            if ui.add_enabled(!busy, button).clicked() {
                                self.send(Cmd::Update);
                            }
                            ui.hyperlink_to(
                                "Novidades",
                                format!(
                                    "https://github.com/{}/releases/latest",
                                    crate::update::REPO
                                ),
                            );
                        }
                    });
                });
                if let Some(status) = &s.update_status {
                    ui.horizontal(|ui| {
                        if busy {
                            ui.spinner();
                        }
                        ui.label(status);
                    });
                    if busy && cfg!(windows) {
                        ui.label(
                            RichText::new("O Crab fecha por alguns segundos e volta sozinho.")
                                .weak(),
                        );
                    }
                }
            });
        ui.add_space(10.0);
    }

    fn not_running(&self, ui: &mut egui::Ui) {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.add(egui::Image::new(&self.icons[1]).fit_to_exact_size(Vec2::splat(96.0)));
            ui.add_space(12.0);
            ui.label(RichText::new("O Crab não está rodando neste computador.").size(16.0));
            ui.label(RichText::new("A janela conecta sozinha assim que ele iniciar.").weak());
            ui.add_space(12.0);
            if ui
                .button(RichText::new("Iniciar o Crab").size(15.0))
                .clicked()
            {
                start_service();
            }
        });
    }

    fn server_view(&mut self, ui: &mut egui::Ui, s: &State) {
        if s.elevated == Some(false) {
            egui::Frame::new()
                .fill(AMBER.gamma_multiply(0.12))
                .stroke(Stroke::new(1.0, AMBER))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("O Crab não está rodando como administrador").strong());
                    ui.label(
                        RichText::new(
                            "Com um programa aberto como administrador em foco (ex.: Delphi), o Windows esconde o teclado e o mouse do Crab. Corrigir pede permissão uma vez e passa a iniciar o Crab com privilégios.",
                        )
                        .weak(),
                    );
                    ui.add_space(4.0);
                    let fix = egui::Button::new(
                        RichText::new("Corrigir").color(Color32::WHITE).strong(),
                    )
                    .fill(RED);
                    if ui.add(fix).clicked() {
                        self.send(Cmd::Elevate);
                    }
                });
            ui.add_space(10.0);
        }
        if let Status::Pairing { peer, code } = &s.status {
            egui::Frame::new()
                .fill(AMBER.gamma_multiply(0.15))
                .stroke(Stroke::new(1.5, AMBER))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!(
                            "\"{peer}\" quer usar o teclado e o mouse deste computador"
                        ))
                        .size(15.0)
                        .strong(),
                    );
                    ui.horizontal(|ui| {
                        ui.label("Código:");
                        ui.label(RichText::new(code).size(24.0).monospace().strong());
                    });
                    ui.label(
                        RichText::new("Aceite só se o mesmo código aparecer no outro computador.")
                            .weak(),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let accept = egui::Button::new(
                            RichText::new("Aceitar").color(Color32::WHITE).strong(),
                        )
                        .fill(RED);
                        if ui.add(accept).clicked() {
                            self.send(Cmd::AnswerPairing(true));
                        }
                        if ui.button("Recusar").clicked() {
                            self.send(Cmd::AnswerPairing(false));
                        }
                    });
                });
            ui.add_space(10.0);
        }
        section(ui, "Conexão", |ui| {
            egui::Grid::new("conexao")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Endereço deste computador");
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&s.address).monospace().strong());
                        if ui
                            .small_button("Copiar")
                            .on_hover_text("Copiar o endereço")
                            .clicked()
                        {
                            ui.ctx().copy_text(s.address.clone());
                        }
                    });
                    ui.end_row();
                    ui.label("Placa de rede");
                    ui.label(&s.interface);
                    ui.end_row();
                    ui.label("Estado");
                    ui.horizontal(|ui| {
                        ui.label(s.status.text());
                        if let Some(ms) = s.latency_ms {
                            latency_label(ui, ms);
                        }
                    });
                    ui.end_row();
                });
            ui.add_space(4.0);
            if let Some(v) = &s.screen {
                let text = if v.frames == 0 {
                    format!("Tela de {}: esperando o primeiro quadro…", v.name)
                } else {
                    format!("Tela de {}: {} quadros recebidos", v.name, v.frames)
                };
                let color = if v.frames == 0 { AMBER } else { GREEN };
                ui.label(RichText::new(text).color(color));
            }
            ui.label(
                RichText::new(
                    "Os outros computadores acham este sozinhos na rede. Se algum não achar, use o endereço acima no Crab dele.",
                )
                .weak(),
            );
        });

        section(ui, "Disposição das telas", |ui| {
            ui.label(
                RichText::new(
                    "Arraste cada computador para o lado e a posição em que ele fica na sua mesa; puxe as pontas para definir até onde a tela dele vai (o cursor só passa por esse trecho da borda). A tecla de troca passa por todos.",
                )
                .weak(),
            );
            ui.add_space(4.0);
            if let Some((fp, pl)) = self.layout_editor(ui, s) {
                self.send(Cmd::SetPeerPlace(fp, pl.side, pl.start, pl.end));
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Tecla de troca");
                let mut key = s.switch_key.clone();
                egui::ComboBox::from_id_salt("tecla")
                    .selected_text(&key)
                    .show_ui(ui, |ui| {
                        for k in KEYS {
                            ui.selectable_value(&mut key, k.to_owned(), k);
                        }
                    });
                if key != s.switch_key {
                    self.send(Cmd::SetSwitchKey(key));
                }
                ui.label(RichText::new("troca de computador sem usar o mouse").weak());
            });
        });

        section(ui, "Computadores pareados", |ui| {
            if s.peers.is_empty() {
                ui.label(
                    RichText::new("Nenhum ainda. Abra o Crab no outro computador: aqui aparece uma caixa com o código para confirmar.")
                        .weak(),
                );
            }
            self.peer_rows(ui, &s.peers);
        });
    }

    fn client_view(&mut self, ui: &mut egui::Ui, s: &State) {
        section(ui, "Conexão", |ui| {
            ui.horizontal(|ui| {
                ui.label("Estado:");
                ui.label(RichText::new(s.status.text()).strong());
                if let Some(ms) = s.latency_ms {
                    latency_label(ui, ms);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (label, next) = if s.paused {
                        ("▶  Retomar", false)
                    } else {
                        ("⏸  Pausar", true)
                    };
                    if ui
                        .button(label)
                        .on_hover_text("Pausado, o teclado e o mouse do servidor não chegam aqui")
                        .clicked()
                    {
                        self.send(Cmd::SetPaused(next));
                    }
                });
            });
            if matches!(s.status, Status::Connected { .. }) {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (name, on, tip) in resources(s) {
                        badge(ui, name, if on { GREEN } else { GRAY }).on_hover_text(tip);
                    }
                });
            }
            ui.add_space(6.0);
            let auto = s.address == "auto";
            ui.horizontal(|ui| {
                ui.label("Servidor");
                if ui
                    .radio(
                        auto && self.server_edit.is_none(),
                        "Automático (procura na rede)",
                    )
                    .clicked()
                {
                    self.server_edit = None;
                    if !auto {
                        self.send(Cmd::SetServer("auto".into()));
                    }
                }
                let editing = self.server_edit.is_some() || !auto;
                if ui.radio(editing, "Endereço fixo").clicked() && !editing {
                    self.server_edit = Some(String::new());
                }
            });
            if self.server_edit.is_some() || !auto {
                ui.horizontal(|ui| {
                    let text = self.server_edit.get_or_insert_with(|| {
                        if auto {
                            String::new()
                        } else {
                            s.address.clone()
                        }
                    });
                    ui.add(
                        egui::TextEdit::singleline(text)
                            .hint_text("192.168.0.10 ou 192.168.0.10:24801")
                            .desired_width(240.0),
                    );
                    let value = text.trim().to_owned();
                    let valid = crate::config::parse_addr(&value).is_ok();
                    if ui
                        .add_enabled(valid, egui::Button::new("Aplicar"))
                        .clicked()
                    {
                        let _ = self.cmds.send(Cmd::SetServer(value));
                        self.server_edit = None;
                    }
                });
            }
        });

        if let Some(layout) = &s.server_layout {
            let layout = layout.clone();
            section(ui, "Computadores do servidor", |ui| {
                ui.label(
                    RichText::new(
                        "Arraste para onde cada computador fica. O cursor passa de um para outro onde eles se encostam.",
                    )
                    .weak(),
                );
                ui.add_space(6.0);
                if let Some(new) = self.hub_editor(ui, &layout) {
                    self.send(Cmd::SetServerLayout(new));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Tecla de troca");
                    let mut key = layout.switch_key.clone();
                    egui::ComboBox::from_id_salt("tecla-servidor")
                        .selected_text(&key)
                        .show_ui(ui, |ui| {
                            for k in KEYS {
                                ui.selectable_value(&mut key, k.to_owned(), k);
                            }
                        });
                    if key != layout.switch_key {
                        let mut new = layout.clone();
                        new.switch_key = key;
                        self.send(Cmd::SetServerLayout(new));
                    }
                    ui.label(RichText::new("passa de um computador para o outro").weak());
                });
            });
            section(ui, "Dispositivos do servidor", |ui| {
                ui.label(
                    RichText::new("Desmarcado, o dispositivo fica só no servidor (fora do Crab).")
                        .weak(),
                );
                ui.add_space(4.0);
                if layout.devices.is_empty() {
                    ui.label(RichText::new("Nenhum teclado ou mouse ligado no servidor.").weak());
                }
                for (i, d) in layout.devices.iter().enumerate() {
                    let mut on = d.enabled;
                    let text = format!("{}  ({})", d.name, d.kind);
                    if ui.checkbox(&mut on, text).changed() {
                        let mut new = layout.clone();
                        new.devices[i].enabled = on;
                        self.send(Cmd::SetServerLayout(new));
                    }
                }
                let present = |k: &str| layout.devices.iter().any(|d| d.kind == k);
                let on = |k: &str| layout.devices.iter().any(|d| d.kind == k && d.enabled);
                for (k, what) in [("teclado", "teclado"), ("mouse", "mouse")] {
                    if present(k) && !on(k) {
                        ui.label(
                            RichText::new(format!(
                                "Nenhum {what} vai para os computadores: use o próprio {what} de cada um."
                            ))
                            .color(AMBER),
                        );
                    }
                }
            });
        }

        section(ui, "Servidor pareado", |ui| {
            if s.peers.is_empty() {
                ui.label(
                    RichText::new("Nenhum. Na primeira conexão, confira o código que aparece aqui e no servidor.")
                        .weak(),
                );
            }
            self.peer_rows(ui, &s.peers);
        });
    }

    fn peer_rows(&self, ui: &mut egui::Ui, peers: &[ipc::PeerInfo]) {
        for p in peers {
            ui.horizontal(|ui| {
                let (dot, tip) = if p.connected {
                    (GREEN, "conectado")
                } else {
                    (GRAY, "desconectado")
                };
                ui.label(RichText::new("●").color(dot)).on_hover_text(tip);
                ui.label(RichText::new(&p.name).strong());
                ui.label(
                    RichText::new(crate::tls::short(&p.fingerprint))
                        .monospace()
                        .weak(),
                )
                .on_hover_text(format!("Certificado: {}", p.fingerprint));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .button("Esquecer")
                        .on_hover_text("Na próxima conexão será preciso parear de novo")
                        .clicked()
                    {
                        self.send(Cmd::Forget(p.fingerprint.clone()));
                    }
                    // Servidor: ver a tela dele (se ele compartilhar).
                    if p.side.is_some() {
                        let mut on = p.stream;
                        if ui
                            .checkbox(&mut on, "Ver a tela")
                            .on_hover_text(
                                "Ao entrar neste computador, a tela dele aparece num canto (Ctrl+Alt+M: tela cheia). Ele precisa ligar \"Mostrar a tela\" no Crab dele.",
                            )
                            .changed()
                        {
                            self.send(Cmd::SetPeerStream(p.fingerprint.clone(), on));
                        }
                    }
                });
            });
        }
    }

    fn files(&mut self, ui: &mut egui::Ui, s: &State) {
        use crate::files::{TransferState, human};
        let Some(f) = &s.files else { return };
        let connected = matches!(s.status, Status::Connected { .. });
        section(ui, "Arquivos", |ui| {
            ui.horizontal(|ui| {
                let send = ui
                    .add_enabled(f.available, egui::Button::new("Enviar arquivos…"))
                    .on_disabled_hover_text("Conecte outro computador para enviar");
                if send.clicked() {
                    self.send(Cmd::SendFiles);
                }
                ui.label(
                    RichText::new("ou copie arquivos num computador e aperte Ctrl+V no outro")
                        .weak(),
                );
            });
            if connected && !f.available {
                ui.label(
                    RichText::new("Atualize o Crab do outro computador para trocar arquivos.")
                        .color(AMBER),
                );
            }

            if let Some(t) = &f.transfer {
                ui.add_space(8.0);
                let verb = if t.sending { "Enviando" } else { "Recebendo" };
                match &t.state {
                    TransferState::Running => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new(verb).strong());
                            ui.label(RichText::new(&t.current).weak().monospace());
                        });
                        let p = if t.total > 0 {
                            t.done as f32 / t.total as f32
                        } else {
                            0.0
                        };
                        ui.add(egui::ProgressBar::new(p).show_percentage());
                        ui.horizontal(|ui| {
                            let mut info = format!(
                                "{} de {} · {} de {} arquivo{}",
                                human(t.done),
                                human(t.total),
                                t.files_done,
                                t.files_total,
                                if t.files_total == 1 { "" } else { "s" }
                            );
                            if t.rate > 0 {
                                info.push_str(&format!(" · {}/s", human(t.rate)));
                            }
                            ui.label(RichText::new(info).weak());
                            if ui.small_button("Cancelar").clicked() {
                                self.send(Cmd::CancelTransfer);
                            }
                        });
                    }
                    TransferState::Done => {
                        ui.horizontal(|ui| {
                            let what = format!(
                                "✓ {} arquivo{} ({}) {}",
                                t.files_total,
                                if t.files_total == 1 { "" } else { "s" },
                                human(t.total),
                                if t.sending { "enviados" } else { "recebidos" }
                            );
                            ui.label(RichText::new(what).color(GREEN));
                            if let Some(dest) = &t.dest
                                && ui.small_button("Abrir pasta").clicked()
                            {
                                crate::files::open_folder(
                                    std::path::Path::new(dest),
                                    t.first.as_deref().map(std::path::Path::new),
                                );
                            }
                        });
                    }
                    TransferState::Failed(err) => {
                        ui.label(RichText::new(format!("A cópia falhou: {err}")).color(RED_LIGHT));
                    }
                    TransferState::Cancelled => {
                        ui.label(RichText::new("Cópia cancelada.").weak());
                    }
                }
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("Arquivos recebidos:");
                match &f.save_dir {
                    Some(dir) => {
                        ui.label(RichText::new(dir).monospace());
                        if ui.small_button("Perguntar sempre").clicked() {
                            self.send(Cmd::SetSaveDir(None));
                        }
                    }
                    None => {
                        ui.label(RichText::new("pergunta onde salvar").weak());
                        if ui
                            .small_button("Usar uma pasta fixa…")
                            .on_hover_text("Os arquivos vão direto para ela, sem perguntar")
                            .clicked()
                        {
                            self.send(Cmd::ChooseSaveDir);
                        }
                    }
                }
            });
        });
    }

    fn network(&mut self, ui: &mut egui::Ui, s: &State) {
        let Some(net) = &s.net else { return };
        let connected = matches!(s.status, Status::Connected { .. });
        section(ui, "Rede", |ui| {
            egui::Grid::new("rede")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Placa");
                    match &net.link {
                        Some(l) => {
                            ui.horizontal(|ui| {
                                ui.label(&l.detail);
                                if !l.name.is_empty() {
                                    ui.label(RichText::new(&l.name).weak().monospace());
                                }
                            });
                        }
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new("verificando…").weak());
                            });
                        }
                    }
                    ui.end_row();
                    if let Some(l) = &net.link
                        && l.kind == crate::netopt::LinkKind::Wifi
                        && let Some(ps) = l.power_save
                    {
                        ui.label("Economia de energia do Wi-Fi");
                        if ps {
                            ui.label(RichText::new("ligada: causa travadas no mouse").color(AMBER));
                        } else {
                            ui.label(RichText::new("desligada ✓").color(GREEN));
                        }
                        ui.end_row();
                    }
                    ui.label("Última hora");
                    let h = &net.hour;
                    if h.samples == 0 {
                        ui.label(RichText::new("sem medidas ainda").weak());
                    } else {
                        let text = format!(
                            "média {:.0} ms · {} pico{} acima de 50 ms",
                            h.avg_ms,
                            h.spikes,
                            if h.spikes == 1 { "" } else { "s" }
                        );
                        let bad = h.spikes as f32 > h.samples as f32 * 0.02;
                        ui.label(if bad {
                            RichText::new(text).color(AMBER)
                        } else {
                            RichText::new(text)
                        });
                    }
                    ui.end_row();
                });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let running = matches!(net.test, Some(crate::net::TestView::Running(_)));
                let button = ui
                    .add_enabled(
                        connected && !running,
                        egui::Button::new("Testar a rede (30 s)"),
                    )
                    .on_disabled_hover_text("Conecte outro computador para testar");
                if button.clicked() {
                    self.send(Cmd::NetTest);
                }
                match &net.test {
                    Some(crate::net::TestView::Running(p)) => {
                        ui.add(
                            egui::ProgressBar::new(*p)
                                .desired_width(180.0)
                                .show_percentage(),
                        );
                    }
                    Some(crate::net::TestView::Done(r)) if r.samples > 0 => {
                        let (verdict, color) = if r.spikes == 0 && r.p95_ms < 20.0 {
                            ("ótima", GREEN)
                        } else if (r.spikes as f32) < r.samples as f32 * 0.02 {
                            ("boa, com picos raros", GREEN)
                        } else {
                            ("com picos: o mouse trava de vez em quando", AMBER)
                        };
                        ui.label(
                            RichText::new(format!("Rede {verdict}"))
                                .color(color)
                                .strong(),
                        );
                    }
                    _ => {}
                }
            });
            if let Some(crate::net::TestView::Done(r)) = &net.test
                && r.samples > 0
            {
                ui.label(
                    RichText::new(format!(
                        "{} medidas · média {:.1} ms · 95% abaixo de {:.0} ms · máximo {:.0} ms · {} acima de 50 ms",
                        r.samples, r.avg_ms, r.p95_ms, r.max_ms, r.spikes
                    ))
                    .weak(),
                );
            }

            if let Some(l) = &net.link {
                ui.add_space(6.0);
                match l.kind {
                    crate::netopt::LinkKind::Cable => {
                        ui.label(
                            RichText::new("Conectado por cabo: o melhor caso para o Crab.").weak(),
                        );
                    }
                    crate::netopt::LinkKind::Wifi if l.issues.is_empty() && !l.needs_reconnect => {
                        ui.label(RichText::new("✓ Nada a otimizar neste computador.").color(GREEN));
                        let spiky = |s: &crate::net::Summary| {
                            s.samples > 0 && s.spikes as f32 > s.samples as f32 * 0.02
                        };
                        let test_spiky =
                            matches!(&net.test, Some(crate::net::TestView::Done(r)) if spiky(r));
                        if test_spiky || spiky(&net.hour) {
                            ui.label(
                                RichText::new(
                                    "Os picos então vêm do outro computador (otimize na janela do Crab de lá), do roteador ou de interferência no Wi-Fi. Com cabo em um dos dois eles somem.",
                                )
                                .color(AMBER),
                            );
                        }
                    }
                    _ => {}
                }
                if !l.issues.is_empty() {
                    ui.label("Dá para melhorar neste computador:");
                    for issue in &l.issues {
                        ui.label(format!("  • {issue}"));
                    }
                    ui.horizontal(|ui| {
                        let opt = egui::Button::new(
                            RichText::new("Otimizar").color(Color32::WHITE).strong(),
                        )
                        .fill(RED);
                        if ui.add(opt).clicked() {
                            self.send(Cmd::NetOptimize);
                        }
                        ui.label(
                            RichText::new(
                                "Usa um pouco mais de bateria no notebook. Dá para desfazer.",
                            )
                            .weak(),
                        );
                    });
                }
                if l.needs_reconnect {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("A mudança vale quando o Wi-Fi reconectar.").color(AMBER),
                        );
                        if ui
                            .button("Reconectar agora")
                            .on_hover_text("A rede cai uns 2 segundos")
                            .clicked()
                        {
                            self.send(Cmd::NetReconnect);
                        }
                    });
                }
                if l.can_restore && ui.small_button("Restaurar padrão").clicked() {
                    self.send(Cmd::NetRestore);
                }
            }
            if let Some(a) = &net.action {
                ui.label(RichText::new(a).weak());
            }
            ui.label(
                RichText::new("Cada computador otimiza a própria placa: faça o mesmo na janela do Crab do outro.")
                    .weak()
                    .size(11.0),
            );
        });
    }

    fn preferences(&mut self, ui: &mut egui::Ui, s: &State) {
        section(ui, "Preferências", |ui| {
            ui.horizontal(|ui| {
                let busy = s
                    .update_note
                    .as_deref()
                    .is_some_and(|n| n.starts_with("Procurando"));
                if ui
                    .add_enabled(!busy, egui::Button::new("Procurar atualização"))
                    .on_hover_text("O Crab também procura sozinho ao iniciar e a cada hora")
                    .clicked()
                {
                    self.send(Cmd::CheckUpdate);
                }
                if let Some(note) = &s.update_note {
                    if busy {
                        ui.spinner();
                    }
                    ui.label(RichText::new(note).weak());
                }
            });
            if let Some(udp) = &s.mouse_udp {
                let mut on = udp.on;
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut on, "Movimento do mouse por UDP")
                        .on_hover_text(
                            "Mais fluido no Wi-Fi: um pacote perdido vira uma posição pulada, em vez de segurar o mouse até a retransmissão. Teclas e cliques continuam pelo TCP. Desligado, tudo vai pelo TCP. Reconecta ao mudar.",
                        )
                        .changed()
                    {
                        self.send(Cmd::SetMouseUdp(on));
                    }
                    let (text, color) = match (udp.on, udp.ready) {
                        (true, true) => ("chegando por UDP", GREEN),
                        (true, false) => ("ainda pelo TCP", GRAY),
                        (false, _) => ("tudo pelo TCP", GRAY),
                    };
                    ui.label(RichText::new(text).color(color));
                });
            }
            if let Some(share) = &s.share_audio {
                let mut on = share.on;
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut on, "Usar o som e o microfone do servidor")
                        .on_hover_text(
                            "O som deste computador toca na saída de áudio do servidor (ex.: o headset dele), e o microfone do servidor aparece aqui como \"Crab\". Enquanto ligado, a saída e o microfone \"Crab\" são os padrões deste computador. O Crab reinicia.",
                        )
                        .changed()
                    {
                        self.send(Cmd::SetShareAudio(on));
                    }
                    if share.on && !share.ready {
                        ui.label(
                            RichText::new("sem áudio: veja o log (falta o pactl ou o GStreamer?)")
                                .color(AMBER),
                        );
                    }
                });
            }
            if let Some(share) = &s.share_screen {
                let mut on = share.on;
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut on, "Mostrar a tela deste computador no servidor")
                        .on_hover_text(
                            "Útil quando este computador fica longe da vista: ao entrar nele, a tela aparece no computador do teclado e do mouse (o servidor). O Crab reinicia e o sistema pede permissão para compartilhar a tela uma vez.",
                        )
                        .changed()
                    {
                        self.send(Cmd::SetShareScreen(on));
                    }
                    if share.on && !share.ready {
                        ui.label(
                            RichText::new("sem tela: veja o log (falta o GStreamer do PipeWire?)")
                                .color(AMBER),
                        );
                    }
                });
            }
            let label = match s.role {
                Role::Server => "Iniciar com o Windows",
                Role::Client => "Iniciar com a sessão",
            };
            match s.autostart {
                Some(on) => {
                    let mut v = on;
                    if ui.checkbox(&mut v, label).changed() {
                        self.send(Cmd::SetAutostart(v));
                    }
                }
                None => {
                    ui.add_enabled(false, egui::Checkbox::new(&mut false, label))
                        .on_disabled_hover_text(
                            "Rode `crab install` uma vez para ligar o início automático",
                        );
                }
            }
            ui.horizontal(|ui| {
                if self.confirm_quit {
                    ui.label("Encerrar o Crab neste computador?");
                    if ui
                        .button(RichText::new("Encerrar").color(RED_LIGHT))
                        .clicked()
                    {
                        self.send(Cmd::Quit);
                        self.confirm_quit = false;
                    }
                    if ui.button("Cancelar").clicked() {
                        self.confirm_quit = false;
                    }
                } else if ui
                    .button("Encerrar o Crab")
                    .on_hover_text("Para o Crab aqui. Fechar esta janela não para.")
                    .clicked()
                {
                    self.confirm_quit = true;
                }
            });
        });
    }

    fn log_view(&mut self, ui: &mut egui::Ui, log: &VecDeque<String>) {
        section(ui, "Log", |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.log_filter)
                        .hint_text("Filtrar")
                        .desired_width(220.0),
                );
                if ui.small_button("Copiar tudo").clicked() {
                    let all: Vec<&str> = log.iter().map(String::as_str).collect();
                    ui.ctx().copy_text(all.join("\n"));
                }
            });
            let filter = self.log_filter.to_lowercase();
            egui::Frame::new()
                .fill(ui.visuals().extreme_bg_color)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("log")
                        .max_height(220.0)
                        .auto_shrink([false, true])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in log
                                .iter()
                                .filter(|l| filter.is_empty() || l.to_lowercase().contains(&filter))
                            {
                                let color = if line.contains(" WARN ") {
                                    Some(AMBER)
                                } else if line.contains(" ERROR ") {
                                    Some(RED_LIGHT)
                                } else {
                                    None
                                };
                                let mut text = RichText::new(line).monospace().size(12.0);
                                if let Some(c) = color {
                                    text = text.color(c);
                                }
                                ui.label(text);
                            }
                        });
                });
        });
    }

    /// A disposição: o Windows no meio e cada computador pareado encostado no trecho da borda
    /// dele, tudo na proporção das telas. Arrastar o corpo muda o lado e a posição; puxar uma
    /// ponta muda até onde ele vai. Devolve (impressão digital, novo lugar).
    /// Servidor sem tela: os computadores na área de todos, como os monitores nas
    /// configurações de tela. Devolve a disposição nova quando um é solto num lugar novo.
    fn hub_editor(
        &mut self,
        ui: &mut egui::Ui,
        layout: &crate::proto::HubLayout,
    ) -> Option<crate::proto::HubLayout> {
        let width = ui.available_width();
        let (resp, painter) = ui.allocate_painter(Vec2::new(width, 240.0), Sense::hover());
        let canvas = resp.rect;
        painter.rect_filled(
            canvas,
            CornerRadius::same(10),
            ui.visuals().extreme_bg_color,
        );
        if layout.clients.is_empty() {
            painter.text(
                canvas.center(),
                Align2::CENTER_CENTER,
                "Nenhum computador pareado",
                FontId::proportional(14.0),
                GRAY,
            );
            return None;
        }
        // A escala vem da posição gravada (não muda enquanto arrasta).
        let min_x = layout.clients.iter().map(|c| c.x).min().unwrap_or(0) as f32;
        let min_y = layout.clients.iter().map(|c| c.y).min().unwrap_or(0) as f32;
        let max_x = layout
            .clients
            .iter()
            .map(|c| c.x + c.width as i32)
            .max()
            .unwrap_or(1) as f32;
        let max_y = layout
            .clients
            .iter()
            .map(|c| c.y + c.height as i32)
            .max()
            .unwrap_or(1) as f32;
        // Folga em volta para dar onde soltar.
        let (span_w, span_h) = ((max_x - min_x).max(1.0), (max_y - min_y).max(1.0));
        let inner = canvas.shrink(16.0);
        let k = (inner.width() / (span_w * 1.6)).min(inner.height() / (span_h * 1.4));
        let origin = Pos2::new(
            inner.center().x - span_w * k / 2.0 - min_x * k,
            inner.center().y - span_h * k / 2.0 - min_y * k,
        );
        let to_screen = |x: f32, y: f32, w: u32, h: u32| {
            ERect::from_min_size(
                Pos2::new(origin.x + x * k, origin.y + y * k),
                Vec2::new(w as f32 * k, h as f32 * k),
            )
        };

        let mut result = None;
        for c in &layout.clients {
            // Onde está (o arrastado, onde o mouse está).
            let (x, y) = match &self.hub_drag {
                Some((n, p)) if *n == c.name => *p,
                _ => (c.x as f32, c.y as f32),
            };
            let r = to_screen(x, y, c.width, c.height).shrink(1.5);
            let id = ui.scope_id().with(("hub", &c.name));
            let resp = ui.interact(r, id, Sense::drag());
            if resp.drag_started() {
                self.hub_drag = Some((c.name.clone(), (c.x as f32, c.y as f32)));
            }
            if resp.dragged()
                && let Some((n, p)) = &mut self.hub_drag
                && *n == c.name
            {
                let d = resp.drag_delta();
                p.0 += d.x / k;
                p.1 += d.y / k;
            }
            if resp.drag_stopped()
                && let Some((n, p)) = self.hub_drag.take()
                && n == c.name
            {
                let mut new = layout.clone();
                let (nx, ny) = hub_snap(&new, &n, p);
                if let Some(me) = new.clients.iter_mut().find(|m| m.name == n)
                    && (me.x, me.y) != (nx, ny)
                {
                    me.x = nx;
                    me.y = ny;
                    result = Some(new);
                }
            }
            let color = if c.connected { GREEN } else { GRAY };
            let dragging = matches!(&self.hub_drag, Some((n, _)) if *n == c.name);
            let active = layout.active.as_deref() == Some(c.name.as_str());
            painter.rect(
                r,
                CornerRadius::same(6),
                color.gamma_multiply(if dragging || active { 0.38 } else { 0.18 }),
                Stroke::new(
                    if active {
                        3.0
                    } else if resp.hovered() || dragging {
                        2.0
                    } else {
                        1.0
                    },
                    if active { RED_LIGHT } else { color },
                ),
                StrokeKind::Inside,
            );
            let sub = if active {
                "teclado e mouse aqui".to_owned()
            } else if c.connected {
                format!("{} × {}", c.width, c.height)
            } else {
                "desconectado".to_owned()
            };
            screen_label(&painter, r, &c.name, &sub, ui.visuals().text_color());
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
        }
        // Avisos: quem não encosta em ninguém fica sem caminho para o cursor.
        if self.hub_drag.is_none() && layout.clients.len() > 1 {
            let alone: Vec<&str> = layout
                .clients
                .iter()
                .filter(|c| {
                    !layout
                        .clients
                        .iter()
                        .any(|o| o.name != c.name && touching(c, o))
                })
                .map(|c| c.name.as_str())
                .collect();
            if !alone.is_empty() {
                painter.text(
                    canvas.left_bottom() + Vec2::new(10.0, -8.0),
                    Align2::LEFT_BOTTOM,
                    format!(
                        "{} não encosta em nenhum: só a tecla de troca chega lá",
                        alone.join(", ")
                    ),
                    FontId::proportional(12.0),
                    AMBER,
                );
            }
        }
        result
    }

    fn layout_editor(&mut self, ui: &mut egui::Ui, s: &State) -> Option<(String, Place)> {
        let width = ui.available_width();
        let (canvas, painter) = ui.allocate_painter(Vec2::new(width, 300.0), Sense::hover());
        let canvas = canvas.rect;
        painter.rect_filled(
            canvas,
            CornerRadius::same(10),
            ui.visuals().extreme_bg_color,
        );

        let aspect = |r: Option<Rect>| {
            r.map_or(16.0 / 9.0, |r| {
                r.width.max(1) as f32 / r.height.max(1) as f32
            })
        };
        let server_aspect = aspect(s.local_screen);
        // Cada computador com o lugar que vale agora (o que está sendo arrastado, com a prévia).
        let drag = self.dragging.clone();
        let peers: Vec<(&crate::ipc::PeerInfo, Place)> = s
            .peers
            .iter()
            .filter_map(|p| {
                let side = p.side?;
                let place = Place {
                    side,
                    start: p.start,
                    end: p.end,
                };
                Some((p, place))
            })
            .collect();

        // Tamanhos na unidade "altura do Windows = 1"; depois a escala que cabe no quadro.
        let thickness = |p: &crate::ipc::PeerInfo, pl: &Place| -> f32 {
            let len = (pl.end - pl.start) as f32
                * match pl.side {
                    Side::Left | Side::Right => 1.0,
                    Side::Top | Side::Bottom => server_aspect,
                };
            let a = aspect(p.screen);
            let t = match pl.side {
                Side::Left | Side::Right => len * a,
                Side::Top | Side::Bottom => len / a,
            };
            t.clamp(0.25, 1.6)
        };
        let max_t = |side: Side| {
            peers
                .iter()
                .filter(|(_, pl)| pl.side == side)
                .map(|(p, pl)| thickness(p, pl))
                .fold(0.0f32, f32::max)
                // Sempre um espaço livre de cada lado, para soltar ali.
                .max(0.35)
        };
        let gap = 0.06;
        let total_w = max_t(Side::Left) + gap + server_aspect + gap + max_t(Side::Right);
        let total_h = max_t(Side::Top) + gap + 1.0 + gap + max_t(Side::Bottom);
        let inner = canvas.shrink(14.0);
        let k = (inner.width() / total_w).min(inner.height() / total_h);
        let origin = Pos2::new(
            inner.center().x - total_w * k / 2.0 + (max_t(Side::Left) + gap) * k,
            inner.center().y - total_h * k / 2.0 + (max_t(Side::Top) + gap) * k,
        );
        let win = ERect::from_min_size(origin, Vec2::new(server_aspect * k, k));
        let gap_px = gap * k;

        // O retângulo de um computador num lugar.
        let tile = |p: &crate::ipc::PeerInfo, pl: &Place| -> ERect {
            let t = thickness(p, pl) * k;
            match pl.side {
                Side::Left | Side::Right => {
                    let y0 = win.top() + pl.start as f32 * win.height();
                    let y1 = win.top() + pl.end as f32 * win.height();
                    let x0 = if pl.side == Side::Right {
                        win.right() + gap_px
                    } else {
                        win.left() - gap_px - t
                    };
                    ERect::from_min_max(Pos2::new(x0, y0), Pos2::new(x0 + t, y1))
                }
                Side::Top | Side::Bottom => {
                    let x0 = win.left() + pl.start as f32 * win.width();
                    let x1 = win.left() + pl.end as f32 * win.width();
                    let y0 = if pl.side == Side::Bottom {
                        win.bottom() + gap_px
                    } else {
                        win.top() - gap_px - t
                    };
                    ERect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y0 + t))
                }
            }
        };

        // O Windows.
        let shadow = |r: ERect| {
            painter.rect_filled(
                r.translate(Vec2::new(0.0, 2.0)),
                CornerRadius::same(8),
                Color32::from_black_alpha(40),
            );
        };
        shadow(win);
        painter.rect(
            win,
            CornerRadius::same(8),
            ui.visuals().widgets.inactive.bg_fill,
            Stroke::new(1.5, GRAY),
            StrokeKind::Inside,
        );
        let res = |r: Option<Rect>| r.map(|r| format!("{} × {}", r.width, r.height));
        screen_label(
            &painter,
            win,
            "Este computador",
            &format!("{}  {}", s.name, res(s.local_screen).unwrap_or_default()),
            ui.visuals().text_color(),
        );

        let pointer = ui.input(|i| i.pointer.interact_pos());
        let mut chosen = None;
        let mut dragging_now = None;
        for (p, current) in &peers {
            let rest = tile(p, current);
            let id = ui.scope_id().with(("tela", &p.fingerprint));
            // As pontas (ao longo da borda) puxam; o resto arrasta.
            let along_lr = matches!(current.side, Side::Left | Side::Right);
            let handle = 8.0;
            let (h0, h1) = if along_lr {
                (
                    ERect::from_min_max(
                        rest.left_top(),
                        Pos2::new(rest.right(), rest.top() + handle),
                    ),
                    ERect::from_min_max(
                        Pos2::new(rest.left(), rest.bottom() - handle),
                        rest.right_bottom(),
                    ),
                )
            } else {
                (
                    ERect::from_min_max(
                        rest.left_top(),
                        Pos2::new(rest.left() + handle, rest.bottom()),
                    ),
                    ERect::from_min_max(
                        Pos2::new(rest.right() - handle, rest.top()),
                        rest.right_bottom(),
                    ),
                )
            };
            let body = ui.interact(rest, id, Sense::drag());
            let r0 = ui.interact(h0, id.with("começo"), Sense::drag());
            let r1 = ui.interact(h1, id.with("fim"), Sense::drag());
            let resize_icon = if along_lr {
                egui::CursorIcon::ResizeVertical
            } else {
                egui::CursorIcon::ResizeHorizontal
            };
            for (resp, kind) in [
                (&r0, DragKind::Start),
                (&r1, DragKind::End),
                (&body, DragKind::Body),
            ] {
                if resp.drag_started() {
                    let grab = pointer.map_or(Vec2::ZERO, |ptr| ptr - rest.center());
                    self.dragging = Some(Drag {
                        fingerprint: p.fingerprint.clone(),
                        kind,
                        grab,
                    });
                }
                if resp.hovered() || resp.dragged() {
                    ui.ctx().set_cursor_icon(match kind {
                        DragKind::Body if resp.dragged() => egui::CursorIcon::Grabbing,
                        DragKind::Body => egui::CursorIcon::Grab,
                        _ => resize_icon,
                    });
                }
            }
            let mine = drag.as_ref().filter(|d| d.fingerprint == p.fingerprint);
            let any_dragged = body.dragged() || r0.dragged() || r1.dragged();
            let any_stopped = body.drag_stopped() || r0.drag_stopped() || r1.drag_stopped();
            // Para onde iria, com o ponteiro onde está.
            let preview = match (mine, pointer) {
                (Some(d), Some(ptr)) if any_dragged || any_stopped => {
                    Some(drop_place(win, *current, d, ptr))
                }
                _ => None,
            };
            if let Some(next) = preview {
                if any_stopped {
                    self.dragging = None;
                    if next != *current {
                        chosen = Some((p.fingerprint.clone(), next));
                    }
                } else {
                    dragging_now = Some((*p, next, d_tile(mine, pointer, rest)));
                    continue; // desenhado por último, por cima
                }
            }
            draw_peer(&painter, rest, p, &res, 1.0, along_lr);
        }
        // O arrastado: a prévia de onde cai (contorno) e o computador seguindo o ponteiro.
        if let Some((p, next, moving)) = dragging_now {
            let target = tile(p, &next);
            painter.rect(
                target,
                CornerRadius::same(8),
                RED.gamma_multiply(0.15),
                Stroke::new(2.0, RED),
                StrokeKind::Inside,
            );
            draw_peer(
                &painter,
                moving.unwrap_or(target),
                p,
                &res,
                0.85,
                matches!(next.side, Side::Left | Side::Right),
            );
            let pct = |f: f64| (f * 100.0).round() as i32;
            let text = if next.start <= 0.0 && next.end >= 1.0 {
                "a borda toda".to_owned()
            } else {
                format!("de {}% a {}% da borda", pct(next.start), pct(next.end))
            };
            painter.text(
                canvas.center_bottom() - Vec2::new(0.0, 8.0),
                Align2::CENTER_BOTTOM,
                text,
                FontId::proportional(12.0),
                ui.visuals().weak_text_color(),
            );
        }
        chosen
    }
}

/// O que está sendo arrastado na disposição.
#[derive(Debug, Clone)]
struct Drag {
    fingerprint: String,
    kind: DragKind,
    /// Onde o ponteiro pegou, em relação ao centro do computador.
    grab: Vec2,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DragKind {
    Body,
    Start,
    End,
}

/// Arrastando o corpo: o retângulo segue o ponteiro.
fn d_tile(drag: Option<&Drag>, pointer: Option<Pos2>, rest: ERect) -> Option<ERect> {
    let d = drag.filter(|d| d.kind == DragKind::Body)?;
    Some(ERect::from_center_size(pointer? - d.grab, rest.size()))
}

/// Gruda nos pontos redondos (pontas, terços e metade) quando perto.
fn snap(f: f64) -> f64 {
    for t in [0.0, 1.0 / 3.0, 0.5, 2.0 / 3.0, 1.0, 0.25, 0.75] {
        if (f - t).abs() < 0.03 {
            return t;
        }
    }
    f
}

/// O lugar novo, com o ponteiro em `ptr`.
fn drop_place(win: ERect, current: Place, d: &Drag, ptr: Pos2) -> Place {
    let along = |side: Side, pos: Pos2| -> f64 {
        match side {
            Side::Left | Side::Right => ((pos.y - win.top()) / win.height()) as f64,
            Side::Top | Side::Bottom => ((pos.x - win.left()) / win.width()) as f64,
        }
    };
    match d.kind {
        DragKind::Body => {
            let center = ptr - d.grab;
            let side = nearest_side(win, center);
            let len = current.end - current.start;
            let start = snap((along(side, center) - len / 2.0).clamp(0.0, 1.0 - len));
            let start = if (snap(start + len) - (start + len)).abs() > 0.0 {
                snap(start + len) - len
            } else {
                start
            };
            Place {
                side,
                start: start.clamp(0.0, 1.0 - len),
                end: (start + len).clamp(len, 1.0),
            }
            .normalized()
        }
        DragKind::Start => Place {
            start: snap(along(current.side, ptr)).min(current.end - 0.1),
            ..current
        }
        .normalized(),
        DragKind::End => Place {
            end: snap(along(current.side, ptr)).max(current.start + 0.1),
            ..current
        }
        .normalized(),
    }
}

/// Um computador na disposição: cor de conectado, nome, resolução e latência.
fn draw_peer(
    painter: &egui::Painter,
    r: ERect,
    p: &crate::ipc::PeerInfo,
    res: &dyn Fn(Option<Rect>) -> Option<String>,
    alpha: f32,
    along_lr: bool,
) {
    let fill = if p.connected {
        RED
    } else {
        GRAY.gamma_multiply(0.75)
    };
    painter.rect_filled(
        r.translate(Vec2::new(0.0, 2.0)),
        CornerRadius::same(8),
        Color32::from_black_alpha((40.0 * alpha) as u8),
    );
    painter.rect(
        r,
        CornerRadius::same(8),
        fill.gamma_multiply(alpha),
        Stroke::new(1.0, Color32::from_white_alpha(40)),
        StrokeKind::Inside,
    );
    // As pontas que puxam: dois tracinhos discretos.
    let grip = Color32::from_white_alpha(110);
    // Nas bordas da esquerda e da direita a tela cresce para cima e para baixo.
    let (a, b) = if along_lr {
        (
            [
                r.center_top() + Vec2::new(-8.0, 4.0),
                r.center_top() + Vec2::new(8.0, 4.0),
            ],
            [
                r.center_bottom() + Vec2::new(-8.0, -4.0),
                r.center_bottom() + Vec2::new(8.0, -4.0),
            ],
        )
    } else {
        (
            [
                r.left_center() + Vec2::new(4.0, -8.0),
                r.left_center() + Vec2::new(4.0, 8.0),
            ],
            [
                r.right_center() + Vec2::new(-4.0, -8.0),
                r.right_center() + Vec2::new(-4.0, 8.0),
            ],
        )
    };
    painter.line_segment(a, Stroke::new(2.0, grip));
    painter.line_segment(b, Stroke::new(2.0, grip));
    let detail = match (p.connected, p.latency_ms) {
        (true, Some(ms)) => format!("{} · {ms} ms", res(p.screen).unwrap_or_default()),
        (true, None) => res(p.screen).unwrap_or_else(|| "conectado".into()),
        (false, _) => "desconectado".to_owned(),
    };
    screen_label(painter, r, &p.name, &detail, Color32::WHITE);
}

fn nearest_side(win: ERect, pos: Pos2) -> Side {
    let d = pos - win.center();
    // Normaliza pelo tamanho do Windows, para "em cima" não ganhar só por a tela ser larga.
    let (nx, ny) = (d.x / win.width(), d.y / win.height());
    if nx.abs() >= ny.abs() {
        if nx >= 0.0 { Side::Right } else { Side::Left }
    } else if ny >= 0.0 {
        Side::Bottom
    } else {
        Side::Top
    }
}

fn screen_label(painter: &egui::Painter, r: ERect, title: &str, name: &str, color: Color32) {
    painter.text(
        r.center() - Vec2::new(0.0, 8.0),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(14.0),
        color,
    );
    painter.text(
        r.center() + Vec2::new(0.0, 10.0),
        Align2::CENTER_CENTER,
        name,
        FontId::proportional(11.0),
        color.gamma_multiply(0.8),
    );
}

fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).size(15.0).strong());
            ui.add_space(6.0);
            add(ui);
        });
    ui.add_space(10.0);
}

fn status_color(status: &Status) -> Color32 {
    match status {
        Status::Connected { .. } => GREEN,
        Status::Pairing { .. } => AMBER,
        Status::Problem(_) => RED_LIGHT,
        _ => GRAY,
    }
}

fn pill(ui: &mut egui::Ui, status: &Status) {
    let color = status_color(status);
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(format!("● {}", short_status(status))).color(color));
        });
}

fn short_status(status: &Status) -> &'static str {
    match status {
        Status::Starting => "Iniciando",
        Status::Waiting { .. } => "Esperando",
        Status::Searching => "Procurando",
        Status::Paused => "Pausado",
        Status::Pairing { .. } => "Pareando",
        Status::Connected { .. } => "Conectado",
        Status::Problem(_) => "Problema",
    }
}

/// "8 ms", em âmbar quando alto (o mouse pode travar).
fn latency_label(ui: &mut egui::Ui, ms: u32) {
    let text = RichText::new(format!("· {ms} ms"));
    let text = if ms > 50 {
        text.color(AMBER)
    } else {
        text.weak()
    };
    ui.label(text).on_hover_text(
        "Tempo de ida e volta até o outro computador (média recente). Com cabo fica perto de 1 ms; \
         acima de 50 ms o mouse pode travar.",
    );
}

fn status_bar(ui: &mut egui::Ui, state: Option<&State>, connected: bool) {
    ui.horizontal(|ui| {
        match state {
            Some(s) => {
                ui.label(RichText::new("●").color(status_color(&s.status)));
                ui.label(s.status.text());
                if let Some(ms) = s.latency_ms {
                    latency_label(ui, ms);
                }
            }
            None if connected => {
                ui.label("Conectando…");
            }
            None => {
                ui.label(RichText::new("●").color(GRAY));
                ui.label("O Crab não está rodando");
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let v = state.map_or(env!("CARGO_PKG_VERSION"), |s| s.version.as_str());
            ui.label(RichText::new(format!("v{v}")).weak());
        });
    });
}

/// Abre a janela num processo próprio (pela bandeja).
pub fn spawn_window() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("gui")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: sem console, só a janela
        // Quem clicou na bandeja pode pôr janelas na frente; passa esse direito adiante (para a
        // janela nova, ou para ela trazer a que já está aberta).
        // SAFETY: sem pré-condições.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                windows::Win32::UI::WindowsAndMessaging::ASFW_ANY,
            );
        }
    }
    if let Err(err) = cmd.spawn() {
        tracing::warn!("não deu para abrir a janela: {err}");
    }
}

/// "Iniciar o Crab" quando a janela não acha o serviço.
fn start_service() {
    #[cfg(target_os = "linux")]
    {
        let ok = std::process::Command::new("systemctl")
            .args(["--user", "start", "crab.service"])
            .status()
            .is_ok_and(|s| s.success());
        if !ok && let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe)
                .arg("client")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Ok(exe) = std::env::current_exe() {
            // No papel gravado (servidor ou cliente), não sempre servidor.
            let _ = std::process::Command::new(exe)
                .args(crate::config::Papel::current().background_args().split(' '))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .spawn();
        }
    }
}

/// Dois computadores se encostam (lado com lado, com algum trecho em comum)?
fn touching(a: &crate::proto::HubClient, b: &crate::proto::HubClient) -> bool {
    let (ax1, ay1) = (a.x + a.width as i32, a.y + a.height as i32);
    let (bx1, by1) = (b.x + b.width as i32, b.y + b.height as i32);
    let overlap_y = a.y < by1 && b.y < ay1;
    let overlap_x = a.x < bx1 && b.x < ax1;
    (overlap_y && (ax1 == b.x || bx1 == a.x)) || (overlap_x && (ay1 == b.y || by1 == a.y))
}

/// Onde o computador `name` fica ao ser solto em `p`: encostado no vizinho mais perto (sem
/// sobrepor ninguém), com a borda alinhada à do vizinho quando está perto dela.
fn hub_snap(layout: &crate::proto::HubLayout, name: &str, p: (f32, f32)) -> (i32, i32) {
    let Some(me) = layout.clients.iter().find(|c| c.name == name) else {
        return (p.0 as i32, p.1 as i32);
    };
    let (w, h) = (me.width as f32, me.height as f32);
    let others: Vec<&crate::proto::HubClient> =
        layout.clients.iter().filter(|c| c.name != name).collect();
    if others.is_empty() {
        return (0, 0);
    }
    let overlaps = |x: f32, y: f32| {
        others.iter().any(|o| {
            let (ox, oy) = (o.x as f32, o.y as f32);
            x < ox + o.width as f32 && ox < x + w && y < oy + o.height as f32 && oy < y + h
        })
    };
    // Perto de uma borda do vizinho (8% do menor dos dois): gruda nela.
    let near = |v: f32, targets: [f32; 2], size: f32| {
        targets
            .into_iter()
            .find(|t| (v - t).abs() < size * 0.08)
            .unwrap_or(v)
    };
    let mut best: Option<((f32, f32), f32)> = None;
    for o in &others {
        let (ox, oy) = (o.x as f32, o.y as f32);
        let (ow, oh) = (o.width as f32, o.height as f32);
        // Na altura (ou coluna) do mouse, mas com algum trecho em comum com o vizinho.
        let y = near(
            p.1.clamp(oy - h + 1.0, oy + oh - 1.0),
            [oy, oy + oh - h],
            h.min(oh),
        );
        let x = near(
            p.0.clamp(ox - w + 1.0, ox + ow - 1.0),
            [ox, ox + ow - w],
            w.min(ow),
        );
        let cands = [
            (ox + ow, y), // à direita
            (ox - w, y),  // à esquerda
            (x, oy + oh), // embaixo
            (x, oy - h),  // em cima
        ];
        for c in cands {
            if overlaps(c.0, c.1) {
                continue;
            }
            let d = (c.0 - p.0).hypot(c.1 - p.1);
            if best.is_none_or(|(_, b)| d < b) {
                best = Some((c, d));
            }
        }
    }
    best.map_or((p.0.round() as i32, p.1.round() as i32), |((x, y), _)| {
        (x.round() as i32, y.round() as i32)
    })
}

/// Um selo: texto pequeno numa pílula colorida.
fn badge(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.7)))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(7, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.0).color(color));
        })
        .response
}

/// Como este computador está funcionando (o selo do topo) e a explicação.
fn mode_badge(s: &State) -> (String, &'static str) {
    let server = s.peers.first().map(|p| p.name.as_str());
    match (s.role, &s.server_layout, server) {
        (Role::Server, _, _) => (
            "Servidor".into(),
            "O teclado e o mouse ligados neste computador vão para os outros.",
        ),
        (Role::Client, Some(_), Some(name)) => (
            format!("Cliente · servidor sem tela: {name}"),
            "O teclado e o mouse ficam no servidor, um computador só para eles; este computador recebe.",
        ),
        (Role::Client, _, Some(name)) => (
            format!("Cliente · servidor: {name}"),
            "Este computador usa o teclado e o mouse do servidor.",
        ),
        (Role::Client, _, None) => (
            "Cliente · sem servidor pareado".into(),
            "Na primeira conexão, confira o código aqui e no servidor.",
        ),
    }
}

/// Onde estão o teclado e o mouse agora (só cliente conectado).
fn focus_badge(s: &State) -> Option<(String, Color32, &'static str)> {
    match s.focus_here? {
        true => Some((
            "Teclado e mouse aqui".into(),
            GREEN,
            "O que você digita no teclado do servidor vai para este computador.",
        )),
        false => {
            let other = s.server_layout.as_ref().and_then(|l| l.active.clone());
            let text = match other {
                Some(n) => format!("Teclado e mouse no {n}"),
                None => "Teclado e mouse em outro computador".into(),
            };
            Some((
                text,
                GRAY,
                "Leve o cursor até a borda ou aperte a tecla de troca para trazer para cá.",
            ))
        }
    }
}

/// Os recursos da conexão do cliente: nome, funcionando e a explicação.
fn resources(s: &State) -> Vec<(&'static str, bool, String)> {
    let files = s.files.as_ref().is_some_and(|f| f.available);
    let audio = s.share_audio.as_ref();
    let (audio_on, audio_tip) = match (s.server_audio, audio) {
        (Some(false), _) => (false, "O servidor não tem som nem microfone.".to_owned()),
        (_, Some(a)) if a.on && a.ready => (true, "O som e o microfone do servidor.".to_owned()),
        (_, Some(a)) if a.on => (
            false,
            "Ligado nas preferências, mas falta o PipeWire ou o GStreamer aqui.".to_owned(),
        ),
        _ => (false, "Desligado nas preferências.".to_owned()),
    };
    let (udp_on, udp_tip) = match &s.mouse_udp {
        Some(u) if u.on && u.ready => (true, "O movimento do mouse chega por UDP.".to_owned()),
        Some(u) if u.on => (
            false,
            "Pedido nas preferências, mas o servidor ainda não manda por UDP (versão antiga?)."
                .to_owned(),
        ),
        _ => (
            false,
            "Desligado nas preferências: tudo pelo TCP.".to_owned(),
        ),
    };
    vec![
        ("Teclado e mouse", true, "Chegam do servidor.".to_owned()),
        ("Mouse por UDP", udp_on, udp_tip),
        ("Clipboard", true, "O texto copiado vai e vem.".to_owned()),
        (
            "Arquivos",
            files,
            if files {
                "Copiar e colar arquivos entre os computadores.".to_owned()
            } else {
                "O servidor não recebe arquivos.".to_owned()
            },
        ),
        ("Som", audio_on, audio_tip),
    ]
}
