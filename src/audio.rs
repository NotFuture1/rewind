//! Sound: what you hear plus the microphone, each placed on the shared clock. Gaps become silence, so sound can't drift.
use crate::core::*;
use std::collections::VecDeque;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;

/// Stereo samples addressed by their absolute position on the clock.
#[derive(Default)]
struct Line { start: i64, q: VecDeque<[f32; 2]>, next: Option<i64> }
impl Line {
    fn write(&mut self, at: i64, s: &[f32], silent: bool) {
        let n = s.len() / 2;
        // Small timing wobble is normal; only a real jump (device change, pause) moves the write position.
        let pos = match self.next { Some(p) if (p - at).abs() < 1440 => p, _ => at };
        if self.q.is_empty() { self.start = pos }
        let end = self.start + self.q.len() as i64;
        for _ in end..pos.min(end + 480_000) { self.q.push_back([0.0; 2]) }
        let skip = (end - pos).clamp(0, n as i64) as usize;
        for i in skip..n { self.q.push_back(if silent { [0.0; 2] } else { [s[i * 2], s[i * 2 + 1]] }) }
        self.next = Some(pos + n as i64);
    }
    fn read(&mut self, at: i64, out: &mut [[f32; 2]]) {
        while self.start < at && self.q.pop_front().is_some() { self.start += 1 }
        for (i, o) in out.iter_mut().enumerate() {
            *o = if self.start == at + i as i64 { match self.q.pop_front() { Some(x) => { self.start += 1; x } None => [0.0; 2] } } else { [0.0; 2] }
        }
    }
}

fn device_id(en: &IMMDeviceEnumerator, mic: bool) -> Result<(IMMDevice, String)> {
    unsafe {
        let d = en.GetDefaultAudioEndpoint(if mic { eCapture } else { eRender }, eConsole)?;
        let p = d.GetId()?; let id = p.to_string().unwrap_or_default(); CoTaskMemFree(Some(p.0 as _)); Ok((d, id))
    }
}
fn name(d: &IMMDevice) -> String {
    unsafe {
        (|| -> Result<String> {
            let s = d.OpenPropertyStore(STGM_READ)?;
            Ok(s.GetValue(&windows::Win32::Devices::Properties::DEVPKEY_Device_FriendlyName as *const _ as *const _)?.to_string())
        })().unwrap_or_else(|_| "Unknown device".into())
    }
}

fn capture(sh: &Shared, line: &Mutex<Line>, mic: bool) -> Result<()> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let (d, id) = device_id(&en, mic)?;
        sh.audio_names.lock().unwrap()[mic as usize] = name(&d);
        let c: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
        let f = WAVEFORMATEX { wFormatTag: 3, nChannels: 2, nSamplesPerSec: 48000, nAvgBytesPerSec: 384000, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 };
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY | if mic { 0 } else { AUDCLNT_STREAMFLAGS_LOOPBACK };
        c.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &f, None)?;
        let cap: IAudioCaptureClient = c.GetService()?;
        c.Start()?;
        log(format!("audio: {} from {}", if mic { "microphone" } else { "system sound" }, sh.audio_names.lock().unwrap()[mic as usize]));
        let mut n = 0u32;
        while !sh.quit.load(Relaxed) {
            // Sound carries its own timestamps and Windows holds 200 ms of it, so there is no need to look more often.
            std::thread::sleep(Duration::from_millis(20)); n += 1;
            if mic && !sh.cfg.read().unwrap().mic { let _ = c.Stop(); return Ok(()) }
            if n % 50 == 0 && device_id(&en, mic)?.1 != id { let _ = c.Stop(); return Ok(()) }
            while cap.GetNextPacketSize()? > 0 {
                let (mut p, mut k, mut fl, mut q) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                cap.GetBuffer(&mut p, &mut k, &mut fl, None, Some(&mut q))?;
                let s = std::slice::from_raw_parts(p as *const f32, k as usize * 2);
                let ns = if fl & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 { now_ns() - k as i64 * 1_000_000_000 / 48000 } else { q as i64 * 100 };
                let at = ((ns - epoch()) as i128 * 48000 / 1_000_000_000) as i64;
                line.lock().unwrap().write(at, s, fl & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0);
                cap.ReleaseBuffer(k)?;
            }
        }
        let _ = c.Stop(); Ok(())
    }
}

