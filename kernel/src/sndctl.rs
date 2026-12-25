// 音のカードの制御の口 /dev/snd/controlC* (Linux の sound/core/control.c): カードの情報、再生の口の一覧と、部品 (elem:
// 音量、ミュート、口に何かささっているか)。部品は装置が置くもの (add_int、add_bool) と、プログラムが足すもの (ELEM_ADD:
// alsa-lib の softvol の「PCM Playback Volume」)。値が変わったら、SUBSCRIBE_EVENTS した口に知らせる (read と poll。alsamixer)
use crate::cell::Bkl;
use crate::proc;
use crate::sound;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const ENXIO: i64 = 6;
const EAGAIN: i64 = 11;
const ENOMEM: i64 = 12;
const EFAULT: i64 = 14;
const EBUSY: i64 = 16;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const EBADFD: i64 = 77;

/// struct snd_ctl_elem_id、_info、_value の大きさ
const ID: usize = 64;
const INFO: usize = 272;
const VALUE: usize = 1224;
/// 値のある場所 (struct snd_ctl_elem_value の value)
const VAL: usize = 72;

const T_BOOLEAN: u32 = 1;
const T_INTEGER: u32 = 2;
const T_LAST: u32 = 6;

const ACC_READ: u32 = 1;
const ACC_WRITE: u32 = 1 << 1;
const ACC_VOLATILE: u32 = 1 << 2;
const ACC_TLV_READ: u32 = 1 << 4;
const ACC_TLV_WRITE: u32 = 1 << 5;
const ACC_INACTIVE: u32 = 1 << 8;
const ACC_LOCK: u32 = 1 << 9;
const ACC_OWNER: u32 = 1 << 10;
const ACC_TLV_CALLBACK: u32 = 1 << 28;
const ACC_USER: u32 = 1 << 29;

const EV_VALUE: u32 = 1;
const EV_INFO: u32 = 2;
const EV_ADD: u32 = 4;
const EV_TLV: u32 = 8;
const EV_REMOVE: u32 = !0;

/// プログラムが足せる部品の量 (Linux の max_user_ctl_alloc_size)
const USER_MAX: usize = 8 << 20;

pub const IFACE_CARD: u32 = 0;
pub const IFACE_MIXER: u32 = 2;
pub const IFACE_PCM: u32 = 3;

/// 装置の部品の読み書き: arg は置いたものの印。put は変わったら true
pub type Get = fn(u64) -> [i64; 2];
pub type Put = fn(u64, [i64; 2]) -> bool;

enum Src {
    Dev { get: Get, put: Option<Put>, arg: u64 },
    /// 見るだけのバイトの並び。長さも、聞かれたときのもの
    Bytes { get: fn(u64) -> Vec<u8>, arg: u64 },
    User(Vec<u8>),
}

struct Elem {
    numid: u32,
    iface: u32,
    device: u32,
    sub: u32,
    name: [u8; 44],
    index: u32,
    typ: u32,
    access: u32,
    count: u32,
    /// struct snd_ctl_elem_info の value (範囲、選ぶものの名前の数)
    range: [u8; 128],
    tlv: Vec<u8>,
    /// 鍵をかけた口 (0 はなし) とその pid
    owner: u64,
    owner_pid: u32,
    src: Src,
}

/// カードの部品
pub struct Elems {
    list: Vec<Elem>,
    last: u32,
}

/// 開いた制御の口
struct User {
    card: usize,
    subscribed: bool,
    events: VecDeque<(u32, [u8; ID])>,
}

static USERS: Bkl<BTreeMap<u64, User>> = Bkl::new(BTreeMap::new());
static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn name_of(s: &str) -> [u8; 44] {
    let mut n = [0u8; 44];
    let l = s.len().min(43);
    n[..l].copy_from_slice(&s.as_bytes()[..l]);
    n
}

impl Elem {
    fn id(&self) -> [u8; ID] {
        let mut b = [0u8; ID];
        for (o, v) in [(0, self.numid), (4, self.iface), (8, self.device), (12, self.sub), (60, self.index)] {
            put32(&mut b, o, v);
        }
        b[16..60].copy_from_slice(&self.name);
        b
    }

