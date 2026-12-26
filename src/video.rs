//! Screen capture and hardware encoding. Each monitor stays on the graphics chip it's plugged into.
use crate::core::*;
use crate::mp4::{annexb, nal_ok, VideoHeader};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;

pub const SLOTS: usize = 8;
extern "C" {
    fn rw_nv_open(dev: *mut c_void, w: u32, h: u32, fps: u32, avg: u32, max: u32, cq: u32, err: *mut u8, n: i32) -> *mut c_void;
    fn rw_nv_register(r: *mut c_void, s: i32, tex: *mut c_void) -> i32;
    fn rw_nv_encode(r: *mut c_void, s: i32, pts: u64, idr: i32, ptr: *mut *mut u8, size: *mut u32, key: *mut i32) -> i32;
    fn rw_nv_release(r: *mut c_void, s: i32) -> i32;
    fn rw_nv_close(r: *mut c_void);
}
fn bad(s: String) -> Error { Error::new(E_FAIL, s) }

#[derive(Clone)]
pub struct Gpu { pub dev: ID3D11Device, pub ctx: ID3D11DeviceContext, pub luid: LUID, pub vendor: u32, pub name: String }
unsafe impl Send for Gpu {}
impl Gpu {
    pub fn new(a: &IDXGIAdapter1) -> Result<Self> {
        unsafe {
            let d = a.GetDesc1()?; let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(a, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))?;
            let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
            let _ = ctx.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            // Lets short capture work go ahead of the game's queue where Windows allows it.
            let _ = dev.cast::<IDXGIDevice>()?.SetGPUThreadPriority(7);
            Ok(Gpu { dev, ctx, luid: d.AdapterLuid, vendor: d.VendorId, name: String::from_utf16_lossy(&d.Description).trim_end_matches('\0').into() })
        }
    }
    pub fn tex(&self, w: u32, h: u32, f: DXGI_FORMAT, bind: i32, staging: bool) -> Result<ID3D11Texture2D> {
        let d = D3D11_TEXTURE2D_DESC { Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: f, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT }, BindFlags: bind as u32, CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 }, MiscFlags: 0 };
        let mut t = None; unsafe { self.dev.CreateTexture2D(&d, None, Some(&mut t))?; } Ok(t.unwrap())
    }
}

enum Enc { Nv(*mut c_void), Mf(Mf) }
unsafe impl Send for Enc {}
struct Mf { t: IMFTransform, ev: IMFMediaEventGenerator, _m: IMFDXGIDeviceManager, _act: IMFActivate, need: u32, q: std::collections::VecDeque<(i64, Option<usize>, Instant)> }

fn open_mf(g: &Gpu, w: u32, h: u32, avg: u32, max: u32) -> Result<Mf> {
    unsafe {
        let mut token = 0; let mut m = None; MFCreateDXGIDeviceManager(&mut token, &mut m)?; let m = m.unwrap(); m.ResetDevice(&g.dev, token)?;
        let mut at = None; MFCreateAttributes(&mut at, 1)?; let at = at.unwrap();
        at.SetBlob(&MFT_ENUM_ADAPTER_LUID, std::slice::from_raw_parts(&g.luid as *const _ as *const u8, 8))?;
        let out = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let (mut list, mut n) = (std::ptr::null_mut(), 0);
        MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, None, Some(&out), &at, &mut list, &mut n)?;
        let acts: Vec<IMFActivate> = std::slice::from_raw_parts_mut(list, n as usize).iter_mut().filter_map(|x| x.take()).collect();
        CoTaskMemFree(Some(list as _));
        let act = acts.into_iter().next().ok_or_else(|| bad("no hardware encoder on this graphics chip".into()))?;
        let t: IMFTransform = act.ActivateObject()?;
        t.GetAttributes()?.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, m.as_raw() as usize)?;
        let mk = |sub: GUID| -> Result<IMFMediaType> {
            let y = MFCreateMediaType()?; y.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?; y.SetGUID(&MF_MT_SUBTYPE, &sub)?;
            y.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64)?; y.SetUINT64(&MF_MT_FRAME_RATE, (FPS as u64) << 32 | 1)?; y.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
            y.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            y.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?; y.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            y.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?; y.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?; Ok(y)
        };
        let o = mk(MFVideoFormat_H264)?; o.SetUINT32(&MF_MT_AVG_BITRATE, avg)?; o.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        if let Ok(c) = t.cast::<ICodecAPI>() {
            let set = |k: &GUID, v: u32| { let _ = c.SetValue(k, &VARIANT::from(v)); };
            set(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32);
            set(&CODECAPI_AVEncCommonMeanBitRate, avg); set(&CODECAPI_AVEncCommonMaxBitRate, max);
            set(&CODECAPI_AVEncMPVGOPSize, FPS as u32); set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
            let _ = c.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
        }
        t.SetOutputType(0, &o, 0)?; t.SetInputType(0, &mk(MFVideoFormat_NV12)?, 0)?;
        t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?; t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(Mf { ev: t.cast()?, t, _m: m, _act: act, need: 0, q: Default::default() })
    }
}
use windows::Win32::System::Variant::VARIANT;

