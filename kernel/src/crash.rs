// 落ちたプログラムの記録 (/proc/ai/crash): フォールトや abort で終わるプロセスの、終わるまぎわの様子を覚えておく。
// Linux の core のうち「どこで、なぜ」がわかるところだけを、ファイルを作らずに。プロセスがいなくなったあとで、
// aiosd が読んで、写していたファイルの .eh_frame と記号で呼び出しの並びにして残す (user/src/bin/aios/crash.rs の aios crash)
//   /proc/ai/crash/N   N 番目 (起動からの番号。新しい 8 つ) の 1 行の JSON: 何が (cmd、exe、uid、cgroup)、どう終わったか
//                      (signal、code、addr、access、by)、そのスレッドのレジスタとスタック (sp から 64 KiB まで。16 進) と
//                      ファイルを写した地図 (/proc/ai/stack/TID と同じ形)、落ちた番地がどこか (addr_is)
//   /proc/ai/crash/last  いちばん新しい番号 (なければ 0)。ふえると poll の POLLPRI (cgroup.events と同じ: 位置 0 から読むと
//                      消える)。aiosd はここで待つ
// 読めるのは root と wheel の人と、そのプロセスの人 (実 uid。箱の中の人なら、その箱のものだけ: aiproc::Who)。PR_SET_DUMPABLE でない (sudo や su のように、持ち主に中を
// 見せない) ものは、スタックとレジスタの指す字を残さず、root と wheel の人だけ。残すのは signal.rs が kmsg に出すものと同じ
// 種類 (5 秒に 10 こまで)
use crate::cell::Bkl;
use crate::debug::esc;
use crate::proc::Proc;
use crate::signal::SigInfo;
use crate::trap::TrapFrame;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// 残す数
const N: usize = 8;
/// スタックを写す大きさ (sp から)
const STACK: usize = 64 * 1024;
/// コマンドラインを写す大きさ
const CMD: usize = 1024;

struct Rec {
    n: u32,
    who: crate::aiproc::Who,
    /// 持ち主に中を見せてよい (dumpable)
    open: bool,
    /// スタックのほかの欄 (最後の } のない JSON)
    head: String,
    stack: Vec<u8>,
}

/// 番号 (起動から) と、覚えているもの
static RING: Bkl<(u32, VecDeque<Rec>)> = Bkl::new((0, VecDeque::new()));

/// sp から上の、写っているところ (max バイトまで)
pub fn stack_bytes(pt: &mut crate::vm::PageTable, sp: usize, max: usize) -> Vec<u8> {
    let mut out = Vec::new();
    // (カーネルのスタックは小さいので、ヒープに)
    let mut page = alloc::vec![0u8; 4096];
    let mut va = sp;
    // ページの境目までずつ、眠らずに (地図を hold したまま、落ちるまぎわに)。スタックの終わりか、スワップにあるところでやめる
    while va < sp.saturating_add(max) {
        let n = 4096 - (va & 4095);
        // (メモリが足りなければ、そこまで)
        if out.try_reserve(n).is_err() || !pt.copy_in_nofault(va, &mut page[..n]) {
            break;
        }
        out.extend_from_slice(&page[..n]);
        va += n;
    }
    out
}

pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for b in b {
        s.push(char::from(b"0123456789abcdef"[(b >> 4) as usize]));
        s.push(char::from(b"0123456789abcdef"[(b & 15) as usize]));
    }
    s
}

/// ファイルを写した地図: [始まり, 終わり, ファイルの中の位置, 権限, パス, inode の番号]
pub fn maps_json(pt: &crate::vm::PageTable) -> String {
    let v: Vec<String> = pt
        .map_recs(Default::default(), None)
        .iter()
        .filter(|m| m.file.is_some())
        .map(|m| {
            let p = |b: u8, c: char| if m.prot & b != 0 { c } else { '-' };
            let prot = [p(crate::vm::PROT_READ, 'r'), p(crate::vm::PROT_WRITE, 'w'), p(crate::vm::PROT_EXEC, 'x'), if m.shared { 's' } else { 'p' }];
            format!("[\"{:x}\",\"{:x}\",\"{:x}\",\"{}\",\"{}\",{}]", m.start, m.end, m.pgoff, prot.iter().collect::<String>(), esc(&m.name), m.ino)
        })
        .collect();
    v.join(",")
}