/// Windows' own AAC encoder, 192 kbps stereo.
pub struct Aac { t: IMFTransform, n: i64 }
impl Aac {
    pub fn new() -> Result<Self> {
        unsafe {
            let t: IMFTransform = CoCreateInstance(&GUID::from_u128(0x93af0c51_2275_45d2_a35b_f2ba21caed00), None, CLSCTX_INPROC_SERVER)?;
            let mk = |sub: GUID| -> Result<IMFMediaType> {
                let m = MFCreateMediaType()?;
                m.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?; m.SetGUID(&MF_MT_SUBTYPE, &sub)?;
                m.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?; m.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000)?; m.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?; Ok(m)
            };
            let i = mk(MFAudioFormat_PCM)?; i.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?; i.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192000)?;
            let o = mk(MFAudioFormat_AAC)?; o.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24000)?;
            t.SetInputType(0, &i, 0)?; t.SetOutputType(0, &o, 0)?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?; t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Aac { t, n: 0 })
        }
    }
    pub fn encode(&mut self, pcm: &[[f32; 2]], mut out: impl FnMut(Vec<u8>)) -> Result<()> {
        unsafe {
            let b = MFCreateMemoryBuffer(pcm.len() as u32 * 4)?;
            let mut p = std::ptr::null_mut(); b.Lock(&mut p, None, None)?;
            let d = std::slice::from_raw_parts_mut(p as *mut i16, pcm.len() * 2);
            for (i, s) in pcm.iter().enumerate() { for c in 0..2 { d[i * 2 + c] = (s[c].clamp(-1.0, 1.0) * 32767.0) as i16 } }
            b.Unlock()?; b.SetCurrentLength(pcm.len() as u32 * 4)?;
            let s = MFCreateSample()?; s.AddBuffer(&b)?;
            s.SetSampleTime(self.n * 10_000_000 / 48000)?; s.SetSampleDuration(pcm.len() as i64 * 10_000_000 / 48000)?;
            self.n += pcm.len() as i64;
            self.t.ProcessInput(0, &s, 0)?;
            loop {
                let ob = MFCreateMemoryBuffer(8192)?; let os = MFCreateSample()?; os.AddBuffer(&ob)?;
                let mut r = [MFT_OUTPUT_DATA_BUFFER { pSample: std::mem::ManuallyDrop::new(Some(os)), ..Default::default() }]; let mut st = 0;
                let res = self.t.ProcessOutput(0, &mut r, &mut st);
                std::mem::ManuallyDrop::drop(&mut r[0].pSample); std::mem::ManuallyDrop::drop(&mut r[0].pEvents);
                match res {
                    Ok(()) => { let (mut p, mut n) = (std::ptr::null_mut(), 0); ob.Lock(&mut p, None, Some(&mut n))?; out(std::slice::from_raw_parts(p, n as usize).to_vec()); ob.Unlock()?; }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) => return Err(e),
                }
            }
        }
    }
}

pub fn start(sh: Arc<Shared>) {
    let lines: [Arc<Mutex<Line>>; 2] = Default::default();
    for mic in [false, true] {
        let (sh, line) = (sh.clone(), lines[mic as usize].clone());
        let _ = std::thread::Builder::new().name(if mic { "microphone" } else { "system sound" }.into()).spawn(move || {
            unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
            let mut last = String::new();
            while !sh.quit.load(Relaxed) {
                if mic && !sh.cfg.read().unwrap().mic { std::thread::sleep(Duration::from_millis(100)); continue }
                if let Err(e) = capture(&sh, &line, mic) { let m = format!("audio {} lost, retrying: {e}", if mic { "microphone" } else { "system" }); if m != last { log(&m); last = m } std::thread::sleep(Duration::from_millis(500)); }
            }
        });
    }
    let _ = std::thread::Builder::new().name("mix sound".into()).spawn(move || {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        while !sh.quit.load(Relaxed) { if let Err(e) = mix(&sh, &lines) { log(format!("audio encoder restarted: {e}")); std::thread::sleep(Duration::from_millis(500)); } }
    });
}

fn mix(sh: &Shared, lines: &[Arc<Mutex<Line>>; 2]) -> Result<()> {
    let mut enc = [Aac::new()?, Aac::new()?, Aac::new()?];
    let mut n = (now_ns() - epoch()) * 48 / 1_000_000 / BLOCK; let mut out = [n - 1; 3];
    let mut b = [[[0f32; 2]; BLOCK as usize]; 3]; let mut quiet = [0u32; 3]; let mut hush: [Vec<u8>; 3] = Default::default();
    while !sh.quit.load(Relaxed) {
        // 200 ms behind live, so late sound still lands in its place.
        let ready = ((now_ns() - epoch()) / 1000 * 48 / 1000 - 9600) / BLOCK;
        if n >= ready {
            let due = epoch() + ((n + 1) * BLOCK + 9600) * 1_000_000 / 48;
            std::thread::sleep(Duration::from_nanos((due - now_ns()).clamp(1_000_000, 25_000_000) as u64)); continue
        }
        lines[0].lock().unwrap().read(n * BLOCK, &mut b[1]); lines[1].lock().unwrap().read(n * BLOCK, &mut b[2]);
        let mut peak = 0f32;
        for i in 0..BLOCK as usize { for c in 0..2 { b[0][i][c] = b[1][i][c] + b[2][i][c]; peak = peak.max(b[2][i][c].abs()) } }
        sh.mic_level.store((peak * 1000.0) as u32, Relaxed);
        // The encoder's output runs one block behind its input, hence starting at n - 1.
        // Once a track has been completely silent for a while its blocks are all the same, so the last one is repeated
        // and that encoder rests. It stopped on silence, so it picks up cleanly when sound returns.
        for t in 0..3 {
            quiet[t] = if b[t].iter().all(|s| *s == [0.0; 2]) { quiet[t] + 1 } else { 0 }; let o = &mut out[t];
            if quiet[t] > 8 && !hush[t].is_empty() { sh.push_audio(t, ABlock { n: *o, data: hush[t].clone() }); *o += 1; continue }
            enc[t].encode(&b[t], |data| { if quiet[t] == 8 { hush[t] = data.clone() } sh.push_audio(t, ABlock { n: *o, data }); *o += 1; })?;
        }
        n += 1;
    }
    Ok(())
}
