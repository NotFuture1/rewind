//! Shared state: clock, settings, the in-memory replay buffer, saving clips and recordings.
use crate::mp4::{self, Kind, Recorder, Sample, Track, VideoHeader};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub const FPS: i64 = 60;
/// Audio is cut into 1024-sample blocks on the same clock as the video frames.
pub const BLOCK: i64 = 1024;

pub fn now_ns() -> i64 {
    static F: OnceLock<i64> = OnceLock::new();
    let f = *F.get_or_init(|| { let mut f = 0; unsafe { let _ = QueryPerformanceFrequency(&mut f); } f.max(1) });
    let mut c = 0; unsafe { let _ = QueryPerformanceCounter(&mut c); }
    (c as i128 * 1_000_000_000 / f as i128) as i64
}
pub fn epoch() -> i64 { static E: OnceLock<i64> = OnceLock::new(); *E.get_or_init(now_ns) }
pub fn tick_ns(n: i64) -> i64 { epoch() + n * 1_000_000_000 / FPS }
pub fn tick_now() -> i64 { (now_ns() - epoch()) * FPS / 1_000_000_000 }

pub fn data_dir() -> PathBuf {
    let d = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Rewind");
    let _ = std::fs::create_dir_all(&d); d
}
pub fn log(s: impl AsRef<str>) {
    static F: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();
    let f = F.get_or_init(|| {
        let p = data_dir().join("log.txt");
        if std::fs::metadata(&p).map(|m| m.len() > 2 << 20).unwrap_or(false) { let _ = std::fs::rename(&p, data_dir().join("log.old.txt")); }
        Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(p).ok())
    });
    let line = format!("{} {}\n", stamp(), s.as_ref());
    print!("{line}");
    if let Some(f) = f.lock().unwrap().as_mut() { let _ = f.write_all(line.as_bytes()); }
}
pub fn stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}.{:02}.{:02} - {:02}.{:02}.{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

#[derive(Clone, Debug)]
pub struct Config { pub seconds: u32, pub mbps: u32, pub mic: bool, pub replay: bool, pub folder: PathBuf }
impl Config {
    fn path() -> PathBuf { data_dir().join("config.ini") }
    pub fn load() -> Self {
        let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
        let mut c = Config { seconds: 180, mbps: 80, mic: true, replay: true, folder: home.join("Videos").join("Rewind") };
        for l in std::fs::read_to_string(Self::path()).unwrap_or_default().lines() {
            let Some((k, v)) = l.split_once('=') else { continue };
            match k { "seconds" => c.seconds = v.parse().unwrap_or(180).clamp(15, 1200), "mbps" => c.mbps = v.parse().unwrap_or(80).clamp(10, 200),
                "mic" => c.mic = v == "1", "replay" => c.replay = v == "1", "folder" if !v.is_empty() => c.folder = v.into(), _ => {} }
        }
        c
    }
    pub fn save(&self) {
        let _ = std::fs::write(Self::path(), format!("seconds={}\nmbps={}\nmic={}\nreplay={}\nfolder={}\n", self.seconds, self.mbps, self.mic as u8, self.replay as u8, self.folder.display()));
    }
}

/// Frames are packed end to end into big blocks instead of one allocation each, so a long buffer takes the size of its
/// video and nothing more. Each byte is written once, before anyone can see it; a block is freed when its last frame goes.
struct Chunk { p: *mut u8, cap: usize }
unsafe impl Send for Chunk {}
unsafe impl Sync for Chunk {}
impl Chunk {
    fn layout(cap: usize) -> std::alloc::Layout { std::alloc::Layout::from_size_align(cap, 64).unwrap() }
    fn new(cap: usize) -> Self { let l = Self::layout(cap); let p = unsafe { std::alloc::alloc(l) }; if p.is_null() { std::alloc::handle_alloc_error(l) } Chunk { p, cap } }
}
impl Drop for Chunk { fn drop(&mut self) { unsafe { std::alloc::dealloc(self.p, Self::layout(self.cap)) } } }
pub struct Bytes { chunk: Arc<Chunk>, off: usize, len: usize }
impl std::ops::Deref for Bytes { type Target = [u8]; fn deref(&self) -> &[u8] { unsafe { std::slice::from_raw_parts(self.chunk.p.add(self.off), self.len) } } }
/// The only writer of its newest block. Not cloneable, so two writers can't share one.
#[derive(Default)]
pub struct Arena { cur: Option<Arc<Chunk>>, used: usize }
impl Arena {
    pub const BLOCK: usize = 4 << 20;
    pub fn put(&mut self, d: &[u8]) -> Bytes {
        if self.cur.as_ref().is_none_or(|c| c.cap - self.used < d.len()) { self.cur = Some(Arc::new(Chunk::new(d.len().max(Self::BLOCK)))); self.used = 0 }
        let chunk = self.cur.clone().unwrap(); let off = self.used;
        // Bytes from `off` on belong to no frame yet, and only this arena hands them out.
        unsafe { std::ptr::copy_nonoverlapping(d.as_ptr(), chunk.p.add(off), d.len()) }
        self.used += d.len(); Bytes { chunk, off, len: d.len() }
    }
}

/// An encoded frame. Once made it is never modified: the buffer only drops its reference, so a save that is
/// reading a frame can't have it overwritten underneath.
pub struct Packet { pub n: i64, pub key: bool, pub hdr: Arc<VideoHeader>, pub data: Bytes }
pub struct ABlock { pub n: i64, pub data: Vec<u8> }

#[derive(Default)]
pub struct Stats { pub frames: AtomicU64, pub repeats: AtomicU64, pub late: AtomicU64, pub skipped: AtomicU64, pub relinks: AtomicU64, pub enc_us_max: AtomicU64, pub enc_us_sum: AtomicU64, pub last_ns: AtomicI64 }

pub struct Stream {
    pub id: usize, pub device: String, pub label: String, pub rect: [i32; 4],
    pub ring: Mutex<VecDeque<Arc<Packet>>>, pub bytes: AtomicU64, pub stats: Stats, pub shot: Mutex<Option<PathBuf>>, pub encoder: Mutex<String>,
}
impl Stream {
    pub fn push(&self, sh: &Shared, p: Packet) {
        let p = Arc::new(p);
        {
            let mut r = self.ring.lock().unwrap();
            self.bytes.fetch_add(p.data.len() as u64, Relaxed);
            let keep = if sh.cfg.read().unwrap().replay { sh.cfg.read().unwrap().seconds as i64 + 2 } else { 2 } * FPS;
            r.push_back(p.clone());
            while r.len() > 1 && (r[0].n < p.n - keep || self.bytes.load(Relaxed) > sh.max_bytes) {
                if let Some(o) = r.pop_front() { self.bytes.fetch_sub(o.data.len() as u64, Relaxed); }
            }
        }
        if let Some(rec) = sh.rec.lock().unwrap().as_ref() { if rec.stream == self.id { let _ = rec.tx.send(RecMsg::Video(p)); } }
    }
    /// Where this monitor is right now; games can change resolutions while we run.
    pub fn place(&self) -> (isize, [i32; 4]) {
        use windows::Win32::{Foundation::*, Graphics::Gdi::*};
        unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> windows::core::BOOL { (*(l.0 as *mut Vec<HMONITOR>)).push(m); true.into() }
        let mut v: Vec<HMONITOR> = vec![];
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
            for m in v {
                let mut i = MONITORINFOEXW::default(); i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
                if GetMonitorInfoW(m, &mut i as *mut _ as *mut MONITORINFO).as_bool() && String::from_utf16_lossy(&i.szDevice).trim_end_matches('\0') == self.device { let r = i.monitorInfo.rcMonitor; return (m.0 as isize, [r.left, r.top, r.right, r.bottom]) }
            }
        }
        (0, self.rect)
    }
    pub fn seconds(&self) -> i64 { let r = self.ring.lock().unwrap(); match (r.front(), r.back()) { (Some(a), Some(b)) => (b.n - a.n) / FPS, _ => 0 } }
}

