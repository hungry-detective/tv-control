//! Laptop -> TV: the laptop screen (H.264 through Windows' own Media Foundation encoder, or JPEG
//! pictures if that is missing) and the laptop's sound, sent to the "Laptop Mirror" app on the TV.
//!
//! Picture, port 8765: magic 0x48323634, width, height, then [length][H.264 Annex-B] packets
//! (length 0 = close). JPEG fallback: [length][jpeg] frames.
//! Sound, port 8766: 4-byte sample rate, then 16-bit stereo PCM.

use std::io::Write;
use std::mem::ManuallyDrop;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::state::{Event, Shared};

pub const PORT: u16 = 8765;
pub const AUDIO_PORT: u16 = 8766;
const W: i32 = 1280; // the TV is 1280x720: no point sending more
const H: i32 = 720;
const FPS: u32 = 30;
const BITRATE: u32 = 3_000_000;

#[derive(Default)]
pub struct Mirror {
    running: Arc<AtomicBool>,
}

impl Mirror {
    pub fn start(&self, sh: Arc<Shared>) {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = self.running.clone();
        thread::spawn(move || run(sh, running));
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

fn run(sh: Arc<Shared>, running: Arc<AtomicBool>) {
    let ip = crate::tv::tv_ip();
    if !crate::tv::ensure_tv_app(|m| sh.set_status(m)) {
        running.store(false, Ordering::SeqCst);
        sh.event(Event::SetModeTv);
        return;
    }
    sh.shell.send(&format!("am start -n {}/.MainActivity >/dev/null", crate::tv::TV_APP));
    sh.set_status("Starting mirror on the TV…");
    let addr: SocketAddr = match format!("{ip}:{PORT}").parse() {
        Ok(a) => a,
        Err(_) => return running.store(false, Ordering::SeqCst),
    };
    let mut sock = None;
    for _ in 0..40 {
        if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) {
            sock = Some(s);
            break;
        }
        if !running.load(Ordering::SeqCst) {
            return;
        }
        thread::sleep(Duration::from_millis(250));
    }
    let Some(mut sock) = sock else {
        sh.set_status("Mirror app on the TV did not start");
        running.store(false, Ordering::SeqCst);
        sh.event(Event::SetModeTv);
        return;
    };
    let _ = sock.set_nodelay(true);
    {
        let running = running.clone();
        let ip = ip.clone();
        thread::spawn(move || audio(ip, running));
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
    }
    let result = match H264::new(W, H, FPS, BITRATE) {
        Ok(enc) => run_h264(&sh, &running, &mut sock, enc),
        Err(_) => run_jpeg(&sh, &running, &mut sock),
    };
    unsafe {
        let _ = MFShutdown();
    }
    match result {
        Ok(()) => {
            let _ = sock.write_all(&0u32.to_be_bytes()); // tell the TV app to close
            sh.set_status("Stopped sharing");
        }
        Err(_) => {
            sh.set_status("Mirror connection lost");
            if running.load(Ordering::SeqCst) {
                sh.event(Event::SetModeTv);
            }
        }
    }
    running.store(false, Ordering::SeqCst);
}

fn run_h264(sh: &Shared, running: &AtomicBool, sock: &mut TcpStream, mut enc: H264) -> std::io::Result<()> {
    let mut head = Vec::with_capacity(12);
    head.extend_from_slice(&0x4832_3634u32.to_be_bytes());
    head.extend_from_slice(&(W as u32).to_be_bytes());
    head.extend_from_slice(&(H as u32).to_be_bytes());
    sock.write_all(&head)?;
    let mut grab = Grab::new(W, H).ok_or(std::io::ErrorKind::Other)?;
    let mut nv12 = vec![0u8; (W * H * 3 / 2) as usize];
    let (mut frames, mut sent, mut t0) = (0u32, 0usize, Instant::now());
    while running.load(Ordering::SeqCst) {
        let t = Instant::now();
        bgra_to_nv12(grab.frame(), W as usize, H as usize, &mut nv12);
        let packets = enc.encode(&nv12).map_err(|_| std::io::ErrorKind::Other)?;
        for p in packets {
            let mut msg = Vec::with_capacity(p.len() + 4);
            msg.extend_from_slice(&(p.len() as u32).to_be_bytes());
            msg.extend_from_slice(&p);
            sock.write_all(&msg)?;
            sent += p.len();
        }
        frames += 1;
        let dt = t0.elapsed().as_secs_f64();
        if dt >= 2.0 {
            sh.set_status(&format!(
                "Sharing laptop → TV  ({:.0} fps, {:.1} MB/s)",
                frames as f64 / dt,
                sent as f64 / dt / 1e6
            ));
            (frames, sent, t0) = (0, 0, Instant::now());
        }
        if let Some(left) = Duration::from_secs_f64(1.0 / FPS as f64).checked_sub(t.elapsed()) {
            thread::sleep(left);
        }
    }
    Ok(())
}

fn run_jpeg(sh: &Shared, running: &AtomicBool, sock: &mut TcpStream) -> std::io::Result<()> {
    let mut grab = Grab::new(W, H).ok_or(std::io::ErrorKind::Other)?;
    let mut rgb = vec![0u8; (W * H * 3) as usize];
    let (mut frames, mut t0) = (0u32, Instant::now());
    while running.load(Ordering::SeqCst) {
        let t = Instant::now();
        for (d, s) in rgb.chunks_exact_mut(3).zip(grab.frame().chunks_exact(4)) {
            d.copy_from_slice(&[s[2], s[1], s[0]]);
        }
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 65)
            .encode(&rgb, W as u32, H as u32, image::ExtendedColorType::Rgb8)
            .map_err(|_| std::io::ErrorKind::Other)?;
        let mut msg = (jpg.len() as u32).to_be_bytes().to_vec();
        msg.extend_from_slice(&jpg);
        sock.write_all(&msg)?;
        frames += 1;
        let dt = t0.elapsed().as_secs_f64();
        if dt >= 2.0 {
            sh.set_status(&format!("Sharing laptop → TV  ({:.0} fps)", frames as f64 / dt));
            (frames, t0) = (0, Instant::now());
        }
        if let Some(left) = Duration::from_secs_f64(1.0 / 30.0).checked_sub(t.elapsed()) {
            thread::sleep(left);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- screen capture

/// Copies the laptop screen, scaled to w x h, with the mouse pointer drawn in (BGRA, top-down).
struct Grab {
    screen: HDC,
    mem: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Grab {
    fn new(w: i32, h: i32) -> Option<Self> {
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            let mut bits = std::ptr::null_mut();
            let dib = CreateDIBSection(Some(screen), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let old = SelectObject(mem, dib.into());
            SetStretchBltMode(mem, HALFTONE);
            let _ = SetBrushOrgEx(mem, 0, 0, None);
            Some(Self { screen, mem, dib, old, bits: bits as *mut u8, w, h })
        }
    }

    fn frame(&mut self) -> &[u8] {
        unsafe {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            let _ = StretchBlt(self.mem, 0, 0, self.w, self.h, Some(self.screen), 0, 0, sw, sh, SRCCOPY);
            // mouse pointer (screen copies leave it out)
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut ci).is_ok() && ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.is_invalid() {
                let mut ii = ICONINFO::default();
                let (mut hx, mut hy) = (0, 0);
                if GetIconInfo(HICON(ci.hCursor.0), &mut ii).is_ok() {
                    hx = ii.xHotspot as i32;
                    hy = ii.yHotspot as i32;
                    if !ii.hbmMask.is_invalid() {
                        let _ = DeleteObject(ii.hbmMask.into());
                    }
                    if !ii.hbmColor.is_invalid() {
                        let _ = DeleteObject(ii.hbmColor.into());
                    }
                }
                let size = (GetSystemMetrics(SM_CXCURSOR) * self.w / sw.max(1)).max(16);
                let x = (ci.ptScreenPos.x - hx) * self.w / sw.max(1);
                let y = (ci.ptScreenPos.y - hy) * self.h / sh.max(1);
                let _ = DrawIconEx(self.mem, x, y, HICON(ci.hCursor.0), size, size, 0, None, DI_NORMAL);
            }
            let _ = GdiFlush();
            std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize)
        }
    }
}

impl Drop for Grab {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem, self.old);
            let _ = DeleteObject(self.dib.into());
            let _ = DeleteDC(self.mem);
            ReleaseDC(None, self.screen);
        }
    }
}

