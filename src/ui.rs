//! The Alt+Z menu and the small notices. Plain topmost windows drawn by the desktop compositor: nothing is injected
//! into games, and the menu never takes focus, so a game is not minimised by opening it.
use crate::core::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const W: f32 = 360.0;
const TOAST: (f32, f32) = (340.0, 72.0);
const WM_MOUSELEAVE: u32 = 0x02A3; const M_MOVE: u32 = WM_APP + 1; const M_CLICK: u32 = WM_APP + 2; const M_CLOSE: u32 = WM_APP + 3; const M_TOAST: u32 = WM_APP + 4; const M_TRAY: u32 = WM_APP + 5;
const SLIDE: f64 = 0.18;

#[derive(Clone, PartialEq, Debug)]
pub enum Act { Close, Gear, Back, Shot, Record, Replay, Save(u32), Mic, Folder, Open(PathBuf), Seconds(u32), Quality(u32), Startup, Quit }
#[derive(Clone, Default)]
pub struct View { pub settings: bool, pub hover: Option<Act>, pub cursor: Option<(f32, f32)>, pub recording: Option<u64>, pub ready: i64, pub monitor: String, pub healthy: bool, pub recents: Vec<(String, String, PathBuf)>, pub startup: bool, pub saving: bool }

pub struct Pen { pub c: ID2D1DeviceContext, b: ID2D1SolidColorBrush, f: Vec<IDWriteTextFormat> }
const fn rgb(v: u32) -> [f32; 3] { [(v >> 16 & 255) as f32 / 255.0, (v >> 8 & 255) as f32 / 255.0, (v & 255) as f32 / 255.0] }
const GREEN: u32 = 0x76b900; const HI: u32 = 0xf2f2f2; const LO: u32 = 0xa3a3a3;
#[derive(Clone, Copy)]
enum T { Title, Body, Bold, Small, Icon, Right, Mid, MidBold }
impl Pen {
    pub fn new(c: ID2D1DeviceContext) -> Result<Self> {
        unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mk = |fam: PCWSTR, z: f32, w: DWRITE_FONT_WEIGHT, al: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
                let f = dw.CreateTextFormat(fam, None, w, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, z, w!("en-us"))?;
                f.SetTextAlignment(al)?; f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?; f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let t = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() }; f.SetTrimming(&t, &dw.CreateEllipsisTrimmingSign(&f)?)?; Ok(f)
            };
            let (s, i) = (w!("Segoe UI"), w!("Segoe Fluent Icons")); let (l, r, m) = (DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_ALIGNMENT_CENTER); let (n, b) = (DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD);
            let f = vec![mk(s, 16.0, b, l)?, mk(s, 14.0, n, l)?, mk(s, 14.0, b, l)?, mk(s, 12.0, n, l)?, mk(i, 18.0, n, m)?, mk(s, 12.0, n, r)?, mk(s, 13.0, n, m)?, mk(s, 14.0, b, m)?];
            let b = c.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?; Ok(Pen { c, b, f })
        }
    }
    fn col(&self, v: u32) { let [r, g, b] = rgb(v); unsafe { self.b.SetColor(&D2D1_COLOR_F { r, g, b, a: 1.0 }) } }
    fn rect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, v: u32) { self.col(v); let q = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, radiusX: r, radiusY: r }; unsafe { self.c.FillRoundedRectangle(&q, &self.b) } }
    fn text(&self, s: &str, k: T, x: f32, y: f32, w: f32, h: f32, v: u32) {
        self.col(v); let u: Vec<u16> = s.encode_utf16().collect();
        unsafe { self.c.DrawText(&u, &self.f[k as usize], &D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, &self.b, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL) }
    }
    fn toggle(&self, x: f32, y: f32, on: bool) { self.rect(x, y, 36.0, 20.0, 10.0, if on { GREEN } else { 0x4a4a4a }); self.rect(if on { x + 19.0 } else { x + 3.0 }, y + 3.0, 14.0, 14.0, 7.0, if on { 0x111111 } else { 0xd0d0d0 }) }
}
pub type Hit = ([f32; 4], Act);
fn dur(s: u32) -> String { if s < 60 { format!("{s} sec") } else if s % 60 == 0 { format!("{} min", s / 60) } else { format!("{}:{:02}", s / 60, s % 60) } }

