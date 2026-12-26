// /dev/uhid (Linux の drivers/hid/uhid.c): プログラムが HID の装置を作る口。Bluetooth のマウス、キーボード、コントローラーの
// 係 (aibt) が、装置の report descriptor を渡して作り、届いた report をここに書く
// - 1 度の read と write が struct uhid_event 1 つ。書くもの: CREATE2 (作る)、DESTROY (消す)、INPUT2 (report。古い
//   INPUT も)、GET_REPORT_REPLY、SET_REPORT_REPLY。読むもの: START、STOP、OPEN、CLOSE、OUTPUT (装置へ送る report)、
//   GET_REPORT (装置に聞く)。32 こで、あふれたら捨てる (Linux の uhid_queue)
// - 作った装置は Linux の hid の芯と同じく、合うドライバがあればそれが (playstation.rs: PS5 のコントローラー)、なければ
//   usbhid.rs が report descriptor を読んで (hid-generic) /dev/input/eventN にする。/sys では devices/virtual/input の下
// - 閉じると消える
// まだ: hidraw、/sys の HID の装置 (/sys/devices/virtual/misc/uhid/BBBB:VVVV:PPPP.NNNN)、CREATE (ポインタの入った古い形)、
// SET_REPORT を出すもの、GET_REPORT の 5 秒の期限
use crate::cell::Bkl;
use crate::file::{FileOps, Kind};
use crate::input::{self, Ask, Caps};
use crate::playstation::Ps;
use crate::proc;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

pub const MINOR: u32 = 239;

// enum uhid_event_type
const DESTROY: u32 = 1;
const START: u32 = 2;
const STOP: u32 = 3;
const OPEN: u32 = 4;
const CLOSE: u32 = 5;
const OUTPUT: u32 = 6;
const INPUT: u32 = 8;
const GET_REPORT: u32 = 9;
const GET_REPORT_REPLY: u32 = 10;
const CREATE2: u32 = 11;
const INPUT2: u32 = 12;
const SET_REPORT_REPLY: u32 = 14;
/// UHID_DATA_MAX と、struct uhid_event の大きさ (type と、いちばん大きい CREATE2。union は 8 にそろう: START の u64)
const DATA_MAX: usize = 4096;
const EVENT: usize = 4 + (128 + 64 + 64 + 2 + 2 + 4 * 4 + DATA_MAX).next_multiple_of(8);
/// UHID_BUFSIZE の輪に入るだけ
const QUEUE: usize = 31;

const EAGAIN: i64 = 11;
const EINVAL: i64 = 22;
const EALREADY: i64 = 114;
const EOPNOTSUPP: i64 = 95;

/// 作った装置のドライバ
enum Driver {
    /// まだ (START だけ出した) か、あてるもののない装置
    None,
    Generic(crate::usbhid::Report),
    Ps(Ps),
}

struct Hid {
    name: String,
    phys: String,
    uniq: String,
    /// bus、vendor、product、version
    id: [u16; 4],
    driver: Driver,
    input: Option<usize>,
    open: bool,
}

/// 開いた口
#[derive(Default)]
struct Dev {
    hid: Option<Hid>,
    /// 読まれるのを待つもの (種類と中身。のこりは 0)
    queue: VecDeque<(u32, Vec<u8>)>,
    /// 最後に出した GET_REPORT の番号
    asked: u32,
}

static DEVS: Bkl<BTreeMap<usize, Dev>> = Bkl::new(BTreeMap::new());
static NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);

fn chan(id: usize) -> usize {
    &DEVS as *const _ as usize + id
}

fn text(b: &[u8]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len() - 1);
    String::from_utf8_lossy(&b[..n]).into()
}

pub fn init() {
    crate::file::register_misc(MINOR, |_| {
        let id = NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        DEVS.get().insert(id, Dev::default());
        Ok(Kind::Ops(Rc::new(Uhid { id })))
    });
    crate::fs::add_dev("uhid", 0o600, false, 10, MINOR);
}

/// input.rs から: 開いたか閉じた、震え、LED
fn ask(id: usize, what: Ask) {
    let Some(d) = DEVS.get().get_mut(&id) else { return };
    match what {
        Ask::Open(on) => d.open(id, on),
        Ask::Rumble(strong, weak) => {
            if let Some(Hid { driver: Driver::Ps(p), .. }) = &mut d.hid {
                let out = p.rumble(strong, weak);
                d.output(id, &out);
            }
        }
        Ask::Leds(on) => {
            if let Some(Hid { driver: Driver::Generic(r), .. }) = &d.hid
                && let Some((_, b)) = r.led_report(on).filter(|(_, b)| b.len() <= DATA_MAX)
            {
                // まだ読まれていないものは、いまの様子のものに (Linux の led_work も、つづいたものは 1 つにまとまる)
                d.queue.pop_back_if(|q| q.0 == OUTPUT);
                d.output(id, &b);
            }
        }
    }
}