/// `done` is the picture before this one: once this job is reached, nothing needs it any more.
pub struct Job { pub slot: usize, pub n: i64, pub idr: bool, pub done: Option<usize> }
pub struct Encoder { pub tx: Option<mpsc::Sender<Job>>, pub free: mpsc::Receiver<usize>, pub dead: Arc<AtomicBool>, busy: Arc<AtomicUsize>, join: Option<std::thread::JoinHandle<()>>, pub kind: String }
impl Drop for Encoder { fn drop(&mut self) { self.tx.take(); if let Some(j) = self.join.take() { let _ = j.join(); } } }

impl Encoder {
    pub fn new(sh: &Arc<Shared>, st: &Arc<Stream>, g: &Gpu, w: u32, h: u32, slots: &[ID3D11Texture2D]) -> Result<Self> {
        let max = sh.cfg.read().unwrap().mbps * 1_000_000; let max = if (w * h) < 2560 * 1440 { max / 2 } else { max }; let avg = max * 5 / 8;
        let mut enc = None; let mut kind = String::new();
        if g.vendor == 0x10de {
            let mut e = [0u8; 256];
            let r = unsafe { rw_nv_open(g.dev.as_raw(), w, h, FPS as u32, avg, max, 21, e.as_mut_ptr(), 256) };
            if r.is_null() { log(format!("NVENC unavailable: {}", String::from_utf8_lossy(&e).trim_end_matches('\0'))) } else {
                enc = Some(Enc::Nv(r)); kind = "NVENC".into();
                for (i, t) in slots.iter().enumerate() { let s = unsafe { rw_nv_register(r, i as i32, t.as_raw()) }; if s != 0 { unsafe { rw_nv_close(r) }; return Err(bad(format!("NVENC register {s}"))) } }
            }
        }
        let enc = match enc { Some(e) => e, None => { kind = "Media Foundation".into(); Enc::Mf(open_mf(g, w, h, avg, max)?) } };
        let (tx, rx) = mpsc::channel::<Job>(); let (ftx, free) = mpsc::channel(); for i in 0..SLOTS { let _ = ftx.send(i); }
        let dead = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicUsize::new(0));
        let (sh, st, d, tex, b) = (sh.clone(), st.clone(), dead.clone(), Texs(slots.to_vec()), busy.clone());
        let join = std::thread::Builder::new().name("encode".into()).spawn(move || {
            let tex = tex; let mut enc = enc;
            unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST); }
            let mut o = Out { sh, st, sps: vec![], pps: vec![], hdr: None, w, h, busy: b, scratch: vec![], arena: Arena::default() };
            let r = match &mut enc { Enc::Nv(p) => run_nv(*p, &rx, &ftx, &mut o), Enc::Mf(m) => run_mf(m, &tex.0, &rx, &ftx, &mut o) };
            if let Err(e) = r { log(format!("encoder on {} stopped: {e}", o.st.label)) }
            d.store(true, Relaxed);
            if let Enc::Nv(p) = enc { unsafe { rw_nv_close(p) } }
        }).unwrap();
        Ok(Encoder { tx: Some(tx), free, dead, busy, join: Some(join), kind })
    }
}
struct Texs(Vec<ID3D11Texture2D>);
unsafe impl Send for Texs {}

