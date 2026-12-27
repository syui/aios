// カーネルが落ちたときの記録の終わりを、UEFI の変数に残す (Linux の drivers/firmware/efi/efi-pstore.c と fs/pstore)。
// lastwords.rs が残す RAM は、電源を切ると消える。起こしなおすだけでも消える PC がある (メモリの中身をかきまぜる鍵を、ファームウェアが
// 起動のたびにかえる)。マザーボードのフラッシュにある UEFI の変数は、電源を切っても残る。
//
//   書く     落ちたときだけ (lastwords::run のおわり)。記録の終わりの PARTS * PART バイトまでを、1024 バイトずつ、新しいほうから。
//            名前は Linux と同じ dump-type0-部-1-エポック秒-D (D は、ちぢめていないもの)、GUID は LINUX_EFI_CRASH_GUID
//   見つける 起動のとき、efivarfs の一覧から (ファームウェアには、中身を聞くだけ)
//   消す     aiosd が /proc/ai/crash/kernel を読んで /var/log/crash に残すのを待って (KEEP_SECS)
//
// フラッシュは、書ける回数にかぎりがあり、いっぱいにすると起きなくなる機械もある (Linux の efi_query_variable_store)。だから、のこりの
// 半分までしか使わず、5 KiB は空けておく。まだ aiosd が読んでいないものがあるあいだは、また落ちても書かない (はじめのものを残す)。
// efi_pstore.pstore_disable=1 (Linux と同じ) か efi=noruntime で使わない
use crate::efirt::{self, Guid};
use crate::spinlock::SpinLock;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

/// LINUX_EFI_CRASH_GUID (cfc8fc79-be2e-4ddc-97f0-9f98bfe298a0)
const CRASH: Guid = Guid([0x79, 0xfc, 0xc8, 0xcf, 0x2e, 0xbe, 0xdc, 0x4d, 0x97, 0xf0, 0x9f, 0x98, 0xbf, 0xe2, 0x98, 0xa0]);
/// NON_VOLATILE | BOOTSERVICE_ACCESS | RUNTIME_ACCESS
const ATTR: u32 = 7;
/// 1 つの変数の中身 (Linux の record_size の既定。大きな変数を書けないファームウェアもある)
const PART: usize = 1024;
/// いちどに残す変数の数 (Linux の pstore.kmsg_bytes の既定は 10 KB)
const PARTS: usize = 16;
/// 1 つの変数に、中身のほかに要る大きさ (頭と名前)
const EXTRA: u64 = 160;
/// 空けておく大きさ (Linux の EFI_MIN_RESERVE: それより少ないと起きなくなる機械がある)
const RESERVE: u64 = 5120;
/// 読まれてから消すまで
const KEEP_SECS: u64 = 60;

/// 落ちたら書いてよい。まだ読まれていない前のものがあるあいだと、使わないと言われたときは false
static READY: AtomicBool = AtomicBool::new(false);
/// /proc/ai/crash/kernel を読んだ人がいる
static TAKEN: AtomicBool = AtomicBool::new(false);
/// 前の起動が残した変数の名前 (NUL まで。消すため)
static FOUND: crate::cell::Early<Vec<Vec<u16>>> = crate::cell::Early::new(Vec::new());

/// dump-type0-部-数-時刻-D を読む: (時刻, 数, 部)。ほかの形 (Linux がちぢめた C など) なら None
fn parse(name: &[u16]) -> Option<(u64, u32, u32)> {
    let s = String::from_utf16(name).ok()?;
    let mut f = s.strip_prefix("dump-type0-")?.split('-');
    let (part, count, time) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?, f.next()?.parse().ok()?);
    (f.next() == Some("D") && f.next().is_none()).then_some((time, count, part))
}

/// 起動のとき、efivarfs をかぶせた (fs::init) あと: 前の起動が残したものを探す
pub fn init() {
    if !efirt::available() || crate::dtb::arg("efi_pstore.pstore_disable").is_some_and(|a| matches!(&*a, "1" | "y" | "Y")) {
        return;
    }
    if let Some((time, text, names)) = find() {
        crate::println!("efi_pstore: the kernel died at {} and left {} bytes", time, text.len());
        FOUND.set(names);
        crate::lastwords::found(time, text.leak());
        return;
    }
    READY.store(true, Ordering::Release);
}

