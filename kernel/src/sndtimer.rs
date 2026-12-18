// 音の時計 /dev/snd/timer (Linux の sound/core/timer.c と pcm_timer.c): 再生の口の周期が終わるたびに数える時計 (class PCM)。
// alsa-lib の dmix は、口を開いた人みながこれを poll で待つ (口そのものは、はじめに開いた人が止めずに回しつづける)。
// 読めるものは TREAD なら struct snd_timer_tread (32 バイト: できごと、時刻、数)、そうでなければ struct snd_timer_read
// (8 バイト)。まとめの時計 (system、hrtimer) はない
use crate::cell::Bkl;
use crate::proc;
use crate::sound;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

const EAGAIN: i64 = 11;
const EFAULT: i64 = 14;
const EBUSY: i64 = 16;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const EBADFD: i64 = 77;

/// SNDRV_TIMER_CLASS_PCM
const CLASS_PCM: i32 = 3;

// できごと (SNDRV_TIMER_EVENT_*)
const E_RESOLUTION: u32 = 0;
const E_TICK: u32 = 1;
const E_START: u32 = 2;
const E_STOP: u32 = 3;
const E_CONTINUE: u32 = 4;
const E_PAUSE: u32 = 5;
const E_EARLY: u32 = 6;
pub const MSTART: u32 = 12;
pub const MSTOP: u32 = 13;

#[derive(Clone, Copy)]
struct Event {
    event: u32,
    ns: u64,
    val: u32,
}

struct User {
    tread: bool,
    /// えらんだ口 (カード, 装置)
    sel: Option<(usize, u32)>,
    running: bool,
    paused: bool,
    /// 何周期ごとか、あと何周期か、くり返すか
    ticks: u32,
    left: u32,
    auto: bool,
    filter: u32,
    queue: VecDeque<Event>,
    queue_size: usize,
    overrun: u32,
    lost: u32,
    last_ns: u64,
    resolution: u64,
}

static USERS: Bkl<BTreeMap<u64, User>> = Bkl::new(BTreeMap::new());
static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// 待つときの印
fn key() -> usize {
    &USERS as *const _ as usize
}

fn wake() {
    proc::wakeup(key());
    proc::poll_wake(key());
}

impl User {
    fn push(&mut self, e: Event) {
        if self.queue.len() >= self.queue_size {
            self.overrun += 1;
        } else {
            self.queue.push_back(e);
        }
    }

    /// 頼んだできごとなら入れる (TREAD だけ: Linux の snd_timer_user_ccallback)
    fn event(&mut self, event: u32, val: u64) -> bool {
        if matches!(event, E_START..=E_PAUSE) {
            self.last_ns = crate::timer::uptime_ns();
        }
        if !self.tread || self.filter & 1 << event == 0 {
            return false;
        }
        self.push(Event { event, ns: crate::timer::uptime_ns(), val: val as u32 });
        true
    }
}

/// 口の周期が n 回終わった (Linux の snd_timer_interrupt)
pub fn tick(card: usize, dev: u32, n: u32, resolution: u64) {
    for u in USERS.get().values_mut().filter(|u| u.running && u.sel == Some((card, dev))) {
        if u.left > n {
            u.left -= n;
            continue;
        }
        u.left = u.ticks;
        u.running = u.auto;
        let now = crate::timer::uptime_ns();
        u.last_ns = now;
        let mut added = false;
        if u.tread {
            if u.filter & 1 << E_RESOLUTION != 0 && u.resolution != resolution {
                u.push(Event { event: E_RESOLUTION, ns: now, val: resolution as u32 });
                added = true;
            }
            if u.filter & 1 << E_TICK != 0 {
                match u.queue.back_mut() {
                    Some(e) if e.event == E_TICK => (e.ns, e.val) = (now, e.val + n),
                    _ => u.push(Event { event: E_TICK, ns: now, val: n }),
                }
                added = true;
            }
        } else {
            match u.queue.back_mut() {
                Some(e) if e.ns == resolution => e.val += n,
                _ => u.push(Event { event: E_TICK, ns: resolution, val: n }),
            }
            added = true;
        }
        u.resolution = resolution;
        if added {
            wake();
        }
    }
}

/// 口が動きだした、止まった (Linux の snd_timer_notify: MSTART、MSTOP)
pub fn notify(card: usize, dev: u32, event: u32, resolution: u64) {
    for u in USERS.get().values_mut().filter(|u| u.running && u.sel == Some((card, dev))) {
        if u.event(event, resolution) {
            wake();
        }
    }
}

