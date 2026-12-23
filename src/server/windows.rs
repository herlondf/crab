//! Servidor no Windows: hooks de teclado e mouse, clipboard e pareamento.
//!
//! Os hooks de baixo nível (`WH_KEYBOARD_LL`, `WH_MOUSE_LL`) rodam numa thread com laço de
//! mensagens própria. Cada evento passa pela [`Focus`]; o hook só deixa o evento chegar ao
//! Windows quando o foco está no servidor. O Windows desiste de um hook que demora (cerca de
//! 1 s), então nada aqui bloqueia: o envio para a rede é por canal.

use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM},
        System::{
            Console::FreeConsole, DataExchange::GetClipboardSequenceNumber,
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::KeyboardAndMouse::GetAsyncKeyState,
            WindowsAndMessaging::{
                CallNextHookEx, DispatchMessageW, FindWindowW, GetMessageW, GetSystemMetrics, IDNO,
                IDYES, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, LLMHF_INJECTED,
                MB_ICONQUESTION, MB_SETFOREGROUND, MB_SYSTEMMODAL, MB_TOPMOST, MB_YESNO, MSG,
                MSLLHOOKSTRUCT, MessageBoxW, PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
                SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetCursorPos, SetWindowsHookExW,
                TranslateMessage, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_COMMAND, WM_LBUTTONDOWN,
                WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
                WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
            },
        },
    },
    core::HSTRING,
};

use super::{
    ALL, ClientId, Place, Platform,
    focus::{Focus, Out},
};
use crate::{
    config::ServerConfig,
    keymap::{self, ev},
    proto::{self, Msg, Rect},
};