    /// 1 つの値のバイト数と、値ぜんぶ
    fn width(&self) -> usize {
        match self.typ {
            T_BOOLEAN | T_INTEGER | 6 => 8,
            3 => 4,
            4 => 1,
            _ => 176, // IEC958: struct snd_aes_iec958
        }
    }

    fn size(&self) -> usize {
        self.width() * if self.typ == 5 { 1 } else { self.count as usize }
    }

    fn read(&self) -> Vec<u8> {
        match &self.src {
            Src::User(v) => v.clone(),
            Src::Bytes { get, arg } => get(*arg),
            Src::Dev { get, arg, .. } => get(*arg).iter().take(self.count as usize).flat_map(|v| v.to_le_bytes()).collect(),
        }
    }

    /// 範囲の外なら None (Linux の sanity_check_input_values)
    fn valid(&self, v: &[u8]) -> bool {
        let q = |b: &[u8], o: usize| i64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        match self.typ {
            T_BOOLEAN => v.chunks(8).all(|c| matches!(q(c, 0), 0 | 1)),
            T_INTEGER | 6 => {
                let (lo, hi, step) = (q(&self.range, 0), q(&self.range, 8), q(&self.range, 16));
                v.chunks(8).map(|c| q(c, 0)).all(|x| x >= lo && x <= hi && (step == 0 || (x as i128 - lo as i128) % step as i128 == 0))
            }
            3 => v.chunks(4).all(|c| u32_at(c, 0) < u32_at(&self.range, 0)),
            _ => true,
        }
    }
}

impl Elems {
    pub const fn new() -> Elems {
        Elems { list: Vec::new(), last: 0 }
    }

    /// プログラムが足したものの大きさ (USER_MAX まで)
    fn user_bytes(&self) -> usize {
        self.list.iter().map(|e| e.tlv.len() + if matches!(e.src, Src::User(_)) { e.size() } else { 0 }).sum()
    }

    /// numid か、名前で (Linux の snd_ctl_find_id)
    fn find(&self, id: &[u8]) -> Option<usize> {
        let numid = u32_at(id, 0);
        if numid != 0 {
            return self.list.iter().position(|e| e.numid == numid);
        }
        let name = |n: &[u8]| n.iter().position(|&c| c == 0).unwrap_or(n.len());
        let want = &id[16..16 + name(&id[16..60])];
        self.list.iter().position(|e| e.iface == u32_at(id, 4) && e.device == u32_at(id, 8) && e.sub == u32_at(id, 12) && e.index == u32_at(id, 60) && e.name[..name(&e.name)] == *want)
    }

    fn add(&mut self, mut e: Elem) -> u32 {
        self.last += 1;
        e.numid = self.last;
        self.list.push(e);
        self.last
    }
}

/// 装置の部品を足す
fn add(card: usize, iface: u32, device: u32, name: &str, typ: u32, count: u32, range: (i64, i64), tlv: &[u32], src: Src) {
    let Some(c) = sound::card(card) else { return };
    let mut r = [0u8; 128];
    r[0..8].copy_from_slice(&range.0.to_le_bytes());
    r[8..16].copy_from_slice(&range.1.to_le_bytes());
    let mut access = ACC_READ;
    access |= if matches!(src, Src::Dev { put: Some(_), .. }) { ACC_WRITE } else { ACC_VOLATILE };
    if !tlv.is_empty() {
        access |= ACC_TLV_READ;
    }
    let tlv = tlv.iter().flat_map(|v| v.to_le_bytes()).collect();
    c.ctl.add(Elem { numid: 0, iface, device, sub: 0, name: name_of(name), index: 0, typ, access, count, range: r, tlv, owner: 0, owner_pid: 0, src });
}

/// 音量: 0〜max、いちばん小さいのが min (1/100 dB)、1 つで step (1/100 dB)
#[allow(clippy::too_many_arguments)]
pub fn add_volume(card: usize, name: &str, count: u32, max: i64, min: i32, step: u32, get: Get, put: Put, arg: u64) {
    // SNDRV_CTL_TLVT_DB_SCALE
    let tlv = [1, 8, min as u32, step];
    add(card, IFACE_MIXER, 0, name, T_INTEGER, count, (0, max), &tlv, Src::Dev { get, put: Some(put), arg });
}

