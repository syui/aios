// USB Attached SCSI (Linux の drivers/usb/storage/uas.c): USB のディスクに、コマンドをいくつも並べて出す。Bulk-Only (usbstor.rs) は
// 決まりで 1 度に 1 つなので、飛び飛びの読み書きは、1 つごとに USB を何往復もして、ディスクの中の並べかえ (NCQ) も使えない。
//   口         class 8、subclass 6、protocol 0x62 の alternate setting (たいてい、Bulk-Only の口の 1 番)。端点は 4 つで、役は端点ごとの
//              Pipe Usage の descriptor が言う: コマンド、状態、読むデータ、書くデータ
//   コマンド   札 (1 から) ごとに、状態を受けるところ、データ、コマンドの順に出す。状態とデータの端点は stream を使い、札と同じ番号の
//              stream に出すので、どのコマンドのものかはコントローラが分ける (SuperSpeed だけ。USB 2 では、使わずに Bulk-Only で)
//   終わり     状態の IU (SCSI の status と sense)。しくじりなら、来ないデータの転送をとりやめる。とりやめるには端点を止めるしかなく、ほかの札の
//              データのとちゅうで止めるのは、うまくいかないコントローラもある (QEMU も): 同じ向きのものが終わるまで、次を出さずに待ってから
//   しくじり   転送のしくじりか時間切れ: 出ているコマンドをみなとりやめ、装置をリセットして (usb.rs の reset_start。alternate setting も
//              もどす)、みな出しなおす (usbstor.rs の retry。Linux の uas_eh_host_reset_handler)。時間切れなら、その前に、次を出さずに、ほかの
//              ものが終わるのを待つ (Linux の scsi_error_handler は、のこりもみな時間切れになるまで。ここでは GRACE_NS まで。そのあいだに
//              答えが来れば、リセットしない)
// ものを進めるのは、見に来た人ならだれでも (progress: usbstor.rs の step と同じ)。大きなロックを持ったまま回って待つ人が、眠っている
// 人のコマンドを終わらせて、札を空けられるように。
//
// こわれたものの多い決まりなので (Linux も、長いあいだ 1 つずつ外してきた)、aios.uas=1 と言ったときだけ。だめなら Bulk-Only にもどる。
use super::usbstor::{Done, NEXT, READ, READ_16, SYNC_CACHE, UNMAP, alloc_pages, chan, copy, is_write, layout, now_ns, places, stor_mut, timeout};
use crate::blkq::{BlkQ, Span};
use crate::usb::{self, Seg, Urb, UsbDev};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

const EIO: i64 = 5;
const ENODEV: i64 = 19;
const ETIMEDOUT: i64 = 110;

/// 端点の番地と、descriptor の bmAttributes、wMaxPacketSize、bInterval
type Ep = (u8, (u8, u16, u8));

/// 札の数の上限 (Linux は 256。いまのブリッジの stream は 32 まで) と、1 回に運ぶセクタの上限 (Linux の SCSI_DEFAULT_MAX_SECTORS)
const MAX_TAGS: u16 = 32;
const MAX_SECTORS: usize = 1024;
/// IU の置きどころ: 札ごとに 256 バイト (コマンドの IU は 32、状態の IU は後ろ半分に 16 + sense の 96)
const SLOT: usize = 256;
const CMD_IU: usize = 32;
const STAT_AT: usize = 128;
const STAT_IU: usize = 112;
/// ハブの thread がほかの装置を数えおわるのを待つ長さ (Linux の usb_lock_device_for_reset) と、見る間
const LOCK_NS: u64 = 1_000_000_000;
const LOCK_STEP_NS: u64 = 10_000_000;
/// 時間切れのものがあるとき、ほかのものが終わるのを待つ長さ
const GRACE_NS: u64 = 2_000_000_000;
/// INQUIRY の答えを待つ長さ
const INQUIRY_NS: u64 = 5_000_000_000;

/// SCSI の status の TASK SET FULL
const FULL: u8 = 0x28;

/// コマンドの転送の番号 (Tag の id と st)
const CMD: usize = 0;
const STAT: usize = 1;
const DATA: usize = 2;

