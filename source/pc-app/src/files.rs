//! "TV files": browse the TV's storage like File Explorer, copy both ways with a progress bar,
//! play on the TV, open/edit on the laptop, rename, delete, drag-and-drop.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, Context, CursorIcon, Key, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    ViewportBuilder, ViewportCommand, ViewportId,
};

use crate::tv::{self, human, nice_time, q};
use crate::ui::*;
use crate::win;

const VIDEO: [&str; 12] = ["mp4", "mkv", "avi", "mov", "webm", "m4v", "ts", "flv", "wmv", "3gp", "mpg", "mpeg"];
const AUDIO: [&str; 8] = ["mp3", "m4a", "aac", "flac", "wav", "ogg", "opus", "wma"];
const IMAGE: [&str; 6] = ["jpg", "jpeg", "png", "gif", "bmp", "webp"];
pub const TITLE: &str = "TV files";

fn ext_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() => e.to_lowercase(),
        _ => String::new(),
    }
}

/// ("dir"/"video"/"image"/"audio"/"apk"/"file", type text)
fn kind_of(name: &str, is_dir: bool) -> (&'static str, String) {
    if is_dir {
        return ("dir", "File folder".into());
    }
    let e = ext_of(name);
    let k = if VIDEO.contains(&e.as_str()) {
        "video"
    } else if IMAGE.contains(&e.as_str()) {
        "image"
    } else if AUDIO.contains(&e.as_str()) {
        "audio"
    } else if e == "apk" {
        "apk"
    } else {
        "file"
    };
    (k, if e.is_empty() { "File".into() } else { format!("{} file", e.to_uppercase()) })
}

fn base_name(p: &str) -> String {
    p.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

fn tv_parent(p: &str) -> String {
    match p.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((a, _)) => a.into(),
    }
}

/// Bytes of a file or folder on the TV (0 if it does not exist yet).
fn tv_size(path: &str) -> u64 {
    let p = q(path);
    let (ok, out) = tv::sh(
        &format!(
            "if [ -d {p} ]; then echo $(( $(du -sk {p} | cut -f1) * 1024 )); \
             elif [ -e {p} ]; then stat -c %s {p}; else echo 0; fi"
        ),
        15,
    );
    if !ok {
        return 0;
    }
    out.lines().last().and_then(|l| l.trim().parse().ok()).unwrap_or(0)
}

fn local_size(path: &Path) -> u64 {
    if path.is_dir() {
        std::fs::read_dir(path)
            .map(|rd| rd.flatten().map(|e| local_size(&e.path())).sum())
            .unwrap_or(0)
    } else {
        std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
    }
}

// ---------------------------------------------------------------- copying

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Push, // laptop -> TV
    Pull, // TV -> laptop
}

#[derive(Clone, PartialEq)]
pub enum St {
    Start,
    Run,
    Done,
    Cancel,
    Error,
}

#[derive(Clone)]
pub struct Info {
    pub state: St,
    pub name: String,
    pub index: usize,
    pub count: usize,
    pub pct: f32,
    pub detail: String,
}

/// Copies items one after another, measuring the other side's size for percent, speed, time left.
pub struct Transfer {
    pub kind: Kind,
    pub dest: String,
    pub info: Arc<Mutex<Info>>,
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl Transfer {
    pub fn start(kind: Kind, sources: Vec<String>, dest: String, ctx: Context) -> Self {
        let info = Arc::new(Mutex::new(Info {
            state: St::Start,
            name: "Counting…".into(),
            index: 1,
            count: sources.len(),
            pct: 0.0,
            detail: String::new(),
        }));
        let t = Self {
            kind,
            dest: dest.clone(),
            info: info.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
            child: Arc::new(Mutex::new(None)),
        };
        let (cancelled, child) = (t.cancelled.clone(), t.child.clone());
        thread::spawn(move || run_transfer(kind, sources, dest, info, cancelled, child, ctx));
        t
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
    }

    pub fn info(&self) -> Info {
        self.info.lock().unwrap().clone()
    }

    pub fn finished(&self) -> bool {
        !matches!(self.info().state, St::Start | St::Run)
    }
}

fn run_transfer(
    kind: Kind,
    sources: Vec<String>,
    dest: String,
    info: Arc<Mutex<Info>>,
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    ctx: Context,
) {
    let push = kind == Kind::Push;
    let count = sources.len();
    let say = |i: Info| {
        *info.lock().unwrap() = i;
        ctx.request_repaint();
    };
    let sizes: Vec<u64> = sources.iter().map(|s| if push { local_size(Path::new(s)) } else { tv_size(s) }).collect();
    let total = sizes.iter().sum::<u64>().max(1);
    let mut done = 0u64;
    let mut samples: VecDeque<(Instant, u64)> = VecDeque::from([(Instant::now(), 0)]);
    let tvdest = format!("{}/", dest.trim_end_matches('/'));
    for (i, (src, size)) in sources.iter().zip(&sizes).enumerate() {
        let i = i + 1;
        let name = base_name(src);
        let target = if push { format!("{tvdest}{name}") } else { Path::new(&dest).join(&name).to_string_lossy().into_owned() };
        let existed = if push { tv_size(&target) > 0 } else { Path::new(&target).exists() };
        let t = tv::tv();
        let args: Vec<&str> = if push { vec!["-s", &t, "push", src, &tvdest] } else { vec!["-s", &t, "pull", src, &dest] };
        let c = match tv::spawn_adb(&args) {
            Ok(c) => c,
            Err(e) => {
                say(Info { state: St::Error, name, index: i, count, pct: 0.0, detail: e.to_string() });
                return;
            }
        };
        *child.lock().unwrap() = Some(c);
        let status = loop {
            let st = child.lock().unwrap().as_mut().and_then(|c| c.try_wait().ok().flatten());
            if let Some(s) = st {
                break s;
            }
            let cur = (if push { tv_size(&target) } else { local_size(Path::new(&target)) }).min(*size);
            let now = done + cur;
            samples.push_back((Instant::now(), now));
            while samples.len() > 1 && samples[0].0.elapsed() > Duration::from_secs(4) {
                samples.pop_front();
            }
            let dt = samples.back().unwrap().0.duration_since(samples[0].0).as_secs_f64();
            let speed = if dt > 0.5 { (samples.back().unwrap().1 as f64 - samples[0].1 as f64) / dt } else { 0.0 };
            let mut detail = format!("{}%  ·  {} of {}", now * 100 / total, human(now as f64), human(total as f64));
            if speed > 0.0 {
                detail += &format!("  ·  {}/s  ·  about {} left", human(speed), nice_time((total - now) as f64 / speed));
            }
            say(Info { state: St::Run, name: name.clone(), index: i, count, pct: now as f32 * 100.0 / total as f32, detail });
            for _ in 0..5 {
                thread::sleep(Duration::from_millis(100));
                if child.lock().unwrap().as_mut().and_then(|c| c.try_wait().ok().flatten()).is_some() {
                    break;
                }
            }
        };
        let out = child
            .lock()
            .unwrap()
            .take()
            .and_then(|c| c.wait_with_output().ok())
            .map(|o| String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).trim().to_string())
            .unwrap_or_default();
        if cancelled.load(Ordering::SeqCst) {
            if !existed {
                // remove the half-copied item (never something that was there before)
                if push {
                    tv::sh(&format!("rm -rf -- {}", q(&target)), 30);
                } else if Path::new(&target).is_dir() {
                    let _ = std::fs::remove_dir_all(&target);
                } else {
                    let _ = std::fs::remove_file(&target);
                }
            }
            let detail = if existed { "Cancelled (the old copy was partly overwritten)" } else { "Cancelled" };
            say(Info { state: St::Cancel, name, index: i, count, pct: 0.0, detail: detail.into() });
            return;
        }
        if !status.success() {
            let last: String = out.lines().last().unwrap_or("failed").chars().take(120).collect();
            say(Info { state: St::Error, name, index: i, count, pct: 0.0, detail: last });
            return;
        }
        done += size;
    }
    say(Info {
        state: St::Done,
        name: format!("{count} item(s)"),
        index: count,
        count,
        pct: 100.0,
        detail: format!("Done  ·  {}", human(total as f64)),
    });
}