struct Out { sh: Arc<Shared>, st: Arc<Stream>, sps: Vec<u8>, pps: Vec<u8>, hdr: Option<Arc<VideoHeader>>, w: u32, h: u32, busy: Arc<AtomicUsize>, scratch: Vec<u8>, arena: Arena }
impl Out {
    fn emit(&mut self, n: i64, key: bool, raw: &[u8], took: Duration) -> Result<()> {
        self.busy.fetch_sub(1, Relaxed);
        annexb(raw, &mut self.sps, &mut self.pps, &mut self.scratch);
        if !nal_ok(&self.scratch) { return Err(bad("the encoder returned a damaged frame".into())) }
        if key {
            let h = VideoHeader { w: self.w, h: self.h, sps: self.sps.clone(), pps: self.pps.clone() };
            if h.sps.len() < 4 { return Err(bad("the encoder sent no stream header".into())) }
            if self.hdr.as_deref() != Some(&h) { self.hdr = Some(Arc::new(h)) }
        }
        let Some(hdr) = self.hdr.clone() else { return Ok(()) };
        let s = &self.st.stats; let us = took.as_micros() as u64;
        s.frames.fetch_add(1, Relaxed); s.enc_us_sum.fetch_add(us, Relaxed); s.enc_us_max.fetch_max(us, Relaxed); s.last_ns.store(now_ns(), Relaxed);
        let data = self.arena.put(&self.scratch); self.st.push(&self.sh, Packet { n, key, hdr, data }); Ok(())
    }
}
fn run_nv(r: *mut c_void, rx: &mpsc::Receiver<Job>, free: &mpsc::Sender<usize>, o: &mut Out) -> Result<()> {
    while let Ok(j) = rx.recv() {
        if let Some(s) = j.done { let _ = free.send(s); }
        let t = Instant::now(); let (mut p, mut n, mut k) = (std::ptr::null_mut(), 0, 0);
        let s = unsafe { rw_nv_encode(r, j.slot as i32, j.n as u64, j.idr as i32, &mut p, &mut n, &mut k) };
        if s != 0 { return Err(bad(format!("NVENC encode status {s}"))) }
        let res = o.emit(j.n, k != 0, unsafe { std::slice::from_raw_parts(p, n as usize) }, t.elapsed());
        let s = unsafe { rw_nv_release(r, j.slot as i32) }; if s != 0 { return Err(bad(format!("NVENC release status {s}"))) }
        res?;
    }
    Ok(())
}
fn run_mf(m: &mut Mf, tex: &[ID3D11Texture2D], rx: &mpsc::Receiver<Job>, free: &mpsc::Sender<usize>, o: &mut Out) -> Result<()> {
    unsafe {
        let mut wait: Option<Job> = None;
        loop {
            loop {
                match m.ev.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(e) => { let ty = e.GetType()?; if e.GetStatus()?.is_err() { return Err(e.GetStatus()?.into()) }
                        if ty == METransformNeedInput.0 as u32 { m.need += 1 } else if ty == METransformHaveOutput.0 as u32 { mf_out(m, free, o)? } }
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break, Err(e) => return Err(e),
                }
            }
            if wait.is_none() { match rx.recv_timeout(Duration::from_millis(1)) { Ok(j) => wait = Some(j), Err(mpsc::RecvTimeoutError::Timeout) => continue, Err(_) => return Ok(()) } }
            if m.need == 0 { std::thread::sleep(Duration::from_micros(500)); continue }
            let j = wait.take().unwrap(); m.need -= 1;
            let b = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &tex[j.slot], 0, false)?;
            b.SetCurrentLength(b.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            let s = MFCreateSample()?; s.AddBuffer(&b)?; s.SetSampleTime(j.n * 10_000_000 / FPS)?; s.SetSampleDuration(10_000_000 / FPS)?;
            if j.idr { if let Ok(c) = m.t.cast::<ICodecAPI>() { let _ = c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32)); } }
            m.t.ProcessInput(0, &s, 0)?; m.q.push_back((j.n, j.done, Instant::now()));
        }
    }
}
unsafe fn mf_out(m: &mut Mf, free: &mpsc::Sender<usize>, o: &mut Out) -> Result<()> {
    let mut r = [MFT_OUTPUT_DATA_BUFFER::default()]; let mut st = 0;
    let info = m.t.GetOutputStreamInfo(0)?;
    if info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 == 0 {
        let s = MFCreateSample()?; s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1 << 22))?)?; r[0].pSample = std::mem::ManuallyDrop::new(Some(s));
    }
    let res = m.t.ProcessOutput(0, &mut r, &mut st);
    let s = std::mem::ManuallyDrop::take(&mut r[0].pSample); std::mem::ManuallyDrop::drop(&mut r[0].pEvents);
    if let Err(e) = res {
        if e.code() == MF_E_TRANSFORM_STREAM_CHANGE { let y = m.t.GetOutputAvailableType(0, 0)?; m.t.SetOutputType(0, &y, 0)?; return Ok(()) }
        return Err(e);
    }
    let s = s.ok_or_else(|| bad("encoder gave no output".into()))?;
    let (n, done, t) = m.q.pop_front().ok_or_else(|| bad("unexpected encoder output".into()))?;
    let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
    if key && o.sps.is_empty() {
        if let Ok(y) = m.t.GetOutputCurrentType(0) { let mut b = vec![0u8; 1024]; let mut k = 0; if y.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut b, Some(&mut k)).is_ok() { annexb(&b[..k as usize], &mut o.sps, &mut o.pps, &mut o.scratch); } }
    }
    let b = s.ConvertToContiguousBuffer()?; let (mut p, mut k) = (std::ptr::null_mut(), 0); b.Lock(&mut p, None, Some(&mut k))?;
    let res = o.emit(n, key, std::slice::from_raw_parts(p, k as usize), t.elapsed()); b.Unlock()?;
    if let Some(s) = done { let _ = free.send(s); } res
}

