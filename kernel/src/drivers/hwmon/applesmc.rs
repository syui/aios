// Apple の SMC (System Management Controller。Intel の Mac): ファンの回転数と、あちこちの温度を読む。モジュール applesmc
// (modprobe applesmc)。/sys/class/hwmon に出すのは hwmon.rs (Linux の drivers/hwmon/applesmc.c と同じ名前)
//
// ACPI の APP0001 の I/O ポートで話す: base + 0 がデータ、base + 4 が命令 (読むと様子)、base + 0x1e がしくじりのわけ。値には 4 文字の
// 名前 (キー) と型がある。キーは名前の順にならんでいて、番号からも引ける:
//   FNum  ファンの数。FnAc、FnMn、FnMx、FnTg、FnSf は回転数 (fpe2: 下の 2 ビットが小数)、FnID は場所の名前
//   T...  温度 (sp78: 符号つきで、下の 8 ビットが小数)。TC0D は CPU、TB0T は電池など。はじめに 1 度、みな数える
// 読むだけ (ファンの速さは SMC が決める。キーに書く命令は出さない)。1 バイトごとに SMC の返事を待つので、待ちが長ければ大きなロックを
// 放して眠る。1 度に話すのはひとり (BUSY)。まだ: T2 のある Mac の型 (flt)、加速度と光のセンサー、キーボードの明かり
use crate::hwmon::{Chip, Kind, Sensor};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering::Relaxed};

/// ACPI の _HID と、_CRS が読めないときのポート
pub const HID: &str = "APP0001";
const BASE: u16 = 0x300;

const DATA: u16 = 0;
const CMD: u16 = 4;
const WHY: u16 = 0x1e;

/// 様子: 読むデータがある、まだ受けとれない、命令の途中
const ST_DATA: u8 = 1;
const ST_FULL: u8 = 2;
const ST_ON: u8 = 4;

const READ: u8 = 0x10;
const KEY_AT: u8 = 0x12;
const KEY_INFO: u8 = 0x13;

/// 1 バイトの返事を待つ長さ (Linux は 0.13 秒)
const WAIT_NS: u64 = 130_000_000;
const QUIT_NS: u64 = 5_000_000;
const EIO: i64 = 5;

type Key = [u8; 4];

static PORT: AtomicU16 = AtomicU16::new(0);
/// だれかが話している (眠って待つあいだ、ほかの人が割りこまない)
static BUSY: AtomicBool = AtomicBool::new(false);

fn chan() -> usize {
    &BUSY as *const _ as usize
}

fn inb(port: u16) -> u8 {
    crate::arch::port_in(port, 1) as u8
}

fn outb(port: u16, v: u8) {
    crate::arch::port_out(port, 1, v as u64);
}

/// SMC と話しているあいだ (落とすと次の人へ)
struct Talk(u16);

impl Drop for Talk {
    fn drop(&mut self) {
        BUSY.store(false, Relaxed);
        crate::proc::wakeup(chan());
    }
}

impl Talk {
    fn begin() -> Talk {
        while BUSY.swap(true, Relaxed) {
            crate::proc::sleep_nointr(chan());
        }
        Talk(PORT.load(Relaxed))
    }

    fn status(&self) -> u8 {
        inb(self.0 + CMD)
    }

    /// 様子の mask のビットが want になるまで待つ。はじめの 50 us は回って、それからは眠って (50 us から倍に)
    fn wait(&self, mask: u8, want: u8) -> Result<(), i64> {
        self.wait_or(mask, want, WAIT_NS)
    }

    /// 命令の途中の印が quit ns のあいだ消えていたら、待たずにあきらめる (キーがなければ、SMC は命令をやめている)
    fn wait_or(&self, mask: u8, want: u8, quit: u64) -> Result<(), i64> {
        let start = crate::timer::uptime_ns();
        let mut nap = 50_000;
        let mut on = start;
        loop {
            let st = self.status();
            if st & mask == want {
                return Ok(());
            }
            let now = crate::timer::uptime_ns();
            if st & ST_ON != 0 {
                on = now;
            }
            if now - start > WAIT_NS || now - on > quit {
                return Err(-EIO);
            }
            if now - start < 50_000 {
                core::hint::spin_loop();
                continue;
            }
            crate::proc::sleep_nointr_until_ns(chan(), now + nap);
            nap = (nap * 2).min(5_000_000);
        }
    }

