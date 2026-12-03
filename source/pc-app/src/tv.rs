//! Talking to the TV over Wi-Fi debugging (adb): commands, fast remote-control keys, finding the TV.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Mutex, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

pub const NO_WINDOW: u32 = 0x0800_0000;
/// The helper app on the TV (tv-mirror.apk): laptop-to-TV mirroring and app icons.
pub const TV_APP: &str = "com.tvcontrol.mirror";

/// Linux key codes for a remote-control input device (standard input-event-codes.h numbers).
pub fn key_code(name: &str) -> Option<u32> {
    Some(match name {
        "HOME" => 102, "BACK" => 158, "MENU" => 139, "OK" => 28, "UP" => 103, "DOWN" => 108,
        "LEFT" => 105, "RIGHT" => 106, "VOL_UP" => 115, "VOL_DOWN" => 114, "MUTE" => 113,
        "CH_UP" => 402, "CH_DOWN" => 403, "INFO" => 358, "POWER" => 116, "TV" => 377,
        "LAST_CH" => 405, "GUIDE" => 365,
        "1" => 2, "2" => 3, "3" => 4, "4" => 5, "5" => 6, "6" => 7, "7" => 8, "8" => 9, "9" => 10,
        "0" => 11,
        _ => return None,
    })
}

/// Android key codes, for `input keyevent` (works on every TV, a little slower).
pub fn android_key(name: &str) -> Option<u32> {
    Some(match name {
        "HOME" => 3, "BACK" => 4, "MENU" => 82, "OK" => 23, "UP" => 19, "DOWN" => 20,
        "LEFT" => 21, "RIGHT" => 22, "VOL_UP" => 24, "VOL_DOWN" => 25, "MUTE" => 164,
        "CH_UP" => 166, "CH_DOWN" => 167, "INFO" => 165, "POWER" => 26, "TV" => 170,
        "LAST_CH" => 229, "GUIDE" => 172, "INPUT" => 178,
        "0" => 7, "1" => 8, "2" => 9, "3" => 10, "4" => 11, "5" => 12, "6" => 13, "7" => 14,
        "8" => 15, "9" => 16,
        _ => return None,
    })
}

pub fn app_name(pkg: &str) -> Option<&'static str> {
    Some(match pkg {
        "com.google.android.youtube.tv" => "YouTube",
        "org.smarttube.stable" => "SmartTube",
        "com.android.chrome" => "Chrome",
        "com.android.vending" => "Play Store",
        "com.ecloud.eshare.server" => "EShare",
        "com.ecloud.eairplay" => "AirPlay",
        "org.videolan.vlc" => "VLC",
        "com.android.gallery3d" => "Gallery",
        "com.crunchyroll.crunchyroid" => "Crunchyroll",
        "com.android.tv.settings" => "Settings",
        "com.yablio.sendfilestotv" => "Send Files",
        "org.fdroid.fdroid" => "F-Droid",
        "de.szalkowski.activitylauncher" => "Activity Launcher",
        _ => return None,
    })
}

/// Names for what is on the TV screen (the "now playing" line).
pub fn friendly(pkg: &str) -> Option<&'static str> {
    Some(match pkg {
        "com.toptech.tvmenu" | "com.google.android.tv" | "com.android.tv" => "Live TV",
        "com.gathin.tvhome" | "com.google.android.tvlauncher" | "com.google.android.apps.tv.launcherx" => "Home screen",
        TV_APP => "Showing your laptop",
        "com.android.tv.settings" => "Settings",
        _ => return app_name(pkg),
    })
}

pub const SKIP_APPS: [&str; 5] = [
    "com.gathin.tvhome", "com.toptech.tvmenu", "com.google.android.tvlauncher",
    "com.google.android.apps.tv.launcherx", TV_APP,
];

// ---------------------------------------------------------------- folders

pub struct Paths {
    pub scrcpy_dir: PathBuf,
    pub adb: PathBuf,
    pub data: PathBuf,
    pub icons: PathBuf,
    pub config: PathBuf,
}

