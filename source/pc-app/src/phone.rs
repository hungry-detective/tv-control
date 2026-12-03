//! Phone remote server (port 8080): the same buttons as the window, for the phone's browser.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::phone_page::PAGE;
use crate::state::{Event, Shared};
use crate::tv;

pub const PORT: u16 = 8080;

pub struct PhoneServer {
    pub pin: String,
}

impl PhoneServer {
    /// None if the port is busy (another copy of TV Control is running).
    pub fn start(sh: Arc<Shared>) -> Option<Self> {
        let listener = TcpListener::bind(("0.0.0.0", PORT)).ok()?;
        let pin = format!("{:04}", fastrand::u32(0..10000));
        let p = pin.clone();
        thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let sh = sh.clone();
                let p = p.clone();
                thread::spawn(move || {
                    let _ = handle(conn, &sh, &p);
                });
            }
        });
        Some(Self { pin })
    }

    pub fn url(&self) -> String {
        format!("http://{}:{PORT}/?k={}", tv::laptop_ip(), self.pin)
    }
}

fn reply(s: &mut TcpStream, code: u16, ctype: &str, body: &[u8]) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Service Unavailable",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ctype}\r\nCache-Control: no-store\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes())?;
    s.write_all(body)
}

fn handle(mut s: TcpStream, sh: &Arc<Shared>, pin: &str) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    // skip the headers
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let key = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("k="))
        .unwrap_or("");

    if method == "GET" && path == "/" {
        return reply(&mut s, 200, "text/html; charset=utf-8", PAGE.as_bytes());
    }
    if key != pin {
        return reply(&mut s, 403, "text/plain", b"wrong pin");
    }
    if method == "GET" {
        if path == "/state" {
            let apps: Vec<String> = sh.apps.lock().unwrap().iter().map(|(n, _)| n.clone()).collect();
            let body = serde_json::json!({
                "online": sh.is_online(),
                "now": sh.now_playing.lock().unwrap().clone(),
                "screen_off": sh.screen_is_off(),
                "apps": apps,
            });
            return reply(&mut s, 200, "application/json", body.to_string().as_bytes());
        }
        if let Some(i) = path.strip_prefix("/icon/") {
            let pkg = i
                .parse::<usize>()
                .ok()
                .and_then(|i| sh.apps.lock().unwrap().get(i).map(|(_, c)| c.split('/').next().unwrap_or("").to_string()));
            if let Some(png) = pkg.and_then(|p| std::fs::read(tv::paths().icons.join(format!("{p}.png"))).ok()) {
                return reply(&mut s, 200, "image/png", &png);
            }
            return reply(&mut s, 404, "image/png", b"");
        }
        if path == "/shot.jpg" {
            return match screenshot(sh) {
                Some(j) => reply(&mut s, 200, "image/jpeg", &j),
                None => reply(&mut s, 503, "image/jpeg", b""),
            };
        }
        return reply(&mut s, 404, "text/plain", b"not found");
    }
    // POST
    if let Some(k) = path.strip_prefix("/key/") {
        sh.press(k);
    } else if path == "/screen" {
        if sh.is_online() {
            sh.event(Event::ToggleScreen);
        }
    } else if path == "/power" {
        if sh.is_online() {
            sh.press("POWER");
        }
    } else if let Some(i) = path.strip_prefix("/app/") {
        let app = i.parse::<usize>().ok().and_then(|i| sh.apps.lock().unwrap().get(i).cloned());
        if let Some((name, comp)) = app {
            sh.launch(&format!("{name} (phone)"), &comp);
        }
    }
    reply(&mut s, 200, "application/json", b"{}")
}

/// The TV's screen as a small JPEG (live TV and protected video show black: a TV hardware limit).
fn screenshot(sh: &Shared) -> Option<Vec<u8>> {
    if !sh.is_online() {
        return None;
    }
    let t = tv::tv();
    let (ok, png, _) = tv::run_adb_bytes(&["-s", &t, "exec-out", "screencap", "-p"], Duration::from_secs(8))?;
    if !ok {
        return None;
    }
    let img = image::load_from_memory(&png).ok()?.thumbnail(640, 360).to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 60)
        .encode(&img, img.width(), img.height(), image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(out)
}
