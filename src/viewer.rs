//! `crab tela`: a tela do computador com o foco, vista no servidor.
//!
//! Aberta pelo servidor quando um cliente que mostra a tela ganha o foco. Fica escondida
//! quando o foco volta ao Windows; aparece pequena num canto (miniatura) ou na tela inteira
//! (`Ctrl+Alt+M`). Nunca rouba o foco do programa em uso. Uma só por sessão.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use eframe::egui::{self, Color32, RichText, TextureHandle};

use crate::{
    ipc::{self, Cmd, Event},
    proto::{read_frame, write_frame},
    screen::ScreenView,
};

/// Sem quadro novo por esse tempo, a janela some (a tela parou de vir).
const STALE: Duration = Duration::from_secs(4);

#[derive(Default)]
struct Model {
    view: Option<ScreenView>,
    /// Quadro mais novo, já decodificado.
    image: Option<egui::ColorImage>,
    fresh: bool,
    last_frame: Option<Instant>,
}

/// Log próprio da janela da tela (`tela.log`, na pasta do log): ela roda sem console.
fn log(msg: &str) {
    use std::io::Write;
    static FILE: std::sync::OnceLock<Option<Mutex<std::fs::File>>> = std::sync::OnceLock::new();
    let file = FILE.get_or_init(|| {
        let dir = crate::config::log_dir().ok()?;
        std::fs::File::create(dir.join("tela.log"))
            .ok()
            .map(Mutex::new)
    });
    if let Some(f) = file {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            % 86400;
        let _ = writeln!(
            f.lock().unwrap(),
            "{:02}:{:02}:{:02} UTC {msg}",
            t / 3600,
            t / 60 % 60,
            t % 60
        );
    }
}

pub fn run() -> Result<()> {
    if !single() {
        log("outra janela da tela já está aberta; esta sai");
        return Ok(());
    }
    std::panic::set_hook(Box::new(|info| log(&format!("pânico: {info}"))));
    log(&format!(
        "janela da tela abrindo (Crab {})",
        env!("CARGO_PKG_VERSION")
    ));
    let model = Arc::new(Mutex::new(Model::default()));
    let ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::default();
    {
        let (model, ctx_slot) = (model.clone(), ctx_slot.clone());
        std::thread::Builder::new()
            .name("crab-tela-ipc".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                rt.block_on(channel(model, ctx_slot));
                // O serviço saiu: a janela da tela também.
                std::process::exit(0);
            })?;
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_app_id("crab-tela")
            .with_decorations(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false)
            .with_position([-32000.0, -32000.0])
            .with_inner_size([320.0, 180.0]),
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            *ctx_slot.lock().unwrap() = Some(cc.egui_ctx.clone());
            Ok(Box::new(Viewer {
                model,
                texture: None,
                shown: None,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("não deu para abrir a janela da tela: {e}"))
}

#[cfg(windows)]
const TITLE: &str = crate::winui::viewer::TITLE;
#[cfg(not(windows))]
const TITLE: &str = "Crab: tela";

#[cfg(windows)]
fn single() -> bool {
    crate::winui::single("crab-tela")
}

#[cfg(not(windows))]
fn single() -> bool {
    use std::os::fd::AsRawFd;
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("crab-tela.lock"))
    else {
        return true;
    };
    // SAFETY: flock num fd aberto; a trava some quando o processo sai.
    let ok = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if ok {
        std::mem::forget(file);
    }
    ok
}

async fn channel(model: Arc<Mutex<Model>>, ctx_slot: Arc<Mutex<Option<egui::Context>>>) {
    let ctx = || ctx_slot.lock().unwrap().clone();
    let stream = match ipc::connect().await {
        Ok(s) => s,
        Err(err) => {
            log(&format!("sem canal com o Crab: {err:#}"));
            return;
        }
    };
    let (mut rd, mut wr) = tokio::io::split(stream);
    if write_frame(&mut wr, &Cmd::WatchScreen).await.is_err() {
        log("o Crab fechou o canal");
        return;
    }
    log("conectada ao Crab; esperando quadros");
    let mut decoded = 0u64;
    // Leitura numa task (`read_frame` não pode ser cancelado no meio).
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok(Some(ev)) = read_frame::<_, Event>(&mut rd).await {
            if tx.send(ev).is_err() {
                break;
            }
        }
    });
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Some(Event::State(s)) => {
                    let mut m = model.lock().unwrap();
                    if m.view != s.screen {
                        m.view = s.screen;
                        if m.view.is_none() {
                            m.last_frame = None;
                        }
                    }
                }
                Some(Event::Frame(jpeg)) => {
                    let img = decode(&jpeg);
                    decoded += 1;
                    if decoded == 1 || img.is_none() {
                        log(&format!(
                            "quadro {decoded}: {} bytes, {}",
                            jpeg.len(),
                            match &img {
                                Some(i) => format!("{}x{}", i.resolution()[0], i.resolution()[1]),
                                None => "não deu para decodificar".into(),
                            }
                        ));
                    }
                    if let Some(img) = img {
                        let mut m = model.lock().unwrap();
                        m.image = Some(img);
                        m.fresh = true;
                        m.last_frame = Some(Instant::now());
                    }
                }
                Some(Event::Closing) | None => {
                    log("o Crab fechou o canal");
                    return;
                }
                Some(Event::Log(_)) => {}
            },
            _ = tick.tick() => {}
        }
        if let Some(c) = ctx() {
            c.request_repaint();
        }
    }
}