/// Draws the whole menu and returns what can be clicked where.
pub fn draw_menu(p: &Pen, v: &View, cfg: &Config, h: f32) -> Vec<Hit> {
    let mut hits: Vec<Hit> = vec![]; let hot = |a: &Act| v.hover.as_ref() == Some(a);
    p.rect(0.0, 0.0, W, h, 0.0, 0x191919); p.rect(W - 1.0, 0.0, 1.0, h, 0.0, 0x2e2e2e);
    let icon = |x: f32, g: &str, a: Act, hits: &mut Vec<Hit>| { if hot(&a) { p.rect(x, 14.0, 36.0, 36.0, 4.0, 0x333333) } p.text(g, T::Icon, x, 14.0, 36.0, 36.0, HI); hits.push(([x, 14.0, 36.0, 36.0], a)) };
    if v.settings { icon(10.0, "\u{e72b}", Act::Back, &mut hits); p.text("Settings", T::Title, 56.0, 14.0, 180.0, 36.0, HI) } else { p.rect(20.0, 24.0, 4.0, 16.0, 0.0, GREEN); p.text("Rewind", T::Title, 34.0, 14.0, 180.0, 36.0, HI); icon(W - 92.0, "\u{e713}", Act::Gear, &mut hits) }
    icon(W - 50.0, "\u{e711}", Act::Close, &mut hits); p.rect(0.0, 63.0, W - 1.0, 1.0, 0.0, 0x2e2e2e);
    let row = |y: f32, g: &str, gc: u32, t: &str, sub: &str, right: &str, sw: Option<bool>, a: Act, hits: &mut Vec<Hit>| {
        if hot(&a) { p.rect(0.0, y, W - 1.0, 64.0, 0.0, 0x262626) }
        p.text(g, T::Icon, 14.0, y + 14.0, 36.0, 36.0, gc); p.text(t, T::Body, 60.0, y + 12.0, 190.0, 22.0, HI); p.text(sub, T::Small, 60.0, y + 33.0, 210.0, 18.0, LO);
        match sw { Some(on) => p.toggle(W - 56.0, y + 22.0, on), None => p.text(right, T::Right, W - 130.0, y + 12.0, 110.0, 22.0, LO) }
        hits.push(([0.0, y, W, 64.0], a));
    };
    let mut y = 64.0;
    if v.settings {
        let chips = |y: f32, set: &[(String, Act, bool)], hits: &mut Vec<Hit>| { let w = (W - 40.0 - 8.0 * 2.0) / 3.0; for (i, (t, a, on)) in set.iter().enumerate() { let (x, y) = (20.0 + (i % 3) as f32 * (w + 8.0), y + (i / 3) as f32 * 44.0);
            p.rect(x, y, w, 36.0, 4.0, if *on { GREEN } else if hot(a) { 0x3a3a3a } else { 0x2b2b2b }); p.text(t, if *on { T::MidBold } else { T::Mid }, x, y, w, 36.0, if *on { 0x111111 } else { HI }); hits.push(([x, y, w, 36.0], a.clone())) } };
        p.text("Replay length", T::Bold, 20.0, y + 14.0, 200.0, 22.0, HI); p.text(&format!("Uses up to {:.1} GB of memory per monitor", cfg.seconds as f32 * cfg.mbps as f32 / 8000.0), T::Small, 20.0, y + 36.0, 320.0, 18.0, LO);
        chips(y + 64.0, &[30, 60, 120, 180, 300, 600].map(|s| (dur(s), Act::Seconds(s), cfg.seconds == s)), &mut hits); y += 168.0;
        p.text("Quality", T::Bold, 20.0, y, 200.0, 22.0, HI); p.text(&format!("60 fps, up to {} Mbps", cfg.mbps), T::Small, 20.0, y + 22.0, 320.0, 18.0, LO);
        chips(y + 50.0, &[("Smaller", 40), ("Balanced", 80), ("Highest", 120)].map(|(n, m)| (n.to_string(), Act::Quality(m), cfg.mbps == m)), &mut hits); y += 104.0; p.rect(0.0, y, W - 1.0, 1.0, 0.0, 0x2e2e2e);
        row(y, "\u{e7e8}", HI, "Start with Windows", if v.startup { "On" } else { "Off" }, "", Some(v.startup), Act::Startup, &mut hits); y += 64.0;
        let f = cfg.folder.display().to_string(); row(y, "\u{e8b7}", HI, "Clips folder", &f, "Open", None, Act::Folder, &mut hits); y += 64.0;
        row(y, "\u{e711}", HI, "Quit Rewind", "Stops the replay buffer", "", None, Act::Quit, &mut hits);
    } else {
        row(y, "\u{e722}", HI, "Screenshot", "Save this screen as an image", "Alt+F1", None, Act::Shot, &mut hits); y += 64.0;
        let (t, s) = match v.recording { Some(s) => ("Stop recording", format!("Recording {}:{:02}", s / 60, s % 60)), None => ("Record", "Record until you stop".into()) };
        row(y, "\u{e7c8}", if v.recording.is_some() { 0xff4d4d } else { HI }, t, &s, "Alt+F9", None, Act::Record, &mut hits); y += 64.0;
        let s = if !cfg.replay { "Off".into() } else if v.ready >= cfg.seconds as i64 { format!("On, last {} ready", dur(cfg.seconds)) } else { format!("On, {} of {} ready", dur(v.ready.max(0) as u32), dur(cfg.seconds)) };
        row(y, "\u{e81c}", if cfg.replay { GREEN } else { HI }, "Instant Replay", &s, "", Some(cfg.replay), Act::Replay, &mut hits); y += 64.0;
        if cfg.replay {
            let a = Act::Save(cfg.seconds); p.rect(20.0, y + 4.0, W - 40.0, 44.0, 4.0, if hot(&a) { 0x8ad400 } else { GREEN });
            p.text(&if v.saving { "Saving…".into() } else { format!("Save last {}", dur(cfg.seconds)) }, T::Bold, 36.0, y + 4.0, 200.0, 44.0, 0x111111); p.text("Alt+F10", T::Right, W - 136.0, y + 4.0, 100.0, 44.0, 0x24380a); hits.push(([20.0, y + 4.0, W - 40.0, 44.0], a));
            let w = (W - 40.0 - 16.0) / 3.0;
            for (i, s) in [15, 30, 60].into_iter().enumerate() { let (a, x) = (Act::Save(s), 20.0 + i as f32 * (w + 8.0)); if s == cfg.seconds { continue } p.rect(x, y + 56.0, w, 36.0, 4.0, if hot(&a) { 0x3a3a3a } else { 0x2b2b2b }); p.text(&dur(s), T::Mid, x, y + 56.0, w, 36.0, HI); hits.push(([x, y + 56.0, w, 36.0], a)) }
            y += 104.0;
        }
        row(y, if cfg.mic { "\u{e720}" } else { "\u{ec54}" }, HI, "Microphone", if cfg.mic { "In your clips, and on its own track" } else { "Not recorded" }, "", Some(cfg.mic), Act::Mic, &mut hits); y += 64.0;
        p.rect(0.0, y, W - 1.0, 1.0, 0.0, 0x2e2e2e);
        row(y, "\u{e8b9}", HI, "Gallery", if v.recents.is_empty() { "No clips yet" } else { "Open the clips folder" }, "", None, Act::Folder, &mut hits); y += 64.0;
        for (n, w, f) in &v.recents { if y + 44.0 > h - 56.0 { break } let a = Act::Open(f.clone()); if hot(&a) { p.rect(0.0, y, W - 1.0, 44.0, 0.0, 0x262626) } p.text(n, T::Body, 60.0, y, 170.0, 44.0, HI); p.text(w, T::Right, W - 130.0, y, 110.0, 44.0, LO); hits.push(([0.0, y, W, 44.0], a)); y += 44.0 }
    }
    p.rect(20.0, h - 32.0, 8.0, 8.0, 4.0, if v.healthy { GREEN } else { 0xffb020 }); p.text(&if v.healthy { v.monitor.clone() } else { format!("{}: reconnecting", v.monitor) }, T::Small, 36.0, h - 40.0, 300.0, 24.0, LO);
    if let Some((x, y)) = v.cursor { p.rect(x - 7.0, y - 7.0, 14.0, 14.0, 7.0, 0x111111); p.rect(x - 5.0, y - 5.0, 10.0, 10.0, 5.0, 0xffffff) }
    hits
}
pub fn draw_toast(p: &Pen, title: &str, sub: &str, ok: bool) {
    p.rect(0.0, 0.0, TOAST.0, TOAST.1, 0.0, 0x191919); p.rect(0.0, 0.0, 4.0, TOAST.1, 0.0, if ok { GREEN } else { 0xffb020 });
    p.text(if ok { "\u{e73e}" } else { "\u{e7ba}" }, T::Icon, 16.0, 18.0, 36.0, 36.0, if ok { GREEN } else { 0xffb020 }); p.text(title, T::Bold, 62.0, 14.0, 264.0, 22.0, HI); p.text(sub, T::Small, 62.0, 37.0, 264.0, 18.0, LO);
}