/// UAS の口
pub struct Uas {
    eps: [Ep; 4],
    /// 開く stream の数。札は 1 から tags.len() まで (Linux と同じく 2 つ残す: 1 つ多く数えるブリッジがある)
    streams: u16,
    /// 札の順番 (重なるところへの読み書きは、来た順に: blkq.rs) と、出ているコマンド
    q: BlkQ<Result<Done, i64>>,
    tags: Vec<Option<Tag>>,
    /// 一度に出す数 (ディスクがいっぱいと言ったら、へらす: Linux の scsi_track_queue_full)
    limit: usize,
    ius: Vec<*mut u8>,
    state: State,
    /// 順番を待っている人の数
    waiting: u32,
    /// 終わった書きの数 (flush のあいだに終わった書きは、まだキャッシュにある)
    wrote: u64,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Ready,
    /// リセットを始められるまで (いつまで待つか、次に見るとき)
    Lock(u64, u64),
    /// リセットしている (次に見るとき)
    Reset(u64),
    /// リセットしても、もどってこなかった (もうすぐ、抜いたことになる): もう出さない
    Dead,
}

/// 出ているコマンド
struct Tag {
    id: [u64; 3],
    /// 終わった転送の状態と長さ
    st: [Option<(i32, usize)>; 3],
    /// しくじったと状態が言った (データの転送をとりやめるのを待っている)
    bad: Option<Result<Done, i64>>,
    /// みなをとりやめるもとになったもの (転送のしくじりか、時間切れ) なら、そのわけ
    why: Option<i64>,
    end: u64,
    input: bool,
    len: usize,
    op: u8,
    /// 読んだものを、写して運ぶページから移す先と、そのページを使っているか
    back: Option<*mut u8>,
    bounce: bool,
    /// 出したときの Uas::wrote
    wrote: u64,
    /// 出した人の眠るところ
    on: usize,
}

/// UAS を使うか
pub(super) fn enabled() -> bool {
    crate::dtb::arg("aios.uas").is_some_and(|v| v == "1")
}

/// 口 iface の UAS の alternate setting: (番号、コマンド、状態、読み、書きの端点、stream の数)。Linux の uas_find_endpoints
fn find(cd: &[u8], iface: u8) -> Option<(u8, [Ep; 4], u16)> {
    let (mut o, mut alt, mut last, mut eps, mut streams) = (0, None, None, [None; 4], [0u16; 4]);
    let mut most = 0;
    while o + 2 <= cd.len() && cd[o] >= 2 && o + cd[o] as usize <= cd.len() {
        let b = &cd[o..o + cd[o] as usize];
        o += b.len();
        match b[1] {
            4 if b.len() >= 9 => {
                if alt.is_some() {
                    break;
                }
                alt = (b[2] == iface && b[5] == 8 && b[6] == 6 && b[7] == 0x62).then_some(b[3]);
            }
            5 if b.len() >= 7 && alt.is_some() => {
                last = (b[3] & 3 == 2).then_some((b[2], (b[3], u16::from_le_bytes([b[4], b[5]]), b[6])));
                most = 0;
            }
            // SuperSpeed の companion: stream の数は 2 の (bmAttributes の下 5 ビット) 乗
            0x30 if b.len() >= 6 => most = if b[3] & 0x1f == 0 { 0 } else { 1u16 << (b[3] & 0x1f).min(15) },
            // Pipe Usage
            0x24 if b.len() >= 3 && (1..=4).contains(&b[2]) => {
                (eps[b[2] as usize - 1], streams[b[2] as usize - 1]) = (last, most);
            }
            _ => {}
        }
    }
    let eps = [eps[0]?, eps[1]?, eps[2]?, eps[3]?];
    // 向き: コマンドと書くデータは OUT、状態と読むデータは IN
    let right = eps[0].0 & 0x80 == 0 && eps[1].0 & 0x80 != 0 && eps[2].0 & 0x80 != 0 && eps[3].0 & 0x80 == 0;
    right.then_some((alt?, eps, *streams[1..].iter().min()?))
}

/// Bulk-Only のない、UAS だけの口
pub(super) fn only(cd: &[u8]) -> Option<u8> {
    let mut o = 0;
    while enabled() && o + 2 <= cd.len() && cd[o] >= 2 && o + cd[o] as usize <= cd.len() {
        let b = &cd[o..o + cd[o] as usize];
        if b.len() >= 9 && b[1] == 4 && b[5] == 8 && b[6] == 6 && b[7] == 0x62 {
            return Some(b[2]);
        }
        o += b.len();
    }
    None
}