pub struct SndTimerFile {
    id: u64,
}

pub fn open() -> Rc<SndTimerFile> {
    let id = NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let u = User { tread: false, sel: None, running: false, paused: false, ticks: 1, left: 1, auto: false, filter: 0, queue: VecDeque::new(), queue_size: 128, overrun: 0, lost: 0, last_ns: 0, resolution: 0 };
    USERS.get().insert(id, u);
    Rc::new(SndTimerFile { id })
}

fn i32_at(b: &[u8], o: usize) -> i32 {
    i32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

impl SndTimerFile {
    fn user(&self) -> Result<&'static mut User, i64> {
        USERS.get().get_mut(&self.id).ok_or(-ENODEV)
    }

    /// 1 つのできごとのバイト数
    fn unit(u: &User) -> usize {
        if u.tread { 32 } else { 8 }
    }

    fn timer_ioctl(&self, req: u64, arg: usize) -> Result<i64, i64> {
        let pt = || proc::current().pt();
        let out = |b: &[u8]| pt().copy_out(arg, b).ok_or(-EFAULT).map(|_| 0);
        let inb = |n: usize| -> Result<Vec<u8>, i64> {
            let mut b = alloc::vec![0u8; n];
            pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
            Ok(b)
        };
        if (req >> 8) & 0xff != b'T' as u64 {
            return Err(-ENOTTY);
        }
        let u = self.user()?;
        let nr = req & 0xff;
        if matches!(nr, 0x11..=0x14 | 0x20..=0x23 | 0xa0..=0xa3) && u.sel.is_none() {
            return Err(-EBADFD);
        }
        match nr {
            // PVERSION: 2.0.8
            0x00 => out(&0x20008u32.to_le_bytes()),
            // NEXT_DEVICE: struct snd_timer_id { dev_class, dev_sclass, card, device, subdevice }
            0x01 => {
                let b = inb(20)?;
                let after = match i32_at(&b, 0) {
                    c if c < CLASS_PCM => None,
                    CLASS_PCM => Some((i32_at(&b, 8).max(0) as usize, i32_at(&b, 12).max(0) as u32)),
                    _ => Some((usize::MAX, u32::MAX)),
                };
                let id = match sound::next_sub(after) {
                    Some((c, d)) => [CLASS_PCM, 0, c as i32, d as i32, 0],
                    None => [-1; 5],
                };
                out(&id.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>())
            }
            // TREAD (古い番号も 64 ビットでは同じ形)、TREAD64
            0x02 | 0xa4 => {
                if u.sel.is_some() {
                    return Err(-EBUSY);
                }
                u.tread = i32_at(&inb(4)?, 0) != 0;
                Ok(0)
            }
            // SELECT (52 バイト)
            0x10 => {
                let b = inb(52)?;
                (u.sel, u.running) = (None, false);
                let (class, card, dev, subdev) = (i32_at(&b, 0), i32_at(&b, 8), i32_at(&b, 12), i32_at(&b, 16));
                // subdevice は substream × 2 + 録音なら 1
                if class != CLASS_PCM || subdev != 0 || card < 0 || dev < 0 || sound::sub_info(card as usize, dev as u32).is_none() {
                    return Err(-ENODEV);
                }
                u.sel = Some((card as usize, dev as u32));
                Ok(0)
            }
            // INFO (232 バイト): flags, card, id[64], name[80], reserved0, resolution, reserved[64]
            0x11 => {
                let (card, dev) = u.sel.unwrap();
                let (_, res) = sound::sub_info(card, dev).ok_or(-ENODEV)?;
                let mut b = [0u8; 232];
                b[0..4].copy_from_slice(&1u32.to_le_bytes()); // SNDRV_TIMER_FLG_SLAVE
                b[4..8].copy_from_slice(&(card as u32).to_le_bytes());
                let mut put = |o: usize, s: &str| b[o..o + s.len().min(63)].copy_from_slice(&s.as_bytes()[..s.len().min(63)]);
                put(8, "PCM");
                put(72, &format!("PCM playback {}-{}-0", card, dev));
                b[160..168].copy_from_slice(&res.to_le_bytes());
                out(&b)
            }
            // PARAMS (80 バイト): flags, ticks, queue_size, reserved0, filter
            0x12 => {
                let b = inb(80)?;
                let (flags, ticks, size, filter) = (i32_at(&b, 0), i32_at(&b, 4) as u32, i32_at(&b, 8) as u32, i32_at(&b, 16) as u32);
                // 頼めるのは RESOLUTION〜RESUME (EARLY のほか) と、口のもの (M*)
                const EVENTS: u32 = 0x1bf | 0x1bc << 10;
                if size > 0 && !(32..=1024).contains(&size) || filter & !EVENTS != 0 {
                    return Err(-EINVAL);
                }
                u.running = false;
                u.auto = flags & 1 != 0;
                if size > 0 {
                    u.queue_size = size as usize;
                }
                (u.ticks, u.filter) = (ticks.max(1), filter);
                u.queue.clear();
                if flags & 4 != 0 {
                    u.push(Event { event: E_EARLY, ns: 0, val: 0 });
                    wake();
                }
                Ok(0)
            }
            // STATUS (96 バイト): tstamp, resolution, lost, overrun, queue
            0x14 => {
                let mut b = [0u8; 96];
                b[0..8].copy_from_slice(&(u.last_ns / 1_000_000_000).to_le_bytes());
                b[8..16].copy_from_slice(&(u.last_ns % 1_000_000_000).to_le_bytes());
                for (o, v) in [(16, u.resolution as u32), (20, u.lost), (24, u.overrun), (28, u.queue.len() as u32)] {
                    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
                }
                out(&b)
            }
            // START、STOP、CONTINUE、PAUSE (0x20 からは古い番号)
            0x20..=0x23 | 0xa0..=0xa3 => {
                let (card, dev) = u.sel.unwrap();
                let res = sound::sub_info(card, dev).map_or(0, |x| x.1);
                let event = match nr & 3 {
                    0 => {
                        (u.running, u.paused, u.left, u.lost) = (true, false, u.ticks, 0);
                        E_START
                    }
                    1 if !u.running => return Err(-EBUSY),
                    1 => {
                        (u.running, u.paused) = (false, false);
                        E_STOP
                    }
                    2 => {
                        if !u.paused {
                            u.left = u.ticks;
                        }
                        (u.running, u.paused, u.lost) = (true, false, 0);
                        E_CONTINUE
                    }
                    _ if !u.running => return Err(-EBUSY),
                    _ => {
                        (u.running, u.paused) = (false, true);
                        E_PAUSE
                    }
                };
                if u.event(event, if matches!(event, E_START | E_CONTINUE) { res } else { 0 }) {
                    wake();
                }
                Ok(0)
            }
            _ => Err(-ENOTTY),
        }
    }
}