/// Everything needed to turn a desktop picture into encoder input on the GPU.
pub struct Pipe { pub g: Gpu, pub w: u32, pub h: u32, pub clean: ID3D11Texture2D, pub work: ID3D11Texture2D, pub d2d: ID2D1DeviceContext, target: ID2D1Bitmap1,
    vctx: ID3D11VideoContext, vp: ID3D11VideoProcessor, vin: [ID3D11VideoProcessorInputView; 2], vout: Vec<ID3D11VideoProcessorOutputView>, pub slots: Vec<ID3D11Texture2D> }
impl Pipe {
    pub fn new(g: Gpu, w: u32, h: u32) -> Result<Self> {
        unsafe {
            // H.264 needs even sizes.
            let (ew, eh) = (w & !1, h & !1);
            let clean = g.tex(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0, false)?;
            let work = g.tex(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0, false)?;
            let f: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None)?;
            let d2d = f.CreateDevice(&g.dev.cast::<IDXGIDevice>()?)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let bp = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW, ..Default::default() };
            let target = d2d.CreateBitmapFromDxgiSurface(&work.cast::<IDXGISurface>()?, Some(&bp))?; d2d.SetTarget(&target);
            let vdev: ID3D11VideoDevice = g.dev.cast()?; let vctx: ID3D11VideoContext = g.ctx.cast()?;
            let r = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let en = vdev.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC { InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, InputFrameRate: r, InputWidth: w, InputHeight: h, OutputFrameRate: r, OutputWidth: ew, OutputHeight: eh, Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL })?;
            let vp = vdev.CreateVideoProcessor(&en, 0)?;
            let c1: ID3D11VideoContext1 = vctx.cast()?;
            c1.VideoProcessorSetStreamColorSpace1(&vp, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709); c1.VideoProcessorSetOutputColorSpace1(&vp, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            let rc = RECT { left: 0, top: 0, right: ew as i32, bottom: eh as i32 }; vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&rc));
            let view = |t: &ID3D11Texture2D| -> Result<ID3D11VideoProcessorInputView> { let mut v = None; vdev.CreateVideoProcessorInputView(t, &en, &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { FourCC: 0, ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, ..Default::default() }, Some(&mut v))?; Ok(v.unwrap()) };
            let vin = [view(&work)?, view(&clean)?];
            let (mut slots, mut vout) = (vec![], vec![]);
            for _ in 0..SLOTS {
                let t = g.tex(ew, eh, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET.0 | if g.vendor == 0x10de { 0 } else { D3D11_BIND_VIDEO_ENCODER.0 }, false)?; let mut v = None;
                vdev.CreateVideoProcessorOutputView(&t, &en, &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() }, Some(&mut v))?;
                slots.push(t); vout.push(v.unwrap());
            }
            Ok(Pipe { g, w, h, clean, work, d2d, target, vctx, vp, vin, vout, slots })
        }
    }
    /// `clean` reads the desktop picture itself; otherwise the copy with the mouse pointer drawn on it.
    pub fn convert(&self, slot: usize, clean: bool) -> Result<()> {
        unsafe {
            let _ = &self.target;
            let mut s = D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: std::mem::ManuallyDrop::new(Some(self.vin[clean as usize].clone())), ..Default::default() };
            let r = self.vctx.VideoProcessorBlt(&self.vp, &self.vout[slot], 0, std::slice::from_ref(&s)); std::mem::ManuallyDrop::drop(&mut s.pInputSurface); r
        }
    }
    pub fn screenshot(&self, path: &std::path::Path) -> std::result::Result<(), String> {
        unsafe {
            let e = |e: Error| e.to_string();
            let s = self.g.tex(self.w, self.h, DXGI_FORMAT_B8G8R8A8_UNORM, 0, true).map_err(e)?; self.g.ctx.CopyResource(&s, &self.clean);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default(); self.g.ctx.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m)).map_err(e)?;
            let mut px = Vec::with_capacity((self.w * self.h * 3) as usize);
            for y in 0..self.h as usize { let row = std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), self.w as usize * 4); for p in row.chunks_exact(4) { px.extend([p[2], p[1], p[0]]) } }
            self.g.ctx.Unmap(&s, 0); let (w, h, path) = (self.w, self.h, path.to_owned());
            std::thread::spawn(move || { let _ = (|| -> std::io::Result<()> { let mut e = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(&path)?), w, h); e.set_color(png::ColorType::Rgb); e.set_compression(png::Compression::Fast); e.write_header()?.write_image_data(&px)?; Ok(()) })(); });
            Ok(())
        }
    }
}