struct Pane { hwnd: HWND, sc: IDXGISwapChain1, pen: Pen, vis: IDCompositionVisual, dc: IDCompositionDevice, _t: IDCompositionTarget, size: (u32, u32), from: f64, to: f64, at: Instant }
impl Pane {
    fn new(g: &ID3D11Device, hwnd: HWND) -> Result<Self> {
        unsafe {
            let dx: IDXGIDevice = g.cast()?; let f: IDXGIFactory2 = dx.GetAdapter()?.GetParent()?;
            let d = DXGI_SWAP_CHAIN_DESC1 { Width: 8, Height: 8, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, BufferCount: 2, SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED, Scaling: DXGI_SCALING_STRETCH, ..Default::default() };
            let sc = f.CreateSwapChainForComposition(g, &d, None)?; let dc: IDCompositionDevice = DCompositionCreateDevice(&dx)?;
            let t = dc.CreateTargetForHwnd(hwnd, true)?; let vis = dc.CreateVisual()?; vis.SetContent(&sc)?; t.SetRoot(&vis)?; dc.Commit()?;
            let d2: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let pen = Pen::new(d2.CreateDevice(&dx)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?)?;
            Ok(Pane { hwnd, sc, pen, vis, dc, _t: t, size: (8, 8), from: 0.0, to: 0.0, at: Instant::now() })
        }
    }
    fn paint(&mut self, size: (u32, u32), scale: f32, f: impl FnOnce(&Pen)) -> Result<()> {
        unsafe {
            let c = &self.pen.c; c.SetTarget(None);
            if size != self.size { self.sc.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?; self.size = size }
            let bp = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW, ..Default::default() };
            let b = c.CreateBitmapFromDxgiSurface(&self.sc.GetBuffer::<IDXGISurface>(0)?, Some(&bp))?; c.SetTarget(&b);
            c.BeginDraw(); c.Clear(None); c.SetTransform(&windows_numerics::Matrix3x2::scale(scale, scale)); f(&self.pen); let r = c.EndDraw(None, None); c.SetTarget(None); r?;
            self.sc.Present(1, DXGI_PRESENT(0)).ok()
        }
    }
    /// Slides from wherever the pane is right now, so opening and closing can interrupt each other.
    fn slide(&mut self, from: Option<f64>, to: f64) -> Result<()> {
        let s = (self.at.elapsed().as_secs_f64() / SLIDE).min(1.0); let cur = from.unwrap_or(self.to + (self.from - self.to) * (1.0 - s).powi(3));
        let d = cur - to; (self.from, self.to, self.at) = (cur, to, Instant::now());
        unsafe { let a = self.dc.CreateAnimation()?; a.AddCubic(0.0, (to + d) as f32, (-3.0 * d / SLIDE) as f32, (3.0 * d / SLIDE / SLIDE) as f32, (-d / SLIDE.powi(3)) as f32)?; a.End(SLIDE, to as f32)?; self.vis.SetOffsetX(&a)?; self.dc.Commit() }
    }
}

