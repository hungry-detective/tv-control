//! The main window: the TV's screen (scrcpy, embedded) and the remote-control buttons beside it.

use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, Context, CursorIcon, Rect, Sense, TextureHandle, Ui,
    ViewportBuilder, ViewportCommand, ViewportId,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::files::{FilesWin, Kind, St, Transfer};
use crate::mirror::Mirror;
use crate::phone::PhoneServer;
use crate::state::{Event, Shared};
use crate::tv::{self, load_setting, save_setting, NO_WINDOW};
use crate::ui::*;
use crate::win;

const SIDE_W: f32 = 176.0;
const RAIL_W: f32 = 54.0;
/// Media volume: the speaker's value if listed, else the first output's.
const VOL_CMD: &str = r"dumpsys audio | grep -A7 '^- STREAM_MUSIC:' | grep -m1 'Current:' | sed -E 's/.*\(speaker\): ([0-9]+).*/\1/; t; s/.*Current: [0-9a-fx]+ \([^)]*\): ([0-9]+).*/\1/'";

pub fn embed_title() -> String {
    format!("tvscreen-{}", std::process::id())
}

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Tv, // TV -> laptop (watch the TV here)
    Pc, // laptop -> TV
}

#[derive(Clone)]
enum Action {
    Key(&'static str),
    Keycode(&'static str),
    Launch(String, String),
    FindTv,
    ChangeTv,
}

#[derive(PartialEq, Clone, Copy)]
enum Popup {
    Apps,
    Numbers,
    Input,
}

pub struct TvApp {
    sh: Arc<Shared>,
    hwnd: isize,
    ws: WinState,
    mode: Mode,
    mirror: Mirror,
    phone: Option<PhoneServer>,
    scrcpy: Arc<Mutex<Option<Child>>>,
    starting: Arc<AtomicBool>,
    screen_hwnd: Option<isize>,
    screen_started: Option<Instant>,
    start_at: Option<Instant>,
    embed_retry: Option<(isize, Instant, u32)>,
    screen_msg: String,
    child_rect: Option<[i32; 4]>,
    panel_open: bool,
    popup: Option<Popup>,
    tip: Option<(String, Rect)>,
    phone_dlg: bool,
    notice: Option<(String, Instant)>,
    seen_once: bool,
    last_watch: Instant,
    icons: HashMap<String, Option<TextureHandle>>,
    files: Option<FilesWin>,
    send: Option<Transfer>,
    closed: bool,
    edge_rect: Rect,
    test_open: Option<(String, Instant)>,
    /// the address typed in the "connect your TV" box
    ip_input: String,
    connecting: Arc<AtomicBool>,
}

impl TvApp {
    pub fn new(cc: &eframe::CreationContext<'_>, sh: Arc<Shared>) -> Self {
        setup(&cc.egui_ctx);
        let _ = sh.ctx.set(cc.egui_ctx.clone());
        let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
            _ => 0,
        };
        if hwnd != 0 {
            win::set_clip_children(hwnd);
        }
        let phone = PhoneServer::start(sh.clone());
        {
            let sh = sh.clone();
            thread::spawn(move || watchdog(sh));
        }
        Self {
            sh,
            hwnd,
            ws: WinState::default(),
            mode: Mode::Tv,
            mirror: Mirror::default(),
            phone,
            scrcpy: Arc::new(Mutex::new(None)),
            starting: Arc::new(AtomicBool::new(false)),
            screen_hwnd: None,
            screen_started: None,
            start_at: None,
            embed_retry: None,
            screen_msg: "Opening TV screen…".into(),
            child_rect: None,
            panel_open: !load_setting("panel_folded").and_then(|v| v.as_bool()).unwrap_or(false),
            popup: None,
            tip: None,
            phone_dlg: false,
            notice: None,
            seen_once: false,
            last_watch: Instant::now(),
            icons: HashMap::new(),
            files: None,
            send: None,
            closed: false,
            edge_rect: Rect::NOTHING,
            // for testing without a mouse: TVC_OPEN=panel|rail|apps|numbers|input|files|phone
            test_open: std::env::var("TVC_OPEN").ok().map(|v| (v, Instant::now())),
            ip_input: tv::tv_ip(),
            connecting: Arc::new(AtomicBool::new(false)),
        }
    }

    fn online(&self) -> bool {
        self.sh.is_online()
    }

    fn status(&self, s: &str) {
        self.sh.set_status(s);
    }

    fn press(&self, k: &str) {
        self.sh.press(k);
    }

    fn needs_tv(&self) -> bool {
        if !self.online() {
            self.status("The TV is off - turn it on with its remote");
            return false;
        }
        true
    }

    // ---------------------------------------------------------------- TV view (scrcpy)

    fn scrcpy_alive(&self) -> bool {
        self.scrcpy.lock().unwrap().as_mut().map(|c| matches!(c.try_wait(), Ok(None))).unwrap_or(false)
    }

    fn start_screen(&mut self) {
        if self.starting.load(Ordering::SeqCst) || self.scrcpy_alive() {
            return;
        }
        self.starting.store(true, Ordering::SeqCst);
        self.screen_started = Some(Instant::now());
        self.screen_msg = "Opening TV screen…".into();
        self.screen_hwnd = None;
        // screen off: the view also keeps the TV panel dark (only ONE scrcpy may run at a time)
        let off = self.sh.screen_is_off();
        let (sh, slot, starting) = (self.sh.clone(), self.scrcpy.clone(), self.starting.clone());
        thread::spawn(move || {
            let t = tv::tv();
            tv::run_adb(&["connect", &t], Duration::from_secs(10));
            // A TV view closed abruptly can leave its helper running on the TV, holding the TV's
            // only hardware video encoder; then YouTube fails with "Something went wrong".
            tv::sh("pkill -f '^app_process / com.genymobile.scrcpy'; true", 10);
            thread::sleep(Duration::from_millis(300));
            let p = tv::paths();
            let log = std::fs::File::create(p.data.join("tv_view.log")).ok();
            let mut cmd = Command::new(p.scrcpy_dir.join("scrcpy.exe"));
            cmd.args(["-s", &t, "--window-title", &embed_title(), "--window-borderless", "--stay-awake",
                // This TV can only capture ~4 frames/s at full 1280x720 while a video plays,
                // but ~17/s at 800 wide (= the TV area of this window): smooth wins.
                "--max-size=800", "--max-fps=30", "--video-encoder=c2.android.avc.encoder", "--video-bit-rate=4M", "--video-buffer=50", "--no-audio"]);
            if off {
                cmd.arg("--turn-screen-off");
            }
            cmd.args(["--window-x", "-3000", "--window-y", "-3000"])
                .current_dir(&p.scrcpy_dir)
                .creation_flags(NO_WINDOW)
                .stdin(Stdio::null());
            if let Some(f) = log {
                if let Ok(f2) = f.try_clone() {
                    cmd.stdout(f).stderr(f2);
                }
            }
            let child = cmd.spawn();
            starting.store(false, Ordering::SeqCst);
            let Ok(child) = child else {
                sh.event(Event::ScreenFailed);
                return;
            };
            *slot.lock().unwrap() = Some(child);
            let alive = || slot.lock().unwrap().as_mut().map(|c| matches!(c.try_wait(), Ok(None))).unwrap_or(false);
            for _ in 0..150 {
                if let Some(h) = win::find_window(&embed_title()) {
                    // let scrcpy finish setting up its (off-screen) window first:
                    // grabbing it too early makes scrcpy crash (divide by zero)
                    thread::sleep(Duration::from_millis(1500));
                    if alive() {
                        sh.event(Event::Embed(h));
                        return;
                    }
                    break;
                }
                if !alive() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            sh.event(Event::ScreenFailed);
        });
    }

    fn stop_screen(&mut self) {
        if let Some(mut c) = self.scrcpy.lock().unwrap().take() {
            let _ = c.kill(); // its clean-up on the TV turns the panel back on
            let _ = c.wait();
        }
        self.screen_hwnd = None;
        self.child_rect = None;
    }

    fn embed(&mut self, h: isize) {
        if win::embed_child(h, self.hwnd) {
            self.embed_retry = None;
            self.screen_hwnd = Some(h);
            self.child_rect = None;
        } else {
            // scrcpy still creating its window: try again
            let n = self.embed_retry.map(|r| r.2).unwrap_or(0) + 1;
            self.embed_retry = if n < 50 { Some((h, Instant::now() + Duration::from_millis(200), n)) } else { None };
        }
    }

    fn screen_failed(&mut self) {
        self.screen_hwnd = None;
        self.screen_msg = "TV screen closed — click here to open it again".into();
    }

    fn restart_screen(&mut self) {
        self.stop_screen();
        self.screen_msg = "Switching…".into();
        self.screen_started = Some(Instant::now()); // keep the watcher from starting a second copy
        // the old view finishes its clean-up on the TV first, or the two collide
        self.start_at = Some(Instant::now() + Duration::from_secs(3));
    }

    fn watch_screen(&mut self) {
        let dead = !self.scrcpy_alive();
        if dead && self.screen_hwnd.is_some() {
            self.screen_failed();
        }
        let old = self.screen_started.map(|t| t.elapsed() > Duration::from_secs(8)).unwrap_or(true);
        if dead && self.online() && self.mode == Mode::Tv && old && self.start_at.is_none() && !self.starting.load(Ordering::SeqCst) {
            self.start_screen();
        }
    }

    // ---------------------------------------------------------------- screen off

    fn toggle_screen_off(&mut self) {
        if self.mode != Mode::Tv {
            self.status("Switch to TV → Laptop first");
            return;
        }
        let off = !self.sh.screen_is_off();
        self.sh.screen_off.store(off, Ordering::SeqCst);
        self.status(if off { "TV screen off and muted - TV view here only" } else { "TV screen on, sound back" });
        thread::spawn(move || if off { mute_tv() } else { unmute_tv() });
        self.restart_screen(); // the view restarts with/without screen-off
    }

    // ---------------------------------------------------------------- modes

    fn set_mode(&mut self, mode: Mode) {
        if mode == self.mode && mode == Mode::Pc {
            return;
        }
        self.mode = mode;
        if mode == Mode::Tv {
            self.mirror.stop();
            if self.online() {
                self.start_screen();
            }
            return;
        }
        // the TV is about to show the laptop: viewing it here would show the laptop twice
        self.stop_screen();
        self.screen_msg = "Your laptop screen is showing on the TV.\n\nClick here or TV → Laptop to stop sharing.".into();
        self.mirror.start(self.sh.clone());
    }

    fn on_online(&mut self, ok: bool) {
        if !ok && self.sh.screen_is_off() {
            // TV switched off while darkened: next time it is turned on it must look normal
            self.sh.screen_off.store(false, Ordering::SeqCst);
            save_setting("unmute_on_return", true.into());
        }
        if ok && load_setting("unmute_on_return").and_then(|v| v.as_bool()).unwrap_or(false) {
            save_setting("unmute_on_return", false.into());
            thread::spawn(unmute_tv);
        }
        let first = self.seen_once;
        self.seen_once = true;
        if !ok && self.mode == Mode::Pc {
            self.mirror.stop();
            self.set_mode(Mode::Tv);
        }
        if ok && first && (win::is_minimized(self.hwnd) || !win::is_foreground(self.hwnd)) {
            self.notice = Some(("Your TV is on\nClick to watch it here".into(), Instant::now()));
        }
        if ok {
            self.status(&format!("Connected ({})", tv::tv_ip()));
            let sh = self.sh.clone();
            thread::spawn(move || load_apps(&sh));
            if self.mode == Mode::Tv {
                self.start_screen();
            }
        } else {
            self.status("TV is off or not on Wi-Fi");
            self.stop_screen();
            self.screen_msg = "TV is off or not on the Wi-Fi.\n\nIt will reconnect by itself when the TV is on.".into();
        }
    }

    fn power(&mut self) {
        if !self.online() {
            win::message(Some(self.hwnd), "TV is off", "The TV is off.\n\nThis TV switches its Wi-Fi off when it is off, \
                so it can only be turned on with its remote.\nThis app connects again by itself as soon as it is on.", false, false);
            return;
        }
        if win::message(Some(self.hwnd), "TV", "Turn the TV off?\n\nYou will need the remote to turn it on.\n\
            (To just darken it and keep using it here, use Screen instead.)", true, false) {
            self.press("POWER");
        }
    }

    fn set_panel(&mut self, show: bool) {
        self.panel_open = show;
        self.popup = None;
        self.tip = None;
        save_setting("panel_folded", (!show).into());
    }

    fn open_files(&mut self, ctx: &Context) {
        if let Some(f) = &self.files {
            f.focus();
            return;
        }
        let at = ctx.input(|i| i.viewport().outer_rect).map(|r| r.min + vec2(40.0, 40.0)).unwrap_or(pos2(100.0, 100.0));
        self.files = Some(FilesWin::new(ctx, at));
    }

    fn drop_to_download(&mut self, paths: Vec<String>) {
        if !self.online() {
            self.status("The TV is off - cannot send files");
            return;
        }
        if let Some(f) = &mut self.files {
            f.start_transfer(Kind::Push, paths, "/sdcard/Download".into()); // full progress bar there
            return;
        }
        let ctx = self.sh.ctx.get().cloned().unwrap();
        self.send = Some(Transfer::start(Kind::Push, paths, "/sdcard/Download".into(), ctx));
    }

    fn report_send(&mut self) {
        let Some(t) = &self.send else { return };
        let i = t.info();
        match i.state {
            St::Start | St::Run => {
                let mut parts = i.detail.split('·').map(str::trim);
                let pct = parts.next().unwrap_or("");
                let left = if i.detail.contains("left") { format!("  ·  {}", i.detail.rsplit('·').next().unwrap_or("").trim()) } else { String::new() };
                self.status(&format!("Sending {}  ({}/{})  {pct}{left}", i.name, i.index, i.count));
            }
            St::Done => {
                self.status(&format!("Sent to TV Download  ·  {}", i.detail));
                self.send = None;
            }
            _ => {
                self.status(&format!("Send stopped: {}", i.detail));
                self.send = None;
            }
        }
    }

    fn run_action(&mut self, a: Action) {
        match a {
            Action::Key(k) => self.press(k),
            Action::Keycode(code) => {
                let sh = self.sh.clone();
                thread::spawn(move || sh.shell.send(&format!("input keyevent {code}")));
            }
            Action::Launch(name, comp) => self.sh.launch(&name, &comp),
            Action::FindTv => self.connect(None),
            Action::ChangeTv => {
                // forget this TV: the "connect your TV" box comes up
                tv::set_tv("");
                self.sh.shell.reset();
                save_setting("tv", "".into());
                save_setting("tv_mac", serde_json::Value::Null);
                self.ip_input.clear();
                self.status("Choose a TV to connect to");
            }
        }
    }

    fn app_icon(&mut self, ctx: &Context, pkg: &str) -> Option<TextureHandle> {
        if let Some(t) = self.icons.get(pkg) {
            return t.clone();
        }
        let path = tv::paths().icons.join(format!("{pkg}.png"));
        let tex = std::fs::read(&path).ok().and_then(|b| image::load_from_memory(&b).ok()).map(|img| {
            let img = img.resize(60, 60, image::imageops::FilterType::Lanczos3).to_rgba8();
            let ci = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], &img);
            ctx.load_texture(pkg, ci, egui::TextureOptions::LINEAR)
        });
        if tex.is_some() || !path.exists() {
            self.icons.insert(pkg.to_string(), tex.clone());
        }
        tex
    }