#[derive(Default)]
struct Cursor { shape: Option<ID2D1Bitmap1>, x: i32, y: i32, visible: bool }
impl Cursor {
    fn update(&mut self, dup: &IDXGIOutputDuplication, d2d: &ID2D1DeviceContext, i: &DXGI_OUTDUPL_FRAME_INFO) -> Result<()> {
        if i.LastMouseUpdateTime != 0 { self.x = i.PointerPosition.Position.x; self.y = i.PointerPosition.Position.y; self.visible = i.PointerPosition.Visible.as_bool() }
        if i.PointerShapeBufferSize == 0 { return Ok(()) }
        let mut b = vec![0u8; i.PointerShapeBufferSize as usize]; let (mut n, mut s) = (0, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
        unsafe { dup.GetFramePointerShape(b.len() as u32, b.as_mut_ptr() as _, &mut n, &mut s)?; }
        let (w, pitch) = (s.Width as usize, s.Pitch as usize); let mono = s.Type == 1; let h = s.Height as usize / if mono { 2 } else { 1 };
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h { for x in 0..w {
            let o = &mut px[(y * w + x) * 4..][..4];
            if mono {
                let bit = |r: usize| b[r * pitch + x / 8] >> (7 - x % 8) & 1; let (and, xor) = (bit(y), bit(y + h));
                // "Invert the screen" pixels (the text cursor) are drawn as solid grey-white: readable on any background.
                o.copy_from_slice(&match (and, xor) { (0, 0) => [0, 0, 0, 255], (0, _) => [255; 4], (_, 0) => [0; 4], _ => [200, 200, 200, 255] });
            } else {
                let p = &b[y * pitch + x * 4..][..4];
                if s.Type == 4 { let k = p[3] == 0 || p[..3] != [0, 0, 0]; o.copy_from_slice(&if k { [p[0], p[1], p[2], 255] } else { [0; 4] }) }
                else { let a = p[3] as u32; for c in 0..3 { o[c] = (p[c] as u32 * a / 255) as u8 } o[3] = p[3] }
            }
        } }
        let bp = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, ..Default::default() };
        self.shape = Some(unsafe { d2d.CreateBitmap(D2D_SIZE_U { width: w as u32, height: h as u32 }, Some(px.as_ptr() as _), w as u32 * 4, &bp)? }); Ok(())
    }
    fn shown(&self) -> bool { self.visible && self.shape.is_some() }
    fn draw(&self, d2d: &ID2D1DeviceContext) -> Result<()> {
        let Some(s) = self.shape.as_ref().filter(|_| self.visible) else { return Ok(()) };
        unsafe {
            let z = s.GetSize(); let r = D2D_RECT_F { left: self.x as f32, top: self.y as f32, right: self.x as f32 + z.width, bottom: self.y as f32 + z.height };
            d2d.BeginDraw(); d2d.DrawBitmap(s, Some(&r), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None); d2d.EndDraw(None, None)
        }
    }
}