    /// 前の命令が途中で止まっていれば、新しい命令で終わらせる
    fn ready(&self) -> Result<(), i64> {
        if self.wait(ST_ON, 0).is_ok() {
            return Ok(());
        }
        outb(self.0 + CMD, READ);
        self.wait(ST_ON, 0)
    }

    /// データを 1 バイト。受けとれるようになって、命令の途中なら
    fn put(&self, b: u8) -> Result<(), i64> {
        self.wait(ST_FULL, 0)?;
        self.wait_or(ST_ON, ST_ON, QUIT_NS)?;
        outb(self.0 + DATA, b);
        Ok(())
    }

    /// 命令 cmd に arg (キーか番号) を渡して、答えの out.len() バイトを読む
    fn ask(&self, cmd: u8, arg: Key, out: &mut [u8]) -> Result<(), i64> {
        self.ready()?;
        self.wait(ST_FULL, 0)?;
        outb(self.0 + CMD, cmd);
        for b in arg {
            self.put(b)?;
        }
        self.put(out.len() as u8)?;
        for x in out.iter_mut() {
            self.wait_or(ST_DATA | ST_ON, ST_DATA | ST_ON, QUIT_NS)?;
            *x = inb(self.0 + DATA);
        }
        // のこりがあれば捨てて、終わるのを見とどける
        for _ in 0..16 {
            if self.status() & ST_DATA == 0 {
                break;
            }
            inb(self.0 + DATA);
        }
        self.wait(ST_ON, 0)
    }

    fn read<const N: usize>(&self, key: Key) -> Result<[u8; N], i64> {
        let mut b = [0; N];
        self.ask(READ, key, &mut b)?;
        Ok(b)
    }

    /// i 番目のキー (名前の順)
    fn key_at(&self, i: u32) -> Result<Key, i64> {
        let mut k = [0; 4];
        self.ask(KEY_AT, i.to_be_bytes(), &mut k)?;
        Ok(k)
    }

    /// キーの (長さ, 型)
    fn info(&self, key: Key) -> Result<(u8, Key), i64> {
        let mut b = [0; 6];
        self.ask(KEY_INFO, key, &mut b)?;
        Ok((b[0], [b[1], b[2], b[3], b[4]]))
    }

    /// 名前が from かそれより後のはじめのキーの番号 (キーは n 個)
    fn first(&self, n: u32, from: Key) -> Result<u32, i64> {
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.key_at(mid)? < from { lo = mid + 1 } else { hi = mid }
        }
        Ok(lo)
    }
}

/// sp78 を 1000 分の 1 度に、fpe2 を回転数に
fn milli(b: [u8; 2]) -> i64 {
    i16::from_be_bytes(b) as i64 * 1000 / 256
}

fn rpm(b: [u8; 2]) -> i64 {
    (u16::from_be_bytes(b) >> 2) as i64
}

/// hwmon.rs から: センサー s のいまの値
fn value(s: &Sensor) -> Result<i64, i64> {
    let key: Key = s.id.to_be_bytes();
    let t = Talk::begin();
    match s.kind {
        Kind::Temp => t.read(key).map(milli),
        Kind::FanManual => t.read(key).map(|b| (u16::from_be_bytes(b) >> s.n & 1) as i64),
        _ => t.read(key).map(rpm),
    }
}