/// UAS では動かないもの (Linux の uas_use_uas_driver と unusual_uas.h の US_FL_IGNORE_UAS)。動くなら、1 回に運ぶセクタの上限
fn quirk(u: &UsbDev, streams: u16) -> Option<usize> {
    let id = |o: usize| u16::from_le_bytes([u.dd[o], u.dd[o + 1]]);
    let (vendor, product, version) = (id(8), id(10), id(12));
    let has = |s: &Option<alloc::string::String>, t: &str| s.as_ref().is_some_and(|s| s.contains(t));
    match (vendor, product) {
        (0x0781, 0x55e8) | (0x090c, 0x2000) | (0x0b05, 0x1932) | (0x17ef, 0x3899) | (0x2537, 0x1068) | (0x357d, 0x7788) | (0x4971, 0x1012) => return None,
        (0x0984, 0x0301) if version == 0x0128 => return None,
        (0x0bda, 0x9210) if has(&u.manufacturer, "HIKSEMI") && has(&u.product, "MD202") => return None,
        // ASMedia: どれも同じ番号。電力が 0 なら ASM1153 (ASMT135x はだめ)、stream が 32 なら ASM1051 (だめ)、ほかは ASM1053 (大きいものは
        // だめ)
        (0x174c, 0x5106 | 0x55aa) => {
            if u.cds.first().is_some_and(|c| c[8] == 0) {
                return (!has(&u.product, "ASMT135")).then_some(MAX_SECTORS);
            }
            return (streams != 32).then_some(240);
        }
        _ => {}
    }
    Some(MAX_SECTORS)
}

/// 装置の口 iface で UAS を使えるか。使えるなら、その alternate setting と、1 回に運ぶセクタの上限
pub(super) fn usable(b: u8, d: u8, u: &UsbDev, iface: u8) -> Option<(Uas, u8, usize)> {
    if !enabled() || u.speed < 4 {
        return None;
    }
    let (alt, eps, own) = find(u.cds.first()?, iface)?;
    let Some(sectors) = quirk(u, own) else {
        println!("uas: UAS is ignored for this device, using usb-storage instead");
        return None;
    };
    let streams = own.min(usb::streams(b, d)).min(MAX_TAGS);
    if streams < 4 {
        return None;
    }
    let n = streams as usize - 2;
    let ius = alloc_pages(streams as usize * SLOT).ok()?;
    let tags: Vec<Option<Tag>> = (0..n).map(|_| None).collect();
    Some((Uas { eps, streams, q: BlkQ::new(n), tags, limit: n, ius, state: State::Ready, waiting: 0, wrote: 0 }, alt, sectors))
}

impl Uas {
    /// 一度に出せるコマンドの数
    pub fn depth(&self) -> usize {
        self.tags.len()
    }

    /// 札 t の IU の置きどころ
    fn iu(&self, t: usize) -> *mut u8 {
        let per = crate::memlayout::PGSIZE / SLOT;
        unsafe { self.ius[t / per].add(t % per * SLOT) }
    }

    fn active(&self) -> impl Iterator<Item = &Tag> {
        self.tags.iter().flatten()
    }

    /// 次を出してよいか。straight でなければ、写して運ぶページも空いていること
    fn open(&self, straight: bool) -> bool {
        self.state == State::Ready && self.active().count() < self.limit && self.active().all(|t| t.bad.is_none() && t.why.is_none() && (straight || !t.bounce))
    }

    /// 時間切れのものがあるなら、みなをとりやめるとき (それだけになったら、すぐ)
    fn doom(&self) -> Option<u64> {
        let end = self.active().filter(|c| c.why.is_some()).map(|c| c.end).min()?;
        Some(if self.active().all(|c| c.why.is_some()) { 0 } else { end + GRACE_NS })
    }

    /// 待っている人が、次に見るとき (リセットの次の歩か、出ているものの時間切れ)
    fn next(&self) -> u64 {
        let ends = self.active().filter(|c| c.why.is_none()).map(|c| c.end).min();
        self.mending().or_else(|| self.doom().into_iter().chain(ends).min()).unwrap_or(u64::MAX)
    }

