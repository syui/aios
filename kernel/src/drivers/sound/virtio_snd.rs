// virtio-sound: 仮想機械の音 (Linux の sound/virtio)。口は sound.rs の ALSA のカードに置く。
// 書かれたところから 1 ページずつ (ヘッダー + 音 + 返事) 装置の txq に渡す。装置は鳴らし終わったものを返してくるので
// (割り込み)、そこまでを「鳴った」(played) とする。形は S16 / S32 / FLOAT のリトルエンディアン、1 か 2 チャンネルだけ
use crate::cell::Bkl;
use crate::kalloc;
use crate::memlayout::{v2p, PGSIZE};
use crate::sound::{self, Caps, Config};
use crate::virtio::{self, Mmio, Queue, DESC_NEXT, DESC_WRITE};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

const DEVICE_SND: u32 = 25;
const CTRLQ: u32 = 0;
const TXQ: u32 = 2;

// 制御の要求 (virtio_snd_hdr の code) と返事
const R_PCM_INFO: u32 = 0x0100;
const R_PCM_SET_PARAMS: u32 = 0x0101;
const R_PCM_PREPARE: u32 = 0x0102;
const R_PCM_RELEASE: u32 = 0x0103;
const R_PCM_START: u32 = 0x0104;
const R_PCM_STOP: u32 = 0x0105;
const S_OK: u32 = 0x8000;
const D_OUTPUT: u8 = 0;

/// 音の形: (ALSA の番号, virtio の番号)
const FORMATS: [(u32, u8); 3] = [(sound::S16_LE, 5), (sound::S32_LE, 17), (sound::FLOAT_LE, 19)];
/// virtio のレートの番号 → Hz
const RATES: [u32; 14] = [5512, 8000, 11025, 16000, 22050, 32000, 44100, 48000, 64000, 88200, 96000, 176400, 192000, 384000];

/// リングバッファの最大 (バイト)
const MAX_BUFFER: u32 = 512 * 1024;
/// 装置へ一度に渡す大きさ (1 ページ)
const CHUNK: usize = PGSIZE;
/// 周期の最短 (µs) [quirk sound-min-period]。カーネルの tick も QEMU が音を取りにくる間隔も 10 ms なので、それより短い周期は
/// 間に合わない。cpal は alsa-lib の選ぶ周期 (短いほう) の 2 倍をバッファにするので、ここで止めないと
/// 5 ms の周期と 10 ms のバッファになり、10 ms ごとにアンダーランする
const MIN_PERIOD_US: u64 = 20_000;

struct Snd {
    mmio: Mmio,
    ctrl: Queue,
    tx: Queue,
    /// 制御の要求と返事に使うページ
    req: *mut u8,
    resp: *mut u8,
    /// txq の塊ごとのヘッダー (4 バイト) と返事 (8 バイト) を置くページ
    hdrs: *mut u8,
    stream: u32,
    formats: u64,
    rates: u64,
    channels: (u32, u32),
    /// sound.rs のカード
    card: usize,
    ring: Vec<*mut u8>,
    frame_bytes: usize,
    buffer: u64,
    /// 装置へ渡したところまで (はじめからのフレーム数)
    sent: u64,
    /// 渡している塊の (先頭の記述子, フレーム数)。返ってくる順に
    inflight: VecDeque<(u16, u64)>,
    /// 空いている記述子の組 (3 つずつ) の番号
    free_slots: Vec<u16>,
    /// START した
    on: bool,
}

static SND: Bkl<Option<Snd>> = Bkl::new(None);

#[track_caller]
fn get() -> &'static mut Snd {
    SND.get().as_mut().expect("virtio-snd is there")
}

impl Snd {
    /// 制御の要求を送って、返事 (resp_len バイト) の状態を返す
    fn cmd(&mut self, req: &[u8], resp_len: usize) -> u32 {
        unsafe {
            core::ptr::copy_nonoverlapping(req.as_ptr(), self.req, req.len());
            core::ptr::write_bytes(self.resp, 0, resp_len);
        }
        *self.ctrl.desc(0) = virtio::Desc { addr: v2p(self.req as usize) as u64, len: req.len() as u32, flags: DESC_NEXT, next: 1 };
        *self.ctrl.desc(1) = virtio::Desc { addr: v2p(self.resp as usize) as u64, len: resp_len as u32, flags: DESC_WRITE, next: 0 };
        self.ctrl.push(0);
        self.ctrl.notify(&self.mmio);
        while self.ctrl.pop_used().is_none() {
            core::hint::spin_loop();
        }
        u32::from_le_bytes(unsafe { core::slice::from_raw_parts(self.resp, 4) }.try_into().unwrap())
    }