pub enum RecMsg { Video(Arc<Packet>), Audio(usize, Arc<ABlock>), Stop }
pub struct Recording { pub end: Arc<AtomicI64>, pub stream: usize, pub tx: mpsc::Sender<RecMsg>, pub started: Instant, pub path: PathBuf, pub join: std::thread::JoinHandle<Result<(), String>> }

pub struct Shared {
    pub cfg: RwLock<Config>, pub streams: Vec<Arc<Stream>>, pub audio: [Mutex<VecDeque<Arc<ABlock>>>; 3], pub rec: Mutex<Option<Recording>>,
    pub quit: AtomicBool, pub saving: AtomicBool, pub max_bytes: u64, pub audio_names: Mutex<[String; 2]>, pub mic_level: AtomicU32,
}
pub const TRACKS: [&str; 3] = ["Everything", "System", "Microphone"];

impl Shared {
    pub fn new(cfg: Config, streams: Vec<Arc<Stream>>) -> Arc<Self> {
        let ram = unsafe { let mut m = windows::Win32::System::SystemInformation::MEMORYSTATUSEX { dwLength: 64, ..Default::default() };
            let _ = windows::Win32::System::SystemInformation::GlobalMemoryStatusEx(&mut m); m.ullTotalPhys };
        let n = streams.len().max(1) as u64;
        // All buffers together never take more than a quarter of the PC's memory.
        Arc::new(Shared { cfg: RwLock::new(cfg), streams, audio: Default::default(), rec: Mutex::new(None), quit: AtomicBool::new(false), saving: AtomicBool::new(false),
            max_bytes: (ram / 4 / n).max(512 << 20), audio_names: Default::default(), mic_level: AtomicU32::new(0) })
    }
    pub fn push_audio(&self, track: usize, b: ABlock) {
        let b = Arc::new(b);
        let keep = (self.cfg.read().unwrap().seconds as i64 + 5) * 48000 / BLOCK;
        let mut q = self.audio[track].lock().unwrap();
        q.push_back(b.clone());
        while q.front().is_some_and(|o| o.n < b.n - keep) { q.pop_front(); }
        drop(q);
        if let Some(r) = self.rec.lock().unwrap().as_ref() { let _ = r.tx.send(RecMsg::Audio(track, b)); }
    }