/// レジスタの指す字 (abort の文など): 4 字より長い、印字できるもの
fn text_at(pt: &mut crate::vm::PageTable, va: u64) -> Option<String> {
    if va < 0x1000 {
        return None;
    }
    let mut b = [0u8; 160];
    // ページの終わりにあっても読めるところまで
    let n = (4096 - (va as usize & 4095)).min(b.len());
    if !pt.copy_in_nofault(va as usize, &mut b[..n]) {
        return None;
    }
    let z = b[..n].iter().position(|&c| c == 0).unwrap_or(n);
    let s = core::str::from_utf8(&b[..z]).ok()?;
    (z >= 4 && s.chars().all(|c| !c.is_control() || c == '\n')).then(|| String::from(s))
}

/// p (いまのスレッド) が sig で終わる (signal::on_fatal): 覚える (/proc/ai を切ったカーネルと、アドレス空間のないものはのぞく)
pub fn record(p: &mut Proc, tf: &TrapFrame, sig: i32, info: &SigInfo) {
    if crate::parts::off(crate::parts::Part::Aiproc) {
        return;
    }
    let Some(mm) = p.mm_get() else { return };
    let (exe, args, open) = (String::from(crate::home::plain(mm.get().exe.text())), mm.get().args, mm.get().dumpable == 1);
    let (pc, sp) = (tf.pc(), tf.sp());
    let general = crate::arch::regs::general(tf);
    let pt = &mut mm.get().pt;
    let _h = pt.hold();
    // コマンドライン (NUL は空白に)
    let mut cmd = alloc::vec![0u8; args.1.saturating_sub(args.0).min(CMD)];
    if !pt.copy_in_nofault(args.0, &mut cmd) {
        cmd.clear();
    }
    let cmd = String::from_utf8_lossy(&cmd).trim_end_matches('\0').replace('\0', " ");
    let threads = p.siblings().count() + 1;
    let parent = crate::proc::find_leader(p.ppid).map(|q| q.comm()).unwrap_or_default();
    let mut s = format!(
        "\"t\":{},\"pid\":{},\"tid\":{},\"ppid\":{},\"parent\":\"{}\",\"uid\":{},\"gid\":{},\"name\":\"{}\",\"exe\":\"/{}\",\"cmd\":\"{}\",\"cgroup\":\"{}\",\"threads\":{},\"signal\":{},\"code\":{},\"last_syscall\":{}",
        crate::timer::epoch_ns() / 1_000_000_000,
        p.tgid,
        p.pid,
        p.ppid,
        esc(&parent),
        p.cred.uid,
        p.cred.gid,
        esc(&p.comm()),
        esc(exe.trim_start_matches('/')),
        esc(&cmd),
        esc(crate::cgroup::proc_text(p).trim_end().trim_start_matches("0::")),
        threads,
        sig,
        info.code,
        p.last_sys.0 as i64,
    );
    if info.code > 0 {
        // カーネルがフォールトで出したもの: 落ちた番地がどこか、何をしようとしたか、そのページの最近の mmap や munmap
        s += &format!(",\"addr\":\"{:#x}\"", info.addr);
        // (last_fault は、このスレッドが前にフォールトしたときのものかもしれない: pc が同じものだけ)
        if let Some(a) = crate::trap::fault_access(p.last_fault.2, p.last_esr).filter(|_| p.last_fault.0 == pc && sig != 31) {
            s += &format!(",\"access\":\"{}\"", a);
            s += &format!(",\"addr_is\":\"{}\"", esc(&pt.region_text(info.addr as usize)));
            let h: Vec<String> = pt.hist_text(info.addr as usize).iter().rev().take(4).rev().map(|l| format!("\"{}\"", esc(l))).collect();
            if !h.is_empty() {
                s += &format!(",\"addr_history\":[{}]", h.join(","));
            }
        }
        s += &format!(",\"sp_is\":\"{}\"", esc(&pt.region_text(sp as usize)));
    } else if info.pid != p.tgid {
        s += &format!(",\"by\":{}", info.pid);
    }
    if !open {
        s += ",\"private\":true";
    }
    let x: Vec<String> = general.iter().map(|v| format!("{}", v)).collect();
    s += &format!(",\"pc\":{},\"sp\":{}", pc, sp);
    if open {
        let mut texts: Vec<String> = Vec::new();
        for t in general.iter().filter_map(|&v| text_at(pt, v)) {
            let t = format!("\"{}\"", esc(&t));
            if texts.len() < 4 && !texts.contains(&t) {
                texts.push(t);
            }
        }
        s += &format!(",\"x\":[{}],\"texts\":[{}]", x.join(","), texts.join(","));
    }
    s += &format!(",\"maps\":[{}]", maps_json(pt));
    let mut stack = if open { stack_bytes(pt, sp as usize, STACK) } else { Vec::new() };
    if open && stack.is_empty() {
        // あふれて、sp がもう写っていないところ (番兵のページや、その下): すぐ上の写っているところから
        let above = pt.map_recs(Default::default(), None).iter().map(|m| m.start).filter(|&a| a > sp as usize && a - sp as usize <= 1 << 20).take(4).collect::<Vec<_>>();
        for at in above {
            stack = stack_bytes(pt, at, STACK);
            if !stack.is_empty() {
                s += &format!(",\"stack_at\":{}", at);
                break;
            }
        }
    }
    let who = crate::aiproc::Who::of(p);
    let r = RING.get();
    r.0 += 1;
    if r.1.len() >= N {
        r.1.pop_front();
    }
    r.1.push_back(Rec { n: r.0, who, open, head: s, stack });
    crate::proc::poll_wake(key());
}