/// 入り切り (put がなければ見るだけ: ジャック)
pub fn add_bool(card: usize, iface: u32, device: u32, name: &str, count: u32, get: Get, put: Option<Put>, arg: u64) {
    add(card, iface, device, name, T_BOOLEAN, count, (0, 1), &[], Src::Dev { get, put, arg });
}

/// 見るだけのバイトの並び (モニタの ELD。Linux の hdmi.c の eld_bytes_ctl)
pub fn add_bytes(card: usize, iface: u32, device: u32, name: &str, get: fn(u64) -> Vec<u8>, arg: u64) {
    add(card, iface, device, name, 4, 0, (0, 0), &[], Src::Bytes { get, arg });
}

/// 部品の知らせを、聞いている口に (Linux の snd_ctl_notify: 同じ部品のものはまとめる)
fn notify(card: usize, mask: u32, id: &[u8; ID]) {
    for u in USERS.get().values_mut().filter(|u| u.card == card && u.subscribed) {
        match u.events.iter_mut().find(|(_, i)| i[..4] == id[..4]) {
            Some(e) => e.0 |= mask,
            None => u.events.push_back((mask, *id)),
        }
        proc::wakeup(key());
        proc::poll_wake(key());
    }
}

/// 待つときの印
fn key() -> usize {
    &USERS as *const _ as usize
}

pub struct SndCtlFile {
    card: usize,
    id: u64,
}

pub fn open(card: usize) -> Rc<SndCtlFile> {
    let id = NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    USERS.get().insert(id, User { card, subscribed: false, events: VecDeque::new() });
    Rc::new(SndCtlFile { card, id })
}