    // ---------------------------------------------------------------- closing

    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.mirror.stop();
        let off = self.sh.screen_is_off();
        let keep_off = off && win::message(Some(self.hwnd), "TV Control", "The TV screen is off and muted.\n\n\
            Keep it off after closing this app?\n(No = turn the TV screen and sound back on)", true, false);
        if off && !keep_off {
            unmute_tv();
        }
        self.stop_screen();
        if keep_off {
            thread::sleep(Duration::from_secs(2)); // let the view's clean-up finish first
            let p = tv::paths();
            let _ = Command::new(p.scrcpy_dir.join("scrcpy.exe"))
                .args(["-s", &tv::tv(), "--no-video", "--no-audio", "--no-window", "--turn-screen-off"])
                .current_dir(&p.scrcpy_dir)
                .creation_flags(NO_WINDOW | 0x0000_0008) // DETACHED_PROCESS
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
        self.sh.shell.reset();
    }

    // ---------------------------------------------------------------- drawing

    fn side_panel(&mut self, ui: &mut Ui, r: Rect) {
        let ctx = ui.ctx().clone();
        let on = self.online();
        ui.painter().rect_filled(r, 0.0, SIDE);
        // header
        let hy = r.top() + 20.0;
        ui.painter().text(pos2(r.left() + 14.0, hy), Align2::CENTER_CENTER, "●", font(9.0), if on { GREEN } else if self.sh.online.lock().unwrap().is_some() { RED } else { DIM });
        ui.painter().text(pos2(r.left() + 24.0, hy), Align2::LEFT_CENTER, "TV Control", semibold(11.0), TEXT);
        if link(ui, pos2(r.right() - 12.0, hy), Align2::RIGHT_CENTER, "\u{E76C}", icons(10.0), DIM, ACCENT) {
            self.set_panel(false);
        }
        // now playing
        let off = self.sh.screen_is_off();
        let (now_text, now_col) = if !on {
            ("TV is off".to_string(), RED)
        } else {
            let np = self.sh.now_playing.lock().unwrap().clone();
            let extra = if off { "   ·   screen off, muted" } else { "" };
            (format!("{}{extra}", if np.is_empty() { "On".into() } else { np }), if off { AMBER } else { GREEN })
        };
        let now_text = shorten(&now_text, 34);
        ui.painter().text(pos2(r.left() + 12.0, r.top() + 38.0), Align2::LEFT_CENTER, now_text, font(8.0), now_col);
        // TV -> Laptop | Laptop -> TV
        let seg = Rect::from_min_size(pos2(r.left() + 10.0, r.top() + 50.0), vec2(r.width() - 20.0, 24.0));
        for (i, (label, m)) in [("TV → Laptop", Mode::Tv), ("Laptop → TV", Mode::Pc)].iter().enumerate() {
            let half = Rect::from_min_size(pos2(seg.left() + i as f32 * seg.width() / 2.0, seg.top()), vec2(seg.width() / 2.0, seg.height()));
            let resp = ui.interact(half, ui.id().with(("seg", i)), Sense::click());
            let sel = self.mode == *m;
            ui.painter().rect_filled(half, 0.0, if sel { ACCENT } else if resp.hovered() { TILE_HOVER } else { TILE });
            ui.painter().text(half.center(), Align2::CENTER_CENTER, *label, font(8.0), if sel { Color32::WHITE } else { TEXT });
            if resp.hovered() {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            if resp.clicked() {
                self.set_mode(*m);
            }
        }
        // status line at the bottom
        let status = self.sh.status.lock().unwrap().clone();
        ui.painter().text(pos2(r.left() + 10.0, r.bottom() - 14.0), Align2::LEFT_CENTER, shorten(&status, 38), font(8.0), DIM);

        // the buttons (they scroll when the window is too short for them)
        let area = Rect::from_min_max(pos2(r.left(), seg.bottom() + 6.0), pos2(r.right(), r.bottom() - 28.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
        let mut fire: Vec<u8> = Vec::new();
        egui::ScrollArea::vertical().id_salt("side").auto_shrink([false, false]).show(&mut child, |ui| {
            let top = ui.min_rect().top();
            let left = area.left() + 8.0;
            let (tw, th) = (74.0, 48.0);
            let ic = |ok: bool| if ok { ACCENT } else { OFF_ICON };
            let tc = |ok: bool| if ok { TEXT } else { OFF_TEXT };
            let cell = |row: f32, col: f32, extra: f32| {
                Rect::from_min_size(pos2(left + 3.0 + col * (tw + 6.0), top + 3.0 + row * (th + 6.0) + extra), vec2(tw, th))
            };
            // Home / Back
            if tile(ui, cell(0.0, 0.0, 0.0), "\u{E80F}", "Home", ic(on), tc(on)) { fire.push(1); }
            if tile(ui, cell(0.0, 1.0, 0.0), "\u{E72B}", "Back", ic(on), tc(on)) { fire.push(2); }
            // D-pad
            let dtop = top + 3.0 + (th + 6.0) + 4.0;
            let cx = left + 3.0 + tw + 3.0;
            let spots = [(0.0, -1.0, "\u{E70E}", "UP"), (-1.0, 0.0, "\u{E76B}", "LEFT"), (0.0, 0.0, "OK", "OK"), (1.0, 0.0, "\u{E76C}", "RIGHT"), (0.0, 1.0, "\u{E70D}", "DOWN")];
            for (dx, dy, g, name) in spots {
                let b = Rect::from_center_size(pos2(cx + dx * 50.0, dtop + 66.0 + dy * 44.0), vec2(46.0, 40.0));
                let resp = ui.interact(b, ui.id().with(("dpad", name)), Sense::click());
                let down = resp.is_pointer_button_down_on();
                ui.painter().rect_filled(b, 0.0, if down { ACCENT } else if resp.hovered() { TILE_HOVER } else { TILE });
                let (f, c) = if name == "OK" { (semibold(10.0), if on { TEXT } else { OFF_ICON }) } else { (icons(12.0), if on { ACCENT } else { OFF_ICON }) };
                ui.painter().text(b.center(), Align2::CENTER_CENTER, g, f, if down { Color32::WHITE } else { c });
                if resp.hovered() && ui.input(|i| i.pointer.primary_pressed()) {
                    self.sh.press(name);
                }
            }
            let extra = 3.0 * 44.0 + 12.0 - (th + 6.0);
            let rows: [[(&str, &str, u8); 2]; 7] = [
                [("\u{E995}", "Vol +", 10), ("\u{E70E}", "CH +", 11)],
                [("\u{E993}", "Vol −", 12), ("\u{E70D}", "CH −", 13)],
                [("\u{E74F}", "Mute", 14), ("\u{E700}", "Menu", 15)],
                [("\u{E7F4}", "Live TV", 16), ("\u{E8AB}", "Input", 17)],
                [("\u{E71D}", "Apps", 18), ("\u{E75F}", "123", 19)],
                [("\u{E898}", "Files", 20), ("\u{E7B3}", "", 21)],
                [("\u{E8EA}", "Phone", 22), ("\u{E7E8}", "", 23)],
            ];
            let mut last = Rect::NOTHING;
            for (ri, row) in rows.iter().enumerate() {
                for (ci, (g, label, id)) in row.iter().enumerate() {
                    let rect = cell(2.0 + ri as f32, ci as f32, extra);
                    last = rect;
                    let (label, icol, tcol) = match id {
                        21 => {
                            let off = self.sh.screen_is_off();
                            if !on { ("Screen", OFF_ICON, OFF_TEXT) } else if off { ("Screen: Off", RED, TEXT) } else { ("Screen: On", GREEN, TEXT) }
                        }
                        22 => (*label, ACCENT, TEXT),
                        23 => if on { ("TV: On", GREEN, TEXT) } else { ("TV: Off", RED, TEXT) },
                        _ => (*label, ic(on), tc(on)),
                    };
                    if tile(ui, rect, g, label, icol, tcol) {
                        fire.push(*id);
                    }
                }
            }
            ui.allocate_rect(Rect::from_min_max(pos2(area.left(), top), pos2(area.right(), last.bottom() + 6.0)), Sense::hover());
        });
        for id in fire {
            self.side_action(&ctx, id);
        }
    }

    fn side_action(&mut self, ctx: &Context, id: u8) {
        match id {
            1 => self.press("HOME"),
            2 => self.press("BACK"),
            10 => self.press("VOL_UP"),
            11 => self.press("CH_UP"),
            12 => self.press("VOL_DOWN"),
            13 => self.press("CH_DOWN"),
            14 => self.press("MUTE"),
            15 => self.press("MENU"),
            16 => self.press("TV"),
            17 => if self.needs_tv() { self.toggle_popup(Popup::Input) },
            18 => if self.needs_tv() { self.toggle_popup(Popup::Apps) },
            19 => if self.needs_tv() { self.toggle_popup(Popup::Numbers) },
            20 => if self.needs_tv() { self.open_files(ctx) },
            21 => if self.needs_tv() { self.toggle_screen_off() },
            22 => {
                self.popup = None;
                if self.phone.is_none() {
                    win::message(Some(self.hwnd), "Phone remote", "The phone remote is already running in another copy of TV Control.", false, false);
                } else {
                    self.phone_dlg = true;
                }
            }
            23 => self.power(),
            _ => {}
        }
    }

    fn toggle_popup(&mut self, p: Popup) {
        if p == Popup::Apps && self.sh.apps.lock().unwrap().is_empty() {
            self.status("Loading apps…");
            return;
        }
        self.popup = if self.popup == Some(p) { None } else { Some(p) };
    }

    /// The slim strip used instead of the full panel while watching.
    fn rail(&mut self, ui: &mut Ui, r: Rect) {
        let ctx = ui.ctx().clone();
        let on = self.online();
        ui.painter().rect_filled(r, 0.0, SIDE);
        let x = r.left() + 4.0;
        let mut y = r.top() + 10.0;
        let mut hovered = None;
        let open = Rect::from_min_size(pos2(x, y), vec2(38.0, 38.0));
        if tile(ui, open, "\u{E76B}", "", ACCENT, TEXT) {
            self.set_panel(true);
            return;
        }
        if ui.rect_contains_pointer(open) {
            hovered = Some(("Show all buttons", open));
        }
        y += 38.0 + 6.0 + 3.0;
        ui.painter().line_segment([pos2(r.left() + 8.0, y), pos2(r.right() - 14.0, y)], egui::Stroke::new(1.0_f32, LINE));
        y += 6.0 + 3.0;
        let items: [(&str, &str, u8); 9] = [
            ("\u{E80F}", "Home", 1), ("\u{E72B}", "Back", 2), ("\u{E995}", "Volume up", 10),
            ("\u{E993}", "Volume down", 12), ("\u{E74F}", "Mute", 14), ("\u{E700}", "Menu", 15),
            ("\u{E7F4}", "Live TV", 16), ("\u{E71D}", "Apps", 18), ("\u{E898}", "Files", 20),
        ];
        for (g, tip, id) in items {
            let b = Rect::from_min_size(pos2(x, y), vec2(38.0, 38.0));
            if tile(ui, b, g, "", if on { ACCENT } else { OFF_ICON }, TEXT) {
                self.side_action(&ctx, id);
            }
            if ui.rect_contains_pointer(b) {
                hovered = Some((tip, b));
            }
            y += 44.0;
        }
        self.tip = hovered.map(|(t, b)| (t.to_string(), b));
    }

    /// Connects to a typed address, or (None) searches the Wi-Fi for an Android TV.
    fn connect(&mut self, addr: Option<String>) {
        if self.connecting.swap(true, Ordering::SeqCst) {
            return;
        }
        let (sh, busy) = (self.sh.clone(), self.connecting.clone());
        thread::spawn(move || {
            let result = match addr {
                Some(a) => {
                    let a = if a.contains(':') { a } else { format!("{a}:5555") };
                    sh.set_status(&format!("Connecting to {a}…"));
                    match tv::try_tv(&a, false) {
                        tv::Reach::Ok => Ok(a),
                        tv::Reach::Unauthorized => Err(Some(a)),
                        tv::Reach::No => {
                            sh.set_status(&format!("No Android TV with network debugging at {a}"));
                            Err(None)
                        }
                    }
                }
                None => {
                    sh.set_status("Searching the Wi-Fi for an Android TV…");
                    match tv::scan(false) {
                        (Some(a), _) => Ok(a),
                        (None, Some(u)) => Err(Some(u)),
                        (None, None) => {
                            sh.set_status("No TV found. Is network debugging on? Try typing its IP address.");
                            Err(None)
                        }
                    }
                }
            };
            match result {
                Ok(a) => {
                    if a != tv::tv() {
                        save_setting("tv_mac", serde_json::Value::Null); // a different TV
                    }
                    use_tv(&sh, &a);
                    sh.set_status(&format!("Connected to {}", tv::tv_ip()));
                    *sh.online.lock().unwrap() = None; // let the watchdog refresh everything
                }
                Err(Some(a)) => sh.set_status(&format!(
                    "{a}: on the TV choose \"Allow\" (tick \"Always allow\"), then Connect again"
                )),
                Err(None) => {}
            }
            busy.store(false, Ordering::SeqCst);
            sh.repaint();
        });
    }

    /// Shown while no TV is connected: type the TV's address or search the Wi-Fi.
    fn connect_box(&mut self, ui: &mut Ui, r: Rect) {
        let w = 380.0_f32.min(r.width() - 24.0);
        let top = r.center().y - 110.0;
        let cx = r.center().x;
        let p = ui.painter().clone();
        let known = !tv::tv().is_empty();
        let title = if known { "Your TV is off or not on the Wi-Fi" } else { "Connect your Android TV" };
        p.text(pos2(cx, top), Align2::CENTER_TOP, title, semibold(13.0), TEXT);
        let help = if known {
            "It reconnects by itself when the TV is on.\nOr connect to another address:"
        } else {
            "On the TV: Settings → Device Preferences → About → press Build 7 times,\n\
             then Developer options → turn on Network debugging (or Wireless debugging).\n\
             Then search, or type the TV's IP address (Settings → Network)."
        };
        let g = p.layout(help.into(), font(9.5), DIM, w);
        let gh = g.size().y;
        p.galley(pos2(cx - g.size().x / 2.0, top + 30.0), g, DIM);
        let y = top + 30.0 + gh + 16.0;
        let busy = self.connecting.load(Ordering::SeqCst);
        let edit = Rect::from_min_size(pos2(cx - 150.0, y), vec2(170.0, 30.0));
        let resp = ui.put(
            edit,
            egui::TextEdit::singleline(&mut self.ip_input)
                .hint_text("TV IP, e.g. 192.168.1.50")
                .font(font(11.0))
                .vertical_align(egui::Align::Center)
                .margin(vec2(8.0, 4.0)),
        );
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let b1 = Rect::from_min_size(pos2(cx + 26.0, y), vec2(124.0, 30.0));
        let go = flat_button(ui, b1, if busy { "Connecting…" } else { "Connect" }, true);
        if (go || enter) && !busy && !self.ip_input.trim().is_empty() {
            let a = self.ip_input.trim().to_string();
            self.connect(Some(a));
        }
        let b2 = Rect::from_min_size(pos2(cx - 150.0, y + 40.0), vec2(300.0, 30.0));
        if flat_button(ui, b2, "Search the Wi-Fi for my TV", false) && !busy {
            self.connect(None);
        }
        let st = self.sh.status.lock().unwrap().clone();
        let g = p.layout(st, font(9.5), AMBER, w);
        p.galley(pos2(cx - g.size().x / 2.0, y + 84.0), g, AMBER);
    }

    fn tv_area(&mut self, ui: &mut Ui, r: Rect) {
        ui.painter().rect_filled(r, 0.0, Color32::BLACK);
        if !self.online() && self.mode == Mode::Tv {
            self.connect_box(ui, r);
            return;
        }
        if self.screen_hwnd.is_none() {
            let resp = ui.interact(r, ui.id().with("screen-msg"), Sense::click());
            let g = ui.painter().layout(self.screen_msg.clone(), font(12.0), DIM, r.width() - 40.0);
            let pos = r.center() - g.size() / 2.0;
            ui.painter().galley(pos, g, DIM);
            if resp.clicked() {
                self.set_mode(Mode::Tv);
                if self.online() {
                    self.start_screen();
                }
            }
        }
    }

    fn fit_child(&mut self, ctx: &Context, r: Rect) {
        let Some(h) = self.screen_hwnd else { return };
        if !win::is_window(h) {
            self.screen_failed();
            return;
        }
        let ppp = ctx.pixels_per_point();
        let rect = [(r.left() * ppp).round() as i32, (r.top() * ppp).round() as i32, (r.width() * ppp).round() as i32, (r.height() * ppp).round() as i32];
        // not laid out / minimised: a 0-size view crashes scrcpy
        if rect[2] < 64 || rect[3] < 64 || self.child_rect == Some(rect) {
            return;
        }
        win::move_child(h, rect[0], rect[1], rect[2], rect[3]);
        self.child_rect = Some(rect);
    }

    fn popups(&mut self, ctx: &Context) {
        let outer = ctx.input(|i| i.viewport().outer_rect).unwrap_or(Rect::NOTHING);
        let edge = self.edge_rect;
        // tooltip for the slim strip
        if let Some((text, b)) = self.tip.clone() {
            let w = text_width(ctx, &text, font(9.0)) + 18.0;
            let pos = outer.min + vec2(b.left() - w - 6.0, b.center().y - 12.0);
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("tip"),
                ViewportBuilder::default().with_title("tip").with_decorations(false).with_taskbar(false)
                    .with_always_on_top().with_active(false).with_resizable(false)
                    .with_position(pos).with_inner_size(vec2(w, 24.0)),
                |ctx, _| {
                    egui::CentralPanel::default().frame(egui::Frame::new().fill(TILE)).show(ctx, |ui| {
                        ui.painter().text(ui.max_rect().center(), Align2::CENTER_CENTER, &text, font(9.0), TEXT);
                    });
                },
            );
        }
        let Some(kind) = self.popup else { return };
        let (title, cols, w, items): (&str, usize, f32, Vec<(String, Action, Option<String>)>) = match kind {
            Popup::Apps => ("Apps", 3, 104.0, self.sh.apps.lock().unwrap().iter()
                .map(|(n, c)| (n.clone(), Action::Launch(n.clone(), c.clone()), Some(c.split('/').next().unwrap_or("").to_string())))
                .collect()),
            Popup::Numbers => {
                let mut v: Vec<(String, Action, Option<String>)> = ["1", "2", "3", "4", "5", "6", "7", "8", "9"].iter().map(|d| (d.to_string(), Action::Key(d), None)).collect();
                v.push(("Last".into(), Action::Key("LAST_CH"), None));
                v.push(("0".into(), Action::Key("0"), None));
                v.push(("Info".into(), Action::Key("INFO"), None));
                ("Numbers", 3, 56.0, v)
            }
            Popup::Input => ("Input", 1, 150.0, vec![
                ("Live TV".into(), Action::Key("TV"), None),
                ("TV's input menu".into(), Action::Key("INPUT"), None),
                ("HDMI 1".into(), Action::Keycode("KEYCODE_TV_INPUT_HDMI_1"), None),
                ("HDMI 2".into(), Action::Keycode("KEYCODE_TV_INPUT_HDMI_2"), None),
                ("HDMI 3".into(), Action::Keycode("KEYCODE_TV_INPUT_HDMI_3"), None),
                ("Home screen".into(), Action::Key("HOME"), None),
                ("Find TV on Wi-Fi".into(), Action::FindTv, None),
                ("Change TV…".into(), Action::ChangeTv, None),
            ]),
        };
        let keep_open = kind == Popup::Numbers; // stays open while a channel number is typed
        let ih = if kind == Popup::Apps { 66.0 } else { 36.0 };
        let rows = items.len().div_ceil(cols);
        let size = vec2(cols as f32 * (w + 6.0) + 6.0, 26.0 + rows as f32 * (ih + 6.0) + 30.0);
        let pos = pos2((outer.min.x + edge.left() - size.x - 6.0).max(0.0), outer.min.y + edge.top() + 40.0);
        let textures: Vec<Option<TextureHandle>> = items.iter().map(|it| it.2.as_ref().and_then(|p| self.app_icon(ctx, p))).collect();
        let mut chosen = None;
        let mut close = false;
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("popup"),
            ViewportBuilder::default().with_title(title).with_decorations(false).with_taskbar(false)
                .with_always_on_top().with_resizable(false).with_position(pos).with_inner_size(size),
            |ctx, _| {
                egui::CentralPanel::default().frame(egui::Frame::new().fill(SIDE)).show(ctx, |ui| {
                    let r = ui.max_rect();
                    ui.painter().text(pos2(r.left() + 10.0, r.top() + 14.0), Align2::LEFT_CENTER, title, semibold(9.0), DIM);
                    for (i, (label, action, _)) in items.iter().enumerate() {
                        let (row, col) = (i / cols, i % cols);
                        let b = Rect::from_min_size(pos2(r.left() + 6.0 + col as f32 * (w + 6.0), r.top() + 26.0 + row as f32 * (ih + 6.0)), vec2(w, ih));
                        let resp = ui.interact(b, ui.id().with(("item", i)), Sense::click());
                        let down = resp.is_pointer_button_down_on();
                        ui.painter().rect_filled(b, 0.0, if down { ACCENT } else if resp.hovered() { TILE_HOVER } else { TILE });
                        if let Some(Some(tex)) = textures.get(i) {
                            let ir = Rect::from_center_size(pos2(b.center().x, b.top() + 7.0 + 15.0), vec2(30.0, 30.0));
                            ui.painter().image(tex.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                            ui.painter().text(pos2(b.center().x, b.bottom() - 13.0), Align2::CENTER_CENTER, shorten(label, 16), font(9.0), TEXT);
                        } else {
                            ui.painter().text(b.center(), Align2::CENTER_CENTER, shorten(label, 18), font(9.0), TEXT);
                        }
                        if resp.hovered() {
                            ctx.set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            chosen = Some(action.clone());
                        }
                    }
                    if link(ui, pos2(r.center().x, r.bottom() - 15.0), Align2::CENTER_CENTER, "Close", font(9.0), ACCENT, Color32::WHITE) {
                        close = true;
                    }
                });
                if ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested()) {
                    close = true;
                }
            },
        );
        if let Some(a) = chosen {
            if !keep_open {
                close = true;
            }
            self.run_action(a);
        }
        if close {
            self.popup = None;
        }
    }

    fn phone_dialog(&mut self, ctx: &Context) {
        if !self.phone_dlg {
            return;
        }
        let Some(phone) = &self.phone else { return };
        let url = phone.url();
        let pin = phone.pin.clone();
        let mut close = false;
        let mut copy = false;
        let mut send = false;
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("phone"),
            ViewportBuilder::default().with_title("Phone remote").with_always_on_top().with_resizable(false)
                .with_inner_size(vec2(380.0, 250.0)).with_minimize_button(false).with_maximize_button(false),
            |ctx, _| {
                egui::CentralPanel::default().frame(egui::Frame::new().fill(SIDE)).show(ctx, |ui| {
                    let r = ui.max_rect();
                    let c = r.center().x;
                    ui.painter().text(pos2(c, r.top() + 22.0), Align2::CENTER_CENTER, "Control the TV from your phone", semibold(11.0), TEXT);
                    ui.painter().text(pos2(c, r.top() + 44.0), Align2::CENTER_CENTER, "Phone on the same Wi-Fi, then open this in its browser:", font(9.0), DIM);
                    let box_ = Rect::from_center_size(pos2(c, r.top() + 76.0), vec2(r.width() - 32.0, 32.0));
                    ui.painter().rect_filled(box_, 0.0, TILE);
                    ui.painter().text(box_.center(), Align2::CENTER_CENTER, &url, egui::FontId::monospace(px(11.0)), TEXT);
                    ui.painter().text(pos2(c, r.top() + 106.0), Align2::CENTER_CENTER, format!("PIN {pin}  (already inside the link)"), font(9.0), DIM);
                    let b1 = Rect::from_min_size(pos2(c - 102.0, r.top() + 122.0), vec2(96.0, 48.0));
                    let b2 = Rect::from_min_size(pos2(c + 6.0, r.top() + 122.0), vec2(96.0, 48.0));
                    if tile(ui, b1, "\u{E8C8}", "Copy link", ACCENT, TEXT) { copy = true; }
                    if tile(ui, b2, "\u{E8EA}", "Open on phone", ACCENT, TEXT) { send = true; }
                    let note = "The first time, Windows may ask to allow TV Control on private networks:\nchoose Allow, or the phone cannot reach the laptop.";
                    let g = ui.painter().layout(note.into(), font(8.0), DIM, r.width() - 24.0);
                    ui.painter().galley(pos2(c - g.size().x / 2.0, r.top() + 184.0), g, DIM);
                });
                if ctx.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
            },
        );
        if copy {
            ctx.copy_text(url.clone());
            self.status("Phone link copied");
        }
        if send {
            let sh = self.sh.clone();
            thread::spawn(move || {
                let (_, out) = tv::run_adb(&["devices"], Duration::from_secs(10));
                let tvip = tv::tv_ip();
                let mut ok = false;
                for line in out.lines().skip(1) {
                    let line = line.trim();
                    if line.ends_with("device") && !line.starts_with(&tvip) {
                        let ph = line.split_whitespace().next().unwrap_or("");
                        let (r, _) = tv::run_adb(&["-s", ph, "shell", "am", "start", "-a", "android.intent.action.VIEW", "-d", &url], Duration::from_secs(10));
                        ok |= r;
                    }
                }
                sh.set_status(if ok { "Opened on your phone" } else { "No phone connected over adb - type the link instead" });
            });
        }
        if close {
            self.phone_dlg = false;
        }
    }