fn sensors(t: &Talk) -> Vec<Sensor> {
    let mut v = Vec::new();
    let fans = t.read::<1>(*b"FNum").map_or(0, |b| b[0].min(10));
    for n in 0..fans {
        let key = |s: &[u8; 2]| [b'F', b'0' + n, s[0], s[1]];
        // FnID: はじめの 4 バイトのあとが名前 (あまりは空白か 0)
        let id = t.read::<16>(key(b"ID")).ok();
        let label: String = id.map_or(String::new(), |b| b[4..].iter().take_while(|&&c| c != 0).filter(|c| (0x20..0x7f).contains(*c)).map(|&c| c as char).collect());
        let label = Some(label.trim()).filter(|s| !s.is_empty()).map_or_else(|| format!("Fan {}", n + 1), String::from);
        let kinds = [(Kind::FanInput, b"Ac"), (Kind::FanMin, b"Mn"), (Kind::FanMax, b"Mx"), (Kind::FanTarget, b"Tg"), (Kind::FanSafe, b"Sf")];
        for (kind, k) in kinds.into_iter().filter(|(_, k)| t.info(key(k)).is_ok_and(|i| i == (2, *b"fpe2"))) {
            v.push(Sensor { kind, n, label: label.clone(), id: u32::from_be_bytes(key(k)) });
        }
        // だれかがファンの速さを決めている印 (ファンごとに 1 ビット)
        if t.info(*b"FS! ").is_ok_and(|i| i.0 == 2) {
            v.push(Sensor { kind: Kind::FanManual, n, label, id: u32::from_be_bytes(*b"FS! ") });
        }
    }
    let count = t.read(*b"#KEY").map_or(0, u32::from_be_bytes).min(4096);
    let (Ok(from), Ok(to)) = (t.first(count, *b"T\0\0\0"), t.first(count, *b"U\0\0\0")) else { return v };
    let temps = (from..to).filter_map(|i| t.key_at(i).ok()).filter(|&k| t.info(k).is_ok_and(|i| i == (2, *b"sp78")));
    for (n, k) in temps.take(255).enumerate() {
        v.push(Sensor { kind: Kind::Temp, n: n as u8, label: k.iter().map(|&c| if c.is_ascii_graphic() { c as char } else { '?' }).collect(), id: u32::from_be_bytes(k) });
    }
    v
}

/// モジュール applesmc を読みこんだ: SMC を見つけて、センサーを数える
pub fn init() -> bool {
    let Some((name, node)) = crate::sysacpi::by_hid(HID) else { return false };
    let crs = match crate::aml::eval_child(node, b"_CRS", &[]) {
        Some(crate::aml::Obj::Buf(b)) => io_port(&b),
        _ => None,
    };
    PORT.store(crs.unwrap_or(BASE), Relaxed);
    let t = Talk::begin();
    // 口がなければ、読むと 0xff
    if t.status() == 0xff {
        return false;
    }
    let Ok(r) = t.read::<6>(*b"REV ") else {
        println!("applesmc: no answer from port {:#x} (status {:#x}, reason {:#x})", t.0, t.status(), inb(t.0 + WHY));
        return false;
    };
    let v = sensors(&t);
    drop(t);
    let count = |f: fn(&Kind) -> bool| v.iter().filter(|s| f(&s.kind)).count();
    println!("applesmc: SMC {:x}.{:x}{:x}{:x}: {} fans, {} temperatures", r[0], r[1], r[2], r[5], count(|k| *k == Kind::FanInput), count(|k| *k == Kind::Temp));
    if v.is_empty() {
        return false;
    }
    crate::hwmon::register(Chip { name: "applesmc", plat: name, sensors: v, value });
    true
}

/// _CRS のはじめの I/O ポート (小さい項目: 0x47 は IO、0x4b は FixedIO)
fn io_port(b: &[u8]) -> Option<u16> {
    let mut i = 0;
    while i < b.len() {
        let at = |k: usize| b.get(i + k).map(|&x| x as u16);
        match b[i] {
            0x47 => return Some(at(2)? | at(3)? << 8),
            0x4b => return Some(at(1)? | at(2)? << 8),
            t if t & 0x80 == 0 => i += 1 + (t & 7) as usize,
            _ => i += 3 + (at(1)? | at(2)? << 8) as usize,
        }
    }
    None
}