impl SndCtlFile {
    fn user(&self) -> Result<&'static mut User, i64> {
        USERS.get().get_mut(&self.id).ok_or(-ENODEV)
    }

    /// 書くときに、ほかの口が鍵をかけていないか
    fn locked(&self, e: &Elem) -> bool {
        e.owner != 0 && e.owner != self.id
    }

    /// ELEM_ADD、ELEM_REPLACE (Linux の snd_ctl_elem_add)
    fn elem_add(&self, b: &mut [u8], replace: bool) -> Result<(), i64> {
        let c = sound::card(self.card).ok_or(-ENODEV)?;
        if b[16] == 0 || b[59] != 0 {
            return Err(-EINVAL);
        }
        if replace {
            put32(b, 0, 0);
            self.elem_remove(b)?;
        }
        // owner のところは、つづけて置く数 (index が 1 つずつ増える)
        let sets = u32_at(b, 76).max(1);
        let (typ, count) = (u32_at(b, 64), u32_at(b, 72));
        let most = match typ {
            T_BOOLEAN | T_INTEGER | 3 => 128,
            4 => 512,
            5 => 1,
            T_LAST => 64,
            _ => 0,
        };
        if count < 1 || count > most || sets > 1028 {
            return Err(-EINVAL);
        }
        let access = match u32_at(b, 68) {
            0 => ACC_READ | ACC_WRITE,
            a => a & (ACC_READ | ACC_WRITE | ACC_INACTIVE | ACC_TLV_WRITE),
        };
        let access = access | ACC_USER | if access & ACC_TLV_WRITE != 0 { ACC_TLV_CALLBACK } else { 0 };
        let range: [u8; 128] = b[80..208].try_into().unwrap();
        let q = |o: usize| i64::from_le_bytes(range[o..o + 8].try_into().unwrap());
        if matches!(typ, T_INTEGER | T_LAST) && q(0) > q(8) || typ == 3 && u32_at(&range, 0) == 0 {
            return Err(-EINVAL);
        }
        if c.ctl.user_bytes() + sets as usize * 1024 > USER_MAX {
            return Err(-ENOMEM);
        }
        let mut first = [0u8; ID];
        for i in 0..sets {
            let mut e = Elem {
                numid: 0,
                iface: u32_at(b, 4),
                device: u32_at(b, 8),
                sub: u32_at(b, 12),
                name: b[16..60].try_into().unwrap(),
                index: u32_at(b, 60).wrapping_add(i),
                typ,
                access,
                count,
                range,
                tlv: Vec::new(),
                owner: self.id,
                owner_pid: proc::current().tgid,
                src: Src::User(Vec::new()),
            };
            if c.ctl.find(&e.id()).is_some() {
                return Err(-EBUSY);
            }
            // はじめの値は 0 (範囲に 0 がなければ、いちばん小さい数)
            let mut v = alloc::vec![0u8; e.size()];
            if matches!(typ, T_INTEGER | T_LAST) {
                v.chunks_mut(8).for_each(|x| x.copy_from_slice(&0i64.clamp(q(0), q(8)).to_le_bytes()));
            }
            e.src = Src::User(v);
            c.ctl.add(e);
            let id = c.ctl.list.last().unwrap().id();
            if i == 0 {
                first = id;
            }
            notify(self.card, EV_ADD, &id);
        }
        b[..ID].copy_from_slice(&first);
        Ok(())
    }

    /// ELEM_REMOVE: プログラムが足したものだけ (Linux の snd_ctl_remove_user_ctl)
    fn elem_remove(&self, id: &[u8]) -> Result<(), i64> {
        let c = sound::card(self.card).ok_or(-ENODEV)?;
        let i = c.ctl.find(id).ok_or(-ENOENT)?;
        let e = &c.ctl.list[i];
        if e.access & ACC_USER == 0 {
            return Err(-EINVAL);
        }
        if self.locked(e) {
            return Err(-EBUSY);
        }
        let id = e.id();
        c.ctl.list.remove(i);
        notify(self.card, EV_REMOVE, &id);
        Ok(())
    }

    /// TLV_READ、TLV_WRITE (Linux の snd_ctl_tlv_ioctl): { numid, length, tlv[] }
    fn tlv(&self, arg: usize, write: bool) -> Result<(), i64> {
        let pt = proc::current().pt();
        let mut h = [0u8; 8];
        pt.copy_in(&mut h, arg).ok_or(-EFAULT)?;
        let (numid, len) = (u32_at(&h, 0), u32_at(&h, 4) as usize);
        if numid == 0 || len < 8 {
            return Err(-EINVAL);
        }
        // ユーザーのメモリを写したあとは引きなおす (そのあいだに ELEM_REMOVE される)
        let find = || sound::card(self.card).ok_or(-ENODEV)?.ctl.list.iter_mut().find(|e| e.numid == numid).ok_or(-ENOENT);
        let e = find()?;
        if !write {
            if e.access & ACC_TLV_READ == 0 || e.tlv.is_empty() {
                return Err(-ENXIO);
            }
            if len < e.tlv.len() {
                return Err(-ENOMEM);
            }
            // 写すあいだに眠ると、ほかの人が Elem を消したり足したりする
            let v = e.tlv.clone();
            return pt.copy_out(arg + 8, &v).ok_or(-EFAULT);
        }
        if e.access & ACC_TLV_WRITE == 0 {
            return Err(-ENXIO);
        }
        if self.locked(e) {
            return Err(-EPERM);
        }
        if len > 128 << 10 {
            return Err(-EINVAL);
        }
        if sound::card(self.card).ok_or(-ENODEV)?.ctl.user_bytes() + len > USER_MAX {
            return Err(-ENOMEM);
        }
        let mut v = alloc::vec![0u8; len];
        pt.copy_in(&mut v, arg + 8).ok_or(-EFAULT)?;
        let e = find()?;
        if e.access & ACC_TLV_WRITE == 0 || self.locked(e) {
            return Err(-EPERM);
        }
        if e.tlv != v {
            let mask = if e.tlv.is_empty() { EV_INFO | EV_TLV } else { EV_TLV };
            e.access |= ACC_TLV_READ;
            e.tlv = v;
            notify(self.card, mask, &e.id());
        }
        Ok(())
    }

    /// ioctl (Linux の SNDRV_CTL_IOCTL_*)
    fn ctl_ioctl(&self, req: u64, arg: usize) -> Result<i64, i64> {
        let pt = || proc::current().pt();
        let out = |b: &[u8]| pt().copy_out(arg, b).ok_or(-EFAULT).map(|_| 0);
        let inb = |n: usize| -> Result<Vec<u8>, i64> {
            let mut b = alloc::vec![0u8; n];
            pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
            Ok(b)
        };
        if (req >> 8) & 0xff != b'U' as u64 {
            return Err(-ENOTTY);
        }
        // inb のあとで引く (写すあいだに変わることがある)
        let card = || sound::card(self.card).ok_or(-ENODEV);
        let c = card()?;
        match req & 0xff {
            // PVERSION: 2.0.9
            0x00 => out(&0x20009u32.to_le_bytes()),
            // CARD_INFO (376 バイト): card, pad, id[16], driver[16], name[32], longname[80], reserved[16], mixername[80], components[128]
            0x01 => {
                let mut b = [0u8; 376];
                b[0..4].copy_from_slice(&(self.card as u32).to_le_bytes());
                for (o, max, s) in [(8, 16, c.id.as_str()), (24, 16, c.driver), (40, 32, c.name.as_str()), (72, 80, c.longname.as_str()), (168, 80, c.mixer.as_str()), (248, 128, c.components.as_str())] {
                    let n = s.len().min(max - 1);
                    b[o..o + n].copy_from_slice(&s.as_bytes()[..n]);
                }
                out(&b)
            }
            // ELEM_LIST (80 バイト): offset, space, used, count, pids
            0x10 => {
                let mut b = inb(80)?;
                let (offset, space) = (u32_at(&b, 0) as usize, u32_at(&b, 4) as usize);
                let pids = usize::from_le_bytes(b[16..24].try_into().unwrap());
                let c = card()?;
                let ids: Vec<u8> = c.ctl.list.iter().skip(offset).take(space).flat_map(|e| e.id()).collect();
                put32(&mut b, 8, (ids.len() / ID) as u32);
                put32(&mut b, 12, c.ctl.list.len() as u32);
                if !ids.is_empty() {
                    pt().copy_out(pids, &ids).ok_or(-EFAULT)?;
                }
                out(&b)
            }
            // ELEM_INFO
            0x11 => {
                let mut b = inb(INFO)?;
                let c = card()?;
                let e = &c.ctl.list[c.ctl.find(&b).ok_or(-ENOENT)?];
                b[..ID].copy_from_slice(&e.id());
                let count = if let Src::Bytes { .. } = e.src { e.read().len() as u32 } else { e.count };
                let lock = if e.owner == 0 { 0 } else { ACC_LOCK | if e.owner == self.id { ACC_OWNER } else { 0 } };
                for (o, v) in [(64, e.typ), (68, e.access | lock), (72, count), (76, if e.owner == 0 { !0 } else { e.owner_pid })] {
                    put32(&mut b, o, v);
                }
                b[80..208].copy_from_slice(&e.range);
                out(&b)
            }
            // ELEM_READ
            0x12 => {
                let mut b = inb(VALUE)?;
                let c = card()?;
                let e = &c.ctl.list[c.ctl.find(&b).ok_or(-ENOENT)?];
                if e.access & ACC_READ == 0 {
                    return Err(-EPERM);
                }
                b[..ID].copy_from_slice(&e.id());
                b[VAL..].fill(0);
                let v = e.read();
                b[VAL..VAL + v.len()].copy_from_slice(&v);
                out(&b)
            }
            // ELEM_WRITE
            0x13 => {
                let mut b = inb(VALUE)?;
                let c = card()?;
                let i = c.ctl.find(&b).ok_or(-ENOENT)?;
                let e = &mut c.ctl.list[i];
                if e.access & ACC_WRITE == 0 || self.locked(e) {
                    return Err(-EPERM);
                }
                let n = e.size();
                let new = &b[VAL..VAL + n];
                if !e.valid(new) {
                    return Err(-EINVAL);
                }
                let changed = match &mut e.src {
                    Src::User(v) => {
                        let ch = v != new;
                        v.copy_from_slice(new);
                        ch
                    }
                    Src::Bytes { .. } => return Err(-EPERM),
                    Src::Dev { put, arg, .. } => {
                        let mut v = [0i64; 2];
                        for (k, x) in new.chunks(8).take(2).enumerate() {
                            v[k] = i64::from_le_bytes(x.try_into().unwrap());
                        }
                        if e.count == 1 {
                            v[1] = v[0];
                        }
                        put.is_some_and(|f| f(*arg, v))
                    }
                };
                let id = e.id();
                b[..ID].copy_from_slice(&id);
                if changed {
                    notify(self.card, EV_VALUE, &id);
                }
                out(&b)
            }
            // ELEM_LOCK、ELEM_UNLOCK
            n @ (0x14 | 0x15) => {
                let b = inb(ID)?;
                let c = card()?;
                let i = c.ctl.find(&b).ok_or(-ENOENT)?;
                let e = &mut c.ctl.list[i];
                match (n == 0x14, e.owner) {
                    (true, 0) => (e.owner, e.owner_pid) = (self.id, proc::current().tgid),
                    (true, _) => return Err(-EBUSY),
                    (false, 0) => return Err(-EINVAL),
                    (false, o) if o != self.id => return Err(-EPERM),
                    (false, _) => e.owner = 0,
                }
                Ok(0)
            }
            // SUBSCRIBE_EVENTS: 0 でやめる、1 で聞く、負ならいまの様子
            0x16 => {
                let v = u32_at(&inb(4)?, 0) as i32;
                let u = self.user()?;
                if v < 0 {
                    return out(&(u.subscribed as i32).to_le_bytes());
                }
                u.subscribed = v > 0;
                if v == 0 {
                    u.events.clear();
                }
                Ok(0)
            }
            // ELEM_ADD、ELEM_REPLACE
            n @ (0x17 | 0x18) => {
                let mut b = inb(INFO)?;
                self.elem_add(&mut b, n == 0x18)?;
                out(&b)
            }
            // ELEM_REMOVE
            0x19 => self.elem_remove(&inb(ID)?).map(|_| 0),
            0x1a => self.tlv(arg, false).map(|_| 0),
            0x1b => self.tlv(arg, true).map(|_| 0),
            0x1c => Err(-ENXIO),
            // HWDEP、RAWMIDI、UMP の NEXT_DEVICE: ない
            0x20 | 0x40 | 0x43 => out(&(-1i32).to_le_bytes()),
            // PCM_NEXT_DEVICE
            0x30 => {
                let d = u32_at(&inb(4)?, 0) as i32;
                out(&sound::next_pcm(self.card, d).to_le_bytes())
            }
            // PCM_INFO: 口には、再生 (stream 0) か録音 (1) のどちらかだけ
            0x31 => {
                let b = inb(12)?;
                let (dev, sub, stream) = (u32_at(&b, 0), u32_at(&b, 4), u32_at(&b, 8));
                let info = sound::pcm_info(self.card, dev).ok_or(-ENXIO)?;
                if stream != u32_at(&info, 8) {
                    return Err(-ENOENT);
                }
                if sub != 0 {
                    return Err(-ENXIO);
                }
                out(&info)
            }
            // PCM_PREFER_SUBDEVICE
            0x32 => Ok(0),
            // POWER_STATE: D0
            0xd1 => out(&0u32.to_le_bytes()),
            _ => Err(-ENOTTY),
        }
    }
}