// ---------------------------------------------------------------- the window

#[derive(Clone)]
struct Row {
    name: String,
    is_dir: bool,
    size: u64,
    mtime: i64,
}

enum Msg {
    Listed { path: String, rows: Vec<Row>, ok: bool, out: String },
    Navigate(String),
    Refresh,
    Status(String),
    Edited(PathBuf, String, SystemTime),
}

enum Dialog {
    Rename { old: String, text: String },
    NewFolder { text: String },
}

pub struct FilesWin {
    cwd: String,
    back: Vec<String>,
    fwd: Vec<String>,
    rows: Vec<Row>,
    selected: HashSet<String>,
    anchor: Option<usize>,
    sort_key: &'static str,
    sort_rev: bool,
    status: String,
    note: String,
    address: Option<String>,
    focus_address: bool,
    jobs: VecDeque<(Kind, Vec<String>, String)>,
    job: Option<Transfer>,
    edits: HashMap<PathBuf, (String, SystemTime)>,
    last_edit_check: Instant,
    dialog: Option<Dialog>,
    ws: WinState,
    hwnd: Option<isize>,
    inbox: Arc<Mutex<Vec<Msg>>>,
    ctx: Context,
    pub open: bool,
    start_pos: Pos2,
}

impl FilesWin {
    pub fn new(ctx: &Context, start_pos: Pos2) -> Self {
        let mut w = Self {
            cwd: "/sdcard".into(),
            back: vec![],
            fwd: vec![],
            rows: vec![],
            selected: HashSet::new(),
            anchor: None,
            sort_key: "name",
            sort_rev: false,
            status: String::new(),
            note: String::new(),
            address: None,
            focus_address: false,
            jobs: VecDeque::new(),
            job: None,
            edits: HashMap::new(),
            last_edit_check: Instant::now(),
            dialog: None,
            ws: WinState::default(),
            hwnd: None,
            inbox: Arc::new(Mutex::new(Vec::new())),
            ctx: ctx.clone(),
            open: true,
            start_pos,
        };
        w.refresh();
        w
    }

    pub fn focus(&self) {
        if let Some(h) = self.hwnd {
            win::bring_to_front(h);
        }
    }