/// last を poll で待つ印
fn key() -> usize {
    &raw const RING as usize
}

/// last の番号と、poll で待つ印 (vfs の poll_event)
pub fn event() -> (u64, usize) {
    (RING.get().0 as u64, key())
}

/// いま読む人が見てよいか
fn visible(r: &Rec) -> bool {
    crate::aiproc::Who::reader().is_none_or(|w| r.open && r.who.seen_by(&w))
}

/// /proc/ai/crash の中 (読む人が見てよいもの)
pub fn list() -> Vec<u32> {
    RING.get().1.iter().filter(|r| visible(r)).map(|r| r.n).collect()
}

/// /proc/ai/crash/N の off から
pub fn read_at(n: u32, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
    const ENOENT: i64 = 2;
    let r = RING.get().1.iter().find(|r| r.n == n && visible(r)).ok_or(-ENOENT)?;
    // スタックは大きいので、頼まれたところだけ 16 進に
    // (中を見せないものは、欄もない)
    let front = format!("{{\"n\":{},{}{}", r.n, r.head, if r.open { ",\"stack\":\"" } else { "" });
    let mid = r.stack.len() * 2;
    let back = if r.open { "\"}\n" } else { "}\n" };
    let total = front.len() + mid + back.len();
    let end = total.min(off.saturating_add(buf.len()));
    for i in off..end.max(off) {
        buf[i - off] = if i < front.len() {
            front.as_bytes()[i]
        } else if i < front.len() + mid {
            let k = i - front.len();
            let b = r.stack[k / 2];
            b"0123456789abcdef"[(if k % 2 == 0 { b >> 4 } else { b & 15 }) as usize]
        } else {
            back.as_bytes()[i - front.len() - mid]
        };
    }
    Ok(end.saturating_sub(off))
}
