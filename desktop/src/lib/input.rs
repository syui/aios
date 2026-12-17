// キーボードやマウス (/dev/input/eventN、Linux の evdev と同じ形)。あとからつないだもの (USB、Bluetooth) は inotify で
// 気づいて開き、外したものは閉じる。ゲームのコントローラーと動きのセンサーは開かない (ゲームがじかに読む)
#![allow(dead_code)]
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

pub const EV_KEY: u16 = 1;
const BTN_JOYSTICK: usize = 0x120;
const BTN_GAMEPAD: usize = 0x130;
const PROP_BUTTONPAD: usize = 2;
const PROP_ACCELEROMETER: usize = 6;

pub struct Event {
    pub typ: u16,
    pub code: u16,
    pub value: i32,
}

struct Dev {
    /// eventN の N
    num: u32,
    file: File,
    /// 押しているキー (外したときに離す)
    down: Vec<u16>,
    gone: bool,
}

pub struct Inputs {
    devs: Vec<Dev>,
    /// /dev/input の inotify
    watch: Option<File>,
}

/// _IOR('E', nr, len)
fn ask(f: &File, nr: u32, b: &mut [u8]) -> bool {
    let req = 2u32 << 30 | (b.len() as u32) << 16 | 0x45 << 8 | nr;
    unsafe { libc::ioctl(f.as_raw_fd(), req as _, b.as_mut_ptr()) >= 0 }
}

/// 画面の操作に使う装置か
fn wanted(f: &File) -> bool {
    let (mut keys, mut props) = ([0u8; 96], [0u8; 8]);
    // EVIOCGBIT(EV_KEY)、EVIOCGPROP
    ask(f, 0x21, &mut keys);
    ask(f, 0x09, &mut props);
    let has = |b: &[u8], i: usize| b[i / 8] >> (i % 8) & 1 != 0;
    !has(&keys, BTN_JOYSTICK) && !has(&keys, BTN_GAMEPAD) && !has(&props, PROP_BUTTONPAD) && !has(&props, PROP_ACCELEROMETER)
}

impl Inputs {
    /// /dev/input/event* をぜんぶ開く
    pub fn open() -> Inputs {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        let watch = (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) });
        // 装置が 1 つもないと /dev/input もない。できたら気づくように /dev も見る
        for (dir, mask) in [(c"/dev/input", libc::IN_CREATE | libc::IN_DELETE), (c"/dev", libc::IN_CREATE)] {
            unsafe { libc::inotify_add_watch(fd, dir.as_ptr(), mask) };
        }
        let mut i = Inputs { devs: vec![], watch };
        i.scan();
        i
    }

    fn scan(&mut self) {
        for d in &mut self.devs {
            // EVIOCGVERSION: 外したものは ENODEV
            d.gone |= !ask(&d.file, 0x01, &mut [0u8; 4]);
        }
        for num in 0..32 {
            if self.devs.iter().any(|d| d.num == num && !d.gone) {
                continue;
            }
            let open = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(format!("/dev/input/event{}", num));
            if let Ok(file) = open
                && wanted(&file)
            {
                self.devs.push(Dev { num, file, down: vec![], gone: false });
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.devs.is_empty()
    }

    /// 待つもの (番号は read の i)
    pub fn fds(&mut self) -> Vec<RawFd> {
        self.devs.retain(|d| !d.gone || !d.down.is_empty());
        self.devs.iter().map(|d| &d.file).chain(&self.watch).map(|f| f.as_raw_fd()).collect()
    }

    /// i 番目のものから、来ているイベントを読む
    pub fn read(&mut self, i: usize) -> Vec<Event> {
        let mut b = [0u8; 24 * 64];
        let Some(d) = self.devs.get_mut(i) else {
            while self.watch.as_mut().is_some_and(|w| w.read(&mut b).is_ok_and(|n| n > 0)) {}
            self.scan();
            return vec![];
        };
        let n = match d.file.read(&mut b) {
            Ok(n) if n > 0 => n,
            Err(e) if matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::EINTR)) => 0,
            _ => {
                // 外した: 押したままのキーを離す
                d.gone = true;
                return d.down.drain(..).map(|code| Event { typ: EV_KEY, code, value: 0 }).collect();
            }
        };
        let evs: Vec<Event> = b[..n - n % 24]
            .chunks(24)
            .map(|e| Event { typ: u16::from_le_bytes([e[16], e[17]]), code: u16::from_le_bytes([e[18], e[19]]), value: i32::from_le_bytes(e[20..24].try_into().unwrap()) })
            .collect();
        for e in evs.iter().filter(|e| e.typ == EV_KEY && e.value != 2) {
            d.down.retain(|k| *k != e.code);
            if e.value == 1 {
                d.down.push(e.code);
            }
        }
        evs
    }
}
