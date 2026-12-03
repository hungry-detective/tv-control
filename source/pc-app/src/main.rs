//! TV Control: watch and control an Android TV from a Windows laptop, and show the laptop on the TV.
//!
//! - TV view: scrcpy (in scrcpy\), embedded in the window; click and type on it directly.
//! - Buttons: raw remote-control key events over one adb shell kept open (instant on the TV).
//! - Laptop -> TV: the "Laptop Mirror" app on the TV (tv-mirror.apk), with sound.
//! - Phone remote on port 8080, TV files window, screen off, drag-and-drop.
#![windows_subsystem = "windows"]

mod app;
mod files;
mod mirror;
mod phone;
mod phone_page;
mod state;
mod tv;
mod ui;
mod win;

use std::sync::Arc;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--test-encoder" {
        let report = mirror::selftest(&args[2]);
        let _ = std::fs::write(format!("{}.txt", args[2]), report);
        return Ok(());
    }
    win::set_process_app_id("TVControl.App");
    // TV views left behind by an earlier run of this app (not the Screen-off helper)
    tv::powershell(
        "Get-CimInstance Win32_Process -Filter \"name='scrcpy.exe'\" | ? CommandLine -match 'tvscreen-' | \
         % { Stop-Process -Id $_.ProcessId -Force }",
    );
    tv::load_last_tv();

    // 980 x 570, centred in the screen minus the taskbar
    let scale = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
    let (l, t, r, b) = win::work_area();
    let (aw, ah) = ((r - l) as f32 / scale, (b - t) as f32 / scale);
    let (w, h) = (980f32.min(aw), 570f32.min(ah));
    let pos = egui::pos2(l as f32 / scale + (aw - w) / 2.0, t as f32 / scale + (ah - h) / 2.0);
    let (icon, iw, ih) = win::icon_rgba("tv");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("TV Control")
            .with_decorations(false)
            .with_inner_size([w, h])
            .with_position(pos)
            .with_min_inner_size([420.0, 300.0])
            .with_drag_and_drop(true)
            .with_icon(egui::IconData { rgba: icon, width: iw, height: ih }),
        persist_window: false,
        ..Default::default()
    };
    let shared = Arc::new(state::Shared::new());
    eframe::run_native(
        "TV Control",
        options,
        Box::new(move |cc| Ok(Box::new(app::TvApp::new(cc, shared)))),
    )
}
