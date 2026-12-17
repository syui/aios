// ALSA の control (/dev/snd/controlC*) を、alsa-lib なしで ioctl で: カード、PCM、音量、ジャック、モニタの ELD
use std::io;
use std::os::fd::RawFd;

const CARD_INFO: u64 = 0x8178_5501;
const ELEM_LIST: u64 = 0xc050_5510;
const ELEM_INFO: u64 = 0xc110_5511;
const ELEM_READ: u64 = 0xc4c8_5512;
const ELEM_WRITE: u64 = 0xc4c8_5513;
const ELEM_UNLOCK: u64 = 0x4040_5515;
const SUBSCRIBE: u64 = 0xc004_5516;
const ELEM_ADD: u64 = 0xc110_5517;
const TLV_READ: u64 = 0xc008_551a;
const TLV_WRITE: u64 = 0xc008_551b;
const PCM_NEXT: u64 = 0x8004_5530;
const PCM_INFO: u64 = 0xc120_5531;

pub const IFACE_CARD: u32 = 0;
pub const IFACE_MIXER: u32 = 2;
pub const IFACE_PCM: u32 = 3;

const ID: usize = 64;
const INFO: usize = 272;
const VALUE: usize = 1224;
/// snd_ctl_elem_value の中身の場所
const VAL: usize = 72;

/// struct snd_ctl_elem_id
pub type Id = [u8; ID];

pub struct Ctl {
    pub fd: RawFd,
    pub card: usize,
    pub id: String,
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_ne_bytes(b[o..o + 4].try_into().unwrap())
}

fn i64_at(b: &[u8], o: usize) -> i64 {
    i64::from_ne_bytes(b[o..o + 8].try_into().unwrap())
}

fn put(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_ne_bytes());
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|&c| c == 0).next().unwrap_or(b)).into_owned()
}

pub fn name_of(id: &Id) -> String {
    text(&id[16..60])
}

fn make_id(iface: u32, device: u32, name: &str) -> Id {
    let mut b = [0u8; ID];
    put(&mut b, 4, iface);
    put(&mut b, 8, device);
    b[16..16 + name.len()].copy_from_slice(name.as_bytes());
    b
}

/// 再生できる PCM
pub struct Pcm {
    pub dev: u32,
    pub name: String,
}

/// 整数の値の範囲と、あれば dB (はじめの値の 1/100 dB、1 段の 1/100 dB)
#[derive(Clone, Copy)]
pub struct Range {
    pub count: usize,
    pub min: i64,
    pub max: i64,
    pub db: Option<(i32, i32)>,
}

impl Ctl {
    pub fn open(card: usize) -> io::Result<Ctl> {
        let path = std::ffi::CString::new(format!("/dev/snd/controlC{}", card)).unwrap();
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC | libc::O_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut c = Ctl { fd, card, id: String::new() };
        let mut b = [0u8; 376];
        c.ioctl(CARD_INFO, &mut b)?;
        c.id = text(&b[8..24]);
        Ok(c)
    }

    /// あるカードをみな開く
    pub fn all() -> Vec<Ctl> {
        (0..8).filter_map(|n| Ctl::open(n).ok()).collect()
    }