    fn notice_ui(&mut self, ctx: &Context) {
        let Some((text, since)) = self.notice.clone() else { return };
        if since.elapsed() > Duration::from_secs(10) {
            self.notice = None;
            return;
        }
        let ppp = ctx.pixels_per_point();
        let (_, _, r, b) = win::work_area();
        let size = vec2(300.0, 72.0);
        let pos = pos2(r as f32 / ppp - size.x - 16.0, b as f32 / ppp - size.y - 16.0);
        let mut clicked = false;
        ctx.show_viewport_immediate(
            ViewportId::from_hash_of("notice"),
            ViewportBuilder::default().with_title("TV is on").with_decorations(false).with_taskbar(false)
                .with_always_on_top().with_resizable(false).with_position(pos).with_inner_size(size),
            |ctx, _| {
                egui::CentralPanel::default().frame(egui::Frame::new().fill(ACCENT)).show(ctx, |ui| {
                    let r = ui.max_rect();
                    let inner = r.shrink(1.0);
                    ui.painter().rect_filled(inner, 0.0, SIDE);
                    ui.painter().text(pos2(inner.left() + 28.0, inner.center().y), Align2::CENTER_CENTER, "\u{E7F4}", icons(16.0), ACCENT);
                    let g = ui.painter().layout(text.clone(), font(10.0), TEXT, inner.width() - 70.0);
                    ui.painter().galley(pos2(inner.left() + 56.0, inner.center().y - g.size().y / 2.0), g, TEXT);
                    if ui.interact(r, ui.id().with("notice"), Sense::click()).clicked() {
                        clicked = true;
                    }
                });
            },
        );
        if clicked {
            self.notice = None;
            win::bring_to_front(self.hwnd);
        }
    }
}

