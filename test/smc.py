#!/usr/bin/env python3
# Mac の SMC のドライバ (kernel/src/drivers/hwmon/applesmc.rs) を確かめる: python3 test/smc.py [BUSYBOX]
#   はじめに、開発のマシンの rustc でビルドして、にせの SMC と話す (時計もにせもの): ファンと温度をみな見つけるか、値、遅い返事、
#   ないキー、途中で止まった前の命令、だまる SMC と口のない機械 (待ちすぎずにあきらめる)
#   BUSYBOX (静的な x86_64) があれば、QEMU の isa-applesmc (キーは少しだけで、ファンも温度もない) とも。カーネルはここでビルドする
#   (AIOS_KERNEL に ELF があればそれを)。しくじった数を終了コードで
import importlib.util
import os
import subprocess
import sys
import tempfile

top = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
HARNESS = r'''
#![allow(dead_code)]
extern crate alloc;
#[path = "%s"]
mod applesmc;
use std::cell::RefCell;
use std::collections::BTreeMap;

mod hwmon {
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub enum Kind { Temp, FanInput, FanMin, FanMax, FanTarget, FanSafe, FanManual }
    pub struct Sensor { pub kind: Kind, pub n: u8, pub label: String, pub id: u32 }
    pub struct Chip { pub name: &'static str, pub plat: &'static str, pub sensors: Vec<Sensor>, pub value: fn(&Sensor) -> Result<i64, i64> }
    pub fn register(c: Chip) { super::CHIP.with(|x| *x.borrow_mut() = Some(c)); }
}
mod sysacpi { pub fn by_hid(h: &str) -> Option<(&'static str, usize)> { (h == "APP0001").then_some(("APP0001:00", 7)) } }
mod aml {
    pub enum Obj { Buf(Vec<u8>), Other }
    // IO (0x300 から 32)、IRQ
    pub fn eval_child(_: usize, _: &[u8; 4], _: &[u8]) -> Option<Obj> { Some(Obj::Buf(vec![0x22, 0x40, 0, 0x47, 1, 0, 3, 0, 3, 1, 32, 0x79, 0])) }
}
mod timer { pub fn uptime_ns() -> u64 { super::smc(|s| { s.now += 200; s.now }) } }
mod proc {
    pub fn wakeup(_: usize) {}
    pub fn sleep_nointr(_: usize) { panic!("nobody else is talking") }
    pub fn sleep_nointr_until_ns(_: usize, t: u64) { super::smc(|s| { s.slept += 1; s.now = s.now.max(t) }) }
}
mod arch {
    pub fn port_in(p: u16, w: u32) -> u64 { assert!(w == 1); crate::smc(|s| s.inb(p)) as u64 }
    pub fn port_out(p: u16, w: u32, v: u64) { assert!(w == 1); crate::smc(|s| s.outb(p, v as u8)) }
}

#[derive(Default)]
struct Smc {
    now: u64, slept: u32,
    keys: BTreeMap<[u8; 4], ([u8; 4], Vec<u8>)>,
    /// 1 バイトを受けとる時間、答えはじめるまで、命令を終えるまで (ns)
    take: u64, think: u64, end: u64,
    /// 口がない、だまる、前の命令が途中
    none: bool, dead: bool, stuck: bool,
    cmd: u8, got: Vec<u8>, out: Vec<u8>, on: bool, full_until: u64, data_at: u64, off_at: u64, bad: u32,
}
impl Smc {
    fn inb(&mut self, p: u16) -> u8 {
        self.now += 1000;
        if self.none { return 0xff; }
        let data = !self.out.is_empty() && self.now >= self.data_at;
        match p {
            0x300 if data => {
                let b = self.out.remove(0);
                self.data_at = self.now + self.take;
                if self.out.is_empty() { self.off_at = self.now + self.end; }
                b
            }
            0x300 => { self.bad += 1; 0 }
            0x304 => {
                if self.on && self.now >= self.off_at { self.on = false; }
                data as u8 | ((self.now < self.full_until) as u8) << 1 | (self.on as u8) << 2
            }
            0x31e => 0x84,
            _ => { self.bad += 1; 0xff }
        }
    }
    fn outb(&mut self, p: u16, v: u8) {
        self.now += 1000;
        if self.none || self.dead { return; }
        if self.now < self.full_until { self.bad += 1; }
        match p {
            0x304 => {
                if self.on && !self.stuck { self.bad += 1; }
                if std::mem::take(&mut self.stuck) { self.on = false; return; }
                (self.cmd, self.on, self.off_at) = (v, true, u64::MAX);
                self.got.clear();
                self.out.clear();
            }
            0x300 if self.on => {
                self.got.push(v);
                if self.got.len() == 5 { self.answer(); }
            }
            _ => self.bad += 1,
        }
        self.full_until = self.now + self.take;
    }
    fn answer(&mut self) {
        let key: [u8; 4] = self.got[..4].try_into().unwrap();
        let count = (self.keys.len() as u32).to_be_bytes().to_vec();
        let out = match self.cmd {
            0x10 if &key == b"#KEY" => Some(count),
            0x10 => self.keys.get(&key).map(|k| k.1.clone()),
            0x12 => self.keys.keys().nth(u32::from_be_bytes(key) as usize).map(|k| k.to_vec()),
            0x13 => self.keys.get(&key).map(|k| [&[k.1.len() as u8], &k.0[..], &[0x80]].concat()),
            // 書く命令は来ないはず
            _ => { self.bad += 1; None }
        };
        match out {
            Some(o) => { if o.len() != self.got[4] as usize { self.bad += 1; } (self.out, self.data_at) = (o, self.now + self.think) }
            // ないキー: 命令をやめる
            None => self.off_at = self.now + self.think,
        }
    }
}

thread_local! {
    static SMC: RefCell<Smc> = RefCell::default();
    static CHIP: RefCell<Option<hwmon::Chip>> = const { RefCell::new(None) };
}
fn smc<R>(f: impl FnOnce(&mut Smc) -> R) -> R { SMC.with(|s| f(&mut s.borrow_mut())) }

/// MacBook Air のようなキー
fn mac() -> Smc {
    let mut k = BTreeMap::new();
    let mut add = |n: &[u8; 4], t: &[u8; 4], v: &[u8]| { k.insert(*n, (*t, v.to_vec())); };
    add(b"#KEY", b"ui32", &[0; 4]); add(b"REV ", b"{rev", &[1, 0x73, 0x0f, 0, 0, 0x66]); add(b"FNum", b"ui8 ", &[1]); add(b"FS! ", b"ui16", &[0, 1]);
    add(b"F0Ac", b"fpe2", &[0x1f, 0x43]); add(b"F0Mn", b"fpe2", &[0x1f, 0x40]); add(b"F0Mx", b"fpe2", &[0x65, 0x90]); add(b"F0Tg", b"fpe2", &[0x1f, 0x40]);
    add(b"F0ID", b"{fds", b"\0\0\0\0Exhaust \0\0\0\0"); add(b"BNum", b"ui8 ", &[0]); add(b"TB0T", b"sp78", &[0xff, 0x40]); add(b"TC0D", b"sp78", &[0x3a, 0x80]);
    add(b"TCMX", b"flt ", &[0; 4]); add(b"TW0P", b"sp78", &[0x28, 0]); add(b"Tzzz", b"sp78", &[1, 0]); add(b"UPRC", b"ui16", &[0, 0]); add(b"zEPD", b"ui32", &[0; 4]);
    for i in 0..200u32 { add(&[b'M', b'0' + (i / 100) as u8, b'0' + (i / 10 %% 10) as u8, b'0' + (i %% 10) as u8], b"ui8 ", &[0]); }
    Smc { keys: k, take: 4_000, think: 30_000, end: 10_000, ..Smc::default() }
}

fn main() {
    let mut fails = 0;
    let mut check = |what: &str, ok: bool, more: String| { println!("{} {}{}", if ok { "ok" } else { "FAIL" }, what, if ok { String::new() } else { format!(": {}", more) }); fails += !ok as i32; };
    let run = |s: Smc| { SMC.with(|x| *x.borrow_mut() = s); CHIP.with(|c| *c.borrow_mut() = None); (applesmc::init(), smc(|s| (s.now, s.bad, s.slept)), CHIP.with(|c| c.borrow_mut().take())) };
    let want = "FanInput0 Exhaust 2000|FanMin0 Exhaust 2000|FanMax0 Exhaust 6500|FanTarget0 Exhaust 2000|FanManual0 Exhaust 1|Temp0 TB0T -750|Temp1 TC0D 58500|Temp2 TW0P 40000|Temp3 Tzzz 1000";
    let cases = [("a usual SMC", mac(), 200), ("one which thinks for 30 ms", Smc { think: 30_000_000, take: 400_000, end: 2_000_000, ..mac() }, 4000), ("a command left half done", Smc { on: true, stuck: true, off_at: u64::MAX, ..mac() }, 400)];
    for (what, s, most) in cases {
        let (up, (ns, bad, slept), chip) = run(s);
        let got = chip.map_or(String::new(), |c| c.sensors.iter().map(|s| format!("{:?}{} {} {}", s.kind, s.n, s.label, (c.value)(s).unwrap_or(-99999))).collect::<Vec<_>>().join("|"));
        check(what, up && bad == 0 && got == want && ns / 1_000_000 <= most, format!("{} in {} ms ({} sleeps, {} bad): {}", up, ns / 1_000_000, slept, bad, got));
    }
    // 値が読めなくなったら EIO (だまるまで 1 バイトに 0.13 秒より長くは待たない)
    let (_, _, chip) = run(mac());
    let c = chip.unwrap();
    let t = smc(|s| { s.keys.remove(b"TC0D"); s.now });
    let r = (c.value)(&c.sensors[6]);
    let ms = (smc(|s| s.now) - t) / 1_000_000;
    check("a key which went away", r == Err(-5) && ms <= 10, format!("{:?} {} ms", r, ms));
    check("and the next one is read", (c.value)(&c.sensors[7]) == Ok(40000), String::new());
    let t = smc(|s| { s.dead = true; s.now });
    let r = (c.value)(&c.sensors[7]);
    let ms = (smc(|s| s.now) - t) / 1_000_000;
    check("an SMC which fell silent", r == Err(-5) && ms <= 300, format!("{:?} {} ms", r, ms));
    for (what, s) in [("no port", Smc { none: true, ..mac() }), ("a silent SMC", Smc { dead: true, ..mac() }), ("nothing to read", Smc { keys: [(*b"REV ", (*b"{rev", vec![1, 0, 0, 0, 0, 1]))].into(), take: 4000, think: 30_000, end: 10_000, ..Smc::default() })] {
        let (up, (ns, ..), chip) = run(s);
        check(what, !up && chip.is_none() && ns < 400_000_000, format!("{} {} ms", up, ns / 1_000_000));
    }
    std::process::exit(fails);
}
'''
INIT = r"""#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc p /proc; mount -t sysfs s /sys; mount -t tmpfs t /tmp
echo "acpi: $(cat /sys/bus/acpi/devices/APP0001:00/path 2>/dev/null)"
echo "aios-module applesmc" > /tmp/a.ko; insmod /tmp/a.ko 2>&1 | sed 's/^/insmod: /'
echo "class: $(ls /sys/class | grep -c hwmon)"
echo "x86-usb: done"; poweroff -f
"""