    fn bg(&self, f: impl FnOnce(Arc<Mutex<Vec<Msg>>>) + Send + 'static) {
        let inbox = self.inbox.clone();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            f(inbox);
            ctx.request_repaint();
        });
    }

    fn say(inbox: &Arc<Mutex<Vec<Msg>>>, s: impl Into<String>) {
        inbox.lock().unwrap().push(Msg::Status(s.into()));
    }

    /// [(tv path, is_dir)] of the selected rows, in list order.
    fn selection(&self) -> Vec<(String, bool)> {
        let base = self.cwd.trim_end_matches('/');
        self.sorted()
            .into_iter()
            .filter(|r| self.selected.contains(&r.name))
            .map(|r| (format!("{base}/{}", r.name), r.is_dir))
            .collect()
    }

    fn sorted(&self) -> Vec<Row> {
        let mut rows = self.rows.clone();
        match self.sort_key {
            "size" => rows.sort_by_key(|r| r.size),
            "date" => rows.sort_by_key(|r| r.mtime),
            "type" => rows.sort_by_key(|r| kind_of(&r.name, r.is_dir).1),
            _ => rows.sort_by_key(|r| r.name.to_lowercase()),
        }
        if self.sort_rev {
            rows.reverse();
        }
        rows.sort_by_key(|r| !r.is_dir); // folders first, like Explorer
        rows
    }

    // ----- browsing
    pub fn navigate(&mut self, path: &str) {
        let p = path.trim_end_matches('/');
        let p = if p.is_empty() { "/" } else { p };
        if p != self.cwd {
            self.back.push(self.cwd.clone());
            self.fwd.clear();
        }
        self.cwd = p.to_string();
        self.refresh();
    }

    fn go_back(&mut self) {
        if let Some(p) = self.back.pop() {
            self.fwd.push(std::mem::replace(&mut self.cwd, p));
            self.refresh();
        }
    }

    fn go_forward(&mut self) {
        if let Some(p) = self.fwd.pop() {
            self.back.push(std::mem::replace(&mut self.cwd, p));
            self.refresh();
        }
    }

    fn can_go_up(&self) -> bool {
        self.cwd != "/" && self.cwd != "/sdcard"
    }

    fn go_up(&mut self) {
        if self.can_go_up() {
            let p = tv_parent(&self.cwd);
            self.navigate(&p);
        }
    }

    pub fn refresh(&mut self) {
        let path = self.cwd.clone();
        self.status = "Loading…".into();
        self.address = None;
        self.bg(move |inbox| {
            let (ok, out) = tv::sh(
                &format!(
                    "cd {} && for f in * .[!.]*; do [ -e \"$f\" ] && stat -c '%F|%s|%Y|%n' -- \"$f\"; done; true",
                    q(&path)
                ),
                60,
            );
            let rows = out
                .lines()
                .filter_map(|l| {
                    let p: Vec<&str> = l.splitn(4, '|').collect();
                    if p.len() == 4 && p[1].chars().all(|c| c.is_ascii_digit()) && !p[1].is_empty() {
                        Some(Row {
                            name: p[3].to_string(),
                            is_dir: p[0] == "directory",
                            size: p[1].parse().unwrap_or(0),
                            mtime: p[2].parse().unwrap_or(0),
                        })
                    } else {
                        None
                    }
                })
                .collect();
            inbox.lock().unwrap().push(Msg::Listed { path, rows, ok, out });
        });
    }

    fn address_go(&mut self, raw: String) {
        let raw = raw.trim().trim_matches('"').to_string();
        self.address = None;
        if raw.is_empty() {
            return;
        }
        let path = if raw.starts_with('/') { raw } else { format!("{}/{}", self.cwd.trim_end_matches('/'), raw) };
        // tidy "a/./b" and "a/../b"
        let mut parts: Vec<&str> = Vec::new();
        for s in path.split('/') {
            match s {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                x => parts.push(x),
            }
        }
        let path = format!("/{}", parts.join("/"));
        self.bg(move |inbox| {
            let (_, out) = tv::sh(&format!("[ -d {p} ] && echo DIR || ([ -e {p} ] && echo FILE)", p = q(&path)), 15);
            let mut m = inbox.lock().unwrap();
            if out.contains("DIR") {
                m.push(Msg::Navigate(path));
            } else if out.contains("FILE") {
                m.push(Msg::Navigate(tv_parent(&path)));
                m.push(Msg::Status(format!("Opened the folder of {}", base_name(&path))));
            } else {
                m.push(Msg::Status(format!("Folder not found on the TV: {path}")));
            }
        });
    }

    fn activate(&mut self) {
        let sel = self.selection();
        let Some((path, is_dir)) = sel.first().cloned() else { return };
        if is_dir {
            self.navigate(&path);
        } else {
            self.play();
        }
    }

    // ----- copying
    pub fn start_transfer(&mut self, kind: Kind, sources: Vec<String>, dest: String) {
        self.jobs.push_back((kind, sources, dest));
        if self.job.is_none() {
            self.next_job();
        }
    }

    fn next_job(&mut self) {
        self.job = self.jobs.pop_front().map(|(k, s, d)| Transfer::start(k, s, d, self.ctx.clone()));
    }

    fn check_job(&mut self) {
        let Some(job) = &self.job else { return };
        if !job.finished() {
            return;
        }
        let info = job.info();
        let (kind, dest) = (job.kind, job.dest.clone());
        let verb = if kind == Kind::Push { "Sending" } else { "Copying" };
        let where_ = if kind == Kind::Push { dest.replacen("/sdcard", "TV", 1) } else { dest.clone() };
        let msg = match info.state {
            St::Done => format!("{verb} finished: {} → {where_}", info.detail.replace("Done  ·  ", "")),
            St::Error => format!("Copy failed: {}", info.detail),
            _ => info.detail.clone(),
        };
        self.status = msg.clone();
        if kind == Kind::Push && dest.trim_end_matches('/') == self.cwd.trim_end_matches('/') {
            self.note = msg; // stays next to the item count after the list reloads
            self.refresh();
        }
        self.next_job();
    }

    fn upload(&mut self) {
        if let Some(paths) = rfd::FileDialog::new().set_title("Send files to the TV").pick_files() {
            let s = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
            self.start_transfer(Kind::Push, s, self.cwd.clone());
        }
    }

    fn download(&mut self) {
        let sel = self.selection();
        if sel.is_empty() {
            return;
        }
        if let Some(folder) = rfd::FileDialog::new().set_title("Save to which folder on the laptop?").pick_folder() {
            let s = sel.into_iter().map(|(p, _)| p).collect();
            self.start_transfer(Kind::Pull, s, folder.to_string_lossy().into_owned());
        }
    }

    // ----- play / open
    fn play(&mut self) {
        let Some(path) = self.selection().into_iter().find(|(_, d)| !d).map(|(p, _)| p) else { return };
        let e = ext_of(&path);
        // spaces, [brackets], emoji... must be %-encoded in a file:// address or the player hangs
        const SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'/').remove(b'-').remove(b'_').remove(b'.').remove(b'~');
        let uri = q(&format!("file://{}", percent_encoding::utf8_percent_encode(&path, SET)));
        let (kind, _) = kind_of(&path, false);
        let cmd = match kind {
            "video" | "audio" => {
                let mime = if kind == "video" { "video/*" } else { "audio/*" };
                format!("am start -a android.intent.action.VIEW -d {uri} -t {mime} -p org.videolan.vlc")
            }
            "image" => format!("am start -a android.intent.action.VIEW -d {uri} -t image/* -p com.android.gallery3d"),
            "apk" => {
                if !win::message(self.hwnd, "Install", &format!("Install {} on the TV?", base_name(&path)), true, false) {
                    return;
                }
                format!("pm install -r {}", q(&path))
            }
            _ => format!("am start -a android.intent.action.VIEW -d {uri} -t */*"),
        };
        let _ = e;
        let player = match kind {
            "video" | "audio" => Some("org.videolan.vlc"),
            "image" => Some("com.android.gallery3d"),
            _ => None,
        };
        let name = base_name(&path);
        self.bg(move |inbox| {
            Self::say(&inbox, format!("Opening {name} on the TV…"));
            let (ok, out) = tv::sh(&cmd, 120);
            if !ok || out.contains("Error") || out.contains("Failure") {
                Self::say(&inbox, format!("Could not open: {}", out.chars().take(100).collect::<String>()));
                return;
            }
            let Some(player) = player else {
                Self::say(&inbox, format!("Sent {name} to the TV"));
                return;
            };
            for _ in 0..12 {
                // make sure it really plays, not just that the player opened
                thread::sleep(Duration::from_secs(1));
                if player == "org.videolan.vlc" {
                    let (_, st) = tv::sh(
                        "dumpsys media_session | grep -A12 'package=org.videolan.vlc' | grep -o 'PlaybackState {state=[0-9]*' | head -1",
                        15,
                    );
                    if st.trim().ends_with("state=3") {
                        Self::say(&inbox, format!("Playing on the TV: {name}"));
                        return;
                    }
                } else {
                    let (_, focus) = tv::sh("dumpsys window | grep -m1 mCurrentFocus", 15);
                    if focus.contains(player) {
                        Self::say(&inbox, format!("Showing on the TV: {name}"));
                        return;
                    }
                }
            }
            if player == "org.videolan.vlc" {
                tv::sh("input keyevent 4", 10); // step out of the spinning player (no force-stop)
            }
            Self::say(&inbox, format!("The TV could not play {name} (format not supported?)"));
        });
    }

    fn edit(&mut self) {
        let Some(tvpath) = self.selection().into_iter().find(|(_, d)| !d).map(|(p, _)| p) else { return };
        let dir = std::env::temp_dir().join(format!("tvfile-{}", fastrand::u64(..)));
        let _ = std::fs::create_dir_all(&dir);
        let local = dir.join(base_name(&tvpath));
        let (l2, t2) = (local.clone(), tvpath.clone());
        self.bg(move |inbox| {
            Self::say(&inbox, format!("Opening {} on the laptop…", base_name(&t2)));
            let t = tv::tv();
            let (ok, out) = tv::run_adb(&["-s", &t, "pull", &t2, &l2.to_string_lossy()], Duration::from_secs(6 * 3600));
            if !ok {
                Self::say(&inbox, format!("Open failed: {}", out.chars().take(80).collect::<String>()));
                return;
            }
            let mt = std::fs::metadata(&l2).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            inbox.lock().unwrap().push(Msg::Edited(l2.clone(), t2, mt));
            win::shell_open(&l2);
            Self::say(&inbox, "Opened. Saved changes are sent back to the TV automatically.");
        });
    }

    fn watch_edits(&mut self) {
        if self.last_edit_check.elapsed() < Duration::from_millis(1500) {
            return;
        }
        self.last_edit_check = Instant::now();
        let mut changed = Vec::new();
        for (local, (tvpath, mt)) in self.edits.iter_mut() {
            if let Ok(now) = std::fs::metadata(local).and_then(|m| m.modified()) {
                if now != *mt {
                    *mt = now;
                    changed.push((local.clone(), tvpath.clone()));
                }
            }
        }
        for (l, t) in changed {
            self.bg(move |inbox| {
                let tvv = tv::tv();
                let (ok, _) = tv::run_adb(&["-s", &tvv, "push", &l.to_string_lossy(), &t], Duration::from_secs(6 * 3600));
                Self::say(&inbox, if ok { format!("Saved back to TV: {}", base_name(&t)) } else { "Save to TV failed".into() });
            });
        }
    }

    fn delete(&mut self) {
        let sel = self.selection();
        if sel.is_empty() {
            return;
        }
        let mut names: Vec<String> = sel
            .iter()
            .take(10)
            .map(|(p, d)| base_name(p) + if *d { "/ (folder and everything in it)" } else { "" })
            .collect();
        if sel.len() > 10 {
            names.push(format!("…and {} more", sel.len() - 10));
        }
        let text = format!("Permanently delete from the TV?\n\n{}\n\nThis cannot be undone.", names.join("\n"));
        if !win::message(self.hwnd, "Delete from TV", &text, true, true) {
            return;
        }
        self.bg(move |inbox| {
            for (p, d) in &sel {
                tv::sh(&format!("rm {}-- {}", if *d { "-r " } else { "" }, q(p)), 120);
            }
            let mut m = inbox.lock().unwrap();
            m.push(Msg::Status(format!("Deleted {} item(s)", sel.len())));
            m.push(Msg::Refresh);
        });
    }

    fn finish_dialog(&mut self) {
        match self.dialog.take() {
            Some(Dialog::Rename { old, text }) => {
                let new = text.trim().to_string();
                if new.is_empty() || new.contains('/') || new == base_name(&old) {
                    return;
                }
                let target = format!("{}/{}", tv_parent(&old).trim_end_matches('/'), new);
                self.bg(move |inbox| {
                    tv::sh(&format!("mv -n {} {}", q(&old), q(&target)), 30);
                    inbox.lock().unwrap().push(Msg::Refresh);
                });
            }
            Some(Dialog::NewFolder { text }) => {
                let name = text.trim().to_string();
                if name.is_empty() || name.contains('/') {
                    return;
                }
                let p = format!("{}/{}", self.cwd.trim_end_matches('/'), name);
                self.bg(move |inbox| {
                    tv::sh(&format!("mkdir -p {}", q(&p)), 30);
                    inbox.lock().unwrap().push(Msg::Refresh);
                });
            }
            None => {}
        }
    }

    fn handle_inbox(&mut self) {
        let msgs = std::mem::take(&mut *self.inbox.lock().unwrap());
        for m in msgs {
            match m {
                Msg::Listed { path, rows, ok, out } => {
                    if path != self.cwd {
                        continue;
                    }
                    let names: HashSet<String> = rows.iter().map(|r| r.name.clone()).collect();
                    self.selected.retain(|n| names.contains(n));
                    let n = rows.len();
                    self.rows = rows;
                    let text = if ok || n > 0 {
                        format!("{n} item{}", if n == 1 { "" } else { "s" })
                    } else {
                        format!("Cannot open: {}", out.chars().take(80).collect::<String>())
                    };
                    let note = std::mem::take(&mut self.note);
                    self.status = if note.is_empty() { text } else { format!("{text}   ·   {note}") };
                }
                Msg::Navigate(p) => self.navigate(&p),
                Msg::Refresh => self.refresh(),
                Msg::Status(s) => self.status = s,
                Msg::Edited(l, t, mt) => {
                    self.edits.insert(l, (t, mt));
                }
            }
        }
    }

    // ---------------------------------------------------------------- drawing

    /// Shows the window; returns false once it has been closed.
    pub fn show(&mut self, ctx: &Context) -> bool {
        if !self.open {
            return false;
        }
        let (icon, w, h) = win::icon_rgba("folder");
        let builder = ViewportBuilder::default()
            .with_title(TITLE)
            .with_decorations(false)
            .with_inner_size(vec2(820.0, 520.0))
            .with_min_inner_size(vec2(460.0, 300.0))
            .with_position(self.start_pos)
            .with_drag_and_drop(true)
            .with_icon(egui::IconData { rgba: icon, width: w, height: h });
        ctx.show_viewport_immediate(ViewportId::from_hash_of("tv-files"), builder, |ctx, _| {
            self.frame(ctx);
        });
        self.open
    }

    fn frame(&mut self, ctx: &Context) {
        if self.hwnd.is_none() {
            if let Some(hw) = win::find_window(TITLE) {
                win::set_window_app_id(hw, "TVControl.App.Files"); // its own taskbar button
                self.hwnd = Some(hw);
            }
        }
        self.handle_inbox();
        self.check_job();
        self.watch_edits();
        if ctx.input(|i| i.viewport().close_requested()) {
            self.try_close(ctx);
        }
        // files dragged in from Explorer go into the folder shown
        let dropped: Vec<String> = ctx.input(|i| {
            i.raw.dropped_files.iter().filter_map(|f| f.path.as_ref().map(|p| p.to_string_lossy().into_owned())).collect()
        });
        if !dropped.is_empty() {
            self.start_transfer(Kind::Push, dropped, self.cwd.clone());
        }
        self.keys(ctx);

        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show(ctx, |ui| {
            if let TitleAction::Close = title_bar(ui, &mut self.ws, "\u{E8B7}", TITLE) {
                self.try_close(ctx);
            }
            let full = ui.max_rect();
            let mut y = full.top() + 30.0 + 8.0;
            self.nav_row(ui, Rect::from_min_max(pos2(full.left() + 8.0, y), pos2(full.right() - 8.0, y + 32.0)));
            y += 32.0 + 6.0;
            self.cmd_row(ui, Rect::from_min_max(pos2(full.left() + 8.0, y), pos2(full.right() - 8.0, y + 30.0)));
            y += 30.0 + 6.0;
            ui.painter().line_segment([pos2(full.left(), y), pos2(full.right(), y)], Stroke::new(1.0_f32, LINE));
            // bottom: status line, and the transfer panel above it while copying
            let status_rect = Rect::from_min_max(pos2(full.left() + 10.0, full.bottom() - 24.0), pos2(full.right() - 10.0, full.bottom() - 4.0));
            ui.painter().text(status_rect.left_center(), Align2::LEFT_CENTER, &self.status, font(9.0), DIM);
            let mut bottom = status_rect.top() - 2.0;
            if self.job.is_some() {
                let r = Rect::from_min_max(pos2(full.left(), bottom - 66.0), pos2(full.right(), bottom));
                self.transfer_panel(ui, r);
                bottom = r.top();
            }
            let list = Rect::from_min_max(pos2(full.left() + 4.0, y + 2.0), pos2(full.right() - 12.0, bottom));
            self.list(ui, list);
        });
        resize_edges(ctx, &self.ws);
        self.dialog_ui(ctx);
    }

    fn try_close(&mut self, ctx: &Context) {
        if let Some(job) = &self.job {
            if !win::message(self.hwnd, TITLE, "A copy is still running. Cancel it and close?", true, false) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                return;
            }
            job.cancel();
            self.jobs.clear();
        }
        self.open = false;
    }

    fn keys(&mut self, ctx: &Context) {
        if self.dialog.is_some() || self.address.is_some() || ctx.wants_keyboard_input() {
            return;
        }
        let (alt, ctrl) = ctx.input(|i| (i.modifiers.alt, i.modifiers.command));
        let k = |key: Key| ctx.input(|i| i.key_pressed(key));
        if alt && k(Key::ArrowLeft) || k(Key::Backspace) {
            self.go_back();
        } else if alt && k(Key::ArrowRight) {
            self.go_forward();
        } else if alt && k(Key::ArrowUp) {
            self.go_up();
        } else if k(Key::F5) {
            self.refresh();
        } else if (ctrl && k(Key::L)) || (alt && k(Key::D)) {
            self.address = Some(self.cwd.clone());
            self.focus_address = true;
        } else if ctrl && k(Key::A) {
            self.selected = self.rows.iter().map(|r| r.name.clone()).collect();
        } else if k(Key::Delete) {
            self.delete();
        } else if k(Key::F2) {
            self.start_rename();
        } else if k(Key::Enter) {
            self.activate();
        }
    }

    fn start_rename(&mut self) {
        let sel = self.selection();
        if sel.len() == 1 {
            self.dialog = Some(Dialog::Rename { text: base_name(&sel[0].0), old: sel[0].0.clone() });
        }
    }

    fn nav_row(&mut self, ui: &mut Ui, r: Rect) {
        let can = [!self.back.is_empty(), !self.fwd.is_empty(), self.can_go_up(), true];
        let glyphs = ["\u{E72B}", "\u{E72A}", "\u{E74A}", "\u{E72C}"];
        let mut x = r.left();
        for (i, g) in glyphs.iter().enumerate() {
            let b = Rect::from_min_size(pos2(x, r.top()), vec2(34.0, r.height()));
            let resp = ui.interact(b, ui.id().with(("nav", i)), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(b, 0.0, BAR_HOVER);
            }
            ui.painter().text(b.center(), Align2::CENTER_CENTER, *g, icons(11.0), if can[i] { TEXT } else { OFF_ICON });
            if resp.clicked() {
                match i {
                    0 => self.go_back(),
                    1 => self.go_forward(),
                    2 => self.go_up(),
                    _ => self.refresh(),
                }
            }
            x += 36.0;
        }
        let addr = Rect::from_min_max(pos2(x + 6.0, r.top()), r.max);
        ui.painter().rect_filled(addr, 0.0, TILE);
        if let Some(text) = &mut self.address {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(addr.shrink2(vec2(6.0, 4.0))));
            let te = egui::TextEdit::singleline(text)
                .font(font(10.0))
                .frame(false)
                .desired_width(addr.width() - 12.0)
                .text_color(TEXT);
            let resp = child.add(te);
            ui.painter().rect_stroke(addr, 0.0, Stroke::new(1.0_f32, ACCENT), StrokeKind::Inside);
            if self.focus_address {
                resp.request_focus();
                if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), resp.id) {
                    let all = egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(text.chars().count()),
                    );
                    st.cursor.set_char_range(Some(all));
                    st.store(ui.ctx(), resp.id);
                }
                self.focus_address = false;
            }
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            if resp.lost_focus() {
                let t = text.clone();
                if enter {
                    self.address_go(t);
                } else {
                    self.address = None;
                }
            }
            return;
        }
        // breadcrumbs: TV > Download > Movies
        let resp = ui.interact(addr, ui.id().with("addr"), Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Text);
        }
        let path = if self.cwd.is_empty() { "/".to_string() } else { self.cwd.clone() };
        let (mut crumbs, mut base, rest) = if path == "/sdcard" || path.starts_with("/sdcard/") {
            (vec![("TV".to_string(), "/sdcard".to_string())], "/sdcard".to_string(), path["/sdcard".len()..].to_string())
        } else {
            (vec![("TV".to_string(), "/".to_string())], String::new(), path.clone())
        };
        for part in rest.split('/').filter(|s| !s.is_empty()) {
            base = format!("{base}/{part}");
            crumbs.push((part.to_string(), base.clone()));
        }
        if crumbs.len() > 6 {
            // long paths: keep the end, like Explorer
            let keep = crumbs.split_off(crumbs.len() - 5);
            let dots = ("…".to_string(), crumbs[crumbs.len() - 1].1.clone());
            crumbs.truncate(1);
            crumbs.push(dots);
            crumbs.extend(keep);
        }
        let mut cx = addr.left() + 8.0;
        ui.painter().text(pos2(cx + 7.0, addr.center().y), Align2::CENTER_CENTER, "\u{E7F4}", icons(10.0), ACCENT);
        cx += 18.0;
        let mut clicked_crumb = None;
        for (i, (name, target)) in crumbs.iter().enumerate() {
            if i > 0 {
                ui.painter().text(pos2(cx + 5.0, addr.center().y), Align2::CENTER_CENTER, "\u{E76C}", icons(7.0), DIM);
                cx += 10.0;
            }
            let short = shorten(name, 40);
            let w = text_width(ui.ctx(), &short, font(10.0)) + 10.0;
            if cx + w > addr.right() - 4.0 {
                break;
            }
            let b = Rect::from_min_size(pos2(cx, addr.top() + 3.0), vec2(w, addr.height() - 6.0));
            let r = ui.interact(b, ui.id().with(("crumb", i)), Sense::click());
            if r.hovered() {
                ui.painter().rect_filled(b, 0.0, TILE_HOVER);
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            ui.painter().text(b.center(), Align2::CENTER_CENTER, &short, font(10.0), TEXT);
            if r.clicked() {
                clicked_crumb = Some(target.clone());
            }
            cx += w;
        }
        if let Some(t) = clicked_crumb {
            self.navigate(&t);
        } else if resp.clicked() {
            self.address = Some(self.cwd.clone());
            self.focus_address = true;
        }
    }

    fn cmd_row(&mut self, ui: &mut Ui, r: Rect) {
        let cmds = [
            ("\u{E8F4}", "New folder"),
            ("\u{E898}", "Send here"),
            ("\u{E896}", "To laptop"),
            ("\u{E768}", "Play on TV"),
            ("\u{E70F}", "Open / edit"),
            ("\u{E8AC}", "Rename"),
            ("\u{E74D}", "Delete"),
        ];
        let mut x = r.left();
        for (i, (g, label)) in cmds.iter().enumerate() {
            let w = 8.0 + 18.0 + 5.0 + text_width(ui.ctx(), label, font(9.0)) + 10.0;
            let b = Rect::from_min_size(pos2(x, r.top()), vec2(w, r.height()));
            let resp = ui.interact(b, ui.id().with(("cmd", i)), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(b, 0.0, BAR_HOVER);
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            ui.painter().text(pos2(b.left() + 17.0, b.center().y), Align2::CENTER_CENTER, *g, icons(11.0), ACCENT);
            ui.painter().text(pos2(b.left() + 31.0, b.center().y), Align2::LEFT_CENTER, *label, font(9.0), TEXT);
            if resp.clicked() {
                match i {
                    0 => self.dialog = Some(Dialog::NewFolder { text: String::new() }),
                    1 => self.upload(),
                    2 => self.download(),
                    3 => self.play(),
                    4 => self.edit(),
                    5 => self.start_rename(),
                    _ => self.delete(),
                }
            }
            x += w + 2.0;
        }
    }

    fn transfer_panel(&mut self, ui: &mut Ui, r: Rect) {
        let Some(job) = &self.job else { return };
        let info = job.info();
        ui.painter().rect_filled(r, 0.0, SIDE);
        let verb = if job.kind == Kind::Push { "Sending to TV" } else { "Copying to laptop" };
        let count = if info.count > 1 { format!("  ({} of {})", info.index, info.count) } else { String::new() };
        let more = if self.jobs.is_empty() { String::new() } else { format!("  (+{} waiting)", self.jobs.len()) };
        let title = shorten(&format!("{verb}: {}{count}{more}", info.name), 110);
        ui.painter().text(pos2(r.left() + 10.0, r.top() + 16.0), Align2::LEFT_CENTER, title, semibold(9.0), TEXT);
        if link(ui, pos2(r.right() - 10.0, r.top() + 16.0), Align2::RIGHT_CENTER, "Cancel", font(9.0), ACCENT, Color32::WHITE) {
            job.cancel();
        }
        let bar = Rect::from_min_max(pos2(r.left() + 10.0, r.top() + 30.0), pos2(r.right() - 10.0, r.top() + 38.0));
        ui.painter().rect_filled(bar, 0.0, TILE);
        let mut fill = bar;
        fill.set_width(bar.width() * (info.pct / 100.0).clamp(0.0, 1.0));
        ui.painter().rect_filled(fill, 0.0, ACCENT);
        let detail = if info.detail.is_empty() { "Starting…".to_string() } else { info.detail.clone() };
        ui.painter().text(pos2(r.left() + 10.0, r.top() + 52.0), Align2::LEFT_CENTER, detail, font(9.0), DIM);
    }

    fn list(&mut self, ui: &mut Ui, r: Rect) {
        let cols = [("Name", "name", 0.0), ("Date modified", "date", 140.0), ("Type", "type", 110.0), ("Size", "size", 90.0)];
        let fixed: f32 = cols.iter().map(|c| c.2).sum();
        let name_w = (r.width() - fixed).max(120.0);
        let widths = [name_w, 140.0, 110.0, 90.0];
        // header
        let head = Rect::from_min_size(r.min, vec2(r.width(), 26.0));
        let mut x = head.left();
        for (i, (title, key, _)) in cols.iter().enumerate() {
            let cell = Rect::from_min_size(pos2(x, head.top()), vec2(widths[i], head.height()));
            let resp = ui.interact(cell, ui.id().with(("head", i)), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(cell, 0.0, TILE);
            }
            let arrow = if self.sort_key == *key { if self.sort_rev { " ▾" } else { " ▴" } } else { "" };
            let (pos, al) = if i == 3 { (pos2(cell.right() - 8.0, cell.center().y), Align2::RIGHT_CENTER) } else { (pos2(cell.left() + 8.0, cell.center().y), Align2::LEFT_CENTER) };
            ui.painter().text(pos, al, format!("{title}{arrow}"), font(9.0), DIM);
            if resp.clicked() {
                self.sort_rev = if self.sort_key == *key { !self.sort_rev } else { false };
                self.sort_key = key;
            }
            x += widths[i];
        }
        let body = Rect::from_min_max(pos2(r.left(), head.bottom()), r.max);
        let rows = self.sorted();
        let row_h = 28.0;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
        let ctrl = ui.input(|i| i.modifiers.command);
        let shift = ui.input(|i| i.modifiers.shift);
        let mut clicked: Option<(usize, bool)> = None; // (row, double)
        let mut bg_clicked = false;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(&mut child, row_h, rows.len(), |ui, range| {
            for i in range {
                let row = &rows[i];
                let (rect, resp) = ui.allocate_exact_size(vec2(body.width(), row_h), Sense::click());
                let sel = self.selected.contains(&row.name);
                if sel {
                    ui.painter().rect_filled(rect, 0.0, Color32::from_rgb(0x3d, 0x2a, 0x24));
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 0.0, Color32::from_rgb(0x24, 0x24, 0x24));
                }
                let (kind, type_text) = kind_of(&row.name, row.is_dir);
                list_icon(ui, pos2(rect.left() + 16.0, rect.center().y), kind);
                let name = shorten(&row.name, ((widths[0] - 40.0) / 6.5) as usize);
                ui.painter().text(pos2(rect.left() + 30.0, rect.center().y), Align2::LEFT_CENTER, name, font(9.0), if sel { Color32::WHITE } else { TEXT });
                let mut cx = rect.left() + widths[0];
                let date = if row.mtime > 0 {
                    chrono::DateTime::from_timestamp(row.mtime, 0)
                        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                ui.painter().text(pos2(cx + 8.0, rect.center().y), Align2::LEFT_CENTER, date, font(9.0), TEXT);
                cx += widths[1];
                ui.painter().text(pos2(cx + 8.0, rect.center().y), Align2::LEFT_CENTER, type_text, font(9.0), TEXT);
                cx += widths[2];
                if !row.is_dir {
                    ui.painter().text(pos2(cx + widths[3] - 8.0, rect.center().y), Align2::RIGHT_CENTER, human(row.size as f64), font(9.0), TEXT);
                }
                if resp.double_clicked() {
                    clicked = Some((i, true));
                } else if resp.clicked() {
                    clicked = Some((i, false));
                }
            }
            let rest = ui.available_rect_before_wrap();
            if rest.height() > 0.0 {
                let resp = ui.allocate_rect(rest, Sense::click());
                bg_clicked = resp.clicked();
            }
        });
        if let Some((i, double)) = clicked {
            let name = rows[i].name.clone();
            if double {
                self.selected = HashSet::from([name]);
                self.anchor = Some(i);
                self.activate();
            } else if ctrl {
                if !self.selected.remove(&name) {
                    self.selected.insert(name);
                }
                self.anchor = Some(i);
            } else if shift {
                let a = self.anchor.unwrap_or(i);
                let (lo, hi) = (a.min(i), a.max(i));
                self.selected = rows[lo..=hi].iter().map(|r| r.name.clone()).collect();
            } else {
                self.selected = HashSet::from([name]);
                self.anchor = Some(i);
            }
        } else if bg_clicked {
            self.selected.clear();
        }
    }

    fn dialog_ui(&mut self, ctx: &Context) {
        let Some(d) = &mut self.dialog else { return };
        let (title, text) = match d {
            Dialog::Rename { text, .. } => ("Rename", text),
            Dialog::NewFolder { text } => ("New folder", text),
        };
        let mut done = None;
        egui::Modal::new(egui::Id::new("files-dialog"))
            .frame(egui::Frame::new().fill(SIDE).inner_margin(16).stroke(Stroke::new(1.0_f32, ACCENT)))
            .show(ctx, |ui| {
                ui.set_width(320.0);
                ui.label(egui::RichText::new(title).font(semibold(10.0)));
                ui.add_space(6.0);
                ui.label(egui::RichText::new(if title == "Rename" { "New name:" } else { "Folder name:" }).font(font(9.0)).color(DIM));
                let resp = ui.add(egui::TextEdit::singleline(text).font(font(10.0)).desired_width(f32::INFINITY));
                if !resp.has_focus() && !resp.lost_focus() {
                    resp.request_focus();
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    done = Some(true);
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(egui::RichText::new("  OK  ").font(font(9.0))).clicked() {
                        done = Some(true);
                    }
                    if ui.button(egui::RichText::new("Cancel").font(font(9.0))).clicked() {
                        done = Some(false);
                    }
                });
                if ui.input(|i| i.key_pressed(Key::Escape)) {
                    done = Some(false);
                }
            });
        match done {
            Some(true) => self.finish_dialog(),
            Some(false) => self.dialog = None,
            None => {}
        }
    }
}