/// Everything lives next to "TV Control.exe": scrcpy\ (adb + TV view) and data\ (settings, icons).
/// When run from the build folder, the nearest parent folder that has scrcpy\ is used.
pub fn paths() -> &'static Paths {
    static P: OnceLock<Paths> = OnceLock::new();
    P.get_or_init(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        let mut base = exe.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut probe = base.clone();
        loop {
            if probe.join("scrcpy").join("scrcpy.exe").exists() {
                base = probe;
                break;
            }
            if !probe.pop() {
                break;
            }
        }
        let data = base.join("data");
        let _ = std::fs::create_dir_all(data.join("app_icons"));
        Paths {
            scrcpy_dir: base.join("scrcpy"),
            adb: base.join("scrcpy").join("adb.exe"),
            icons: data.join("app_icons"),
            config: data.join("settings.json"),
            data,
        }
    })
}

// ---------------------------------------------------------------- settings

static SETTINGS_LOCK: Mutex<()> = Mutex::new(());

pub fn load_setting(key: &str) -> Option<serde_json::Value> {
    let _g = SETTINGS_LOCK.lock().ok()?;
    let text = std::fs::read_to_string(&paths().config).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get(key).cloned()
}

pub fn save_setting(key: &str, value: serde_json::Value) {
    let Ok(_g) = SETTINGS_LOCK.lock() else { return };
    let mut v: serde_json::Value = std::fs::read_to_string(&paths().config)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if !v.is_object() {
        v = serde_json::json!({});
    }
    v[key] = value;
    let _ = std::fs::write(&paths().config, v.to_string());
}

// ---------------------------------------------------------------- the TV address

static TV: RwLock<String> = RwLock::new(String::new());

pub fn tv() -> String {
    TV.read().unwrap().clone()
}

pub fn tv_ip() -> String {
    tv().split(':').next().unwrap_or("").to_string()
}

pub fn set_tv(addr: &str) {
    *TV.write().unwrap() = addr.to_string();
}

pub fn load_last_tv() {
    if let Some(s) = load_setting("tv").and_then(|v| v.as_str().map(String::from)) {
        set_tv(&s);
    }
}

// ---------------------------------------------------------------- running adb

fn adb_cmd() -> Command {
    let mut c = Command::new(&paths().adb);
    c.creation_flags(NO_WINDOW).current_dir(&paths().scrcpy_dir);
    c
}

/// Runs adb and returns (ok, stdout+stderr). Output is UTF-8: TV file names contain emoji.
pub fn run_adb(args: &[&str], timeout: Duration) -> (bool, String) {
    match run_adb_bytes(args, timeout) {
        Some((ok, out, err)) => {
            let mut s = String::from_utf8_lossy(&out).into_owned();
            s.push_str(&String::from_utf8_lossy(&err));
            (ok, s.trim().to_string())
        }
        None => (false, "adb did not answer".into()),
    }
}

/// Runs adb, returning (ok, stdout bytes, stderr bytes); None on timeout or start failure.
pub fn run_adb_bytes(args: &[&str], timeout: Duration) -> Option<(bool, Vec<u8>, Vec<u8>)> {
    let mut child = adb_cmd()
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let mut so = child.stdout.take()?;
    let mut se = child.stderr.take()?;
    let t1 = thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let t2 = thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(15)),
            Err(_) => break None,
        }
    };
    let out = t1.join().unwrap_or_default();
    let err = t2.join().unwrap_or_default();
    status.map(|s| (s.success(), out, err))
}

/// A shell command on the TV.
pub fn sh(cmd: &str, timeout_s: u64) -> (bool, String) {
    let t = tv();
    run_adb(&["-s", &t, "shell", cmd], Duration::from_secs(timeout_s))
}

/// Starts adb with the given arguments without waiting (for copies that report progress).
pub fn spawn_adb(args: &[&str]) -> std::io::Result<Child> {
    adb_cmd().args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
}