def host():
    with tempfile.TemporaryDirectory() as d:
        rs, exe = os.path.join(d, "smc.rs"), os.path.join(d, "smc")
        open(rs, "w").write(HARNESS % os.path.join(top, "kernel", "src", "drivers", "hwmon", "applesmc.rs"))
        subprocess.run([os.environ.get("RUSTC", "rustc"), "--edition", "2024", "-Awarnings", "-O", "-o", exe, rs], check=True)
        return subprocess.run([exe]).returncode


def qemu(busybox):
    spec = importlib.util.spec_from_file_location("x86usb", os.path.join(top, "test", "x86-usb.py"))
    u = importlib.util.module_from_spec(spec)
    sys.dont_write_bytecode = True
    spec.loader.exec_module(u)
    u.out = os.path.join(top, "build", "smc")
    os.makedirs(u.out, exist_ok=True)
    elf, bad = u.kernel(), 0
    for name, args, want in (("smc", ["-device", "isa-applesmc"], ["SMC_\n", "applesmc: SMC 1.13f3: 0 fans, 0 temperatures", "insmod: ", "class: 0\n"]), ("no-smc", [], ["acpi: \n", "module applesmc: no device", "insmod: ", "class: 0\n"])):
        log = u.run(elf, busybox, name, "", args, INIT)
        miss = [w for w in want + ["x86-usb: done"] if w not in log]
        print("%s qemu: %s" % ("FAIL" if miss else "ok", name))
        if miss:
            print("   no: %s\n" % miss + "\n".join("   | " + l for l in log.split("\n")[-30:]))
        bad += bool(miss)
    return bad


if __name__ == "__main__":
    bad = host() + (qemu(sys.argv[1]) if len(sys.argv) > 1 else 0)
    print("smc: %d failed" % bad)
    sys.exit(min(bad, 125))