struct Ui { sh: Arc<Shared>, menu: Pane, toast: Pane, view: View, hits: Vec<Hit>, open: bool, stream: usize, scale: f32, height: u32, note: (String, String, bool) }
thread_local! { static UI: RefCell<Option<Ui>> = const { RefCell::new(None) }; }
static MENU: AtomicIsize = AtomicIsize::new(0); static OPEN: AtomicBool = AtomicBool::new(false); static VIRT: AtomicBool = AtomicBool::new(false);
static VX: AtomicI32 = AtomicI32::new(0); static VY: AtomicI32 = AtomicI32::new(0); static BOX: [AtomicI32; 4] = [const { AtomicI32::new(0) }; 4];
static NOTES: Mutex<Vec<(String, String, bool)>> = Mutex::new(vec![]);
fn menu_hwnd() -> HWND { HWND(MENU.load(Relaxed) as _) }
pub fn notify(t: impl Into<String>, s: impl Into<String>, ok: bool) { let n = (t.into(), s.into(), ok); log(format!("notice: {} / {}", n.0, n.1)); NOTES.lock().unwrap().push(n); unsafe { let _ = PostMessageW(Some(menu_hwnd()), M_TOAST, WPARAM(0), LPARAM(0)); } }

/// The monitor of the window in use, and a name for the clip's folder.
fn target(sh: &Shared) -> (usize, String) {
    unsafe {
        let h = GetForegroundWindow(); let mut p = POINT::default(); let _ = GetCursorPos(&mut p); let mut class = [0u16; 64]; let n = GetClassNameW(h, &mut class) as usize; let class = String::from_utf16_lossy(&class[..n]);
        let shell = h.is_invalid() || matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd");
        let m = if shell { MonitorFromPoint(p, MONITOR_DEFAULTTOPRIMARY) } else { MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY) };
        let i = sh.streams.iter().position(|s| s.place().0 == m.0 as isize).unwrap_or(0); let mut r = RECT::default(); let _ = GetWindowRect(h, &mut r); let q = sh.streams[i].place().1;
        let full = !shell && r.left <= q[0] && r.top <= q[1] && r.right >= q[2] && r.bottom >= q[3] && !IsZoomed(h).as_bool();
        let mut t = [0u16; 256]; let n = GetWindowTextW(h, &mut t) as usize; let t = String::from_utf16_lossy(&t[..n]); let t = t.split(" (").next().unwrap_or("").trim().to_string();
        (i, if full && !t.is_empty() { t } else { "Desktop".into() })
    }
}
fn save(sh: &Arc<Shared>, secs: u32) {
    if !sh.cfg.read().unwrap().replay { return notify("Instant Replay is off", "Turn it on in the menu to save clips", false) }
    let (i, app) = target(sh); let sh = sh.clone();
    std::thread::spawn(move || match sh.save_clip(i, secs, &app) { Ok((p, d)) => notify("Instant Replay saved", format!("{} from {app}", dur(d.round() as u32)), p.exists()), Err(e) => notify("Clip not saved", e, false) });
}
fn record(sh: &Arc<Shared>) {
    let on = match sh.rec.lock().unwrap().as_ref() { Some(r) if r.end.load(Relaxed) != i64::MAX => return, r => r.is_some() };
    if on { let sh = sh.clone(); std::thread::spawn(move || match sh.stop_recording() { Ok(p) => notify("Recording saved", p.file_name().unwrap_or_default().to_string_lossy(), true), Err(e) => notify("Recording problem", e, false) }); }
    else { let (i, app) = target(sh); match sh.start_recording(i, &app) { Ok(()) => notify("Recording started", "Press Alt+F9 to stop", true), Err(e) => notify("Can't record", e, false) } }
}
fn shot(sh: &Arc<Shared>) { let (i, app) = target(sh); match sh.new_path(&app, "png") { Ok(p) => { *sh.streams[i].shot.lock().unwrap() = Some(p); notify("Screenshot saved", app, true) } Err(e) => notify("Screenshot not saved", e, false) } }

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
fn startup() -> bool { unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, w!("Rewind"), RRF_RT_REG_SZ, None, None, None).is_ok() } }
fn set_startup(on: bool) {
    unsafe {
        if !on { let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Rewind")); return }
        let v: Vec<u16> = format!("\"{}\"", std::env::current_exe().unwrap_or_default().display()).encode_utf16().chain([0]).collect();
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("Rewind"), REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2);
    }
}
fn open_path(p: &std::path::Path) { let u = HSTRING::from(p); unsafe { ShellExecuteW(None, w!("open"), &u, None, None, SW_SHOWNORMAL); } }
fn recents(sh: &Shared) -> Vec<(String, String, PathBuf)> {
    let mut v: Vec<_> = std::fs::read_dir(&sh.cfg.read().unwrap().folder).into_iter().flatten().flatten().flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten().map(move |f| (d.file_name().to_string_lossy().to_string(), f.path())))
        .filter(|f| f.1.extension().is_some_and(|e| e == "mp4" || e == "png")).filter_map(|f| Some((f.1.metadata().ok()?.modified().ok()?, f))).collect();
    v.sort_by(|a, b| b.0.cmp(&a.0)); v.truncate(5);
    v.into_iter().map(|(t, (n, p))| { let s = t.elapsed().map_or(0, |d| d.as_secs()); (n, match s { 0..=59 => "Just now".into(), 60..=3599 => format!("{} min ago", s / 60), 3600..=86399 => format!("{} h ago", s / 3600), _ => format!("{} d ago", s / 86400) }, p) }).collect()
}