    /// リセットを待っているなら、次に見るとき
    fn mending(&self) -> Option<u64> {
        match self.state {
            State::Lock(_, next) | State::Reset(next) => Some(next),
            _ => None,
        }
    }

    /// 端点の番地 (Bulk-Only にもどすときに閉じる)
    pub(super) fn eps(&self) -> [u8; 4] {
        self.eps.map(|e| e.0)
    }

    pub(super) fn pages(&self) -> &[*mut u8] {
        &self.ius
    }
}

/// 写さずに運べるか: xHCI は、どこから始まるかたまりも運べる (パケットの途中で切れるものは xhci.rs の submit)。写して運ぶページは 1 つしかない
/// ので、そろっていないメモリでも並べて出せるように
pub(super) fn direct(data: &[(*mut u8, usize)]) -> bool {
    data.iter().all(|x| x.0 as usize % 4 == 0)
}

fn uas(k: usize) -> Option<&'static mut Uas> {
    stor_mut(k).ok()?.uas.as_mut()
}

/// 転送が終わった (usbstor.rs の done から)。UAS のものなら true
pub(super) fn done(id: u64, status: i32, actual: usize) -> bool {
    for k in 0..places() {
        let Some(c) = uas(k).and_then(|u| u.tags.iter_mut().flatten().find(|c| c.id.contains(&id))) else { continue };
        for i in (0..3).filter(|&i| c.id[i] == id) {
            c.st[i] = Some((status, actual));
        }
        // 出した人を起こすのは、進めることがあるときだけ
        if status < 0 || c.st[CMD].is_some() && c.st[STAT].is_some() {
            crate::proc::wakeup(c.on);
        }
        return true;
    }
    false
}

/// 札 t のコマンドを r で終える: 答えを出した人に渡して、札を空ける (転送は、もうみな終わっている)
fn finish(k: usize, t: usize, r: Result<Done, i64>) {
    let Ok(s) = stor_mut(k) else { return };
    let Some(u) = s.uas.as_mut() else { return };
    let Some(c) = u.tags[t].take() else { return };
    s.cnt[1] = s.cnt[1].wrapping_add(1);
    match r {
        Ok(Done::Ok(_)) if is_write(c.op) => {
            u.wrote += 1;
            s.cached = true;
        }
        // 出してから、終わった書きがなければ、キャッシュは空
        Ok(Done::Ok(_)) if c.op == SYNC_CACHE => s.cached = u.wrote != c.wrote,
        Ok(Done::Ok(_)) => {}
        _ => s.cnt[2] = s.cnt[2].wrapping_add(1),
    }
    if let (Some(to), Ok(Done::Ok(n))) = (c.back, r) {
        copy(&s.bufs[2..], to, n, false);
    }
    u.q.finish(t, r);
    if u.waiting > 0 {
        crate::proc::wakeup(chan());
    }
}

/// 札 t の、まだ終わっていない転送をとりやめる
fn cancel(k: usize, t: usize, which: &[usize]) {
    let Some(c) = uas(k).and_then(|u| u.tags[t].as_ref()) else { return };
    let ids: Vec<u64> = which.iter().filter(|&&i| c.st[i].is_none()).map(|&i| c.id[i]).collect();
    for id in ids {
        usb::cancel(id);
    }
}

/// 出ているコマンドを、みなとりやめて e で終える (端点を閉じるので、まとめて。次に使うときに、また開く)
pub(super) fn zap(k: usize, e: i64) {
    let Ok(s) = stor_mut(k) else { return };
    let (b, d) = (s.b, s.d);
    let Some(u) = s.uas.as_ref().filter(|u| u.active().next().is_some()) else { return };
    let (eps, n) = (u.eps(), u.tags.len());
    usb::close_eps(b, d, &eps);
    for t in 0..n {
        // (端点を閉じられなければ、1 つずつ)
        cancel(k, t, &[CMD, DATA, STAT]);
        let why = uas(k).and_then(|u| u.tags[t].as_ref()?.why).filter(|_| e != -ENODEV);
        finish(k, t, Err(why.unwrap_or(e)));
    }
}