impl Dev {
    fn push(&mut self, id: usize, typ: u32, body: Vec<u8>) {
        if self.queue.len() < QUEUE {
            self.queue.push_back((typ, body));
            proc::wakeup(chan(id));
            proc::poll_wake(chan(id));
        }
    }

    fn open(&mut self, id: usize, on: bool) {
        if let Some(h) = self.hid.as_mut().filter(|h| h.open != on) {
            h.open = on;
            self.push(id, if on { OPEN } else { CLOSE }, Vec::new());
        }
    }

    /// 装置へ送る report (struct uhid_output_req: data、size、rtype (UHID_OUTPUT_REPORT))
    fn output(&mut self, id: usize, data: &[u8]) {
        let mut b = alloc::vec![0u8; DATA_MAX + 3];
        b[..data.len()].copy_from_slice(data);
        b[DATA_MAX..DATA_MAX + 2].copy_from_slice(&(data.len() as u16).to_le_bytes());
        b[DATA_MAX + 2] = 1;
        self.push(id, OUTPUT, b);
    }

    /// 装置を作る (struct uhid_create2_req: name[128]、phys[64]、uniq[64]、rd_size、bus、vendor、product、version、
    /// country、rd_data)
    fn create(&mut self, id: usize, b: &[u8]) -> Result<(), i64> {
        if self.hid.is_some() {
            return Err(-EALREADY);
        }
        let u16at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let n = u16at(256) as usize;
        if n == 0 || n > DATA_MAX {
            return Err(-EINVAL);
        }
        let rd = &b[276..276 + n];
        let ids = [u16at(258), u16at(260), u16at(264), u16at(268)];
        let mut h = Hid { name: text(&b[..128]), phys: text(&b[128..192]), uniq: text(&b[192..256]), id: ids, driver: Driver::None, input: None, open: false };
        crate::usb::HID_NUM.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        // UHID_START の dev_flags: 番号のある report (FEATURE、OUTPUT、INPUT)
        let flags = crate::usbhid::numbered(rd) as u64;
        if Ps::matches(ids) {
            h.driver = Driver::Ps(Ps::new(ids));
        } else if let Some(r) = crate::usbhid::parse(rd) {
            h.input = input::add(h.name.clone(), Caps { id: ids, bits: r.bits.clone(), abs: r.abs.clone(), ..h.caps(id) });
            h.driver = Driver::Generic(r);
        }
        self.hid = Some(h);
        self.push(id, START, flags.to_le_bytes().to_vec());
        match &self.hid {
            Some(Hid { driver: Driver::Ps(_), .. }) => {
                self.open(id, true);
                self.next(id);
            }
            // キーボードは、画面のコンソールがいつも開いている
            Some(Hid { driver: Driver::Generic(r), .. }) if r.bits[1].iter().take(0x100 / 8).any(|&x| x != 0) => self.open(id, true),
            _ => {}
        }
        Ok(())
    }

    /// PS のコントローラー: つぎの feature を聞くか、聞きおわったら入力の装置を作る
    fn next(&mut self, id: usize) {
        let Some(h) = &mut self.hid else { return };
        let Driver::Ps(p) = &mut h.driver else { return };
        if let Some(num) = p.want() {
            self.asked += 1;
            let mut b = self.asked.to_le_bytes().to_vec();
            // rnum と rtype (UHID_FEATURE_REPORT は 0)
            b.extend([num, 0]);
            return self.push(id, GET_REPORT, b);
        }
        if h.input.is_some() {
            return;
        }
        let (caps, out) = (p.caps(), p.start());
        h.uniq = p.uniq();
        h.input = input::add(h.name.clone(), Caps { id: caps.id, bits: caps.bits, abs: caps.abs, rest: caps.rest, ..h.caps(id) });
        for o in out {
            self.output(id, &o);
        }
    }

    fn reply(&mut self, id: usize, b: &[u8]) {
        let u16at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        if u32::from_le_bytes([b[0], b[1], b[2], b[3]]) != self.asked {
            return;
        }
        let Some(Hid { driver, name, .. }) = &mut self.hid else { return };
        let Driver::Ps(p) = driver else { return };
        let n = (u16at(6) as usize).min(DATA_MAX);
        if u16at(4) != 0 || !p.reply(&b[8..8 + n]) {
            println!("playstation: {}: feature report {:#x} failed", name, p.want().unwrap_or(0));
            *driver = Driver::None;
            return;
        }
        self.next(id);
    }