pub fn find_output(device: &str) -> Result<(IDXGIAdapter1, IDXGIOutput1, DXGI_OUTPUT_DESC)> {
    unsafe {
        let f: IDXGIFactory1 = CreateDXGIFactory1()?; let mut a = 0;
        while let Ok(ad) = f.EnumAdapters1(a) {
            a += 1; let mut i = 0;
            while let Ok(o) = ad.EnumOutputs(i) { i += 1; let d = o.GetDesc()?; if String::from_utf16_lossy(&d.DeviceName).trim_end_matches('\0') == device { return Ok((ad, o.cast()?, d)) } }
        }
        Err(bad(format!("{device} isn't connected")))
    }
}
pub fn list_outputs() -> Vec<Arc<Stream>> {
    let mut v = vec![];
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return v }; let mut a = 0;
        while let Ok(ad) = f.EnumAdapters1(a) {
            a += 1; let mut i = 0;
            while let Ok(o) = ad.EnumOutputs(i) {
                i += 1; let Ok(d) = o.GetDesc() else { continue }; let r = d.DesktopCoordinates; let n = String::from_utf16_lossy(&d.DeviceName).trim_end_matches('\0').to_string();
                v.push(Arc::new(Stream { id: v.len(), label: format!("Monitor {} ({}x{})", n.trim_start_matches("\\\\.\\DISPLAY"), r.right - r.left, r.bottom - r.top), device: n, rect: [r.left, r.top, r.right, r.bottom],
                    ring: Default::default(), bytes: Default::default(), stats: Default::default(), shot: Default::default(), encoder: Default::default() }));
            }
        }
    }
    v
}

/// Sleeps to a point on the clock with sub-millisecond accuracy.
struct Pacer(HANDLE);
impl Pacer {
    fn new() -> Self { unsafe { Pacer(CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).unwrap_or_default()) } }
    fn until(&self, ns: i64) { let d = ns - now_ns(); if d <= 0 { return } unsafe { if SetWaitableTimer(self.0, &(-(d / 100)), 0, None, None, false).is_ok() { WaitForSingleObject(self.0, 100); } else { std::thread::sleep(Duration::from_nanos(d as u64)) } } }
}
impl Drop for Pacer { fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } } }

/// Frames start at the next tick; every tick gets a frame, repeating the last picture when nothing new arrived.
/// A repeat sends the picture that is already converted, so a still screen costs the 3D part of the graphics card nothing.
struct Clock { next: i64, first: bool, held: Option<usize> }
impl Clock {
    fn submit(&mut self, st: &Stream, p: &Pipe, enc: &Encoder, mut fresh: bool, clean: bool) -> Result<()> {
        let now = tick_now(); let behind = now - self.next;
        if behind > 0 { st.stats.late.fetch_add(1, Relaxed); }
        // After a hitch, the missed ticks are filled with the current picture so timing stays constant. After a long stop
        // (sleep, monitor off) the last frame is simply held longer.
        if behind > 30 { st.stats.skipped.fetch_add((behind - 1) as u64, Relaxed); self.next = now }
        while self.next <= now {
            let stuck = || bad("the encoder stopped responding".into()); let t = Instant::now();
            while enc.busy.load(Relaxed) >= SLOTS { if t.elapsed() > Duration::from_millis(500) { return Err(stuck()) } std::thread::sleep(Duration::from_millis(1)) }
            let mut done = None;
            if fresh || self.held.is_none() {
                let slot = enc.free.recv_timeout(Duration::from_millis(500)).map_err(|_| stuck())?;
                p.convert(slot, clean)?; done = self.held.replace(slot); fresh = false;
            }
            enc.busy.fetch_add(1, Relaxed);
            enc.tx.as_ref().unwrap().send(Job { slot: self.held.unwrap(), n: self.next, idr: self.first || self.next % FPS == 0, done }).map_err(|_| bad("the encoder stopped".into()))?;
            self.first = false; self.next += 1;
        }
        Ok(())
    }
}