/// Small Explorer-like pictures: a yellow folder, or a page with a coloured badge.
fn list_icon(ui: &Ui, c: Pos2, kind: &str) {
    let p = ui.painter();
    if kind == "dir" {
        p.rect_filled(Rect::from_min_size(pos2(c.x - 7.0, c.y - 6.0), vec2(6.5, 3.5)), 1.0, Color32::from_rgb(0xd9, 0xa2, 0x1b));
        p.rect_filled(Rect::from_min_size(pos2(c.x - 7.0, c.y - 4.0), vec2(14.0, 9.5)), 1.5, Color32::from_rgb(0xf6, 0xc4, 0x45));
        return;
    }
    p.rect_filled(Rect::from_min_size(pos2(c.x - 5.0, c.y - 7.0), vec2(10.0, 14.0)), 1.0, Color32::from_rgb(0xe9, 0xe9, 0xe9));
    let color = match kind {
        "video" => Some(Color32::from_rgb(0xc0, 0x39, 0x2b)),
        "image" => Some(Color32::from_rgb(0x2e, 0x86, 0xde)),
        "audio" => Some(Color32::from_rgb(0x8e, 0x44, 0xad)),
        "apk" => Some(Color32::from_rgb(0x27, 0xae, 0x60)),
        _ => None,
    };
    if let Some(col) = color {
        p.rect_filled(Rect::from_min_size(pos2(c.x - 3.5, c.y - 0.5), vec2(7.0, 5.5)), 1.0, col);
    }
}
