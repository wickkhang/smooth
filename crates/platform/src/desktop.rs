//! Show or restore the desktop via Explorer's taskbar, COM, or Win+D fallback,
//! plus Aero Peek hover preview.
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use windows::core::{w, BOOL, HRESULT, PCSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{IShellDispatch4, Shell};
use windows::Win32::UI::WindowsAndMessaging::*;

const OURS: usize = 0x534d_4f4f;
/// Explorer's built-in `ToggleDesktop` command id on `Shell_TrayWnd`.
const TOGGLE_DESKTOP: usize = 407;

static PEEKING: AtomicBool = AtomicBool::new(false);
static PEEK_TOGGLED: AtomicBool = AtomicBool::new(false);

/// Toggle the desktop without blocking the UI thread.
pub fn toggle() {
    let was_peeking = PEEKING.swap(false, SeqCst);
    let was_toggled = PEEK_TOGGLED.swap(false, SeqCst);
    if was_peeking && was_toggled {
        // Preview already restored the windows; clicking commits that state.
        return;
    }
    std::thread::spawn(move || {
        if was_peeking {
            dwm_peek(false);
        }
        do_toggle();
    });
}

/// Start (`true`) or end (`false`) hover preview, matching Windows Aero Peek.
pub fn peek(on: bool) {
    if on {
        if PEEKING.swap(true, SeqCst) {
            return;
        }
        std::thread::spawn(|| {
            if !PEEKING.load(SeqCst) {
                return;
            }
            if on_desktop() {
                PEEK_TOGGLED.store(true, SeqCst);
                do_toggle();
            } else {
                PEEK_TOGGLED.store(false, SeqCst);
                dwm_peek(true);
            }
        });
    } else {
        if !PEEKING.swap(false, SeqCst) {
            return;
        }
        let was_toggled = PEEK_TOGGLED.swap(false, SeqCst);
        std::thread::spawn(move || {
            if was_toggled {
                do_toggle();
            } else {
                dwm_peek(false);
            }
        });
    }
}

fn do_toggle() {
    // Smooth hosts its own `Shell_TrayWnd` for tray icons, which intercepts
    // `IShellDispatch4::ToggleDesktop`'s `FindWindowW("Shell_TrayWnd")` lookup.
    // Target Explorer's real `Shell_TrayWnd` directly first.
    if toggle_explorer() {
        return;
    }
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if toggle_com().is_err() {
        toggle_hotkey();
    }
    if hr.is_ok() {
        unsafe {
            CoUninitialize();
        }
    }
}

fn toggle_explorer() -> bool {
    let Some(&tray) = crate::taskbar::explorer_bars().first() else {
        return false;
    };
    unsafe { PostMessageW(Some(tray), WM_COMMAND, WPARAM(TOGGLE_DESKTOP), LPARAM(0)).is_ok() }
}

fn toggle_com() -> windows::core::Result<()> {
    unsafe {
        let shell: IShellDispatch4 = CoCreateInstance(&Shell, None, CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER)?;
        shell.ToggleDesktop()
    }
}

fn dwm_peek(on: bool) {
    type FnPeek = unsafe extern "system" fn(BOOL, HWND, HWND, u32, usize) -> HRESULT;
    unsafe {
        let Ok(dll) = LoadLibraryW(w!("dwmapi.dll")) else { return };
        // Ordinal 113: DwmpActivateLivePreview(fActivate, hWndExclude, hWndInsertBefore, uFlag=1, 0)
        if let Some(p) = GetProcAddress(dll, PCSTR(113 as *const u8)) {
            let f: FnPeek = std::mem::transmute(p);
            let _ = f(BOOL(on as i32), HWND::default(), HWND::default(), 1, 0);
        }
    }
}

/// True when the desktop (`Progman`/`WorkerW`) sits above all normal app windows.
fn on_desktop() -> bool {
    unsafe extern "system" fn visit(h: HWND, l: LPARAM) -> BOOL {
        unsafe {
            let state = &mut *(l.0 as *mut Option<bool>);
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                return true.into();
            }
            let mut buf = [0u16; 64];
            let n = GetClassNameW(h, &mut buf).max(0) as usize;
            let cls = String::from_utf16_lossy(&buf[..n]);
            if matches!(cls.as_str(), "Progman" | "WorkerW") {
                *state = Some(true);
                return false.into();
            }
            if matches!(cls.as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
                return true.into();
            }
            let ex = WINDOW_EX_STYLE(GetWindowLongW(h, GWL_EXSTYLE) as u32);
            if ex.contains(WS_EX_TOOLWINDOW) || ex.contains(WS_EX_NOACTIVATE) || ex.contains(WS_EX_TRANSPARENT | WS_EX_LAYERED) {
                return true.into();
            }
            if GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return true.into();
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
            if cloaked != 0 {
                return true.into();
            }
            *state = Some(false);
            false.into()
        }
    }
    let mut result: Option<bool> = None;
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut result as *mut _ as isize));
    }
    result.unwrap_or(true)
}

fn key(v: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: v,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                dwExtraInfo: OURS,
                ..Default::default()
            },
        },
    }
}

fn toggle_hotkey() {
    unsafe {
        SendInput(&[key(VK_LWIN, false), key(VK_D, false), key(VK_D, true), key(VK_LWIN, true)], size_of::<INPUT>() as i32);
    }
}