/// 状態の IU を読む (n バイト来た)
fn status(iu: *const u8, tag: u16, n: usize) -> Result<Done, i64> {
    let b = unsafe { core::slice::from_raw_parts(iu, STAT_IU) };
    if n < 7 || u16::from_be_bytes([b[2], b[3]]) != tag || b[0] != 3 {
        // response の IU (4: コマンドの IU がおかしいなど) か、知らないもの
        return Err(-EIO);
    }
    let sense = &b[16..n.clamp(16, STAT_IU)];
    let at = |k: usize| sense.get(k).copied().unwrap_or(0);
    Ok(match b[6] {
        0 => Done::Ok(0),
        // sense の形: 0x72 と 0x73 は descriptor の形、ほかは固定の形
        2 if matches!(at(0) & 0x7f, 0x72 | 0x73) => Done::Check(at(1) & 0xf, at(2), at(3)),
        2 => Done::Check(at(2) & 0xf, at(12), at(13)),
        // BUSY と TASK SET FULL: 出しなおす (ABORTED COMMAND と同じに)
        8 | FULL => Done::Check(0xb, 0, 0),
        _ => return Err(-EIO),
    })
}

/// ディスク k の、終わったコマンドを片づけ、時間切れを見て、リセットを進める。呼ぶ前に usb.rs の kick を
fn progress(k: usize, sleep: bool) {
    let Ok(s) = stor_mut(k) else { return };
    let now = now_ns();
    match s.uas.as_ref().map(|u| u.state) {
        Some(State::Lock(until, next)) if now >= next || !sleep => return reset(k, if sleep { until } else { 0 }),
        Some(State::Reset(_)) => {
            return match usb::reset_poll(s.b, s.d) {
                Err(next) => set(k, State::Reset(next)),
                Ok(r) => {
                    if let Err(e) = r {
                        println!("uas: host{}: the reset failed ({})", s.host, e);
                    }
                    set(k, if r == Err(-ENODEV) { State::Dead } else { State::Ready });
                }
            };
        }
        Some(State::Ready) => {}
        _ => return,
    }
    // (札が 1 つ終わると、とりやめるのを待っているものを、とりやめられるかもしれない)
    while pass(k, now, sleep) && uas(k).is_some_and(|u| u.active().any(|c| c.bad.is_some())) {}
    if uas(k).and_then(|u| u.doom()).is_some_and(|at| now >= at) {
        fail(k, false, sleep);
    }
}

/// 札をひとまわり見る。どれか終わらせたら true
fn pass(k: usize, now: u64, sleep: bool) -> bool {
    let mut any = false;
    for t in 0..uas(k).map_or(0, |u| u.tags.len()) {
        let Some(u) = uas(k) else { return false };
        let iu = u.iu(t);
        let busy = u.active().count();
        let Some(c) = u.tags[t].as_mut() else { continue };
        if let Some(e) = c.st.iter().flatten().map(|x| x.0).find(|&e| e < 0) {
            let gone = e == -(ENODEV as i32);
            if !gone {
                blame(k, t, -EIO);
            }
            fail(k, gone, sleep);
            return false;
        }
        let mut r = None;
        if let (Some(_), Some((_, n)), None) = (c.st[CMD], c.st[STAT], c.bad) {
            match status(unsafe { iu.add(STAT_AT) }, t as u16 + 1, n) {
                Ok(Done::Ok(_)) => r = c.st[DATA].map(|(_, n)| Ok(Done::Ok(n))),
                x => {
                    c.bad = Some(x);
                    if unsafe { *iu.add(STAT_AT + 6) } == FULL {
                        // いっぱい: 一度に出す数を、いま出ている数より 1 つへらす
                        u.limit = u.limit.min(busy - 1).max(1);
                    }
                }
            }
        }
        let c = u.tags[t].as_ref();
        if let Some((bad, input)) = c.and_then(|c| Some((c.bad?, c.input)))
            && !u.tags.iter().enumerate().any(|(i, o)| i != t && o.as_ref().is_some_and(|o| o.input == input && o.st[DATA].is_none()))
        {
            cancel(k, t, &[DATA]);
            r = Some(bad);
        }
        match r {
            Some(r) => {
                finish(k, t, r);
                any = true;
            }
            None if c.is_some_and(|c| c.why.is_none() && now >= c.end) => {
                if let Ok(s) = stor_mut(k) {
                    s.cnt[3] = s.cnt[3].wrapping_add(1);
                }
                blame(k, t, -ETIMEDOUT);
            }
            None => {}
        }
    }
    any
}