pub fn decode(jpeg: &[u8]) -> Option<egui::ColorImage> {
    use zune_jpeg::{
        JpegDecoder,
        zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
    };
    // Sai em RGB (o decodificador não converte JPEG em RGB puro para RGBA); o alfa é posto
    // aqui.
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut d = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    let pixels = d.decode().ok()?;
    let (w, h) = d.output_dimensions()?;
    (pixels.len() == w * h * 3).then(|| egui::ColorImage::from_rgb([w, h], &pixels))
}

struct Viewer {
    model: Arc<Mutex<Model>>,
    texture: Option<TextureHandle>,
    /// Como a janela está: fora da tela (`None`), miniatura ou cheia (com o tamanho do quadro).
    shown: Option<Option<(bool, [usize; 2])>>,
}

impl eframe::App for Viewer {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let (view, image, want) = {
            let mut m = self.model.lock().unwrap();
            let image = if m.fresh { m.image.clone() } else { None };
            m.fresh = false;
            let stale = m.last_frame.is_none_or(|t| t.elapsed() > STALE);
            let want = m
                .view
                .as_ref()
                .filter(|_| !stale)
                .zip(m.image.as_ref().map(|i| i.resolution()))
                .map(|(v, size)| (v.maximized, size));
            (m.view.clone(), image, want)
        };
        // Mostra, esconde ou muda o tamanho quando o pedido muda.
        if self.shown != Some(want) {
            self.shown = Some(want);
            place(&ctx, frame, want);
        }
        // Olha de novo daqui a pouco: a tela pode ter parado de vir.
        ctx.request_repaint_after(Duration::from_millis(300));
        if let Some(img) = image {
            match &mut self.texture {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => {
                    self.texture = Some(ctx.load_texture("tela", img, egui::TextureOptions::LINEAR))
                }
            }
        }

        egui::Frame::NONE.fill(Color32::BLACK).show(ui, |ui| {
            let rect = ui.max_rect();
            if let Some(t) = &self.texture {
                let [w, h] = t.resolution();
                let k = (rect.width() / w as f32).min(rect.height() / h as f32);
                let r = egui::Rect::from_center_size(
                    rect.center(),
                    egui::vec2(w as f32 * k, h as f32 * k),
                );
                ui.painter().image(
                    t.id(),
                    r,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            if let Some(v) = &view {
                let hint = if v.maximized {
                    format!("{} · Ctrl+Alt+M: miniatura", v.name)
                } else {
                    format!("{} · Ctrl+Alt+M: tela cheia", v.name)
                };
                ui.painter().text(
                    rect.left_bottom() + egui::vec2(8.0, -6.0),
                    egui::Align2::LEFT_BOTTOM,
                    hint,
                    egui::FontId::proportional(12.0),
                    Color32::from_white_alpha(200),
                );
                if v.maximized {
                    // O cursor do Windows fica parado no meio da tela: some sobre a tela vista.
                    ctx.set_cursor_icon(egui::CursorIcon::None);
                }
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new("Crab").color(Color32::GRAY));
                });
            }
        });
    }
}

/// Miniatura: um quarto da largura, no canto de baixo à direita. Cheia: a tela inteira.
#[cfg(windows)]
fn place(_ctx: &egui::Context, frame: &eframe::Frame, want: Option<(bool, [usize; 2])>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = frame.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(h) = handle.as_raw() else {
        return;
    };
    let hwnd = h.hwnd.get();
    use crate::winui::viewer;

    let rect = want.map(|(maximized, [iw, ih])| {
        let ((wx, wy, ww, wh), (fw, fh)) = viewer::areas();
        if maximized {
            (0, 0, fw, fh)
        } else {
            let w = (ww / 4).max(320);
            let h = (w as i64 * ih as i64 / iw.max(1) as i64) as i32;
            (wx + ww - w - 16, wy + wh - h - 16, w, h)
        }
    });
    log(&format!("janela: {rect:?}"));
    viewer::place(hwnd, rect);
}

#[cfg(not(windows))]
fn place(ctx: &egui::Context, _frame: &eframe::Frame, want: Option<(bool, [usize; 2])>) {
    match want {
        None => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
        Some((maximized, [iw, ih])) => {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(maximized));
            if !maximized {
                let w = 400.0;
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                    w,
                    w * ih as f32 / iw.max(1) as f32,
                )));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Decodifica um quadro capturado (`CRAB_QUADRO=arquivo.jpg`). Manual.
    #[test]
    #[ignore]
    fn decodifica_quadro_capturado() {
        let path = std::env::var("CRAB_QUADRO").expect("CRAB_QUADRO");
        let jpeg = std::fs::read(path).unwrap();
        let img = super::decode(&jpeg).expect("não decodificou");
        println!("ok: {:?}", img.resolution());
    }
}