/// Estado que os hooks enxergam. Hook de baixo nível não recebe contexto, então é global.
struct Hooks {
    focus: Mutex<Focus>,
    tx: mpsc::UnboundedSender<(ClientId, Msg)>,
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// Uma caixa de pareamento por vez. Ela continua aberta mesmo depois de o servidor desistir de
/// esperar; enquanto estiver, novos pedidos são recusados em vez de empilhar caixas.
static DIALOG_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Virtual-key de cada tecla vista (keycode do evdev -> vk), para conferir com
/// `GetAsyncKeyState` se ela ainda está apertada. Só o hook mexe aqui.
static VK_OF: Mutex<Option<std::collections::HashMap<u32, u32>>> = Mutex::new(None);

/// Confere com o Windows o que a [`Focus`] acha que está apertado do lado do servidor.
fn prune(focus: &mut Focus) {
    let vks = VK_OF.lock().unwrap();
    // SAFETY: GetAsyncKeyState não tem pré-condições.
    let down = |vk: u32| unsafe { GetAsyncKeyState(vk as i32) } < 0;
    let key_down = |code: u32| {
        vks.as_ref()
            .and_then(|m| m.get(&code))
            .is_some_and(|&vk| down(vk))
    };
    // Botões físicos (o esquerdo e o direito podem estar trocados nas configurações).
    let any_button = [0x01, 0x02, 0x04, 0x05, 0x06].into_iter().any(down);
    focus.prune_local(key_down, any_button);
}

/// Ctrl e Alt apertados (vistos no hook, dos dois lados) e o V de um Ctrl+V de arquivos, que
/// é engolido até soltar.
static CTRL: AtomicBool = AtomicBool::new(false);
static ALT: AtomicBool = AtomicBool::new(false);
static EAT_V: AtomicBool = AtomicBool::new(false);
const KEY_V: u32 = 47;

/// Ctrl+V com arquivos copiados do outro lado: no lugar de colar texto, a cópia de arquivos
/// começa (quem recebe pergunta onde salvar). `true`: engolir a tecla.
fn paste_files(code: u32, pressed: bool, active: Option<ClientId>) -> bool {
    let remote = active.is_some();
    match code {
        ev::KEY_LEFTCTRL | ev::KEY_RIGHTCTRL => CTRL.store(pressed, Ordering::Relaxed),
        ev::KEY_LEFTALT | ev::KEY_RIGHTALT => ALT.store(pressed, Ordering::Relaxed),
        _ => {}
    }
    if code != KEY_V {
        return false;
    }
    if EAT_V.load(Ordering::Relaxed) {
        if !pressed {
            EAT_V.store(false, Ordering::Relaxed);
        }
        return true; // o auto-repeat e o soltar do V engolido
    }
    if !pressed || !CTRL.load(Ordering::Relaxed) || ALT.load(Ordering::Relaxed) {
        return false;
    }
    match crate::files::paste_action(remote) {
        crate::files::Paste::Pass => false,
        crate::files::Paste::Send(id) => {
            let Some(to) = active else { return false };
            info!("Ctrl+V no outro computador: enviando os arquivos copiados aqui");
            EAT_V.store(true, Ordering::Relaxed);
            crate::files::authorize_and_paste(id, to);
            true
        }
        crate::files::Paste::Receive(id) => {
            info!("Ctrl+V aqui: trazendo os arquivos copiados no outro computador");
            EAT_V.store(true, Ordering::Relaxed);
            crate::files::spawn(crate::files::receive_here(id));
            true
        }
    }
}

/// `Ctrl+Alt+M` com o foco num computador que mostra a tela: miniatura ↔ tela cheia. O M
/// fica no Windows (não vai ao cliente) até soltar.
fn maximize_key(code: u32, pressed: bool, active: Option<ClientId>) -> bool {
    const KEY_M: u32 = 50;
    static EAT_M: AtomicBool = AtomicBool::new(false);
    if code != KEY_M {
        return false;
    }
    if EAT_M.load(Ordering::Relaxed) {
        if !pressed {
            EAT_M.store(false, Ordering::Relaxed);
        }
        return true;
    }
    let Some(active) = active else { return false };
    if pressed
        && CTRL.load(Ordering::Relaxed)
        && ALT.load(Ordering::Relaxed)
        && crate::screen::toggle_maximize(active)
    {
        EAT_M.store(true, Ordering::Relaxed);
        return true;
    }
    false
}

/// O texto que veio do cliente e foi posto no clipboard, para não devolvê-lo.
static LAST_REMOTE_CLIP: Mutex<Option<String>> = Mutex::new(None);

/// O que a captura gera: cada mensagem com o cliente de destino.
pub type Events = mpsc::UnboundedReceiver<(ClientId, Msg)>;

pub fn start(cfg: &ServerConfig) -> Result<(Arc<dyn Platform>, Events)> {
    // Coordenadas físicas em todas as telas, iguais às do hook.
    // SAFETY: chamada simples, antes de qualquer janela.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let switch_key = keymap::switch_key(&cfg.switch_key).with_context(|| {
        format!(
            "tecla de troca desconhecida: \"{}\" (use ScrollLock, Pause, PrintScreen, Insert, RightCtrl, F13 ou F24)",
            cfg.switch_key
        )
    })?;
    let local = virtual_screen();
    info!(?local, side = ?cfg.client_side, key = %cfg.switch_key, "tela do servidor");

    let (tx, rx) = mpsc::unbounded_channel();
    crate::files::set_outbox_many(tx.clone());
    crate::screen::set_outbox(tx.clone());
    if HOOKS
        .set(Hooks {
            focus: Mutex::new(Focus::new(switch_key, local)),
            tx: tx.clone(),
        })
        .is_err()
    {
        bail!("os hooks já foram iniciados");
    }

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    std::thread::Builder::new()
        .name("crab-hooks".into())
        .spawn(move || hook_thread(ready_tx))?;
    ready_rx
        .recv_timeout(Duration::from_secs(5))
        .context("a thread dos hooks não respondeu")??;

    std::thread::Builder::new()
        .name("crab-clipboard".into())
        .spawn(move || clipboard_watch(tx))?;

    Ok((Arc::new(WinPlatform), rx))
}