impl Ui {
    fn refresh(&mut self) {
        let s = &self.sh.streams[self.stream]; let v = &mut self.view;
        v.recording = self.sh.rec.lock().unwrap().as_ref().map(|r| r.started.elapsed().as_secs()); v.ready = s.seconds(); v.saving = self.sh.saving.load(Relaxed);
        v.healthy = now_ns() - s.stats.last_ns.load(Relaxed) < 2_000_000_000; v.monitor = s.label.clone();
    }
    fn paint(&mut self) {
        let cfg = self.sh.cfg.read().unwrap().clone(); let (sc, h) = (self.scale, self.height); let v = self.view.clone(); let mut hits = vec![];
        if let Err(e) = self.menu.paint(((W * sc) as u32, h), sc, |p| hits = draw_menu(p, &v, &cfg, h as f32 / sc)) { log(format!("menu draw: {e}")) } self.hits = hits;
    }
    fn show(&mut self) {
        unsafe {
            let (mut i, _) = target(&self.sh);
            // Exclusive fullscreen hides every normal window, so the menu goes to the other monitor when there is one.
            if SHQueryUserNotificationState().is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN) && self.sh.streams.len() > 1 { i = (i + 1) % self.sh.streams.len() }
            self.stream = i; let (mon, r) = self.sh.streams[i].place(); let (mut dx, mut dy) = (96, 96); let _ = GetDpiForMonitor(HMONITOR(mon as _), MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            self.scale = dx as f32 / 96.0; self.height = (r[3] - r[1]) as u32; let w = (W * self.scale) as i32;
            for (k, x) in [r[0], r[1], r[0] + w, r[3]].into_iter().enumerate() { BOX[k].store(x, Relaxed) }
            let mut ci = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() }; let _ = GetCursorInfo(&mut ci); let virt = ci.flags != CURSOR_SHOWING;
            VIRT.store(virt, Relaxed); VX.store(r[0] + w / 2, Relaxed); VY.store(r[1] + (300.0 * self.scale) as i32, Relaxed);
            self.view.settings = false; self.view.hover = None; self.view.cursor = virt.then_some((W / 2.0, 300.0)); self.view.recents = recents(&self.sh); self.view.startup = startup();
            self.refresh(); self.paint(); let fresh = !IsWindowVisible(self.menu.hwnd).as_bool();
            let _ = SetWindowPos(self.menu.hwnd, Some(HWND_TOPMOST), r[0], r[1], w, r[3] - r[1], SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = self.menu.slide(fresh.then_some(-w as f64), 0.0); self.open = true; OPEN.store(true, Relaxed); let _ = KillTimer(Some(self.menu.hwnd), 2); SetTimer(Some(self.menu.hwnd), 1, 250, None);
        }
    }
    fn hide(&mut self) { if !self.open { return } self.open = false; OPEN.store(false, Relaxed); let _ = self.menu.slide(None, -(W * self.scale) as f64); unsafe { let _ = KillTimer(Some(self.menu.hwnd), 1); SetTimer(Some(self.menu.hwnd), 2, 200, None); } }
    fn at(&self, x: f32, y: f32) -> Option<Act> { self.hits.iter().find(|(r, _)| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]).map(|h| h.1.clone()) }
    fn hover(&mut self, x: f32, y: f32) { let h = self.at(x, y); let c = self.view.cursor.map(|_| (x, y)); if h != self.view.hover || c != self.view.cursor { self.view.hover = h; self.view.cursor = c; self.paint() } }
    fn click(&mut self, a: Act) {
        let sh = self.sh.clone(); let edit = |f: &dyn Fn(&mut Config)| { let mut c = sh.cfg.write().unwrap(); f(&mut c); c.save() };
        match a {
            Act::Close => return self.hide(), Act::Gear => self.view.settings = true, Act::Back => self.view.settings = false,
            Act::Shot => { shot(&sh); return self.hide() } Act::Record => { record(&sh); return self.hide() } Act::Save(s) => { save(&sh, s); return self.hide() }
            Act::Replay => edit(&|c| c.replay = !c.replay), Act::Mic => edit(&|c| c.mic = !c.mic), Act::Seconds(s) => edit(&|c| c.seconds = s), Act::Quality(q) => edit(&|c| c.mbps = q),
            Act::Startup => { set_startup(!self.view.startup); self.view.startup = startup() }
            Act::Folder => { let f = sh.cfg.read().unwrap().folder.clone(); let _ = std::fs::create_dir_all(&f); open_path(&f); return self.hide() } Act::Open(f) => { open_path(&f); return self.hide() }
            Act::Quit => unsafe { PostQuitMessage(0) },
        }
        self.view.hover = None; self.refresh(); self.paint();
    }
    fn next_note(&mut self) {
        let Some(n) = NOTES.lock().unwrap().pop() else { return }; NOTES.lock().unwrap().clear(); self.note = n; let r = self.sh.streams[target(&self.sh).0].place().1; let sc = self.scale; let n = self.note.clone();
        let (w, h) = ((TOAST.0 * sc) as i32, (TOAST.1 * sc) as i32); if let Err(e) = self.toast.paint((w as u32, h as u32), sc, |p| draw_toast(p, &n.0, &n.1, n.2)) { log(format!("notice draw: {e}")) }
        unsafe { let fresh = !IsWindowVisible(self.toast.hwnd).as_bool(); let _ = SetWindowPos(self.toast.hwnd, Some(HWND_TOPMOST), r[2] - w, r[1] + (40.0 * sc) as i32, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW); let _ = self.toast.slide(fresh.then_some(w as f64), 0.0); let _ = KillTimer(Some(self.menu.hwnd), 4); SetTimer(Some(self.menu.hwnd), 3, 3200, None); }
    }
}
fn with(f: impl FnOnce(&mut Ui)) { UI.with(|u| if let Ok(mut u) = u.try_borrow_mut() { if let Some(u) = u.as_mut() { f(u) } }) }