fn bgra_to_nv12(src: &[u8], w: usize, h: usize, out: &mut [u8]) {
    let (y_plane, uv) = out.split_at_mut(w * h);
    for (i, p) in src.chunks_exact(4).enumerate() {
        let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
        y_plane[i] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
    }
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let i = ((y + dy) * w + x + dx) * 4;
                b += src[i] as i32;
                g += src[i + 1] as i32;
                r += src[i + 2] as i32;
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let o = (y / 2) * w + x;
            uv[o] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            uv[o + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
}

// ---------------------------------------------------------------- H.264 (Media Foundation)

struct H264 {
    mft: IMFTransform,
    provides: bool,
    out_size: u32,
    pts: i64,
    headers: Vec<u8>, // last SPS + PPS seen: put in front of key frames that lack them
}

impl H264 {
    fn new(w: i32, h: i32, fps: u32, bitrate: u32) -> windows::core::Result<Self> {
        unsafe {
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
            let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input),
                Some(&output),
                &mut list,
                &mut count,
            )?;
            if count == 0 || list.is_null() {
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(-1)));
            }
            let items = std::slice::from_raw_parts_mut(list, count as usize);
            let act = items[0].clone();
            for it in items.iter_mut() {
                drop(it.take());
            }
            CoTaskMemFree(Some(list as *const _));
            let mft: IMFTransform = act.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))?.ActivateObject()?;

            if let Ok(api) = mft.cast::<ICodecAPI>() {
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
                let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(60u32));
            }
            let size = ((w as u64) << 32) | h as u64;
            let rate = ((fps as u64) << 32) | 1;
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            out.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
            mft.SetOutputType(0, &out, 0)?;
            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &inp, 0)?;
            let info = mft.GetOutputStreamInfo(0)?;
            let provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self { mft, provides, out_size: info.cbSize.max(1 << 20), pts: 0, headers: Vec::new() })
        }
    }

    fn encode(&mut self, nv12: &[u8]) -> windows::core::Result<Vec<Vec<u8>>> {
        let dur = 10_000_000 / FPS as i64;
        unsafe {
            let buf = MFCreateMemoryBuffer(nv12.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), p, nv12.len());
            buf.Unlock()?;
            buf.SetCurrentLength(nv12.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(self.pts * dur)?;
            sample.SetSampleDuration(dur)?;
            self.pts += 1;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        let mut packets = Vec::new();
        loop {
            match self.pull() {
                Ok(Some(p)) => packets.push(self.with_headers(p)),
                Ok(None) => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => unsafe {
                    let t = self.mft.GetOutputAvailableType(0, 0)?;
                    self.mft.SetOutputType(0, &t, 0)?;
                },
                Err(e) => return Err(e),
            }
        }
        Ok(packets)
    }

    fn pull(&mut self) -> windows::core::Result<Option<Vec<u8>>> {
        unsafe {
            let out_sample = if self.provides {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                Some(s)
            };
            let mut db = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(out_sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let r = self.mft.ProcessOutput(0, &mut db, &mut status);
            let sample = ManuallyDrop::take(&mut db[0].pSample);
            drop(ManuallyDrop::take(&mut db[0].pEvents));
            match r {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) => return Err(e),
                Ok(()) => {}
            }
            let Some(sample) = sample else { return Ok(None) };
            let buf = sample.ConvertToContiguousBuffer()?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            buf.Lock(&mut p, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(p, len as usize).to_vec();
            buf.Unlock()?;
            Ok(Some(data))
        }
    }

    /// The TV decoder needs SPS/PPS before every key frame it may start from.
    fn with_headers(&mut self, p: Vec<u8>) -> Vec<u8> {
        let nals = split_nals(&p);
        let has_sps = nals.iter().any(|n| nal_type(n) == 7);
        let is_idr = nals.iter().any(|n| nal_type(n) == 5);
        if has_sps {
            let mut hdr = Vec::new();
            for n in nals.iter().filter(|n| matches!(nal_type(n), 7 | 8)) {
                hdr.extend_from_slice(&[0, 0, 0, 1]);
                hdr.extend_from_slice(n);
            }
            self.headers = hdr;
            p
        } else if is_idr && !self.headers.is_empty() {
            let mut out = self.headers.clone();
            out.extend_from_slice(&p);
            out
        } else {
            p
        }
    }
}

/// NAL units (without start codes) of an Annex-B packet.
fn split_nals(d: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= d.len() {
        if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).map(|&n| n - 3).unwrap_or(d.len());
        while e > s && d[e - 1] == 0 {
            e -= 1; // the extra 0 of a 4-byte start code
        }
        out.push(&d[s..e]);
    }
    out
}