impl eframe::App for TvApp {
    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        [0.078, 0.078, 0.078, 1.0]
    }

    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        // things the background threads asked for
        for e in self.sh.take_events() {
            match e {
                Event::Online(ok) => self.on_online(ok),
                Event::Embed(h) => self.embed(h),
                Event::ScreenFailed => {
                    if self.mode == Mode::Tv {
                        self.screen_failed();
                    }
                }
                Event::SetModeTv => self.set_mode(Mode::Tv),
                Event::ToggleScreen => self.toggle_screen_off(),
            }
        }
        if let Some((h, at, _)) = self.embed_retry {
            if Instant::now() >= at {
                self.embed(h);
            }
        }
        if let Some(at) = self.start_at {
            if Instant::now() >= at {
                self.start_at = None;
                self.start_screen();
            }
        }
        if self.last_watch.elapsed() > Duration::from_secs(2) {
            self.last_watch = Instant::now();
            self.watch_screen();
        }
        self.report_send();
        if let Some((what, since)) = self.test_open.clone() {
            if since.elapsed() > Duration::from_secs(6) && !self.sh.apps.lock().unwrap().is_empty() {
                self.test_open = None;
                match what.as_str() {
                    "panel" => self.panel_open = true,
                    "rail" => self.panel_open = false,
                    "apps" => self.popup = Some(Popup::Apps),
                    "numbers" => self.popup = Some(Popup::Numbers),
                    "input" => self.popup = Some(Popup::Input),
                    "files" => self.open_files(ctx),
                    "phone" => self.phone_dlg = true,
                    _ => {}
                }
            }
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            self.shutdown();
            return;
        }
        // files dragged from Explorer onto this window go to the TV's Download folder
        let dropped: Vec<String> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.as_ref().map(|p| p.to_string_lossy().into_owned())).collect());
        if !dropped.is_empty() {
            self.drop_to_download(dropped);
        }

        let mut tv_rect = Rect::NOTHING;
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show(ctx, |ui| {
            let full = ui.max_rect();
            let title = if self.sh.screen_is_off() { "TV Control  —  TV screen OFF (only you can see it)" } else { "TV Control" };
            if let TitleAction::Close = title_bar(ui, &mut self.ws, "\u{E7F4}", title) {
                self.shutdown();
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            let body = Rect::from_min_max(pos2(full.left(), full.top() + 30.0), full.max);
            let pw = if self.panel_open { SIDE_W } else { RAIL_W };
            let panel = Rect::from_min_max(pos2(body.right() - pw, body.top()), body.max);
            self.edge_rect = panel;
            // TV area leaves the 6 px resize edges free on the left and bottom
            tv_rect = Rect::from_min_max(pos2(body.left() + 6.0, body.top() + 10.0), pos2(panel.left(), body.bottom() - 6.0));
            self.tv_area(ui, tv_rect);
            if self.panel_open {
                self.side_panel(ui, panel);
            } else {
                self.rail(ui, panel);
            }
        });
        if self.closed {
            return;
        }
        resize_edges(ctx, &self.ws);
        self.fit_child(ctx, tv_rect);
        self.popups(ctx);
        self.phone_dialog(ctx);
        self.notice_ui(ctx);
        if let Some(f) = &mut self.files {
            if !f.show(ctx) {
                self.files = None;
            }
        }
        ctx.request_repaint_after(Duration::from_millis(300));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------- background work

fn mute_tv() {
    let (ok, out) = tv::sh(VOL_CMD, 20);
    let vol = out.trim();
    if ok {
        if let Ok(v) = vol.parse::<i64>() {
            save_setting("volume", v.into()); // even 0, so "on" restores exactly this
        }
    }
    tv::sh("cmd media_session volume --stream 3 --set 0", 20);
}

fn unmute_tv() {
    let vol = load_setting("volume").and_then(|v| v.as_i64()).unwrap_or(10);
    tv::sh(&format!("cmd media_session volume --stream 3 --set {vol}"), 20);
}

/// A plain button with its text in the middle (`main`: the orange one).
fn flat_button(ui: &mut Ui, r: Rect, text: &str, main: bool) -> bool {
    let resp = ui.interact(r, ui.id().with(("flat", text)), Sense::click());
    let fill = match (main, resp.hovered()) {
        (true, false) => ACCENT,
        (true, true) => ACCENT.gamma_multiply(0.85),
        (false, false) => TILE,
        (false, true) => TILE_HOVER,
    };
    ui.painter().rect_filled(r, 4.0, fill);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, text, font(10.5), TEXT);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

fn use_tv(sh: &Shared, addr: &str) {
    if addr != tv::tv() {
        tv::set_tv(addr);
        sh.shell.reset();
    }
    save_setting("tv", addr.into());
    remember_tv(addr);
}

/// Keeps the TV's network card address, to find this same TV again if its IP address changes.
fn remember_tv(addr: &str) {
    if load_setting("tv_mac").and_then(|v| v.as_str().map(String::from)).is_none() {
        if let Some(m) = tv::tv_macs(addr).into_iter().next() {
            save_setting("tv_mac", m.into());
        }
    }
}

/// Every few seconds: is the TV there? Reconnect, or search the network if its IP changed.
fn watchdog(sh: Arc<Shared>) {
    take_over_screen_off(&sh);
    let mut last_scan: Option<Instant> = None;
    let mut first = true;
    loop {
        let t = tv::tv();
        let mut ok = false;
        if !t.is_empty() {
            let (o, out) = tv::run_adb(&["-s", &t, "get-state"], Duration::from_secs(6));
            ok = o && out.trim() == "device";
            if !ok {
                ok = tv::is_our_tv(&t);
            }
            if ok {
                remember_tv(&t);
            }
        }
        // the TV used before may have a new IP address: look for it (only that TV)
        let known = load_setting("tv_mac").is_some();
        if !ok && known && last_scan.map(|s| s.elapsed() > Duration::from_secs(30)).unwrap_or(true) {
            last_scan = Some(Instant::now());
            sh.set_status("Looking for your TV…");
            if let (Some(found), _) = tv::scan(true) {
                use_tv(&sh, &found);
                ok = true;
            } else {
                sh.set_status("TV is off or not on the Wi-Fi");
            }
        }
        // very first start: no TV chosen yet, look once for any Android TV
        if !ok && first && t.is_empty() && !known {
            sh.set_status("Searching the Wi-Fi for an Android TV…");
            match tv::scan(false) {
                (Some(found), _) => {
                    use_tv(&sh, &found);
                    ok = true;
                }
                (None, Some(u)) => sh.set_status(&format!(
                    "Found a TV at {u}: on the TV choose \"Allow\" (tick \"Always allow\"), then Connect"
                )),
                (None, None) => sh.set_status("No TV found yet"),
            }
        }
        first = false;
        let changed = {
            let mut o = sh.online.lock().unwrap();
            let c = *o != Some(ok);
            *o = Some(ok);
            c
        };
        if changed {
            sh.event(Event::Online(ok));
        }
        if ok {
            read_now_playing(&sh);
        }
        thread::sleep(Duration::from_secs(4));
    }
}

fn read_now_playing(sh: &Shared) {
    let (ok, out) = tv::sh(&format!("dumpsys window | grep -m1 mCurrentFocus; {VOL_CMD}"), 8);
    if !ok {
        return;
    }
    let lines: Vec<&str> = out.lines().collect();
    let mut app = String::new();
    if let Some(first) = lines.first() {
        if first.contains('/') {
            let pkg = first.rsplit("u0 ").next().unwrap_or("").split('/').next().unwrap_or("").trim();
            app = tv::friendly(pkg).map(String::from).unwrap_or_else(|| {
                let last = pkg.rsplit('.').next().unwrap_or(pkg);
                let mut c = last.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            });
        }
    }
    let vol = if lines.len() > 1 { lines[lines.len() - 1].trim() } else { "" };
    let text = if !vol.is_empty() && vol.chars().all(|c| c.is_ascii_digit()) { format!("{app}   ·   vol {vol}") } else { app };
    let mut np = sh.now_playing.lock().unwrap();
    if *np != text {
        *np = text;
        sh.repaint();
    }
}

/// At start-up: if the app was closed with the screen kept off, carry that on.
fn take_over_screen_off(sh: &Shared) {
    let out = tv::powershell(
        "(Get-CimInstance Win32_Process -Filter \"name='scrcpy.exe'\" | ? CommandLine -match 'turn-screen-off' | \
         ? CommandLine -notmatch 'tvscreen-').ProcessId",
    );
    let pids: Vec<&str> = out.split_whitespace().filter(|s| s.chars().all(|c| c.is_ascii_digit())).collect();
    for pid in &pids {
        let _ = Command::new("taskkill").args(["/F", "/PID", pid]).creation_flags(NO_WINDOW).output();
    }
    if !pids.is_empty() {
        sh.screen_off.store(true, Ordering::SeqCst);
        sh.repaint();
    }
}

/// The TV's apps, with real icons drawn by the Laptop Mirror app on the TV.
fn load_apps(sh: &Shared) {
    let t = tv::tv();
    tv::run_adb(&["connect", &t], Duration::from_secs(10));
    let (_, out) = tv::run_adb(
        &["-s", &t, "shell", "cmd", "package", "query-activities", "--brief", "-a", "android.intent.action.MAIN",
          "-c", "android.intent.category.LEANBACK_LAUNCHER"],
        Duration::from_secs(20),
    );
    let mut comps: Vec<(String, String)> = Vec::new();
    for line in out.lines().map(str::trim) {
        if line.contains('/') && !line.starts_with("priority") {
            let pkg = line.split('/').next().unwrap_or("").to_string();
            if !tv::SKIP_APPS.contains(&pkg.as_str()) && !comps.iter().any(|(p, _)| *p == pkg) {
                comps.push((pkg, line.to_string()));
            }
        }
    }
    let _ = tv::ensure_tv_app(|m| sh.set_status(m)); // without it: app names only, no icons
    sync_icons(&comps.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>());
    let names: HashMap<String, String> = std::fs::read_to_string(tv::paths().icons.join("names.txt"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t').map(|(a, b)| (a.to_string(), b.to_string())))
        .collect();
    let mut apps: Vec<(String, String)> = comps
        .into_iter()
        .map(|(p, c)| {
            let n = tv::app_name(&p).map(String::from).or_else(|| names.get(&p).cloned()).unwrap_or_else(|| p.rsplit('.').next().unwrap_or(&p).to_string());
            (n, c)
        })
        .collect();
    apps.sort_by_key(|(n, _)| n.to_lowercase());
    *sh.apps.lock().unwrap() = apps;
    sh.repaint();
}

fn sync_icons(pkgs: &[String]) {
    let dir = &tv::paths().icons;
    if pkgs.iter().all(|p| dir.join(format!("{p}.png")).exists()) {
        return;
    }
    tv::sh(&format!("am start -n {}/.IconExporter >/dev/null", tv::TV_APP), 15);
    thread::sleep(Duration::from_secs(3));
    let t = tv::tv();
    let Some((_, data, _)) = tv::run_adb_bytes(&["-s", &t, "exec-out", &format!("run-as {} tar -c -C files icons", tv::TV_APP)], Duration::from_secs(30)) else { return };
    let mut ar = tar::Archive::new(std::io::Cursor::new(data));
    let Ok(entries) = ar.entries() else { return };
    for mut e in entries.flatten() {
        let Ok(path) = e.path().map(|p| p.to_string_lossy().replace('\\', "/")) else { continue };
        if let Some(name) = path.strip_prefix("icons/") {
            if !name.is_empty() && !name.contains('/') && e.header().entry_type().is_file() {
                let mut buf = Vec::new();
                if std::io::Read::read_to_end(&mut e, &mut buf).is_ok() {
                    let _ = std::fs::write(dir.join(name), buf);
                }
            }
        }
    }
}