unsafe extern "system" fn mouse_hook(c: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if c >= 0 && OPEN.load(Relaxed) {
        let m = &*(l.0 as *const MSLLHOOKSTRUCT); let msg = w.0 as u32;
        if VIRT.load(Relaxed) {
            // The game has hidden the mouse, so its movement drives our own pointer and never reaches the game.
            if msg == WM_MOUSEMOVE { let mut p = POINT::default(); let _ = GetCursorPos(&mut p); VX.fetch_add(m.pt.x - p.x, Relaxed); VY.fetch_add(m.pt.y - p.y, Relaxed); let _ = PostMessageW(Some(menu_hwnd()), M_MOVE, WPARAM(0), LPARAM(0)); }
            else if msg == WM_LBUTTONDOWN { let _ = PostMessageW(Some(menu_hwnd()), M_CLICK, WPARAM(0), LPARAM(0)); }
            return LRESULT(1);
        }
        let b: Vec<i32> = BOX.iter().map(|x| x.load(Relaxed)).collect();
        if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN) && !(m.pt.x >= b[0] && m.pt.x < b[2] && m.pt.y >= b[1] && m.pt.y < b[3]) { let _ = PostMessageW(Some(menu_hwnd()), M_CLOSE, WPARAM(0), LPARAM(0)); }
    }
    CallNextHookEx(None, c, w, l)
}
unsafe extern "system" fn key_hook(c: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if c >= 0 && OPEN.load(Relaxed) && (*(l.0 as *const KBDLLHOOKSTRUCT)).vkCode == VK_ESCAPE.0 as u32 { if w.0 as u32 == WM_KEYDOWN { let _ = PostMessageW(Some(menu_hwnd()), M_CLOSE, WPARAM(0), LPARAM(0)); } return LRESULT(1) }
    CallNextHookEx(None, c, w, l)
}
/// The hooks exist only while the menu is open.
fn hooks(on: bool) {
    thread_local! { static H: RefCell<Vec<HHOOK>> = const { RefCell::new(vec![]) }; }
    H.with(|h| unsafe { let mut h = h.borrow_mut(); if on && h.is_empty() { let m = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0)); h.extend(SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), m, 0)); h.extend(SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), m, 0)); } else if !on { for k in h.drain(..) { let _ = UnhookWindowsHookEx(k); } } })
}
unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let pt = |s: f32| ((l.0 & 0xffff) as i16 as f32 / s, (l.0 >> 16 & 0xffff) as i16 as f32 / s);
    match m {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => { let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 }; let _ = TrackMouseEvent(&mut t); with(|u| { let (x, y) = pt(u.scale); u.hover(x, y) }) }
        WM_MOUSELEAVE => with(|u| u.hover(-1.0, -1.0)),
        WM_LBUTTONUP => with(|u| { let (x, y) = pt(u.scale); if let Some(a) = u.at(x, y) { u.click(a) } }),
        M_MOVE | M_CLICK => with(|u| { let r = u.sh.streams[u.stream].place().1; let (x, y) = (VX.load(Relaxed).clamp(r[0], r[2] - 1), VY.load(Relaxed).clamp(r[1], r[3] - 1)); VX.store(x, Relaxed); VY.store(y, Relaxed); let (x, y) = ((x - r[0]) as f32 / u.scale, (y - r[1]) as f32 / u.scale); if m == M_MOVE { u.hover(x, y) } else { match u.at(x, y) { Some(a) => u.click(a), None if x > W => u.hide(), None => {} } } }),
        M_CLOSE => with(|u| u.hide()), M_TOAST => with(|u| u.next_note()),
        WM_HOTKEY => with(|u| match w.0 { 1 => if u.open { u.hide() } else { u.show() }, 2 => { let s = u.sh.cfg.read().unwrap().seconds; save(&u.sh, s) } 3 => record(&u.sh), 4 => shot(&u.sh),
            5 => { let on = { let mut c = u.sh.cfg.write().unwrap(); c.replay = !c.replay; c.save(); c.replay }; notify(if on { "Instant Replay is on" } else { "Instant Replay is off" }, "Alt+Shift+F10 to change", on) }
            6 => { let on = { let mut c = u.sh.cfg.write().unwrap(); c.mic = !c.mic; c.save(); c.mic }; notify(if on { "Microphone is on" } else { "Microphone is off" }, "Ctrl+Alt+M to change", on) } _ => {} }),
        WM_TIMER => with(|u| { let hide = |h| { let _ = ShowWindow(h, SW_HIDE); }; match w.0 { 1 => { u.refresh(); u.paint() } 2 => { let _ = KillTimer(Some(h), 2); hide(u.menu.hwnd) } 3 => { let _ = KillTimer(Some(h), 3); let w = u.toast.size.0 as f64; let _ = u.toast.slide(None, w); SetTimer(Some(h), 4, 200, None); } 4 => { let _ = KillTimer(Some(h), 4); hide(u.toast.hwnd) } _ => {} } }),
        M_TRAY => match l.0 as u32 { WM_LBUTTONUP => with(|u| if u.open { u.hide() } else { u.show() }), WM_RBUTTONUP => with(|u| { u.show(); u.view.settings = true; u.paint() }), _ => {} },
        WM_DESTROY => return LRESULT(0), _ => return DefWindowProcW(h, m, w, l),
    }
    hooks(OPEN.load(Relaxed)); LRESULT(0)
}