fn nal_type(n: &[u8]) -> u8 {
    n.first().map(|b| b & 0x1f).unwrap_or(0)
}

// ---------------------------------------------------------------- sound (WASAPI loopback)

fn audio(ip: String, running: Arc<AtomicBool>) {
    use windows::Win32::Media::Audio::*;
    let Ok(addr) = format!("{ip}:{AUDIO_PORT}").parse::<SocketAddr>() else { return };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res: windows::core::Result<()> = (|| {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let fmt = client.GetMixFormat()?;
            let rate = (*fmt).nSamplesPerSec;
            let ch = (*fmt).nChannels as usize;
            let bits = (*fmt).wBitsPerSample;
            let tag = (*fmt).wFormatTag;
            let is_float = tag == 3 || (tag == 0xFFFE && {
                let ext = fmt as *const WAVEFORMATEXTENSIBLE;
                let sub = std::ptr::addr_of!((*ext).SubFormat).read_unaligned();
                sub == windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71)
            });
            if !(is_float && bits == 32) && bits != 16 {
                return Ok(()); // unusual sound format: picture only
            }
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, fmt, None)?;
            let cap: IAudioCaptureClient = client.GetService()?;

            // the TV app opens its sound port together with the picture one
            let mut sock = None;
            for _ in 0..20 {
                if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                    sock = Some(s);
                    break;
                }
                thread::sleep(Duration::from_millis(250));
            }
            let Some(mut sock) = sock else { return Ok(()) };
            let _ = sock.set_nodelay(true);
            if sock.write_all(&rate.to_be_bytes()).is_err() {
                return Ok(());
            }
            // sending happens on its own thread: if the Wi-Fi is slow, drop sound, never fall behind
            let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(25);
            let sender = thread::spawn(move || {
                while let Ok(chunk) = rx.recv() {
                    if sock.write_all(&chunk).is_err() {
                        break;
                    }
                }
            });
            client.Start()?;
            while running.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(10));
                loop {
                    let n = cap.GetNextPacketSize()?;
                    if n == 0 {
                        break;
                    }
                    let mut data = std::ptr::null_mut();
                    let mut frames = 0u32;
                    let mut flags = 0u32;
                    cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let mut pcm = Vec::with_capacity(frames as usize * 4);
                    let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                    for f in 0..frames as usize {
                        for c in 0..2 {
                            let src_c = if ch == 1 { 0 } else { c };
                            let v: i16 = if silent {
                                0
                            } else if bits == 16 {
                                *(data as *const i16).add(f * ch + src_c)
                            } else {
                                let x = *(data as *const f32).add(f * ch + src_c);
                                (x.clamp(-1.0, 1.0) * 32767.0) as i16
                            };
                            pcm.extend_from_slice(&v.to_le_bytes());
                        }
                    }
                    cap.ReleaseBuffer(frames)?;
                    if tx.try_send(pcm).is_err() && sender.is_finished() {
                        return Ok(());
                    }
                }
            }
            let _ = client.Stop();
            drop(tx);
            CoTaskMemFree(Some(fmt as *const _));
            Ok(())
        })();
        let _ = res; // sound is a bonus: the picture keeps going without it
    }
}