/// Muda onde um cliente encosta, na hora.
pub fn set_place(id: ClientId, place: Place) {
    if let Some(hooks) = HOOKS.get() {
        let out = hooks.focus.lock().unwrap().set_place(id, place);
        apply(hooks, out);
    }
}

/// Muda a tecla de troca na hora (pela bandeja). `false` se o nome não existir.
pub fn set_switch_key(name: &str) -> bool {
    let (Some(hooks), Some(code)) = (HOOKS.get(), keymap::switch_key(name)) else {
        return false;
    };
    hooks.focus.lock().unwrap().set_switch_key(code);
    true
}

/// Proteção para o servidor sem privilégios: se uma janela elevada (aberta como administrador)
/// ganhar o foco com o foco do Crab no cliente, o hook fica cego e o foco ficaria preso. Volta
/// o foco ao Windows. Chamado a cada 250 ms pela bandeja. `true` se devolveu.
pub fn guard_elevated_foreground() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    if *ELEVATED.get_or_init(super::admin::is_elevated) {
        return false;
    }
    let Some(hooks) = HOOKS.get() else {
        return false;
    };
    if !hooks.focus.lock().unwrap().is_remote() || !foreground_is_elevated() {
        return false;
    }
    let out = hooks.focus.lock().unwrap().release();
    apply(hooks, out);
    if !WARNED.swap(true, Ordering::Relaxed) {
        warn!(
            "uma janela aberta como administrador ganhou o foco: o Crab sem privilégios não vê o teclado dela; o foco voltou a este computador. Use \"Corrigir\" na janela do Crab."
        );
    }
    true
}

fn foreground_is_elevated() -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    };
    // SAFETY: handles abertos aqui e fechados no fim; buffers locais.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut token = HANDLE::default();
        // Sem acesso ao token de um processo elevado: conta como elevado.
        let elevated = if OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok() {
            let mut e = TOKEN_ELEVATION::default();
            let mut len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut e as *mut _ as *mut _),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(token);
            ok && e.TokenIsElevated != 0
        } else {
            true
        };
        let _ = CloseHandle(process);
        elevated
    }
}

/// Solta o console quando o servidor roda em segundo plano.
pub fn detach_console() {
    // SAFETY: sem pré-condições; falha se não houver console, o que não importa.
    unsafe {
        let _ = FreeConsole();
    }
}

/// A área de todas as telas (para a janela desenhar a disposição).
pub fn screen() -> Rect {
    virtual_screen()
}

fn virtual_screen() -> Rect {
    // SAFETY: GetSystemMetrics não tem pré-condições.
    unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32,
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32,
        }
    }
}