/// いちばん新しい記録: 時刻、中身、変数の名前
fn find() -> Option<(u64, Vec<u8>, Vec<Vec<u16>>)> {
    let mut mine: Vec<_> = crate::efivarfs::names(&CRASH).into_iter().filter_map(|n| Some((parse(&n[..n.len() - 1])?, n))).collect();
    let (time, count, _) = mine.iter().map(|m| m.0).max()?;
    mine.retain(|m| (m.0.0, m.0.1) == (time, count));
    // 部は、新しいほうから 1、2、…
    mine.sort_by_key(|m| core::cmp::Reverse(m.0.2));
    let mut text = Vec::new();
    for (_, name) in &mine {
        if let Ok((_, b)) = efirt::read_variable(name, &CRASH) {
            // 1 行目は Linux の pstore の頭 (Panic#1 Part2)
            text.extend_from_slice(b.splitn(2, |&c| c == b'\n').nth(1).unwrap_or(&[]));
        }
    }
    Some((time, text, mine.into_iter().map(|m| m.1).collect()))
}

/// 見つけたものがあれば、消す係を作る (カーネルのスレッドを作れるようになってから)
pub fn start() {
    if !FOUND.get().is_empty() && crate::proc::kthread(b"efi_pstore", cleaner).is_none() {
        crate::println!("efi_pstore: no thread");
    }
}

fn chan() -> usize {
    &raw const TAKEN as usize
}

/// /proc/ai/crash/kernel を読んだ (procfs.rs)
pub fn taken() {
    if !TAKEN.swap(true, Ordering::Relaxed) {
        crate::proc::wakeup(chan());
    }
}

/// 読まれるのを待ち、読んだ人が残しおわるころに消す。1 つずつ眠りながら (ファームウェアは、割り込みを止めたままフラッシュに書く)
extern "C" fn cleaner() -> ! {
    use crate::timer::{HZ, ticks};
    let nap = |t| {
        let _ = crate::proc::sleep_until(&raw const FOUND as usize, ticks() + t);
    };
    while !TAKEN.load(Ordering::Relaxed) {
        let _ = crate::proc::sleep(chan());
    }
    nap(KEEP_SECS * HZ);
    let mut bad = 0;
    for name in FOUND.get() {
        let r = efirt::set_variable(name, &CRASH, ATTR, &[]);
        if r == efirt::SUCCESS || r == efirt::NOT_FOUND {
            crate::efivarfs::erased(name, &CRASH);
        } else {
            crate::println!("efi_pstore: cannot erase {}: {:#x}", String::from_utf16_lossy(&name[..name.len() - 1]), r);
            bad += 1;
        }
        nap(HZ / 10);
    }
    if bad == 0 {
        READY.store(true, Ordering::Release);
    }
    loop {
        nap(3600 * HZ);
    }
}

/// 落ちたところから (lastwords::run。ほかの CPU は止まっている): 記録の終わりを書く。ヒープは使わない (止めた CPU が持っているかも
/// しれない)。pet は、1 つ書くごとに番犬をなでるもの
pub fn save(pet: fn()) {
    static BUF: SpinLock<[u8; PART]> = SpinLock::new([0; PART]);
    if !READY.load(Ordering::Acquire) {
        return;
    }
    let Some(mut buf) = BUF.try_lock() else { return };
    let left = match efirt::query_variable_info(ATTR) {
        Ok((_, left, _)) => left,
        Err(e) => return crate::println!("efi_pstore: cannot ask for the room: {:#x}", e),
    };
    let parts = (left.saturating_sub(RESERVE) / 2 / (PART as u64 + EXTRA)).min(PARTS as u64) as usize;
    let time = crate::timer::epoch_ns() / 1_000_000_000;
    let mut end = crate::kmsg::len();
    let (mut n, all) = (0, end);
    for part in 1..=parts {
        let mut head = Text { b: &mut buf[..], n: 0 };
        let _ = core::fmt::Write::write_fmt(&mut head, format_args!("Panic#1 Part{}\n", part));
        let h = head.n;
        let from = end.saturating_sub(PART - h);
        let len = crate::kmsg::copy(from, &mut buf[h..h + (end - from)]);
        if len == 0 {
            break;
        }
        let mut raw = [0u8; 64];
        let mut name = Text { b: &mut raw, n: 0 };
        let _ = core::fmt::Write::write_fmt(&mut name, format_args!("dump-type0-{}-1-{}-D\0", part, time));
        let n16 = raw.map(|c| c as u16);
        let r = efirt::set_variable(&n16, &CRASH, ATTR, &buf[..h + len]);
        if r != efirt::SUCCESS {
            crate::println!("efi_pstore: cannot write part {}: {:#x}", part, r);
            break;
        }
        (n, end) = (n + 1, from);
        pet();
    }
    crate::println!("efi_pstore: the last {} bytes of the log are in {} variables of the firmware", all - end, n);
}

/// ヒープを使わずに字を書くところ (入らなければ、そこまで)
struct Text<'a> {
    b: &'a mut [u8],
    n: usize,
}

impl core::fmt::Write for Text<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for (to, c) in self.b[self.n..].iter_mut().zip(s.bytes()) {
            *to = c;
            self.n += 1;
        }
        Ok(())
    }
}