fn set(k: usize, state: State) {
    if let Some(u) = uas(k) {
        u.state = state;
    }
    if matches!(state, State::Ready | State::Dead) {
        crate::proc::wakeup(chan());
    }
}

/// 札 t が e でしくじった (転送のしくじりか時間切れ)
fn blame(k: usize, t: usize, e: i64) {
    let Ok(s) = stor_mut(k) else { return };
    let (host, gone) = (s.host, s.gone);
    let Some(c) = s.uas.as_mut().and_then(|u| u.tags[t].as_mut()) else { return };
    if !gone {
        println!("uas: host{}: tag {}: command {:#x} of {} bytes ended with {} (command {:?}, status {:?}, data {:?})", host, t + 1, c.op, c.len, e, c.st[CMD], c.st[STAT], c.st[DATA]);
    }
    c.why = Some(e);
}

/// 出ているものをみなとりやめて、装置をリセットする (gone なら、もうない)。いっしょに終わらせたものも、出しなおす
fn fail(k: usize, gone: bool, sleep: bool) {
    let gone = gone || stor_mut(k).map_or(true, |s| s.gone);
    zap(k, if gone { -ENODEV } else { -EIO });
    if !gone {
        reset(k, if sleep { now_ns() + LOCK_NS } else { 0 });
    }
}

/// リセットを始める。始められなければ (ハブの thread がほかの装置を数えている) until まで待つ
fn reset(k: usize, until: u64) {
    let Ok(s) = stor_mut(k) else { return };
    let (b, d, host, now) = (s.b, s.d, s.host, now_ns());
    if usb::reset_start(b, d, chan()) {
        set(k, State::Reset(0));
    } else if now < until {
        set(k, State::Lock(until, now + LOCK_STEP_NS));
    } else {
        println!("uas: host{}: cannot reset the device now", host);
        set(k, State::Ready);
    }
}

/// 札 t でコマンドを出す
fn start(k: usize, t: usize, cdb: &[u8], segs: &[Seg], mut c: Tag) -> Result<(), i64> {
    let s = stor_mut(k)?;
    let (b, d) = (s.b, s.d);
    s.cnt[0] = s.cnt[0].wrapping_add(1);
    let u = s.uas.as_mut().ok_or(-ENODEV)?;
    let (iu, tag, n, eps, len, input) = (u.iu(t), t as u16 + 1, u.streams, u.eps, c.len, c.input);
    c.wrote = u.wrote;
    c.id = core::array::from_fn(|_| NEXT.fetch_add(1, Ordering::Relaxed));
    let id = c.id;
    // コマンドの IU: 番号 1、札、優先度と種類 (SIMPLE)、LUN 0、CDB
    let x = unsafe { core::slice::from_raw_parts_mut(iu, SLOT) };
    x.fill(0);
    x[0] = 1;
    x[2..4].copy_from_slice(&tag.to_be_bytes());
    x[16..16 + cdb.len()].copy_from_slice(cdb);
    u.tags[t] = Some(c);
    let pa = crate::memlayout::v2p(iu as usize) as u64;
    let give = |id: u64, ep: Ep, stream: (u16, u16), len: usize, segs: &[Seg]| usb::submit(b, d, &Urb { id, done: super::usbstor::done, ep: ep.0, desc: ep.1, setup: None, len, zero: false, stream }, segs);
    let r = give(id[STAT], eps[1], (tag, n), STAT_IU, &[(pa + STAT_AT as u64, STAT_IU)])
        .and_then(|_| if len == 0 { Ok(()) } else { give(id[DATA], eps[if input { 2 } else { 3 }], (tag, n), len, segs) })
        .and_then(|_| give(id[CMD], eps[0], (0, 0), CMD_IU, &[(pa, CMD_IU)]));
    if r.is_err() {
        cancel(k, t, &[CMD, DATA, STAT]);
    }
    r
}

/// コマンドの触るところ (READ と WRITE の、(10) と (16) と、1 つの範囲の UNMAP: 範囲は data の中)
fn span(cdb: &[u8], data: &[(*mut u8, usize)]) -> Span {
    let be = |b: &[u8], r: core::ops::Range<usize>| b[r].iter().fold(0u64, |v, &b| v << 8 | b as u64);
    match cdb[0] {
        READ_16 | 0x8a => Span::new(be(cdb, 2..10), be(cdb, 10..14), is_write(cdb[0])),
        READ | 0x2a => Span::new(be(cdb, 2..6), be(cdb, 7..9), is_write(cdb[0])),
        UNMAP => {
            // SAFETY: usbstor.rs の discard の 24 バイト
            let list = unsafe { core::slice::from_raw_parts(data[0].0, data[0].1) };
            Span::new(be(list, 8..16), be(list, 16..20), true)
        }
        _ => Span::NONE,
    }
}