fn hook_thread(ready: std::sync::mpsc::Sender<Result<()>>) {
    // SAFETY: os hooks ficam instalados enquanto esta thread roda o laço de mensagens, que é
    // o que o Windows exige para chamar os procs.
    unsafe {
        let module = match GetModuleHandleW(None) {
            Ok(m) => HINSTANCE(m.0),
            Err(e) => {
                let _ = ready.send(Err(e.into()));
                return;
            }
        };
        let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(module), 0);
        let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(module), 0);
        match (kb, mouse) {
            (Ok(_), Ok(_)) => {
                let _ = ready.send(Ok(()));
            }
            (Err(e), _) | (_, Err(e)) => {
                let _ = ready.send(Err(anyhow::anyhow!("SetWindowsHookEx falhou: {e}")));
                return;
            }
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Aplica a decisão da [`Focus`]. Devolve `true` se o evento deve ser engolido.
fn apply(hooks: &Hooks, out: Out) -> bool {
    for (to, msg) in out.msgs {
        if matches!(msg, Msg::Enter { .. }) {
            crate::files::note_focus(to);
        }
        let _ = hooks.tx.send((to, msg));
    }
    if let Some((x, y)) = out.warp {
        // SAFETY: SetCursorPos não tem pré-condições.
        unsafe {
            let _ = SetCursorPos(x, y);
        }
    }
    out.block
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0
        && let Some(hooks) = HOOKS.get()
    {
        // SAFETY: para WH_KEYBOARD_LL, lparam aponta para um KBDLLHOOKSTRUCT válido.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.flags.0 & LLKHF_INJECTED.0 == 0 && handle_key(hooks, info) {
            return LRESULT(1);
        }
    }
    // SAFETY: repassa os parâmetros recebidos.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn handle_key(hooks: &Hooks, info: &KBDLLHOOKSTRUCT) -> bool {
    let pressed = info.flags.0 & LLKHF_UP.0 == 0;
    let extended = info.flags.0 & LLKHF_EXTENDED.0 != 0;
    let mut focus = hooks.focus.lock().unwrap();

    // Ctrl falso que o Windows manda junto com o AltGr (scancode 0x21D). O Linux faz o AltGr
    // sozinho; mandar esse Ctrl viraria Ctrl+Alt.
    let fake = info.scanCode & 0x200 != 0
        // Shift falso das setas/Home/End com NumLock ligado (E0 2A, E0 36).
        || (extended && (info.scanCode == 0x2A || info.scanCode == 0x36));
    let evdev = if fake {
        None
    } else if info.vkCode == keymap::VK_PAUSE {
        Some(ev::KEY_PAUSE)
    } else {
        keymap::scancode_to_evdev(info.scanCode, extended)
    };

    let Some(code) = evdev else {
        if !fake {
            debug!(
                vk = info.vkCode,
                scan = info.scanCode,
                extended,
                "tecla sem mapa"
            );
        }
        return focus.is_remote();
    };
    VK_OF
        .lock()
        .unwrap()
        .get_or_insert_with(Default::default)
        .insert(code, info.vkCode);
    prune(&mut focus);
    if paste_files(code, pressed, focus.active()) || maximize_key(code, pressed, focus.active()) {
        return true;
    }
    let out = focus.key(code, pressed);
    drop(focus);
    tracing::trace!(
        code,
        pressed,
        sent = !out.msgs.is_empty(),
        block = out.block,
        "tecla"
    );
    apply(hooks, out)
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0
        && let Some(hooks) = HOOKS.get()
    {
        // SAFETY: para WH_MOUSE_LL, lparam aponta para um MSLLHOOKSTRUCT válido.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if info.flags & LLMHF_INJECTED == 0 && handle_mouse(hooks, wparam.0 as u32, info) {
            return LRESULT(1);
        }
    }
    // SAFETY: repassa os parâmetros recebidos.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn handle_mouse(hooks: &Hooks, message: u32, info: &MSLLHOOKSTRUCT) -> bool {
    let mut focus = hooks.focus.lock().unwrap();
    let wheel = (info.mouseData >> 16) as u16 as i16 as i32;
    let out = match message {
        WM_MOUSEMOVE => {
            let screen = virtual_screen();
            focus.set_local(screen);
            prune(&mut focus);
            focus.motion(info.pt.x, info.pt.y)
        }
        WM_LBUTTONDOWN => focus.button(ev::BTN_LEFT, true),
        WM_LBUTTONUP => focus.button(ev::BTN_LEFT, false),
        WM_RBUTTONDOWN => focus.button(ev::BTN_RIGHT, true),
        WM_RBUTTONUP => focus.button(ev::BTN_RIGHT, false),
        WM_MBUTTONDOWN => focus.button(ev::BTN_MIDDLE, true),
        WM_MBUTTONUP => focus.button(ev::BTN_MIDDLE, false),
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let Some(code) = keymap::button_to_evdev(3 + (info.mouseData >> 16)) else {
                return focus.is_remote();
            };
            focus.button(code, message == WM_XBUTTONDOWN)
        }
        // Windows: positivo é rolar para cima. Linux: positivo é para baixo.
        WM_MOUSEWHEEL => focus.wheel(0, -wheel),
        WM_MOUSEHWHEEL => focus.wheel(wheel, 0),
        _ => return false,
    };
    drop(focus);
    apply(hooks, out)
}

