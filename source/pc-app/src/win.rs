//! Small Windows helpers: embedding the TV view, taskbar buttons, message boxes, opening files.

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, PROPERTYKEY, RECT};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub type Hwnd = isize;

fn h(x: Hwnd) -> HWND {
    HWND(x as *mut core::ffi::c_void)
}

pub fn find_window(title: &str) -> Option<Hwnd> {
    unsafe { FindWindowW(PCWSTR::null(), &HSTRING::from(title)).ok().map(|w| w.0 as isize) }
        .filter(|&w| w != 0)
}

/// Gives a window its own taskbar button and group ("TVControl.App", "TVControl.App.Files").
pub fn set_window_app_id(hwnd: Hwnd, app_id: &str) {
    unsafe {
        let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(h(hwnd)) else { return };
        let text: Vec<u16> = app_id.encode_utf16().chain([0]).collect();
        // PROPVARIANT { vt = VT_LPWSTR (31), pwszVal = text }: built by hand, never freed by us
        let raw: [u64; 3] = [31, text.as_ptr() as u64, 0];
        let key = PROPERTYKEY {
            fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
            pid: 5,
        };
        let _ = store.SetValue(&key, raw.as_ptr() as *const PROPVARIANT);
        let _ = store.Commit();
    }
}

/// Lets child windows (the TV view) draw on top without our own drawing flickering over them.
pub fn set_clip_children(hwnd: Hwnd) {
    unsafe {
        let style = GetWindowLongPtrW(h(hwnd), GWL_STYLE);
        SetWindowLongPtrW(h(hwnd), GWL_STYLE, style | (WS_CLIPCHILDREN.0 as isize));
    }
}

/// Turns scrcpy's own window into a child of ours. Returns false if it did not take yet.
pub fn embed_child(child: Hwnd, parent: Hwnd) -> bool {
    unsafe {
        let style = GetWindowLongPtrW(h(child), GWL_STYLE) as u32;
        let style = (style & !(WS_POPUP.0 | WS_CAPTION.0 | WS_THICKFRAME.0)) | WS_CHILD.0 | WS_VISIBLE.0;
        SetWindowLongPtrW(h(child), GWL_STYLE, style as i32 as isize);
        let _ = SetParent(h(child), Some(h(parent)));
        GetAncestor(h(child), GA_PARENT).0 as isize == parent
    }
}

pub fn move_child(child: Hwnd, x: i32, y: i32, w: i32, hgt: i32) {
    unsafe {
        let _ = MoveWindow(h(child), x, y, w, hgt, true);
    }
}

pub fn is_window(w: Hwnd) -> bool {
    unsafe { IsWindow(Some(h(w))).as_bool() }
}

/// The screen minus the taskbar, in physical pixels.
pub fn work_area() -> (i32, i32, i32, i32) {
    let mut r = RECT::default();
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut r as *mut RECT as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    (r.left, r.top, r.right, r.bottom)
}

pub fn is_minimized(w: Hwnd) -> bool {
    unsafe { IsIconic(h(w)).as_bool() }
}

pub fn is_foreground(w: Hwnd) -> bool {
    unsafe { GetForegroundWindow().0 as isize == w }
}

pub fn bring_to_front(w: Hwnd) {
    unsafe {
        let _ = ShowWindow(h(w), SW_RESTORE);
        let _ = SetForegroundWindow(h(w));
    }
}

/// A Windows message box. With `ask` it has Yes/No and returns true for Yes.
pub fn message(owner: Option<Hwnd>, title: &str, text: &str, ask: bool, warning: bool) -> bool {
    let mut style = if ask { MB_YESNO } else { MB_OK };
    style |= if warning { MB_ICONWARNING } else if ask { MB_ICONQUESTION } else { MB_ICONINFORMATION };
    style |= MB_SETFOREGROUND;
    unsafe {
        let r = MessageBoxW(owner.map(h), &HSTRING::from(text), &HSTRING::from(title), style);
        r == IDYES
    }
}

/// Opens a file with its usual Windows program.
pub fn shell_open(path: &std::path::Path) {
    unsafe {
        ShellExecuteW(
            None,
            &HSTRING::from("open"),
            &HSTRING::from(path.as_os_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn set_process_app_id(id: &str) {
    unsafe {
        let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(id));
    }
}

/// The window icon, drawn in code: "tv" (orange TV) or "folder" (yellow folder).
pub fn icon_rgba(kind: &str) -> (Vec<u8>, u32, u32) {
    let n = 64usize;
    let mut px = vec![0u8; n * n * 4];
    let mut rect = |x0: f32, y0: f32, x1: f32, y1: f32, r: f32, c: [u8; 3]| {
        for y in 0..n {
            for x in 0..n {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                if fx < x0 || fx > x1 || fy < y0 || fy > y1 {
                    continue;
                }
                // rounded corners
                let cx = fx.clamp(x0 + r, x1 - r);
                let cy = fy.clamp(y0 + r, y1 - r);
                if (fx - cx).powi(2) + (fy - cy).powi(2) > r * r {
                    continue;
                }
                let i = (y * n + x) * 4;
                px[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
    };
    if kind == "folder" {
        rect(4.0, 10.0, 30.0, 25.0, 3.5, [0xd9, 0xa2, 0x1b]);
        rect(4.0, 17.5, 60.0, 55.0, 4.5, [0xf6, 0xc4, 0x45]);
    } else {
        rect(3.0, 9.0, 61.0, 49.0, 5.5, [0xe8, 0x55, 0x3a]);
        rect(8.0, 14.0, 56.0, 44.0, 2.5, [0x1c, 0x1c, 0x1c]);
        rect(24.0, 50.0, 40.0, 56.0, 0.5, [0xe8, 0x55, 0x3a]);
    }
    (px, n as u32, n as u32)
}