/// コマンドを 1 つ出して、終わりを待つ (usbstor.rs の exec の UAS のもの。ほかの人のものと並べて出る)
pub(super) fn exec(k: usize, cdb: &[u8], input: bool, data: &[(*mut u8, usize)], sleep: bool) -> Result<Done, i64> {
    let t0 = now_ns();
    let len: usize = data.iter().map(|x| x.1).sum();
    let straight = direct(data);
    let mut segs = layout(data, straight)?;
    let serial = stor_mut(k)?.serial;
    // (眠っているあいだに外して、別の装置が来たかもしれない)
    let mine = || stor_mut(k).ok().filter(|s| s.serial == serial && !s.gone);
    let wait = |on: usize, until: u64| {
        if sleep {
            // (割り込みを落としても、進むように、長くても 1 秒)
            let now = now_ns();
            crate::proc::as_io(|| crate::proc::sleep_nointr_until_ns(on, until.clamp(now + 1_000_000, now + 1_000_000_000)));
        } else {
            core::hint::spin_loop();
        }
    };
    let look = || {
        usb::kick();
        progress(k, sleep);
    };
    let mut out: Option<Result<Done, i64>> = None;
    let on = &raw mut out;
    let at = span(cdb, data);
    let queue = || mine().and_then(|s| s.uas.as_mut()).filter(|u| u.state != State::Dead);
    let turn = if sleep { Some(queue().ok_or(-ENODEV)?.q.line_up(at)) } else { None };
    let pick = || Some(queue()?).map(|u| if u.open(straight) { u.q.pick(at, on, turn) } else { None });
    let t = loop {
        match pick() {
            None => break None,
            Some(Some(t)) => break Some(t),
            Some(None) => look(),
        }
        match (pick(), queue()) {
            (Some(Some(t)), _) => break Some(t),
            (_, Some(u)) => {
                // (出ているものの時間切れと、リセットの次の歩は、だれかが見る)
                let next = u.next();
                u.waiting += 1;
                wait(chan(), next);
                if let Some(u) = queue() {
                    u.waiting -= 1;
                }
            }
            _ => break None,
        }
    };
    if let (Some(turn), Some(u)) = (turn, queue()) {
        u.q.leave(turn);
    }
    let (Some(t), Some(s)) = (t, mine()) else { return Err(-ENODEV) };
    let mut back = None;
    if !straight {
        segs.extend(usb::segs(&s.bufs[2..], len));
        if input {
            back = Some(data[0].0);
        } else {
            copy(&s.bufs[2..], data[0].0, len, true);
        }
    }
    // INQUIRY は、回っていないディスクも、すぐ答える: UAS だと言うのに黙っている装置は、早く Bulk-Only に
    let end = now_ns() + if cdb[0] == 0x12 { timeout(s).min(INQUIRY_NS) } else { timeout(s) };
    // データのないコマンドは、もう運びおわったことに
    let st = [None, None, (len == 0).then_some((0, 0))];
    if let Err(e) = start(k, t, cdb, &segs, Tag { id: [0; 3], st, bad: None, why: None, end, input, len, op: cdb[0], back, bounce: !straight, wrote: 0, on: on as usize }) {
        finish(k, t, Err(e));
        return Err(e);
    }
    loop {
        look();
        if let Some(r) = unsafe { core::ptr::read_volatile(on) } {
            // しくじったあとのリセットは、しくじった人が、終わりまで見とどける (次のコマンドが来ないかもしれず、そのあいだ、ハブの
            // thread は、このコントローラの、ほかの装置を数えられない)
            while let Some(next) = queue().filter(|_| r.is_err()).and_then(|u| u.mending()) {
                wait(chan(), next);
                look();
            }
            crate::smp::disk_wait(t0, sleep);
            return r;
        }
        wait(on as usize, queue().map_or(end, |u| u.next()));
    }
}