struct WinPlatform;

impl Platform for WinPlatform {
    fn set_client(&self, id: ClientId, _name: &str, client: Option<(Rect, Place)>) {
        if let Some(hooks) = HOOKS.get() {
            let out = hooks.focus.lock().unwrap().set_client(id, client);
            apply(hooks, out);
        }
    }

    fn set_clipboard(&self, _from: ClientId, text: String) {
        match arboard::Clipboard::new().and_then(|mut c| c.set_text(text.clone())) {
            Ok(()) => *LAST_REMOTE_CLIP.lock().unwrap() = Some(text),
            Err(err) => warn!(%err, "não deu para escrever no clipboard"),
        }
    }

    fn confirm_pairing(&self, name: &str, code: &str) -> bool {
        if DIALOG_OPEN.swap(true, Ordering::SeqCst) {
            warn!(%name, "já há uma caixa de pareamento aberta");
            return false;
        }
        let text = HSTRING::from(format!(
            "O computador \"{name}\" quer usar o teclado e o mouse deste computador.\n\n\
             Código: {code}\n\n\
             Confira se o mesmo código aparece no outro computador. Aceitar?"
        ));
        let title = HSTRING::from("Crab: pareamento");
        // SAFETY: as strings vivem até o fim da chamada.
        let answer = unsafe {
            MessageBoxW(
                None,
                &text,
                &title,
                MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND | MB_SYSTEMMODAL,
            )
        };
        DIALOG_OPEN.store(false, Ordering::SeqCst);
        answer == IDYES
    }

    fn dismiss_pairing(&self, accept: bool) {
        // Aperta o botão da caixa aberta, como se o usuário tivesse clicado.
        let title = HSTRING::from("Crab: pareamento");
        // SAFETY: só procura a janela pelo título e manda um WM_COMMAND para ela.
        unsafe {
            if let Ok(hwnd) = FindWindowW(None, &title) {
                let id = if accept { IDYES } else { IDNO };
                let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(id.0 as usize), LPARAM(0));
            }
        }
    }
}

/// Olha o número de sequência do clipboard e manda o texto novo ao cliente.
fn clipboard_watch(tx: mpsc::UnboundedSender<(ClientId, Msg)>) {
    // SAFETY: GetClipboardSequenceNumber não tem pré-condições.
    let mut last_seq = unsafe { GetClipboardSequenceNumber() };
    let mut clipboard = None;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        if tx.is_closed() {
            return;
        }
        // SAFETY: idem.
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq == last_seq {
            continue;
        }
        last_seq = seq;
        if clipboard.is_none() {
            clipboard = arboard::Clipboard::new().ok();
        }
        let Some(c) = clipboard.as_mut() else {
            continue;
        };
        // Arquivos copiados (Explorer): vai só a oferta; o conteúdo, num Ctrl+V do outro lado.
        if let Ok(paths) = c.get().file_list()
            && !paths.is_empty()
        {
            let msg = crate::files::offer_local(paths);
            crate::files::send_msg(None, msg);
            continue;
        }
        let text = match c.get_text() {
            Ok(text) => text,
            Err(arboard::Error::ContentNotAvailable) => continue, // imagem, arquivo...
            Err(err) => {
                debug!(%err, "clipboard ocupado");
                continue;
            }
        };
        if text.is_empty() {
            continue;
        }
        // O que veio do cliente não volta para ele.
        if LAST_REMOTE_CLIP.lock().unwrap().as_deref() == Some(text.as_str()) {
            continue;
        }
        let text = proto::clip_text(&text).to_owned();
        debug!(bytes = text.len(), "clipboard do Windows mudou");
        crate::files::note_text();
        let _ = tx.send((ALL, Msg::Clipboard { text }));
    }
}