    /// 届いた report
    fn input(&mut self, id: usize, data: &[u8]) {
        let Some(Hid { driver, input: Some(n), .. }) = &mut self.hid else { return };
        match driver {
            Driver::Generic(r) => {
                // 短い report は 0 で埋める (Linux の hid_report_raw_event)
                let mut b = data.to_vec();
                b.resize(data.len() + r.max_bytes(), 0);
                if let Some((keys, absv)) = input::state(*n) {
                    let mut out = Vec::new();
                    crate::usbhid::process(r, &b, keys, absv, &mut out);
                    input::report(*n, &out);
                }
            }
            Driver::Ps(p) => {
                let (evs, out) = p.input(data);
                input::inject(*n, &evs);
                if let Some(o) = out {
                    self.output(id, &o);
                }
            }
            Driver::None => {}
        }
    }

    fn destroy(&mut self, id: usize) -> Result<(), i64> {
        let n = self.hid.as_ref().ok_or(-EINVAL)?.input;
        if let Some(n) = n {
            // 閉じたことは、消してから 1 度だけ
            if let Some(h) = &mut self.hid {
                h.input = None;
            }
            input::remove(n);
        }
        self.open(id, false);
        self.hid = None;
        self.push(id, STOP, Vec::new());
        Ok(())
    }
}

impl Hid {
    fn caps(&self, id: usize) -> Caps {
        Caps { strs: Some((self.phys.clone(), self.uniq.clone())), hook: Some((ask, id)), ..Default::default() }
    }
}

struct Uhid {
    id: usize,
}

impl Uhid {
    fn dev(&self) -> &'static mut Dev {
        DEVS.get().entry(self.id).or_default()
    }
}

impl FileOps for Uhid {
    fn describe(&self) -> String {
        "/dev/uhid".into()
    }
    fn opened(&self) -> bool {
        true
    }
    fn stream(&self) -> bool {
        true
    }
    fn lockable(&self) -> bool {
        true
    }
    /// 1 つ読む (Linux の uhid_char_read: 4 バイトより小さいと EINVAL。大きさが足りなければ切る)
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        if dst.len() < 4 {
            return Err(crate::why::inval());
        }
        loop {
            if let Some((typ, body)) = self.dev().queue.pop_front() {
                let n = dst.len().min(EVENT);
                dst[..n].fill(0);
                dst[..4].copy_from_slice(&typ.to_le_bytes());
                let k = body.len().min(n - 4);
                dst[4..4 + k].copy_from_slice(&body[..k]);
                return Ok(n);
            }
            if nonblock {
                return Err(-EAGAIN);
            }
            proc::sleep(chan(self.id))?;
        }
    }
    /// 1 つ書く (Linux の uhid_char_write: 短ければのこりは 0)
    fn write(&self, src: &[u8], _nonblock: bool) -> Result<usize, i64> {
        if src.len() < 4 {
            return Err(crate::why::inval());
        }
        let (id, d) = (self.id, self.dev());
        let typ = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
        let len = src.len().min(EVENT);
        let mut b = alloc::vec![0u8; EVENT - 4];
        b[..len - 4].copy_from_slice(&src[4..len]);
        let live = if d.hid.is_some() { Ok(()) } else { Err(-EINVAL) };
        match typ {
            CREATE2 => d.create(id, &b)?,
            DESTROY => d.destroy(id)?,
            // struct uhid_input2_req: size、data。古い uhid_input_req: data、size
            INPUT2 => {
                live?;
                let n = (u16::from_le_bytes([b[0], b[1]]) as usize).min(DATA_MAX);
                d.input(id, &b[2..2 + n]);
            }
            INPUT => {
                live?;
                let n = (u16::from_le_bytes([b[DATA_MAX], b[DATA_MAX + 1]]) as usize).min(DATA_MAX);
                d.input(id, &b[..n]);
            }
            GET_REPORT_REPLY => {
                live?;
                d.reply(id, &b);
            }
            SET_REPORT_REPLY => live?,
            _ => return Err(-EOPNOTSUPP),
        }
        Ok(src.len())
    }
    fn stat(&self) -> crate::file::Stat {
        crate::file::Stat::dev(crate::vfs::S_IFCHR | 0o600, 10 << 8 | MINOR as u64)
    }
    fn mount(&self) -> (u64, bool) {
        crate::file::dev_mount(&self.describe())
    }
    fn readiness(&self) -> (bool, bool, bool) {
        (!self.dev().queue.is_empty(), true, false)
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(alloc::vec![chan(self.id)])
    }
    fn debug_state(&self, _desc: &str, _rw: &str) -> Option<String> {
        self.dev().hid.as_ref().map(|h| format!("uhid {} {:04x}:{:04x}", h.name, h.id[1], h.id[2]))
    }
    fn release(&self) {
        let _ = self.dev().destroy(self.id);
        DEVS.get().remove(&self.id);
    }
}