/// `tv-control.exe --test-encoder out.h264`: records 3 s of the laptop screen with the same
/// capture + encoder the mirror uses, for checking without the TV. Returns a short report.
pub fn selftest(out: &str) -> String {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
    }
    let mut enc = match H264::new(W, H, FPS, BITRATE) {
        Ok(e) => e,
        Err(e) => return format!("encoder failed: {e}"),
    };
    let Some(mut grab) = Grab::new(W, H) else { return "screen capture failed".into() };
    let mut nv12 = vec![0u8; (W * H * 3 / 2) as usize];
    let mut file = Vec::new();
    let (mut packets, mut keyframes, mut with_sps) = (0, 0, 0);
    let t0 = Instant::now();
    let mut frames = 0;
    while t0.elapsed() < Duration::from_secs(3) {
        let t = Instant::now();
        bgra_to_nv12(grab.frame(), W as usize, H as usize, &mut nv12);
        match enc.encode(&nv12) {
            Ok(ps) => {
                for p in ps {
                    let nals = split_nals(&p);
                    if nals.iter().any(|n| nal_type(n) == 5) {
                        keyframes += 1;
                        if nals.iter().any(|n| nal_type(n) == 7) {
                            with_sps += 1;
                        }
                    }
                    packets += 1;
                    file.extend_from_slice(&p);
                }
            }
            Err(e) => return format!("encode failed: {e}"),
        }
        frames += 1;
        if let Some(left) = Duration::from_secs_f64(1.0 / FPS as f64).checked_sub(t.elapsed()) {
            thread::sleep(left);
        }
    }
    let _ = std::fs::write(out, &file);
    format!(
        "frames {frames}, packets {packets}, key frames {keyframes} (with SPS/PPS {with_sps}), {} KB, {:.1} fps",
        file.len() / 1024,
        frames as f64 / t0.elapsed().as_secs_f64()
    )
}