pub fn run(sh: Arc<Shared>) -> Result<()> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None)?.into(); let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, lpszClassName: w!("RewindPane"), hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() }; RegisterClassW(&wc);
        let mk = |x: WINDOW_EX_STYLE| -> Result<HWND> { let h = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | x, w!("RewindPane"), w!("Rewind"), WS_POPUP, 0, 0, 8, 8, None, None, Some(inst), None)?; if let Err(e) = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE) { log(format!("menu will show in clips: {e}")) } Ok(h) };
        let (hm, ht) = (mk(WINDOW_EX_STYLE(0))?, mk(WS_EX_LAYERED | WS_EX_TRANSPARENT)?); MENU.store(hm.0 as isize, Relaxed);
        let mut dev = None; D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None)?; let dev = dev.unwrap();
        let ui = Ui { sh: sh.clone(), menu: Pane::new(&dev, hm)?, toast: Pane::new(&dev, ht)?, view: View::default(), hits: vec![], open: false, stream: 0, scale: GetDpiForSystem() as f32 / 96.0, height: 8, note: Default::default() }; UI.with(|u| *u.borrow_mut() = Some(ui));
        let mut taken = vec![];
        for (i, m, k, n) in [(1, MOD_ALT, VK_Z, "Alt+Z"), (2, MOD_ALT, VK_F10, "Alt+F10"), (3, MOD_ALT, VK_F9, "Alt+F9"), (4, MOD_ALT, VK_F1, "Alt+F1"), (5, MOD_ALT | MOD_SHIFT, VK_F10, "Alt+Shift+F10"), (6, MOD_CONTROL | MOD_ALT, VK_M, "Ctrl+Alt+M")] { if RegisterHotKey(Some(hm), i, m | MOD_NOREPEAT, k.0 as u32).is_err() { taken.push(n) } }
        let mut ni = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hm, uID: 1, uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP, uCallbackMessage: M_TRAY, hIcon: LoadIconW(None, IDI_APPLICATION)?, ..Default::default() };
        for (d, s) in ni.szTip.iter_mut().zip("Rewind (Alt+Z)".encode_utf16()) { *d = s } let _ = Shell_NotifyIconW(NIM_ADD, &ni);
        if taken.is_empty() { notify("Rewind is running", "Press Alt+Z to open the menu", true) } else { notify(format!("{} is already taken", taken.join(", ")), "Turn off the overlay in the NVIDIA App", false) }
        let mut m = MSG::default(); while GetMessageW(&mut m, None, 0, 0).as_bool() { let _ = TranslateMessage(&m); DispatchMessageW(&m); }
        hooks(false); let _ = Shell_NotifyIconW(NIM_DELETE, &ni); UI.with(|u| u.borrow_mut().take()); Ok(())
    }
}