    /// Saves the last `secs` seconds of one monitor. Blocks until the file is written and checked.
    pub fn save_clip(&self, stream: usize, secs: u32, app: &str) -> Result<(PathBuf, f64), String> {
        if self.saving.swap(true, Relaxed) { return Err("Already saving a clip".into()) }
        let r = self.save_inner(stream, secs, app);
        self.saving.store(false, Relaxed); r
    }
    fn save_inner(&self, stream: usize, secs: u32, app: &str) -> Result<(PathBuf, f64), String> {
        let end = tick_now(); let t0 = Instant::now();
        self.settle(stream, end); let waited = t0.elapsed();
        let v: Vec<Arc<Packet>> = {
            let r = self.streams[stream].ring.lock().unwrap();
            let v: Vec<_> = r.iter().filter(|p| p.n <= end).cloned().collect();
            let hdr = v.last().ok_or("Nothing is in the replay buffer yet")?.hdr.clone();
            let same = v.iter().rposition(|p| p.hdr != hdr).map_or(0, |i| i + 1);
            let want = end - secs as i64 * FPS;
            let start = v.iter().enumerate().skip(same).rfind(|(_, p)| p.key && p.n <= want)
                .or_else(|| v.iter().enumerate().skip(same).find(|(_, p)| p.key)).ok_or("Nothing is in the replay buffer yet")?.0;
            v[start..].to_vec()
        };
        let (first, last) = (v[0].n, v[v.len() - 1].n + 1);
        let audio: Vec<Vec<Arc<ABlock>>> = self.audio.iter().map(|q| {
            let (a, b) = (first * 48000 / FPS / BLOCK, (last * 48000 / FPS + BLOCK - 1) / BLOCK);
            q.lock().unwrap().iter().filter(|x| x.n >= a && x.n < b).cloned().collect()
        }).collect();
        let mut tracks = vec![Track::new(Kind::Video((*v[0].hdr).clone()), 0)];
        let mut order: Vec<(i64, Sample)> = vec![];
        for (i, p) in v.iter().enumerate() {
            let dur = if i + 1 < v.len() { (v[i + 1].n - p.n).max(1) } else { 1 };
            order.push((p.n * 800, Sample { track: 0, dur: dur as u32 * mp4::VTS / FPS as u32, key: p.key, data: &p.data }));
        }
        for (t, q) in audio.iter().enumerate() {
            let Some(f) = q.first() else { continue };
            tracks.push(Track::new(Kind::Audio(TRACKS[t]), (first * 800 - f.n * BLOCK).max(0) as u32));
            let tr = tracks.len() - 1;
            for (i, b) in q.iter().enumerate() {
                let next = q.get(i + 1).map_or(b.n + 1, |x| x.n);
                order.push((b.n * BLOCK, Sample { track: tr, dur: ((next - b.n).max(1) * BLOCK) as u32, key: true, data: &b.data }));
            }
        }
        order.sort_by_key(|x| (x.0, x.1.track));
        let samples: Vec<Sample> = order.into_iter().map(|x| x.1).collect();
        let path = self.new_path(app, "mp4")?;
        let tmp = path.with_extension("saving");
        // A disk hiccup gets one more try before we report a failure; the frames are still safe in memory.
        let mk = || tracks.iter().map(|t| Track::new(match &t.kind { Kind::Video(h) => Kind::Video(h.clone()), Kind::Audio(n) => Kind::Audio(n) }, t.skip)).collect::<Vec<_>>();
        if let Err(e) = mp4::write_clip(&tmp, mk(), &samples) {
            log(format!("clip write failed, trying again: {e}"));
            mp4::write_clip(&tmp, mk(), &samples).map_err(|e| { let _ = std::fs::remove_file(&tmp); format!("Couldn't save the clip: {e}") })?;
        }
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        log(format!("clip saved and checked: {:.1} s, {} MB, {} ms (waited {} ms for the last frames)", (last - first) as f64 / FPS as f64, samples.iter().map(|s| s.data.len()).sum::<usize>() >> 20, t0.elapsed().as_millis(), waited.as_millis()));
        Ok((path, (last - first) as f64 / FPS as f64))
    }
    /// Waits until the picture and all sound up to `end` have been encoded: no longer than needed, and nothing is cut off.
    fn settle(&self, stream: usize, end: i64) {
        let t = Instant::now(); let block = ((end + 1) * 800 + BLOCK - 1) / BLOCK - 1;
        while t.elapsed() < Duration::from_millis(600) {
            let v = self.streams[stream].ring.lock().unwrap().back().is_some_and(|p| p.n >= end);
            if v && self.audio.iter().all(|q| q.lock().unwrap().back().is_some_and(|b| b.n >= block)) { break }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    pub fn new_path(&self, app: &str, ext: &str) -> Result<PathBuf, String> {
        let app: String = app.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { ' ' } else { c }).collect();
        let app = app.trim().trim_end_matches('.').trim(); let app = if app.is_empty() { "Desktop" } else { app };
        let dir = self.cfg.read().unwrap().folder.join(app);
        std::fs::create_dir_all(&dir).map_err(|e| format!("Can't open the clips folder: {e}"))?;
        let base = format!("{app} {}", stamp());
        for i in 1..1000 { let p = dir.join(if i == 1 { format!("{base}.{ext}") } else { format!("{base} ({i}).{ext}") }); if !p.exists() { return Ok(p) } }
        Err("Can't name the clip".into())
    }

    pub fn start_recording(&self, stream: usize, app: &str) -> Result<(), String> {
        let mut g = self.rec.lock().unwrap();
        if g.is_some() { return Err("Already recording".into()) }
        let path = self.new_path(app, "mp4")?; let (tx, rx) = mpsc::channel(); let p = path.clone();
        let end = Arc::new(AtomicI64::new(i64::MAX)); let e = end.clone();
        let join = std::thread::spawn(move || record_loop(rx, &p, &e));
        *g = Some(Recording { end, stream, tx, started: Instant::now(), path, join }); Ok(())
    }
    pub fn stop_recording(&self) -> Result<PathBuf, String> {
        let end = tick_now();
        let stream = { let g = self.rec.lock().unwrap(); let r = g.as_ref().ok_or("Not recording")?; r.end.store(end, Relaxed); r.stream };
        self.settle(stream, end);
        let r = self.rec.lock().unwrap().take().ok_or("Not recording")?;
        let _ = r.tx.send(RecMsg::Stop);
        r.join.join().map_err(|_| "The recorder stopped unexpectedly".to_string())??; Ok(r.path)
    }
}

/// One frame or block is held back so its length is known from the next one.
fn record_loop(rx: mpsc::Receiver<RecMsg>, path: &Path, end: &AtomicI64) -> Result<(), String> {
    let mut rec: Option<Recorder> = None; let mut hdr = None; let mut first = 0i64;
    let mut held: Option<Arc<Packet>> = None; let mut ah: [Option<Arc<ABlock>>; 3] = Default::default();
    let mut early: Vec<(usize, Arc<ABlock>)> = vec![];
    let e = |e: std::io::Error| format!("Recording failed: {e}");
    let audio = |rec: &mut Recorder, first: i64, t: usize, b: Arc<ABlock>, ah: &mut [Option<Arc<ABlock>>; 3]| -> std::io::Result<()> {
        if (b.n + 1) * BLOCK <= first * 800 { return Ok(()) }
        // Tracks are declared as starting at the block that contains the first frame; a late start is padded.
        let prev = ah[t].replace(b.clone());
        if let Some(p) = prev { rec.push(t + 1, ((b.n - p.n).max(1) * BLOCK) as u32, true, &p.data)? }
        Ok(())
    };
    loop {
        match rx.recv() {
            Ok(RecMsg::Video(p)) => {
                if p.n > end.load(Relaxed) { continue }
                if rec.is_none() {
                    if !p.key { continue }
                    first = p.n; hdr = Some(p.hdr.clone());
                    let skip = (first * 800 % BLOCK) as u32;
                    let mut t = vec![Track::new(Kind::Video((*p.hdr).clone()), 0)];
                    for n in TRACKS { t.push(Track::new(Kind::Audio(n), skip)) }
                    rec = Some(Recorder::create(path, t).map_err(e)?);
                    for (t, b) in early.drain(..) { audio(rec.as_mut().unwrap(), first, t, b, &mut ah).map_err(e)? }
                }
                if hdr.as_ref() != Some(&p.hdr) { continue }
                if let Some(h) = held.replace(p.clone()) { rec.as_mut().unwrap().push(0, (p.n - h.n).max(1) as u32 * 256, h.key, &h.data).map_err(e)? }
            }
            Ok(RecMsg::Audio(t, b)) => match rec.as_mut() { Some(r) => audio(r, first, t, b, &mut ah).map_err(e)?, None => { early.push((t, b)); if early.len() > 600 { early.remove(0); } } },
            Ok(RecMsg::Stop) | Err(_) => break,
        }
    }
    let Some(mut r) = rec else { return Err("Nothing was recorded".into()) };
    if let Some(h) = held { r.push(0, 256, h.key, &h.data).map_err(e)? }
    for (t, b) in ah.into_iter().enumerate() { if let Some(b) = b { r.push(t + 1, BLOCK as u32, true, &b.data).map_err(e)? } }
    r.finish().map_err(e)
}
