// Bluetooth の部品 (コントローラー) との道: USB のもの (Linux の drivers/bluetooth/btusb.c と同じ使いかたを、usbfs で) と、
// テストのまね (Unix ソケットに、種類の 1 バイトをつけて: H4)
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::Mutex;

pub enum Packet {
    Event(Vec<u8>),
    Acl(Vec<u8>),
}

/// struct usbdevfs_urb
#[repr(C)]
struct Urb {
    typ: u8,
    endpoint: u8,
    status: i32,
    flags: u32,
    buffer: *mut u8,
    buffer_length: i32,
    actual_length: i32,
    start_frame: i32,
    packets: i32,
    error_count: i32,
    signr: u32,
    context: usize,
}

/// struct usbdevfs_ctrltransfer
#[repr(C)]
struct Control {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    timeout: u32,
    data: *const u8,
}

const CONTROL: u64 = 0xc018_5500;
const SUBMIT: u64 = 0x8038_550a;
const REAP_NOW: u64 = 0x4008_550d;
const CLAIM: u64 = 0x8004_550f;
const URB_INTERRUPT: u8 = 1;
const URB_BULK: u8 = 3;
/// イベントの端点と、データの端点 (どの部品も同じ: Core Specification Vol 4 Part B)
const EVENT_IN: u8 = 0x81;
const ACL_IN: u8 = 0x82;
const ACL_OUT: u8 = 0x02;

