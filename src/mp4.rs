//! MP4 writing. Clips get their index first, so they stream; recordings are fragmented while they run and get a
//! normal index appended when they stop, so a crash or power cut only loses the last second.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const VTS: u32 = 15360; // video ticks per second: 256 per frame at 60 fps
pub const ATS: u32 = 48000;

#[derive(Clone, PartialEq, Debug)]
pub struct VideoHeader { pub w: u32, pub h: u32, pub sps: Vec<u8>, pub pps: Vec<u8> }

pub enum Kind { Video(VideoHeader), Audio(&'static str) }

pub struct Track {
    pub kind: Kind, pub sizes: Vec<u32>, pub durs: Vec<u32>, pub offs: Vec<u64>, pub keys: Vec<bool>,
    /// Media units hidden at the start, so audio that begins a little early still lines up.
    pub skip: u32,
}
impl Track {
    pub fn new(kind: Kind, skip: u32) -> Self { Track { kind, sizes: vec![], durs: vec![], offs: vec![], keys: vec![], skip } }
    fn ts(&self) -> u32 { if matches!(self.kind, Kind::Video(_)) { VTS } else { ATS } }
    fn dur(&self) -> u64 { self.durs.iter().map(|d| *d as u64).sum() }
}

fn bx(t: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let n: usize = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut v = Vec::with_capacity(n);
    v.extend((n as u32).to_be_bytes()); v.extend(t);
    for p in parts { v.extend(*p) }
    v
}
fn u32s(v: &[u32]) -> Vec<u8> { v.iter().flat_map(|x| x.to_be_bytes()).collect() }
fn cat(v: Vec<Vec<u8>>) -> Vec<u8> { v.concat() }
const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

fn stsd(k: &Kind) -> Vec<u8> {
    let entry = match k {
        Kind::Video(h) => {
            let mut a = vec![1, h.sps[1], h.sps[2], h.sps[3], 0xff, 0xe1];
            a.extend((h.sps.len() as u16).to_be_bytes()); a.extend(&h.sps); a.push(1);
            a.extend((h.pps.len() as u16).to_be_bytes()); a.extend(&h.pps);
            if matches!(h.sps[1], 100 | 110 | 122 | 244) { a.extend([0xfd, 0xf8, 0xf8, 0]) }
            let mut b = vec![0u8; 78];
            b[7] = 1; b[24..26].copy_from_slice(&(h.w as u16).to_be_bytes()); b[26..28].copy_from_slice(&(h.h as u16).to_be_bytes());
            b[29] = 0x48; b[33] = 0x48; b[41] = 1; b[75] = 0x18; b[76] = 0xff; b[77] = 0xff;
            bx(b"avc1", &[&b, &bx(b"avcC", &[&a]), &bx(b"colr", &[b"nclx", &[0, 1, 0, 1, 0, 1, 0]])])
        }
        Kind::Audio(_) => {
            let mut b = vec![0u8; 28];
            b[7] = 1; b[17] = 2; b[19] = 16; b[24..26].copy_from_slice(&48000u16.to_be_bytes());
            let mut e = vec![0, 0, 0, 0, 3, 25, 0, 1, 0, 4, 17, 0x40, 0x15, 0, 0x18, 0];
            e.extend(u32s(&[192000, 192000])); e.extend([5, 2, 0x11, 0x90, 6, 1, 2]);
            bx(b"mp4a", &[&b, &bx(b"esds", &[&e])])
        }
    };
    bx(b"stsd", &[&u32s(&[0, 1]), &entry])
}

fn trak(id: u32, t: &Track, first_audio: bool) -> Vec<u8> {
    let video = matches!(t.kind, Kind::Video(_));
    let shown = t.dur().saturating_sub(t.skip as u64) * 1000 / t.ts() as u64;
    let (w, h) = if let Kind::Video(v) = &t.kind { (v.w << 16, v.h << 16) } else { (0, 0) };
    // Only the first audio track is enabled: the full mix. The others are there for editing.
    let flags = if video || first_audio { 3 } else { 2 };
    let mut tk = u32s(&[flags, 0, 0, id, 0, shown as u32, 0, 0, if video { 0 } else { 1 }, if video { 0 } else { 0x0100_0000 }]);
    tk.extend(u32s(&MATRIX)); tk.extend(u32s(&[w, h]));
    let mut stts: Vec<u32> = vec![];
    for d in &t.durs { let n = stts.len(); if n >= 2 && stts[n - 1] == *d { stts[n - 2] += 1 } else { stts.extend([1, *d]) } }
    let mut stbl = vec![stsd(&t.kind), bx(b"stts", &[&u32s(&[0, stts.len() as u32 / 2]), &u32s(&stts)])];
    if video && !t.keys.is_empty() {
        let k: Vec<u32> = t.keys.iter().enumerate().filter(|x| *x.1).map(|x| x.0 as u32 + 1).collect();
        stbl.push(bx(b"stss", &[&u32s(&[0, k.len() as u32]), &u32s(&k)]));
    }
    stbl.push(if t.sizes.is_empty() { bx(b"stsc", &[&u32s(&[0, 0])]) } else { bx(b"stsc", &[&u32s(&[0, 1, 1, 1, 1])]) });
    stbl.push(bx(b"stsz", &[&u32s(&[0, 0, t.sizes.len() as u32]), &u32s(&t.sizes)]));
    let co: Vec<u8> = t.offs.iter().flat_map(|o| o.to_be_bytes()).collect();
    stbl.push(bx(b"co64", &[&u32s(&[0, t.offs.len() as u32]), &co]));
    let dref = bx(b"dref", &[&u32s(&[0, 1]), &bx(b"url ", &[&u32s(&[1])])]);
    let head = if video { bx(b"vmhd", &[&u32s(&[1, 0, 0])]) } else { bx(b"smhd", &[&u32s(&[0, 0])]) };
    let name: &[u8] = match &t.kind { Kind::Video(_) => b"Video\0", Kind::Audio(n) => n.as_bytes() };
    let hdlr = bx(b"hdlr", &[&u32s(&[0, 0]), if video { b"vide" } else { b"soun" }, &[0; 12], name, &[0]]);
    let mdhd = bx(b"mdhd", &[&[1, 0, 0, 0], &[0; 16], &t.ts().to_be_bytes(), &t.dur().to_be_bytes(), &[0x55, 0xc4, 0, 0]]);
    let mdia = bx(b"mdia", &[&mdhd, &hdlr, &bx(b"minf", &[&head, &bx(b"dinf", &[&dref]), &bx(b"stbl", &[&cat(stbl)])])]);
    let edts = bx(b"edts", &[&bx(b"elst", &[&u32s(&[0, 1, shown as u32, t.skip, 0x10000])])]);
    bx(b"trak", &[&bx(b"tkhd", &[&tk]), &edts, &mdia])
}

fn moov(tracks: &[Track], fragmented: bool) -> Vec<u8> {
    let ms = tracks.iter().map(|t| t.dur() * 1000 / t.ts() as u64).max().unwrap_or(0) as u32;
    let mut mv = u32s(&[0, 0, 0, 1000, ms, 0x10000, 0x0100_0000, 0, 0]);
    mv.extend(u32s(&MATRIX)); mv.extend([0; 24]); mv.extend(u32s(&[tracks.len() as u32 + 1]));
    let mut p = vec![bx(b"mvhd", &[&mv])];
    for (i, t) in tracks.iter().enumerate() { p.push(trak(i as u32 + 1, t, i == 1)) }
    if fragmented {
        let tx: Vec<_> = (0..tracks.len()).map(|i| bx(b"trex", &[&u32s(&[0, i as u32 + 1, 1, 0, 0, 0])])).collect();
        p.push(bx(b"mvex", &[&cat(tx)]));
    }
    bx(b"moov", &[&cat(p)])
}
fn ftyp() -> Vec<u8> { bx(b"ftyp", &[b"isom", &512u32.to_be_bytes(), b"isomiso6avc1mp41"]) }

/// One encoded sample on its way into a file.
pub struct Sample<'a> { pub track: usize, pub dur: u32, pub key: bool, pub data: &'a [u8] }

/// Writes a finished clip, then reads every sample back from the file and compares it with what is in memory.
pub fn write_clip(path: &Path, mut tracks: Vec<Track>, samples: &[Sample]) -> io::Result<()> {
    let mut pos = 0u64;
    for s in samples {
        let t = &mut tracks[s.track];
        t.sizes.push(s.data.len() as u32); t.durs.push(s.dur); t.keys.push(s.key); t.offs.push(pos);
        pos += s.data.len() as u64;
    }
    let base = (ftyp().len() + moov(&tracks, false).len() + 16) as u64;
    for t in &mut tracks { for o in &mut t.offs { *o += base } }
    let mut f = io::BufWriter::with_capacity(8 << 20, File::create(path)?);
    f.write_all(&ftyp())?; f.write_all(&moov(&tracks, false))?;
    f.write_all(&1u32.to_be_bytes())?; f.write_all(b"mdat")?; f.write_all(&(pos + 16).to_be_bytes())?;
    for s in samples { f.write_all(s.data)? }
    f.flush()?;
    drop(f);
    let mut r = io::BufReader::with_capacity(8 << 20, File::open(path)?);
    r.seek(SeekFrom::Start(base))?;
    let mut buf = vec![];
    for (i, s) in samples.iter().enumerate() {
        buf.resize(s.data.len(), 0); r.read_exact(&mut buf)?;
        if buf != s.data || (s.track == 0 && !nal_ok(&buf)) { return Err(io::Error::other(format!("sample {i} is damaged on disk"))) }
    }
    if r.read(&mut [0])? != 0 { return Err(io::Error::other("unexpected data after the clip")) }
    Ok(())
}

/// True when the length-prefixed H.264 units add up exactly. ShadowPlay's damaged clips fail this.
pub fn nal_ok(d: &[u8]) -> bool {
    let mut o = 0;
    while o + 5 <= d.len() {
        let n = u32::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]) as usize;
        if n == 0 || d[o + 4] & 0x80 != 0 { return false }
        o += 4 + n;
    }
    o == d.len() && o > 0
}