impl crate::file::FileOps for SndCtlFile {
    fn describe(&self) -> String {
        format!("/dev/snd/controlC{}", self.card)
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
        crate::file::Stat::dev(crate::vfs::S_IFCHR | 0o660, (sound::MAJOR as u64) << 8 | (self.card as u64 * 32)).group(crate::fs::AUDIO)
    }
    fn mount(&self) -> (u64, bool) {
        crate::file::dev_mount(&self.describe())
    }
    fn can_rw(&self) -> (bool, bool) {
        (true, false)
    }
    /// 知らせ (struct snd_ctl_event 72 バイトずつ)
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        if !self.user()?.subscribed {
            return Err(-EBADFD);
        }
        if dst.len() < 72 {
            return Err(-EINVAL);
        }
        loop {
            let u = self.user()?;
            let mut n = 0;
            while let Some((mask, id)) = (n + 72 <= dst.len()).then(|| u.events.pop_front()).flatten() {
                put32(dst, n, 0);
                put32(dst, n + 4, mask);
                dst[n + 8..n + 72].copy_from_slice(&id);
                n += 72;
            }
            if n > 0 {
                return Ok(n);
            }
            if nonblock {
                return Err(-EAGAIN);
            }
            proc::sleep(key())?;
        }
    }
    fn readiness(&self) -> (bool, bool, bool) {
        (self.user().is_ok_and(|u| !u.events.is_empty()), false, false)
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(alloc::vec![key()])
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        Some(self.ctl_ioctl(req, arg))
    }
    fn release(&self) {
        USERS.get().remove(&self.id);
        if let Some(c) = sound::card(self.card) {
            c.ctl.list.iter_mut().filter(|e| e.owner == self.id).for_each(|e| e.owner = 0);
        }
    }
}