fn ioctl(fd: RawFd, req: u64, arg: *mut libc::c_void) -> io::Result<i32> {
    let r = unsafe { libc::ioctl(fd, req as _, arg) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

/// 出してある転送と、つなぎあわせているところ
#[derive(Default)]
struct Flight {
    urbs: HashMap<usize, (Box<Urb>, Vec<u8>)>,
    event: Vec<u8>,
    acl: Vec<u8>,
}

pub struct Usb {
    file: File,
    flight: Mutex<Flight>,
}

// Urb の中のポインタは、いっしょに持っている Vec のもの
unsafe impl Send for Flight {}

pub enum Port {
    Usb(Usb),
    Socket(UnixStream, Mutex<Vec<u8>>),
}

fn hex(path: &str) -> Option<u32> {
    u32::from_str_radix(fs::read_to_string(path).ok()?.trim(), 16).ok()
}

/// Bluetooth の USB の部品をさがす: 口 0 の class が e0/01/01 のもの。/dev/bus/usb のノード
pub fn find() -> Option<String> {
    let mut all: Vec<_> = fs::read_dir("/sys/bus/usb/devices").ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    all.sort();
    all.into_iter().find_map(|n| {
        let base = n.strip_suffix(":1.0")?;
        let p = format!("/sys/bus/usb/devices/{}", n);
        if [("bInterfaceClass", 0xe0), ("bInterfaceSubClass", 1), ("bInterfaceProtocol", 1)].iter().any(|(f, v)| hex(&format!("{}/{}", p, f)) != Some(*v)) {
            return None;
        }
        let num = |f: &str| fs::read_to_string(format!("/sys/bus/usb/devices/{}/{}", base, f)).ok()?.trim().parse::<u32>().ok();
        Some(format!("/dev/bus/usb/{:03}/{:03}", num("busnum")?, num("devnum")?))
    })
}

impl Usb {
    pub fn open(path: &str) -> io::Result<Usb> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let mut n = 0u32;
        ioctl(file.as_raw_fd(), CLAIM, &mut n as *mut _ as _)?;
        let u = Usb { file, flight: Mutex::default() };
        // 受けとるところ。端点の 1 パケットの大きさにすると、ちょうどの長さで終わっても待たされない (大きさは、ノードから
        // 読める descriptor に。端点のものは長さ 7、種類 5、番地、属性、大きさ)
        let mut d = vec![0; 1024];
        let n = (&u.file).read(&mut d)?;
        let size = |ep: u8| {
            let mut b = &d[..n];
            while let [len, typ, rest @ ..] = b {
                if *typ == 5 && rest.first() == Some(&ep) && rest.len() >= 4 {
                    return u16::from_le_bytes([rest[2], rest[3]]) as usize & 0x7ff;
                }
                b = b.get((*len as usize).max(2)..).unwrap_or(&[]);
            }
            0
        };
        for _ in 0..4 {
            u.submit(URB_INTERRUPT, EVENT_IN, vec![0; size(EVENT_IN).max(16)])?;
        }
        for _ in 0..16 {
            u.submit(URB_BULK, ACL_IN, vec![0; size(ACL_IN).max(64)])?;
        }
        Ok(u)
    }

    fn submit(&self, typ: u8, endpoint: u8, mut buf: Vec<u8>) -> io::Result<()> {
        let mut f = self.flight.lock().unwrap();
        let mut urb = Box::new(Urb { typ, endpoint, status: 0, flags: 0, buffer: buf.as_mut_ptr(), buffer_length: buf.len() as i32, actual_length: 0, start_frame: 0, packets: 0, error_count: 0, signr: 0, context: 0 });
        let p: *mut Urb = &mut *urb;
        ioctl(self.file.as_raw_fd(), SUBMIT, p as _)?;
        f.urbs.insert(p as usize, (urb, buf));
        Ok(())
    }

    /// 終わった転送をみな受けとる
    fn reap(&self, out: &mut Vec<Packet>) -> io::Result<()> {
        loop {
            let mut p = 0usize;
            if let Err(e) = ioctl(self.file.as_raw_fd(), REAP_NOW, &mut p as *mut _ as _) {
                return if e.raw_os_error() == Some(libc::EAGAIN) { Ok(()) } else { Err(e) };
            }
            let Some((urb, buf)) = self.flight.lock().unwrap().urbs.remove(&p) else { continue };
            if urb.endpoint == ACL_OUT {
                continue;
            }
            if urb.status != 0 {
                return Err(io::Error::from_raw_os_error(-urb.status));
            }
            {
                let mut f = self.flight.lock().unwrap();
                let data = &buf[..urb.actual_length as usize];
                if urb.endpoint == EVENT_IN {
                    f.event.extend(data);
                    while f.event.len() >= 2 && f.event.len() >= 2 + f.event[1] as usize {
                        let n = 2 + f.event[1] as usize;
                        out.push(Packet::Event(f.event.drain(..n).collect()));
                    }
                } else {
                    f.acl.extend(data);
                    while f.acl.len() >= 4 && f.acl.len() >= 4 + u16::from_le_bytes([f.acl[2], f.acl[3]]) as usize {
                        let n = 4 + u16::from_le_bytes([f.acl[2], f.acl[3]]) as usize;
                        out.push(Packet::Acl(f.acl.drain(..n).collect()));
                    }
                }
            }
            self.submit(urb.typ, urb.endpoint, buf)?;
        }
    }
}

impl Port {
    pub fn fd(&self) -> (RawFd, i16) {
        match self {
            // usbfs は、終わった転送があると POLLOUT
            Port::Usb(u) => (u.file.as_raw_fd(), libc::POLLOUT),
            Port::Socket(s, _) => (s.as_raw_fd(), libc::POLLIN),
        }
    }

    pub fn recv(&self) -> io::Result<Vec<Packet>> {
        let mut out = vec![];
        match self {
            Port::Usb(u) => u.reap(&mut out)?,
            Port::Socket(s, rest) => {
                let mut b = [0u8; 4096];
                let n = (&*s).read(&mut b)?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                let mut r = rest.lock().unwrap();
                r.extend(&b[..n]);
                loop {
                    let n = match r[..] {
                        [4, _, n, ..] => 3 + n as usize,
                        [2, _, _, lo, hi, ..] => 5 + u16::from_le_bytes([lo, hi]) as usize,
                        _ => break,
                    };
                    if r.len() < n {
                        break;
                    }
                    let p: Vec<u8> = r.drain(..n).collect();
                    out.push(if p[0] == 4 { Packet::Event(p[1..].to_vec()) } else { Packet::Acl(p[1..].to_vec()) });
                }
            }
        }
        Ok(out)
    }

    pub fn command(&self, b: &[u8]) -> io::Result<()> {
        match self {
            Port::Usb(u) => {
                let mut c = Control { request_type: 0x20, request: 0, value: 0, index: 0, length: b.len() as u16, timeout: 2000, data: b.as_ptr() };
                ioctl(u.file.as_raw_fd(), CONTROL, &mut c as *mut _ as _).map(|_| ())
            }
            Port::Socket(s, _) => (&*s).write_all(&[&[1], b].concat()),
        }
    }

    pub fn acl(&self, b: Vec<u8>) -> io::Result<()> {
        match self {
            Port::Usb(u) => u.submit(URB_BULK, ACL_OUT, b),
            Port::Socket(s, _) => (&*s).write_all(&[&[2], &b[..]].concat()),
        }
    }
}