    fn ioctl(&self, req: u64, b: &mut [u8]) -> io::Result<()> {
        if unsafe { libc::ioctl(self.fd, req as _, b.as_mut_ptr()) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// 変わったら読めるようにする
    pub fn subscribe(&self) -> io::Result<()> {
        self.ioctl(SUBSCRIBE, &mut 1i32.to_ne_bytes())
    }

    /// たまった知らせを捨てる
    pub fn drain(&self) {
        let mut b = [0u8; 72 * 16];
        while unsafe { libc::read(self.fd, b.as_mut_ptr() as *mut _, b.len()) } > 0 {}
    }

    pub fn pcms(&self) -> Vec<Pcm> {
        let (mut out, mut dev) = (vec![], (-1i32).to_ne_bytes());
        while self.ioctl(PCM_NEXT, &mut dev).is_ok() && i32::from_ne_bytes(dev) >= 0 {
            let mut b = [0u8; 288];
            b[..4].copy_from_slice(&dev);
            if self.ioctl(PCM_INFO, &mut b).is_ok() {
                out.push(Pcm { dev: u32_at(&b, 0), name: text(&b[80..160]) });
            }
        }
        out
    }

    pub fn elems(&self) -> Vec<Id> {
        let mut b = [0u8; 80];
        if self.ioctl(ELEM_LIST, &mut b).is_err() {
            return vec![];
        }
        let mut ids = vec![[0u8; ID]; u32_at(&b, 12) as usize];
        let n = ids.len() as u32;
        put(&mut b, 4, n);
        b[16..24].copy_from_slice(&(ids.as_mut_ptr() as u64).to_ne_bytes());
        if n == 0 || self.ioctl(ELEM_LIST, &mut b).is_err() {
            return vec![];
        }
        ids.truncate(u32_at(&b, 8) as usize);
        ids
    }

    fn info(&self, id: &Id) -> io::Result<[u8; INFO]> {
        let mut b = [0u8; INFO];
        b[..ID].copy_from_slice(id);
        self.ioctl(ELEM_INFO, &mut b)?;
        Ok(b)
    }

    pub fn find(&self, iface: u32, device: u32, name: &str) -> Option<Id> {
        let b = self.info(&make_id(iface, device, name)).ok()?;
        Some(b[..ID].try_into().unwrap())
    }

    /// 整数の control の範囲
    pub fn range(&self, id: &Id) -> Option<Range> {
        let b = self.info(id).ok()?;
        if u32_at(&b, 64) != 2 {
            return None;
        }
        Some(Range { count: u32_at(&b, 72) as usize, min: i64_at(&b, 80), max: i64_at(&b, 88), db: self.db(id) })
    }

    /// TLV の dB の目盛り (DB_SCALE。alsa-lib の softvol も同じ形)
    fn db(&self, id: &Id) -> Option<(i32, i32)> {
        let mut b = [0u8; 8 + 64];
        put(&mut b, 0, u32_at(id, 0));
        put(&mut b, 4, 64);
        self.ioctl(TLV_READ, &mut b).ok()?;
        (u32_at(&b, 8) == 1).then(|| (u32_at(&b, 16) as i32, (u32_at(&b, 20) & 0xffff) as i32))
    }

    fn value(&self, id: &Id) -> io::Result<[u8; VALUE]> {
        let mut b = [0u8; VALUE];
        b[..ID].copy_from_slice(id);
        self.ioctl(ELEM_READ, &mut b)?;
        Ok(b)
    }

    /// はじめの値 (整数と真偽値)
    pub fn read(&self, id: &Id) -> Option<i64> {
        Some(i64_at(&self.value(id).ok()?, VAL))
    }

    pub fn bytes(&self, id: &Id, n: usize) -> Option<Vec<u8>> {
        Some(self.value(id).ok()?[VAL..VAL + n].to_vec())
    }

    /// count 個ともを v に
    pub fn write(&self, id: &Id, count: usize, v: i64) -> io::Result<()> {
        let mut b = [0u8; VALUE];
        b[..ID].copy_from_slice(id);
        for i in 0..count.min(128) {
            b[VAL + i * 8..VAL + i * 8 + 8].copy_from_slice(&v.to_ne_bytes());
        }
        self.ioctl(ELEM_WRITE, &mut b)
    }

    /// alsa-lib の softvol が作るものと同じ control (0 から 255、-51 dB から 0 dB)。softvol はあればそれを使う
    pub fn add_soft(&self, name: &str) -> io::Result<Id> {
        let mut b = [0u8; INFO];
        b[..ID].copy_from_slice(&make_id(IFACE_MIXER, 0, name));
        put(&mut b, 64, 2);
        // 読み書きと、TLV の読み書き
        put(&mut b, 68, 0x33);
        put(&mut b, 72, 2);
        put(&mut b, 76, 1);
        b[88..96].copy_from_slice(&255i64.to_ne_bytes());
        self.ioctl(ELEM_ADD, &mut b)?;
        let id = self.find(IFACE_MIXER, 0, name).ok_or(io::ErrorKind::NotFound)?;
        let mut t = [0u8; 8 + 16];
        for (i, v) in [u32_at(&id, 0), 16, 1, 8, -5100i32 as u32, 20].into_iter().enumerate() {
            put(&mut t, i * 4, v);
        }
        self.ioctl(TLV_WRITE, &mut t)?;
        self.write(&id, 2, 255)?;
        // 足したものは、足した口だけが書ける。ほかのプログラムも書けるように
        self.ioctl(ELEM_UNLOCK, &mut id.clone())?;
        Ok(id)
    }
}

impl Drop for Ctl {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}
