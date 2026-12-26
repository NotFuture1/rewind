#![allow(clippy::too_many_arguments)]
#![windows_subsystem = "windows"]
mod audio; mod core; mod mp4; mod ui; mod video;
use crate::core::*;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::*;

/// Tests everything that doesn't need a visible desktop and leaves the files in `out` for ffprobe.
fn selftest(out: &str, crash: bool) -> i32 {
    let mut cfg = Config::load(); cfg.seconds = 6; cfg.folder = out.into(); cfg.replay = true; cfg.mic = false;
    let mk = |id: usize, l: &str| Arc::new(Stream { id, device: String::new(), label: l.into(), rect: [0; 4], ring: Default::default(), bytes: Default::default(), stats: Default::default(), shot: Default::default(), encoder: Default::default() });
    let ads: Vec<IDXGIAdapter1> = unsafe { let f: IDXGIFactory1 = CreateDXGIFactory1().unwrap(); (0..8).map_while(|i| f.EnumAdapters1(i).ok()).filter(|a| a.GetDesc1().is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)).collect() };
    let sh = Shared::new(cfg, ads.iter().enumerate().map(|(i, _)| mk(i, &format!("adapter {i}"))).collect());
    epoch(); audio::start(sh.clone()); let mut bad = 0;
    std::thread::scope(|s| {
        for (i, a) in ads.iter().enumerate() {
            let sh = &sh; let a = Send1(a.clone());
            s.spawn(move || {
                let a = a; unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
                let (w, h) = if i == 0 { (2560, 1440) } else { (1920, 1080) };
                let r = video::synthetic(sh, &sh.streams[i], &a.0, w, h, 12);
                let t = &sh.streams[i].stats; let n = t.frames.load(Relaxed).max(1);
                println!("adapter {i}: {} | frames {n} late {} skipped {} | encode avg {:.1} ms max {:.1} ms", r.map_err(|e| format!("FAILED {e}")).unwrap_or_else(|e| e), t.late.load(Relaxed), t.skipped.load(Relaxed), t.enc_us_sum.load(Relaxed) as f64 / n as f64 / 1000.0, t.enc_us_max.load(Relaxed) as f64 / 1000.0);
            });
        }
        let sh = &sh;
        std::thread::sleep(std::time::Duration::from_secs(1));
        if let Err(e) = sh.start_recording(0, "record") { println!("record: {e}"); }
        std::thread::sleep(std::time::Duration::from_secs(8));
        // Dies like a crash or power cut would, halfway through a recording.
        if crash { std::process::abort() }
        for i in 0..ads.len() { let t = std::time::Instant::now(); match sh.save_clip(i, 5, &format!("clip{i}")) { Ok((p, d)) => println!("clip {i}: {d:.2}s saved and verified in {} ms: {}", t.elapsed().as_millis(), p.display()), Err(e) => println!("clip {i}: FAILED {e}") } }
        match sh.stop_recording() { Ok(p) => println!("recording: {}", p.display()), Err(e) => println!("recording: FAILED {e}") }
    });
    for i in 0..ads.len() { if sh.streams[i].stats.frames.load(Relaxed) < 600 { bad += 1 } }
    println!("audio blocks: {:?} devices {:?}", sh.audio.iter().map(|q| q.lock().unwrap().len()).collect::<Vec<_>>(), sh.audio_names.lock().unwrap());
    sh.quit.store(true, Relaxed); bad
}
/// `--bench SECONDS old|new`: the usual two-monitor load, for measuring from outside with Windows' own counters.
fn bench(secs: i64, old: bool) -> i32 {
    let mut cfg = Config::load(); cfg.replay = true;
    let mk = |id: usize| Arc::new(Stream { id, device: String::new(), label: format!("bench {id}"), rect: [0; 4], ring: Default::default(), bytes: Default::default(), stats: Default::default(), shot: Default::default(), encoder: Default::default() });
    let Some(a) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>().ok().and_then(|f| (0..8).map_while(|i| f.EnumAdapters1(i).ok()).find(|a| a.GetDesc1().is_ok_and(|d| d.VendorId == 0x10de))) }) else { println!("no NVIDIA card"); return 1 };
    let sh = Shared::new(cfg, vec![mk(0), mk(1)]); epoch(); audio::start(sh.clone());
    std::thread::scope(|s| for i in 0..2 {
        let sh = &sh; let a = Send1(a.clone());
        s.spawn(move || { let a = a; unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
            let (w, h) = if i == 0 { (2560, 1440) } else { (1920, 1080) };
            let r = video::bench(sh, &sh.streams[i], &a.0, w, h, secs, i == 1, old); let t = &sh.streams[i].stats;
            println!("{w}x{h} {:?} | frames {} late {} skipped {} | encode avg {:.1} max {:.1} ms | buffer {} MB", r, t.frames.load(Relaxed), t.late.load(Relaxed), t.skipped.load(Relaxed), t.enc_us_sum.load(Relaxed) as f64 / t.frames.load(Relaxed).max(1) as f64 / 1000.0, t.enc_us_max.load(Relaxed) as f64 / 1000.0, sh.streams[i].bytes.load(Relaxed) >> 20); });
    });
    0
}
struct Send1<T>(T);
unsafe impl<T> Send for Send1<T> {}