/// Splits an Annex B access unit into length-prefixed units, pulling out the parameter sets.
pub fn annexb(d: &[u8], sps: &mut Vec<u8>, pps: &mut Vec<u8>, out: &mut Vec<u8>) {
    out.clear(); out.reserve(d.len() + 16);
    let mut starts = vec![]; let mut i = 0;
    while i + 3 <= d.len() {
        if d[i + 2] > 1 { i += 3 } else if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 { starts.push(i + 3); i += 3 } else { i += 1 }
    }
    for (k, &s) in starts.iter().enumerate() {
        let mut e = if k + 1 < starts.len() { starts[k + 1] - 3 } else { d.len() };
        while e > s && d[e - 1] == 0 { e -= 1 }
        if e <= s { continue }
        let n = &d[s..e];
        match n[0] & 31 { 7 => *sps = n.to_vec(), 8 => *pps = n.to_vec(), 9 | 12 => {}, _ => { out.extend((n.len() as u32).to_be_bytes()); out.extend(n) } }
    }
}

pub struct Recorder { f: File, pos: u64, seq: u32, tracks: Vec<Track>, base: Vec<u64>, pend: Vec<(usize, u32, bool, Vec<u8>)> }
impl Recorder {
    pub fn create(path: &Path, tracks: Vec<Track>) -> io::Result<Self> {
        let mut f = File::create(path)?;
        let head = cat(vec![ftyp(), bx(b"free", &[&[0; 8]]), moov(&tracks, true)]);
        f.write_all(&head)?;
        let base = vec![0; tracks.len()];
        Ok(Recorder { f, pos: head.len() as u64, seq: 0, tracks, base, pend: vec![] })
    }
    pub fn push(&mut self, track: usize, dur: u32, key: bool, data: &[u8]) -> io::Result<()> {
        if track == 0 && key && self.pend.iter().any(|p| p.0 == 0) { self.fragment()? }
        self.pend.push((track, dur, key, data.to_vec()));
        Ok(())
    }
    fn fragment(&mut self) -> io::Result<()> {
        if self.pend.is_empty() { return Ok(()) }
        self.seq += 1;
        self.pend.sort_by_key(|p| p.0);
        let build = |mdat_at: u32| -> Vec<u8> {
            let mut parts = vec![bx(b"mfhd", &[&u32s(&[0, self.seq])])]; let mut off = mdat_at;
            for t in 0..self.tracks.len() {
                let s: Vec<_> = self.pend.iter().filter(|p| p.0 == t).collect();
                if s.is_empty() { continue }
                let mut tr = u32s(&[0x701, s.len() as u32, off]);
                for p in &s { tr.extend(u32s(&[p.1, p.3.len() as u32, if p.2 { 0x0200_0000 } else { 0x0101_0000 }])); off += p.3.len() as u32 }
                parts.push(bx(b"traf", &[&bx(b"tfhd", &[&u32s(&[0x020000, t as u32 + 1])]), &bx(b"tfdt", &[&[1, 0, 0, 0], &self.base[t].to_be_bytes()]), &bx(b"trun", &[&tr])]));
            }
            bx(b"moof", &[&cat(parts)])
        };
        let n = build(0).len() as u32;
        let mut out = build(n + 8);
        let body: usize = self.pend.iter().map(|p| p.3.len()).sum();
        out.extend((body as u32 + 8).to_be_bytes()); out.extend(b"mdat");
        for (t, dur, key, data) in std::mem::take(&mut self.pend) {
            let k = &mut self.tracks[t];
            k.offs.push(self.pos + out.len() as u64); k.sizes.push(data.len() as u32); k.durs.push(dur); k.keys.push(key);
            self.base[t] += dur as u64; out.extend(data);
        }
        self.f.write_all(&out)?; self.pos += out.len() as u64;
        Ok(())
    }
    /// Appends the normal index and hides the fragments inside one big mdat, so every player and editor accepts the file.
    pub fn finish(mut self) -> io::Result<()> {
        self.fragment()?;
        self.f.write_all(&moov(&self.tracks, false))?; self.f.sync_data()?;
        let at = ftyp().len() as u64;
        let mut h = u32s(&[1]); h.extend(b"mdat"); h.extend((self.pos - at).to_be_bytes());
        self.f.seek(SeekFrom::Start(at))?; self.f.write_all(&h)?; self.f.sync_all()
    }
}