/// Quotes a path for the TV's shell (like Python's shlex.quote).
pub fn q(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// The folder that holds "TV Control.exe", scrcpy\ and tv-mirror.apk.
pub fn base_dir() -> PathBuf {
    paths().data.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// Makes sure the helper app is on the TV (installs tv-mirror.apk from next to the exe).
pub fn ensure_tv_app(status: impl Fn(&str)) -> bool {
    let (ok, out) = sh(&format!("pm path {TV_APP}"), 10);
    if ok && out.contains("package:") {
        return true;
    }
    let apk = base_dir().join("tv-mirror.apk");
    if !apk.exists() {
        status("tv-mirror.apk is missing next to TV Control.exe");
        return false;
    }
    status("Installing the TV Control helper app on the TV…");
    let t = tv();
    let (ok, out) = run_adb(&["-s", &t, "install", "-r", &apk.to_string_lossy()], Duration::from_secs(120));
    let done = ok && out.contains("Success");
    status(if done { "Helper app installed on the TV" } else { "Could not install the helper app on the TV" });
    done
}

// ---------------------------------------------------------------- one shell kept open

/// One adb shell kept open: remote-control keys are written to it without waiting (~0.15 s).
pub struct TvShell {
    inner: Mutex<Option<(Child, ChildStdin)>>,
    /// (TV address, its remote-control input device if adb may write to it)
    key_dev: Mutex<Option<(String, Option<String>)>>,
}

impl TvShell {
    pub const fn new() -> Self {
        Self { inner: Mutex::new(None), key_dev: Mutex::new(None) }
    }

    fn open() -> Option<(Child, ChildStdin)> {
        let t = tv();
        run_adb(&["connect", &t], Duration::from_secs(10));
        let mut child = adb_cmd()
            .args(["-s", &t, "shell"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        Some((child, stdin))
    }

    /// Sends one line; returns false if the TV could not be reached.
    pub fn send(&self, line: &str) -> bool {
        let mut g = self.inner.lock().unwrap();
        for _ in 0..2 {
            let alive = match g.as_mut() {
                Some((c, _)) => matches!(c.try_wait(), Ok(None)),
                None => false,
            };
            if !alive {
                *g = Self::open();
            }
            if let Some((_, stdin)) = g.as_mut() {
                if stdin.write_all(format!("{line}\n").as_bytes()).is_ok() && stdin.flush().is_ok() {
                    return true;
                }
            }
            if let Some((mut c, _)) = g.take() {
                let _ = c.kill();
            }
        }
        false
    }

    /// Finds an input device that has remote-control keys and that adb may write to. Many TVs
    /// allow it: then keys are instant (sendevent). Otherwise keys go through `input keyevent`.
    fn key_device(&self) -> Option<String> {
        let t = tv();
        let mut g = self.key_dev.lock().unwrap();
        if let Some((addr, dev)) = g.as_ref() {
            if *addr == t {
                return dev.clone();
            }
        }
        let (ok, out) = sh(
            "for d in /dev/input/event*; do if [ -w $d ] && getevent -pl $d 2>/dev/null | grep -qw KEY_VOLUMEUP \
             && getevent -pl $d 2>/dev/null | grep -qw KEY_HOME; then echo $d; break; fi; done",
            10,
        );
        let dev = out.lines().map(str::trim).find(|l| l.starts_with("/dev/input/")).map(String::from);
        if ok {
            *g = Some((t, dev.clone()));
        }
        dev
    }

    pub fn key(&self, name: &str) -> bool {
        if let (Some(d), Some(c)) = (self.key_device(), key_code(name)) {
            return self.send(&format!(
                "sendevent {d} 1 {c} 1;sendevent {d} 0 0 0;sendevent {d} 1 {c} 0;sendevent {d} 0 0 0"
            ));
        }
        match android_key(name) {
            Some(k) => self.send(&format!("input keyevent {k}")),
            None => false,
        }
    }

    /// Forget the open shell (the TV address changed).
    pub fn reset(&self) {
        if let Some((mut c, mut stdin)) = self.inner.lock().unwrap().take() {
            let _ = stdin.write_all(b"exit\n");
            let _ = c.kill();
        }
        *self.key_dev.lock().unwrap() = None;
    }
}

// ---------------------------------------------------------------- opening apps

/// The TV has one hardware video decoder. A VLC video left open keeps it, and then YouTube etc.
/// fail with "Something went wrong". Never force-stop VLC mid-video (that can leave the decoder
/// stuck until a restart): stop the video and step out of the player instead.
const LEAVE_VLC_VIDEO: &str = "if dumpsys window | grep -m1 mCurrentFocus | grep -q org.videolan.vlc; then \
     input keyevent 86; sleep 0.5; input keyevent 4; sleep 2; fi; ";

pub fn launch_cmd(component: &str) -> String {
    if component.starts_with("org.videolan.vlc/") {
        format!("am start -n {component} >/dev/null")
    } else {
        format!("{LEAVE_VLC_VIDEO}am start -n {component} >/dev/null")
    }
}

// ---------------------------------------------------------------- finding the TV

pub fn laptop_ip() -> String {
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("8.8.8.8:80")?; // picks the network card that has a route (nothing is sent)
            s.local_addr()
        })
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "127.0.0.1".into())
}

/// The TV's network card addresses (Wi-Fi and cable), lower case.
pub fn tv_macs(addr: &str) -> Vec<String> {
    let (_, out) = run_adb(
        &["-s", addr, "shell", "cat /sys/class/net/wlan0/address /sys/class/net/eth0/address 2>/dev/null"],
        Duration::from_secs(6),
    );
    out.lines().map(|l| l.trim().to_lowercase()).filter(|l| l.len() == 17 && l.contains(':')).collect()
}

/// Result of trying one address.
pub enum Reach {
    Ok,
    /// The TV shows "Allow debugging?" and it has not been accepted yet
    Unauthorized,
    No,
}

/// Connects to `addr` and checks it is an Android TV (and, with `same_tv_only`, once a TV has
/// been used, that it is that same TV, so a changed IP address is followed to the right TV).
pub fn try_tv(addr: &str, same_tv_only: bool) -> Reach {
    let (_, out) = run_adb(&["connect", addr], Duration::from_secs(6));
    if out.contains("unauthorized") || out.contains("authenticate") {
        return Reach::Unauthorized;
    }
    let (ok, state) = run_adb(&["-s", addr, "get-state"], Duration::from_secs(6));
    if state.contains("unauthorized") {
        return Reach::Unauthorized;
    }
    if !ok || state.trim() != "device" {
        return Reach::No;
    }
    let (_, f) = run_adb(
        &["-s", addr, "shell", "(pm has-feature android.software.leanback || pm has-feature amazon.hardware.fire_tv            || getprop ro.build.characteristics | grep -q tv) && echo yes"],
        Duration::from_secs(6),
    );
    if !f.contains("yes") {
        return Reach::No; // a phone or tablet, not a TV
    }
    if same_tv_only {
        if let Some(saved) = load_setting("tv_mac").and_then(|v| v.as_str().map(str::to_lowercase)) {
            if !tv_macs(addr).contains(&saved) {
                return Reach::No;
            }
        }
    }
    Reach::Ok
}

pub fn is_our_tv(addr: &str) -> bool {
    !addr.is_empty() && matches!(try_tv(addr, true), Reach::Ok)
}

/// Looks over the home network for an Android TV with network debugging on.
/// `same_only`: only the TV used before. Returns (TV found, else a TV still waiting for "Allow").
pub fn scan(same_only: bool) -> (Option<String>, Option<String>) {
    let mine = laptop_ip();
    let Some((base, _)) = mine.rsplit_once('.') else { return (None, None) };
    let base = base.to_string();
    let hits = std::sync::Arc::new(Mutex::new(Vec::new()));
    let threads: Vec<_> = (1..255)
        .map(|i| {
            let hits = hits.clone();
            let addr = format!("{base}.{i}:5555");
            thread::spawn(move || {
                if let Ok(sa) = addr.parse::<SocketAddr>() {
                    if TcpStream::connect_timeout(&sa, Duration::from_millis(600)).is_ok() {
                        hits.lock().unwrap().push(addr);
                    }
                }
            })
        })
        .collect();
    for t in threads {
        let _ = t.join();
    }
    let hits = hits.lock().unwrap().clone();
    let saved = load_setting("tv_mac").is_some();
    if saved {
        if let Some(a) = hits.iter().find(|a| is_our_tv(a)) {
            return (Some(a.clone()), None);
        }
    }
    if same_only {
        return (None, None);
    }
    let mut waiting = None;
    for a in &hits {
        match try_tv(a, false) {
            Reach::Ok => return (Some(a.clone()), None),
            Reach::Unauthorized => {
                waiting.get_or_insert(a.clone());
            }
            Reach::No => {}
        }
    }
    (None, waiting)
}

// ---------------------------------------------------------------- small helpers

pub fn human(n: f64) -> String {
    let mut n = n;
    for unit in ["B", "KB", "MB", "GB"] {
        if n < 1024.0 || unit == "GB" {
            return if unit == "B" { format!("{n:.0} {unit}") } else { format!("{n:.1} {unit}") };
        }
        n /= 1024.0;
    }
    unreachable!()
}

pub fn nice_time(sec: f64) -> String {
    let s = sec as u64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        format!("{} h {:02} min", s / 3600, s % 3600 / 60)
    }
}

/// Runs a PowerShell one-liner quietly and returns its output.
pub fn powershell(cmd: &str) -> String {
    Command::new("powershell")
        .args(["-NoProfile", "-Command", cmd])
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}