fn session(sh: &Arc<Shared>, st: &Arc<Stream>) -> Result<()> {
    unsafe {
        let (ad, out, _) = find_output(&st.device)?; let g = Gpu::new(&ad)?;
        let mut dup = Some(out.DuplicateOutput(&g.dev)?); let m = dup.as_ref().unwrap().GetDesc().ModeDesc; let (w, h) = (m.Width, m.Height);
        let p = Pipe::new(g.clone(), w, h)?; let enc = Encoder::new(sh, st, &g, w, h, &p.slots)?; let mbps = sh.cfg.read().unwrap().mbps;
        *st.encoder.lock().unwrap() = format!("{} on {}", enc.kind, g.name);
        log(format!("{}: capturing {w}x{h}@{} with {} on {}", st.label, m.RefreshRate.Numerator / m.RefreshRate.Denominator.max(1), enc.kind, g.name));
        let pace = Pacer::new(); let mut cur = Cursor::default(); let mut clk = Clock { next: tick_now() + 1, first: true, held: None }; let mut retry = Instant::now(); let mut dirty = true;
        while !sh.quit.load(Relaxed) {
            pace.until(tick_ns(clk.next));
            if enc.dead.load(Relaxed) { return Err(bad("the encoder stopped".into())) }
            if sh.cfg.read().unwrap().mbps != mbps { return Ok(()) }
            if dup.is_none() && retry.elapsed() > Duration::from_millis(50) {
                retry = Instant::now();
                match out.DuplicateOutput(&g.dev) {
                    Ok(d) => { let n = d.GetDesc().ModeDesc; if (n.Width, n.Height) != (w, h) { log(format!("{}: resolution changed", st.label)); return Ok(()) } dup = Some(d); }
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST || e.code() == E_ACCESSDENIED || e.code() == DXGI_ERROR_SESSION_DISCONNECTED => {}
                    Err(e) => return Err(e),
                }
            }
            if let Some(d) = &dup {
                let (mut i, mut r) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
                match d.AcquireNextFrame(0, &mut i, &mut r) {
                    Ok(()) => {
                        if i.LastPresentTime != 0 { if let Some(r) = &r { g.ctx.CopyResource(&p.clean, &r.cast::<ID3D11Texture2D>()?); } }
                        let c = cur.update(d, &p.d2d, &i); drop(r); let rel = d.ReleaseFrame(); c?; dirty = true;
                        if rel.is_err() { dup = None }
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                    // Fullscreen switches, UAC prompts and alt-tab land here. The encoder keeps running, so the buffer survives.
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST || e.code() == DXGI_ERROR_INVALID_CALL => { dup = None; st.stats.relinks.fetch_add(1, Relaxed); }
                    Err(e) => return Err(e),
                }
            }
            // With replay off and nothing recording there is nothing to encode, so the graphics card is left alone.
            if !sh.cfg.read().unwrap().replay && sh.rec.lock().unwrap().as_ref().is_none_or(|r| r.stream != st.id) {
                if let Some(f) = st.shot.lock().unwrap().take() { if let Err(e) = p.screenshot(&f) { log(format!("screenshot failed: {e}")) } }
                if !st.ring.lock().unwrap().is_empty() { st.ring.lock().unwrap().clear(); st.bytes.store(0, Relaxed); }
                st.stats.last_ns.store(now_ns(), Relaxed); dirty = true; clk.next = tick_now() + 1; clk.first = true; continue;
            }
            // Games hide the pointer; then the desktop picture goes straight to the encoder without another full copy.
            let ptr = cur.shown(); if !dirty { st.stats.repeats.fetch_add(1, Relaxed); } else if ptr { g.ctx.CopyResource(&p.work, &p.clean); cur.draw(&p.d2d)?; }
            if let Some(f) = st.shot.lock().unwrap().take() { if let Err(e) = p.screenshot(&f) { log(format!("screenshot failed: {e}")) } }
            clk.submit(st, &p, &enc, dirty, !ptr)?; dirty = false;
        }
        Ok(())
    }
}

pub fn start(sh: Arc<Shared>, st: Arc<Stream>) {
    std::thread::Builder::new().name("capture".into()).spawn(move || {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL); }
        let mut last = String::new();
        while !sh.quit.load(Relaxed) {
            if let Err(e) = session(&sh, &st) { let m = format!("{}: capture restarting: {e}", st.label); if m != last { log(&m); last = m } std::thread::sleep(Duration::from_millis(300)); } else { last.clear() }
        }
    }).unwrap();
}