fn main() {
    unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL); }
    let a: Vec<String> = std::env::args().collect();
    let arg = a.get(2).map(|s| s.as_str()).unwrap_or(".");
    match a.get(1).map(|s| s.as_str()) {
        Some("--selftest") => std::process::exit(selftest(arg, false)),
        Some("--crashtest") => std::process::exit(selftest(arg, true)),
        Some("--bench") => std::process::exit(bench(arg.parse().unwrap_or(20), a.get(3).is_some_and(|x| x == "old"))),
        Some("--ui-shots") => { if let Err(e) = ui::shots(arg) { println!("{e}"); std::process::exit(1) } return }
        _ => {}
    }
    std::process::exit(app())
}

fn app() -> i32 {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _m = CreateMutexW(None, true, w!("Local\\RewindClipper"));
        if GetLastError() == ERROR_ALREADY_EXISTS { return 0 }
        // Windows' own high-priority class keeps capture on time while a game uses every core.
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
    }
    epoch(); let sh = Shared::new(Config::load(), video::list_outputs());
    log(format!("Rewind {} started, {} monitors, buffer limit {} MB each", env!("CARGO_PKG_VERSION"), sh.streams.len(), sh.max_bytes >> 20));
    if sh.streams.is_empty() { log("no monitors found"); return 1 }
    for s in &sh.streams { video::start(sh.clone(), s.clone()) }
    audio::start(sh.clone());
    let w = sh.clone(); std::thread::spawn(move || watch(&w));
    let r = ui::run(sh.clone()); if let Err(e) = &r { log(format!("menu failed: {e}")) }
    if sh.rec.lock().unwrap().is_some() { let _ = sh.stop_recording(); }
    while sh.saving.load(Relaxed) { std::thread::sleep(std::time::Duration::from_millis(50)) }
    sh.quit.store(true, Relaxed); std::thread::sleep(std::time::Duration::from_millis(300)); log("Rewind closed"); r.is_err() as i32
}

/// Writes what the engine is really doing to the log, and says so out loud when a monitor stops being captured.
fn watch(sh: &Arc<Shared>) {
    let mut down = vec![false; sh.streams.len()]; let mut n = 0u64; let mut prev = vec![[0u64; 5]; sh.streams.len()];
    while !sh.quit.load(Relaxed) {
        std::thread::sleep(std::time::Duration::from_secs(1)); n += 1;
        for (i, s) in sh.streams.iter().enumerate() {
            let t = &s.stats; let stale = n > 8 && now_ns() - t.last_ns.load(Relaxed) > 5_000_000_000;
            if stale != down[i] { down[i] = stale; if stale { ui::notify(format!("{} isn't being captured", s.label), "Rewind keeps trying to reconnect", false) } else { ui::notify("Capture is back", s.label.clone(), true) } }
            if n % 10 == 0 {
                let c = [t.frames.load(Relaxed), t.repeats.load(Relaxed), t.late.load(Relaxed), t.skipped.load(Relaxed), t.enc_us_sum.load(Relaxed)]; let d: Vec<u64> = (0..5).map(|k| c[k] - prev[i][k]).collect(); prev[i] = c;
                log(format!("stats {} | frames {} unchanged {} late {} skipped {} relinks {} | encode avg {:.1} max {:.1} ms | buffer {}s {} MB", s.label, d[0], d[1], d[2], d[3], t.relinks.load(Relaxed), d[4] as f64 / d[0].max(1) as f64 / 1000.0, t.enc_us_max.swap(0, Relaxed) as f64 / 1000.0, s.seconds(), s.bytes.load(Relaxed) >> 20));
            }
        }
    }
}