/// Draws the menu to PNG files, for checking the look without opening it.
pub fn shots(dir: &str) -> Result<()> {
    unsafe {
        let ad: IDXGIAdapter1 = CreateDXGIFactory1::<IDXGIFactory1>()?.EnumAdapters1(0)?; let g = crate::video::Gpu::new(&ad)?; let f: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let pen = Pen::new(f.CreateDevice(&g.dev.cast::<IDXGIDevice>()?)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?)?; let mut cfg = Config::load(); cfg.seconds = 180; cfg.mbps = 80; cfg.replay = true; cfg.mic = true;
        let r = |a: &str, b: &str| (a.to_string(), b.to_string(), PathBuf::from(b)); let base = View { ready: 180, healthy: true, monitor: "Monitor 1 (2560x1440)".into(), recents: vec![r("Rocket League", "2 min ago"), r("Desktop", "1 h ago"), r("VALORANT", "3 h ago")], ..Default::default() };
        let views = [("main", View { hover: Some(Act::Shot), ..base.clone() }), ("recording", View { recording: Some(72), ready: 45, cursor: Some((120.0, 160.0)), hover: Some(Act::Record), ..base.clone() }), ("settings", View { settings: true, startup: true, ..base }), ("toast", View::default())];
        for (n, v) in views {
            let (w, h) = if n == "toast" { (680, 144) } else { (720, 1640) }; let t = g.tex(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET.0, false)?;
            let bp = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW, ..Default::default() };
            let b = pen.c.CreateBitmapFromDxgiSurface(&t.cast::<IDXGISurface>()?, Some(&bp))?; pen.c.SetTarget(&b); pen.c.BeginDraw(); pen.c.Clear(None); pen.c.SetTransform(&windows_numerics::Matrix3x2::scale(2.0, 2.0));
            if n == "toast" { draw_toast(&pen, "Instant Replay saved", "3 min from Rocket League", true) } else { draw_menu(&pen, &v, &cfg, h as f32 / 2.0); } pen.c.EndDraw(None, None)?; pen.c.SetTarget(None);
            let s = g.tex(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, 0, true)?; g.ctx.CopyResource(&s, &t); let mut m = D3D11_MAPPED_SUBRESOURCE::default(); g.ctx.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let mut px = vec![]; for y in 0..h as usize { for p in std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w as usize * 4).chunks_exact(4) { px.extend([p[2], p[1], p[0]]) } } g.ctx.Unmap(&s, 0);
            let mut e = png::Encoder::new(std::fs::File::create(format!("{dir}/ui-{n}.png")).unwrap(), w, h); e.set_color(png::ColorType::Rgb); e.write_header().unwrap().write_image_data(&px).unwrap();
        }
        Ok(())
    }
}
