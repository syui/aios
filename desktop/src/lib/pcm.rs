// いま鳴っている音を録る口 (カード 0 の録音の口 31。kernel/src/sndmon.rs) を、alsa-lib なしで、じかに読む: S16、48 kHz、2 チャンネル
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

pub const DEV: &str = "/dev/snd/pcmC0D31c";
pub const RATE: u64 = 48000;
const HW_PARAMS: u64 = 0xc260_4111;
const SW_PARAMS: u64 = 0xc088_4113;
const PREPARE: u64 = 0x4140;
const START: u64 = 0x4142;
const READI: u64 = 0x8018_4151;
const PERIOD: u32 = 480;
const BUFFER: u32 = 96000;

pub struct Pcm {
    file: File,
}

impl Pcm {
    pub fn open() -> io::Result<Pcm> {
        let file = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(DEV)?;
        let p = Pcm { file };
        // struct snd_pcm_hw_params: mask 3 つ (4 から 32 バイトずつ)、interval 12 こ (260 から 12 バイトずつ)
        let mut h = [0u8; 608];
        let put = |h: &mut [u8], o: usize, v: u32| h[o..o + 4].copy_from_slice(&v.to_ne_bytes());
        h[4..100].fill(0xff);
        (0..12).for_each(|i| put(&mut h, 260 + i * 12 + 4, u32::MAX));
        // access: RW_INTERLEAVED (3)、format: S16_LE (2)
        for (i, bit) in [(0, 3), (1, 2)] {
            h[4 + i * 32..4 + i * 32 + 32].fill(0);
            put(&mut h, 4 + i * 32, 1 << bit);
        }
        // channels (10)、rate (11)、period_size (13)、buffer_size (17)。interval は 8 番から。4 は整数の印
        for (k, v) in [(10, 2), (11, RATE as u32), (13, PERIOD), (17, BUFFER)] {
            let o = 260 + (k - 8) * 12;
            put(&mut h, o, v);
            put(&mut h, o + 4, v);
            put(&mut h, o + 8, 4);
        }
        put(&mut h, 512, u32::MAX);
        p.ioctl(HW_PARAMS, h.as_mut_ptr() as *mut _)?;
        // struct snd_pcm_sw_params
        let mut s = [0u8; 136];
        s[4..8].copy_from_slice(&1u32.to_ne_bytes());
        for (o, v) in [(16, PERIOD as u64), (32, 1), (40, BUFFER as u64)] {
            s[o..o + 8].copy_from_slice(&v.to_ne_bytes());
        }
        p.ioctl(SW_PARAMS, s.as_mut_ptr() as *mut _)?;
        Ok(p)
    }

    fn ioctl(&self, req: u64, arg: *mut libc::c_void) -> io::Result<()> {
        if unsafe { libc::ioctl(self.file.as_raw_fd(), req as _, arg) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// はじめから録りはじめる (あふれたあとも)
    pub fn start(&self) -> io::Result<()> {
        self.ioctl(PREPARE, std::ptr::null_mut())?;
        self.ioctl(START, std::ptr::null_mut())
    }

    /// 録れている分 (左右で 1 組)。まだなら空。あふれていたら Err (EPIPE)
    pub fn read(&self, out: &mut Vec<[i16; 2]>) -> io::Result<()> {
        let mut b = [[0i16; 2]; 4800];
        loop {
            // struct snd_xferi: 読めた数、場所、数
            let mut x = [0u64, b.as_mut_ptr() as u64, b.len() as u64];
            match self.ioctl(READI, x.as_mut_ptr() as *mut _) {
                Ok(()) => out.extend_from_slice(&b[..x[0] as usize]),
                Err(e) if e.raw_os_error() == Some(libc::EAGAIN) => return Ok(()),
                Err(e) => return Err(e),
            }
            if (x[0] as usize) < b.len() {
                return Ok(());
            }
        }
    }
}