impl crate::file::FileOps for SndTimerFile {
    fn describe(&self) -> String {
        "/dev/snd/timer".into()
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn lockable(&self) -> bool {
        true
    }
    fn stream(&self) -> bool {
        true
    }
    fn stat(&self) -> crate::file::Stat {
        crate::file::Stat::dev(crate::vfs::S_IFCHR | 0o660, (sound::MAJOR as u64) << 8 | 33).group(crate::fs::AUDIO)
    }
    fn mount(&self) -> (u64, bool) {
        crate::file::dev_mount(&self.describe())
    }
    fn can_rw(&self) -> (bool, bool) {
        (true, false)
    }
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        loop {
            let u = self.user()?;
            let w = Self::unit(u);
            let mut n = 0;
            while let Some(e) = (n + w <= dst.len()).then(|| u.queue.pop_front()).flatten() {
                let d = &mut dst[n..n + w];
                d.fill(0);
                if u.tread {
                    d[0..4].copy_from_slice(&e.event.to_le_bytes());
                    d[8..16].copy_from_slice(&(e.ns / 1_000_000_000).to_le_bytes());
                    d[16..24].copy_from_slice(&(e.ns % 1_000_000_000).to_le_bytes());
                    d[24..28].copy_from_slice(&e.val.to_le_bytes());
                } else {
                    d[0..4].copy_from_slice(&(e.ns as u32).to_le_bytes());
                    d[4..8].copy_from_slice(&e.val.to_le_bytes());
                }
                n += w;
            }
            if n > 0 || dst.len() < w {
                return Ok(n);
            }
            if nonblock {
                return Err(-EAGAIN);
            }
            proc::sleep(key())?;
        }
    }
    fn readiness(&self) -> (bool, bool, bool) {
        (self.user().is_ok_and(|u| !u.queue.is_empty()), false, false)
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(alloc::vec![key()])
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        Some(self.timer_ioctl(req, arg))
    }
    fn release(&self) {
        USERS.get().remove(&self.id);
    }
}