    fn simple(&mut self, code: u32) -> Result<(), i64> {
        let mut r = [0u8; 8];
        r[0..4].copy_from_slice(&code.to_le_bytes());
        r[4..8].copy_from_slice(&self.stream.to_le_bytes());
        if self.cmd(&r, 4) == S_OK { Ok(()) } else { Err(crate::why::inval()) }
    }

    /// 返ってきた塊のフレーム数
    fn reap(&mut self) -> u64 {
        let mut n = 0;
        while let Some((head, _)) = self.tx.pop_used() {
            if let Some(i) = self.inflight.iter().position(|&(h, _)| h == head) {
                n += self.inflight.remove(i).unwrap().1;
                self.free_slots.push(head / 3);
            }
        }
        n
    }

    /// 渡したままのものが返るのを待つ (STOP の後、装置は残りを返す)
    fn settle(&mut self) {
        for _ in 0..1_000_000 {
            self.reap();
            if self.inflight.is_empty() {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

/// 再生の口 (sound.rs の Output)
struct Out;

impl sound::Output for Out {
    fn caps(&mut self) -> Caps {
        let s = get();
        let quirk = !crate::parts::off(crate::parts::Part::SoundMinPeriod);
        Caps {
            formats: FORMATS.iter().filter(|&&(_, v)| s.formats & 1 << v != 0).fold(0, |m, &(a, _)| m | 1 << a),
            rates: RATES.iter().enumerate().filter(|&(i, _)| s.rates & 1 << i != 0).map(|(_, &r)| r).collect(),
            channels: s.channels,
            msbits: 32,
            max_buffer: MAX_BUFFER,
            min_period: 64,
            // 周期は 3 つから: 起こされてから書くまでの余裕を 2 周期 (40 ms) にする。2 つだと 1 周期 (20 ms) しかなく、
            // ビルドなどで CPU がふさがっているとアンダーランする (cpal はバッファを周期の 2 倍に頼むので、3 倍になる)
            periods: (3, 1024),
            min_period_us: if quirk { MIN_PERIOD_US } else { 0 },
            step: 1,
            whole: false,
        }
    }

    fn setup(&mut self, c: &Config, pages: &[*mut u8]) -> Result<(), i64> {
        let s = get();
        let bytes = c.buffer as usize * c.frame_bytes;
        // SET_PARAMS { hdr, stream_id, buffer_bytes, period_bytes, features, channels, format, rate, pad }
        let rate = RATES.iter().position(|&r| r == c.rate).ok_or_else(|| crate::why::inval())? as u8;
        let format = FORMATS.iter().find(|f| f.0 == c.format).ok_or_else(|| crate::why::inval())?.1;
        let mut q = Vec::new();
        for v in [R_PCM_SET_PARAMS, s.stream, bytes as u32, CHUNK.min(bytes) as u32, 0] {
            q.extend_from_slice(&v.to_le_bytes());
        }
        q.extend_from_slice(&[c.channels as u8, format, rate, 0]);
        if s.cmd(&q, 4) != S_OK {
            return Err(crate::why::inval());
        }
        (s.ring, s.frame_bytes, s.buffer) = (pages.to_vec(), c.frame_bytes, c.buffer);
        Ok(())
    }

    fn free(&mut self) {
        let s = get();
        let _ = s.simple(R_PCM_RELEASE);
        s.settle();
        s.ring = Vec::new();
    }

    fn prepare(&mut self) -> Result<(), i64> {
        let s = get();
        s.settle();
        s.sent = 0;
        s.inflight.clear();
        s.free_slots = (0..(s.tx.size / 3) as u16).rev().collect();
        s.simple(R_PCM_PREPARE)
    }

    fn start(&mut self) -> Result<(), i64> {
        get().on = true;
        get().simple(R_PCM_START)
    }

    fn stop(&mut self) {
        get().on = false;
        let _ = get().simple(R_PCM_STOP);
    }

    fn played(&mut self, _irq: bool) -> u64 {
        get().reap()
    }

    /// まだ渡していない書かれた音を、空いている記述子のあるだけ装置へ渡す
    fn push(&mut self, end: u64) {
        let s = get();
        let total = s.buffer as usize * s.frame_bytes;
        let mut sent = false;
        while s.sent < end {
            let Some(slot) = s.free_slots.pop() else { break };
            let pos = (s.sent % s.buffer) as usize * s.frame_bytes;
            // ページの終わりかバッファの終わりか、書かれたところまで
            let left = (end - s.sent) as usize * s.frame_bytes;
            let n = left.min(CHUNK - pos % PGSIZE).min(total - pos);
            let frames = (n / s.frame_bytes) as u64;
            let d = slot as usize * 3;
            let hdr = unsafe { s.hdrs.add(slot as usize * 16) };
            unsafe { core::ptr::copy_nonoverlapping(s.stream.to_le_bytes().as_ptr(), hdr, 4) };
            let data = unsafe { s.ring[pos / PGSIZE].add(pos % PGSIZE) };
            *s.tx.desc(d) = virtio::Desc { addr: v2p(hdr as usize) as u64, len: 4, flags: DESC_NEXT, next: (d + 1) as u16 };
            *s.tx.desc(d + 1) = virtio::Desc { addr: v2p(data as usize) as u64, len: n as u32, flags: DESC_NEXT, next: (d + 2) as u16 };
            *s.tx.desc(d + 2) = virtio::Desc { addr: v2p(hdr as usize + 8) as u64, len: 8, flags: DESC_WRITE, next: 0 };
            s.tx.push(d as u16);
            s.inflight.push_back((d as u16, frames));
            s.sent += frames;
            sent = true;
        }
        if sent {
            s.tx.notify(&s.mmio);
        }
    }

    fn debug(&mut self) -> alloc::string::String {
        alloc::format!("in flight   : {}\n", get().inflight.len())
    }
}

/// 見つかったら用意して true
pub fn init() -> bool {
    let Some((mmio, _)) = virtio::probe(DEVICE_SND, 0) else { return false };
    let Some(ctrl) = Queue::new(&mmio, CTRLQ, 64) else { return false };
    let Some(_ev) = Queue::new(&mmio, 1, 64) else { return false };
    let tx = [256, 128, 64].iter().find_map(|&n| Queue::new(&mmio, TXQ, n));
    let Some(tx) = tx else { return false };
    let Some(_rx) = Queue::new(&mmio, 3, 64) else { return false };
    virtio::ready(&mmio);
    let (Some(req), Some(resp), Some(hdrs)) = (kalloc::alloc(), kalloc::alloc(), kalloc::alloc()) else { return false };
    // config: jacks, streams, chmaps (u32)
    let streams = mmio.config64(4) as u32;
    let mut s = Snd {
        mmio,
        ctrl,
        tx,
        req,
        resp,
        hdrs,
        stream: u32::MAX,
        formats: 0,
        rates: 0,
        channels: (0, 0),
        card: 0,
        ring: Vec::new(),
        frame_bytes: 1,
        buffer: 1,
        sent: 0,
        inflight: VecDeque::new(),
        free_slots: Vec::new(),
        on: false,
    };
    // PCM_INFO: hdr, start_id, count, size → hdr + virtio_snd_pcm_info (32 バイト) × count
    let count = streams.min(64);
    let mut q = Vec::new();
    for v in [R_PCM_INFO, 0, count, 32] {
        q.extend_from_slice(&v.to_le_bytes());
    }
    if s.cmd(&q, 4 + 32 * count as usize) != S_OK {
        println!("virtio-snd: cannot read the streams");
        return false;
    }
    let all = unsafe { core::slice::from_raw_parts(s.resp.add(4), 32 * count as usize) };
    if let Some((i, info)) = all.chunks(32).enumerate().find(|(_, info)| info[24] == D_OUTPUT) {
        let u64_at = |o: usize| u64::from_le_bytes(info[o..o + 8].try_into().unwrap());
        s.stream = i as u32;
        s.formats = u64_at(8);
        s.rates = u64_at(16);
        s.channels = (info[25] as u32, info[26] as u32);
    }
    let ok_formats = FORMATS.iter().any(|&(_, v)| s.formats & 1 << v != 0);
    if s.stream == u32::MAX || !ok_formats || s.rates == 0 || s.channels.0 > 2 {
        println!("virtio-snd: no output stream we can use ({} streams)", streams);
        return false;
    }
    let rates: Vec<u32> = (0..RATES.len()).filter(|&i| s.rates & 1 << i != 0).map(|i| RATES[i]).collect();
    println!("virtio-snd: output stream {}, {}-{} channels, {:?} Hz", s.stream, s.channels.0, s.channels.1.min(2), rates);
    s.card = sound::add_card("VirtIOSound", "virtio-snd", "VirtIO SoundCard".into(), "VirtIO SoundCard at virtio-mmio".into(), "virtio-snd".into(), "".into());
    let card = s.card;
    let irq = s.mmio.irq;
    *SND.get() = Some(s);
    sound::add_pcm(card, 0, "virtio-snd", "virtio sound", Box::new(Out));
    crate::irqact::request(irq, |id| {
        let Some(s) = SND.get().as_mut() else { return };
        if s.mmio.irq == id {
            s.mmio.ack();
            if s.on || !s.inflight.is_empty() {
                sound::elapsed(s.card, 0);
            }
        }
    });
    true
}
