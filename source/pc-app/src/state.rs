//! What the window, the background threads and the phone remote share.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::tv::TvShell;

/// Things a background thread asks the window to do (handled on the next frame).
pub enum Event {
    Online(bool),
    Embed(isize),
    ScreenFailed,
    SetModeTv,
    ToggleScreen,
}

pub struct Shared {
    pub shell: TvShell,
    pub online: Mutex<Option<bool>>,
    pub now_playing: Mutex<String>,
    pub status: Mutex<String>,
    /// (name shown, package/activity) of the TV's apps
    pub apps: Mutex<Vec<(String, String)>>,
    pub screen_off: AtomicBool,
    events: Mutex<Vec<Event>>,
    pub ctx: OnceLock<eframe::egui::Context>,
}

impl Shared {
    pub fn new() -> Self {
        Self {
            shell: TvShell::new(),
            online: Mutex::new(None),
            now_playing: Mutex::new(String::new()),
            status: Mutex::new(String::new()),
            apps: Mutex::new(Vec::new()),
            screen_off: AtomicBool::new(false),
            events: Mutex::new(Vec::new()),
            ctx: OnceLock::new(),
        }
    }

    pub fn repaint(&self) {
        if let Some(c) = self.ctx.get() {
            c.request_repaint();
        }
    }

    pub fn set_status(&self, s: &str) {
        *self.status.lock().unwrap() = s.to_string();
        self.repaint();
    }

    pub fn event(&self, e: Event) {
        self.events.lock().unwrap().push(e);
        self.repaint();
    }

    pub fn take_events(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }

    pub fn is_online(&self) -> bool {
        self.online.lock().unwrap().unwrap_or(false)
    }

    pub fn screen_is_off(&self) -> bool {
        self.screen_off.load(Ordering::SeqCst)
    }

    /// A remote-control key, sent on a background thread (instant on the TV).
    pub fn press(self: &std::sync::Arc<Self>, name: &str) {
        if !self.is_online() {
            self.set_status("The TV is off - turn it on with its remote");
            return;
        }
        let me = self.clone();
        let n = name.to_string();
        std::thread::spawn(move || {
            me.shell.key(&n);
        });
        let pretty: String = name
            .split('_')
            .map(|w| {
                let mut c = w.chars();
                match c.next() {
                    Some(f) => f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        self.set_status(&pretty);
    }

    /// Opens a TV app (frees the video decoder from a VLC video first).
    pub fn launch(self: &std::sync::Arc<Self>, name: &str, component: &str) {
        let me = self.clone();
        let cmd = crate::tv::launch_cmd(component);
        std::thread::spawn(move || {
            me.shell.send(&cmd);
        });
        self.set_status(&format!("Opening {name}"));
    }
}
