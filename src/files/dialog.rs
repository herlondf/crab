//! Windows: o seletor de pasta e de arquivos do sistema (`IFileOpenDialog`).
//!
//! O servidor roda sem janela; a caixa ganha uma janela dona invisível, posta em primeiro plano
//! (o Windows só deixa um processo roubar o foco se ele se juntar à fila de entrada da janela
//! da frente por um instante).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::HWND,
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
            },
            Threading::{AttachThreadInput, GetCurrentThreadId},
        },
        UI::{
            Shell::{
                FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
                FileOpenDialog, IFileDialogCustomize, IFileOpenDialog, IShellItem,
                SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
            },
            WindowsAndMessaging::{
                BringWindowToTop, CreateWindowExW, DestroyWindow, GetForegroundWindow,
                GetSystemMetrics, GetWindowThreadProcessId, MB_ICONWARNING, MB_OK,
                MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOWNA,
                SetForegroundWindow, ShowWindow, WINDOW_EX_STYLE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_POPUP,
            },
        },
    },
    core::{HSTRING, Interface, w},
};

const ALWAYS: u32 = 1;

/// Janela dona invisível, perto do centro da tela principal, em primeiro plano.
unsafe fn owner() -> Option<HWND> {
    // SAFETY: chamadas Win32 sem ponteiros; a janela é destruída por quem chamou.
    unsafe {
        // O seletor abre com o canto em cima da dona: assim ele fica perto do centro.
        let x = GetSystemMetrics(SM_CXSCREEN) / 2 - 320;
        let y = GetSystemMetrics(SM_CYSCREEN) / 2 - 240;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0),
            w!("STATIC"),
            w!("Crab"),
            WS_POPUP,
            x,
            y,
            0,
            0,
            None,
            None,
            None,
            None,
        )
        .ok()?;
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached =
            fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        let _ = BringWindowToTop(hwnd);
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        Some(hwnd)
    }
}

/// Roda `f` numa thread própria com COM (o seletor exige apartamento de thread única).
async fn on_com_thread<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        // SAFETY: inicializa e finaliza o COM nesta thread, em volta de `f`.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                .ok()
                .context("CoInitializeEx")?;
        }
        let r = f();
        // SAFETY: par do CoInitializeEx acima.
        unsafe { CoUninitialize() };
        r
    })
    .await?
}

unsafe fn path_of(item: &IShellItem) -> Result<PathBuf> {
    // SAFETY: o texto vem do COM e é liberado com CoTaskMemFree.
    unsafe {
        let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let s = p.to_string()?;
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(PathBuf::from(s))
    }
}

/// Erro de "cancelado" do seletor (HRESULT_FROM_WIN32(ERROR_CANCELLED)).
fn is_cancel(e: &windows::core::Error) -> bool {
    e.code().0 as u32 == 0x800704C7
}

pub async fn pick_folder(title: &str, start: &Path) -> Result<Option<(PathBuf, bool)>> {
    let (title, start) = (HSTRING::from(title), HSTRING::from(start.as_os_str()));
    on_com_thread(move || {
        // SAFETY: objetos COM desta thread; a janela dona é destruída no fim.
        unsafe {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
            dialog.SetTitle(&title)?;
            dialog.SetOkButtonLabel(w!("Salvar aqui"))?;
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(&start, None) {
                let _ = dialog.SetFolder(&folder);
            }
            let custom: IFileDialogCustomize = dialog.cast()?;
            custom.AddCheckButton(ALWAYS, w!("Usar sempre esta pasta"), false)?;
            let owner = owner();
            let shown = dialog.Show(owner);
            if let Some(h) = owner {
                let _ = DestroyWindow(h);
            }
            match shown {
                Ok(()) => {}
                Err(e) if is_cancel(&e) => return Ok(None),
                Err(e) => return Err(e.into()),
            }
            let path = path_of(&dialog.GetResult()?)?;
            let always = custom.GetCheckButtonState(ALWAYS)?.as_bool();
            Ok(Some((path, always)))
        }
    })
    .await
}

pub async fn pick_files(title: &str) -> Result<Vec<PathBuf>> {
    let title = HSTRING::from(title);
    on_com_thread(move || {
        // SAFETY: objetos COM desta thread; a janela dona é destruída no fim.
        unsafe {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(
                dialog.GetOptions()?
                    | FOS_ALLOWMULTISELECT
                    | FOS_FILEMUSTEXIST
                    | FOS_FORCEFILESYSTEM,
            )?;
            dialog.SetTitle(&title)?;
            dialog.SetOkButtonLabel(w!("Enviar"))?;
            let owner = owner();
            let shown = dialog.Show(owner);
            if let Some(h) = owner {
                let _ = DestroyWindow(h);
            }
            match shown {
                Ok(()) => {}
                Err(e) if is_cancel(&e) => return Ok(Vec::new()),
                Err(e) => return Err(e.into()),
            }
            let items = dialog.GetResults()?;
            let mut out = Vec::new();
            for i in 0..items.GetCount()? {
                out.push(path_of(&items.GetItemAt(i)?)?);
            }
            Ok(out)
        }
    })
    .await
}

/// Uma mensagem simples, na frente de tudo.
pub fn message(title: &str, text: &str) {
    let (title, text) = (HSTRING::from(title), HSTRING::from(text));
    // SAFETY: as strings vivem até o fim da chamada.
    unsafe {
        MessageBoxW(
            None,
            &text,
            &title,
            MB_OK | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND,
        );
    }
}