/// Runs the real conversion, encoder, buffer and writer on made-up pictures, so it can be tested without a screen.
pub fn synthetic(sh: &Arc<Shared>, st: &Arc<Stream>, adapter: &IDXGIAdapter1, w: u32, h: u32, secs: i64) -> Result<String> {
    unsafe {
        let g = Gpu::new(adapter)?; let p = Pipe::new(g.clone(), w, h)?; let enc = Encoder::new(sh, st, &g, w, h, &p.slots)?;
        let br = p.d2d.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
        let pace = Pacer::new(); let start = tick_now() + 1; let mut clk = Clock { next: start, first: true, held: None };
        while clk.next < start + secs * FPS && !enc.dead.load(Relaxed) {
            pace.until(tick_ns(clk.next)); let t = (clk.next - start) as f32;
            // The picture stands still from second 4 to 6, which exercises the repeat path.
            if (4 * FPS..6 * FPS).contains(&(clk.next - start)) { clk.submit(st, &p, &enc, false, false)?; continue }
            p.d2d.BeginDraw(); p.d2d.Clear(Some(&D2D1_COLOR_F { r: 0.1, g: 0.1, b: 0.12, a: 1.0 }));
            for k in 0..400 { let q = k as f32; let x = (q * 97.0 + t * (3.0 + q % 7.0)) % w as f32; let y = (q * 53.0 + t * (1.0 + q % 5.0)) % h as f32;
                br.SetColor(&D2D1_COLOR_F { r: q % 9.0 / 9.0, g: q % 5.0 / 5.0, b: q % 13.0 / 13.0, a: 1.0 }); p.d2d.FillRectangle(&D2D_RECT_F { left: x, top: y, right: x + 60.0, bottom: y + 40.0 }, &br); }
            // A bar that crosses the picture once per second makes timing visible in the file.
            let x = (clk.next % FPS) as f32 / FPS as f32 * w as f32; br.SetColor(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }); p.d2d.FillRectangle(&D2D_RECT_F { left: x, top: 0.0, right: x + 20.0, bottom: h as f32 }, &br);
            p.d2d.EndDraw(None, None)?; clk.submit(st, &p, &enc, true, false)?;
        }
        Ok(format!("{} on {}", enc.kind, g.name))
    }
}

/// The live loop's work without a screen: a game picture that changes every frame, or a still desktop. `old` does what
/// alpha 1 did (a second full copy, and converting repeats again), so both can be measured under the same load.
pub fn bench(sh: &Arc<Shared>, st: &Arc<Stream>, adapter: &IDXGIAdapter1, w: u32, h: u32, secs: i64, still: bool, old: bool) -> Result<()> {
    unsafe {
        let g = Gpu::new(adapter)?; let p = Pipe::new(g.clone(), w, h)?; let enc = Encoder::new(sh, st, &g, w, h, &p.slots)?;
        let mut pics = vec![]; let mut x = 1u32;
        for _ in 0..4 {
            let mut px = vec![0u8; (w * h * 4) as usize];
            for (i, c) in px.chunks_exact_mut(4).enumerate() { let (cx, cy) = (i as u32 % w / 24, i as u32 / w / 24); if i as u32 % 24 == 0 { x ^= x << 13; x ^= x >> 17; x ^= x << 5 } let v = (cx * 7 + cy * 13 + x % 24) as u8; c.copy_from_slice(&[v, v / 2 + 40, 200 - v / 2, 255]) }
            let t = g.tex(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_SHADER_RESOURCE.0, false)?; g.ctx.UpdateSubresource(&t, 0, None, px.as_ptr() as _, w * 4, 0); pics.push(t);
        }
        let pace = Pacer::new(); let start = tick_now() + 1; let mut clk = Clock { next: start, first: true, held: None };
        while clk.next < start + secs * FPS && !enc.dead.load(Relaxed) {
            pace.until(tick_ns(clk.next)); let new = !still || clk.next == start;
            if new { g.ctx.CopyResource(&p.clean, &pics[(clk.next % 4) as usize]); if old { g.ctx.CopyResource(&p.work, &p.clean) } }
            clk.submit(st, &p, &enc, new || old, !old)?;
        }
        Ok(())
    }
}
