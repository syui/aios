// メモリが足りないとき (OOM): ヒープが予備 (heap.rs の RESERVE) にまで手をつけたら (heap::EMERGENCY)、次のシステム
// コールの入り口 (syscall::dispatch → check) で、ヒープをいちばん多く取ったまま持っているプロセスを SIGKILL で終わらせて空ける
// (hoarder)。終わるまで、ほかのものは入り口で待つ (そのあいだに予備を使いきらないように)。
// ページが足りないときは、いちばんメモリ (rss) を持っているものを: Linux の OOM killer と同じく badness (持っているページ + oom_score_adj × 全部のページ / 1000。-1000 は選ばない) で選ぶ。alloc の中では殺せない (カーネルの表を変えている途中かも
// しれない) ので、安全なところまで待つ。init (pid 1) は殺さない。前の相手がまだ終わっていなければ待つ。
// ふつうの道に空きが戻れば (heap::recovered) EMERGENCY を下ろす。殺した数は /proc/ai/mem の heap の oom_kills、
// 入れもの (cgroup) が自分の memory.max をこえて殺した数は memcg_oom_kills (機械のメモリは足りている)。
// ページフォルトでページが取れなかったときも同じように選んで殺す (on_fault。困ったスレッドはやりなおす)
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

static VICTIM: AtomicU32 = AtomicU32::new(0);
static KILLS: AtomicUsize = AtomicUsize::new(0);
static MEMCG_KILLS: AtomicUsize = AtomicUsize::new(0);
/// 殺せるものがなかった (init だけ): 1 度だけ出す
static NOBODY: AtomicBool = AtomicBool::new(false);

/// (機械のメモリが足りなくて、入れものの上限をこえて) 殺した数
pub fn kills() -> [usize; 2] {
    [KILLS.load(Relaxed), MEMCG_KILLS.load(Relaxed)]
}

/// システムコールの入り口で。heap::EMERGENCY が立っていなければすぐ戻る (ヒープは使わない: 足りないときに呼ばれる)
#[inline]
pub fn check() {
    if crate::heap::EMERGENCY.load(Relaxed) {
        emergency();
    }
}

#[cold]
fn emergency() {
    // わざと (fail ... oom) のときは、空きがあっても 1 度は殺す (この道を確かめるため)
    if !crate::heap::FORCED.swap(false, Relaxed) && crate::heap::recovered() {
        crate::heap::EMERGENCY.store(false, Relaxed);
        VICTIM.store(0, Relaxed);
        NOBODY.store(false, Relaxed);
        crate::println!("heap: back to normal (used {} of {})", crate::heap::used(), crate::heap::size());
        return;
    }
    // まだ終わっていない (終われば持ち物が戻る)
    if let Some(v) = dying() {
        return stand_by(v);
    }
    let Some(best) = hoarder().or_else(biggest) else {
        if !NOBODY.swap(true, Relaxed) {
            crate::println!("oom: nothing to kill (only init); the heap stays on the reserve");
        }
        return;
    };
    let (_, _, reserve, _) = crate::heap::stats_more();
    kill(best, format_args!("heap used {} of {}, {} bytes of the reserve in use", crate::heap::used(), crate::heap::size(), reserve));
    stand_by(best.0);
}

/// v が終わるのを少し待つ (自分がそれなら、すぐ終わりへ)。10 ms ずつ: v が、ここで待つもののすることを待っていても進めるように
fn stand_by(v: u32) {
    if v != crate::proc::current().tgid {
        let _ = crate::proc::sleep_killable_until(0, crate::timer::ticks_after(10_000_000));
    }
}

/// ヒープを上限の半分より使っているとき、ヒープをいちばん多く取ったまま持っているもの (heap::hoard)。そのプロセスがもういないか、
/// 同じ (箱, uid) のほかのものが取ったぶんよりずっと小さければ、その組のいちばん大きいもの (root の組はのぞく)。どちらもヒープの 1/16
/// より小さければ None (ふつうに rss で)
fn hoarder() -> Option<(u32, usize, [u8; 16])> {
    let used = crate::heap::used();
    if used < crate::heap::max_total() / 2 {
        return None;
    }
    let (h, total) = (crate::heap::hoard(|_| true), total_pages());
    if h.bytes >= (used / 16).max(h.group_bytes / 4)
        && let Some(p) = crate::proc::find_leader(h.tgid)
        && let Some((_, rss)) = badness(p, total)
    {
        crate::println!("oom: pid {} holds {} bytes of the heap", h.tgid, h.bytes);
        return Some((p.tgid, rss, p.comm));
    }
    if h.group == 0 || h.group_bytes < used / 16 {
        return None;
    }
    crate::println!("oom: uid {} (memcg {}) holds {} bytes of the heap", h.group & 0x1f_ffff, h.group >> 21, h.group_bytes);
    pick(|p| crate::heap::group(p.memcg, p.cred.uid) == h.group, total, crate::heap::Hoard::default(), false)
}

/// ページフォルトでページが取れなかった (回収してもだめだった) とき: Linux の pagefault_out_of_memory と同じく、
/// いちばんメモリを持っているもの (init のほか) を SIGKILL で終わらせて空ける。困っているスレッドは、選ばれたのが
/// 自分のプロセスでなければ、少し待って同じ命令からやりなおす (true)。前に殺したものがまだ終わっていなければ、それを待つ。
/// 前は困ったスレッドをそのまま SIGKILL にしていたので、大きなもの (モデルを読む llama-server) がメモリを使いきると、
/// たまたまスタックをのばそうとした init が殺されてカーネルが止まった (init exited with status 9)。
/// init は殺さない: ほかに殺せるものがなくても、init のフォルトは待ってやりなおす。
/// メモリが足りているのに取れなかったとき: わざと取れなくした (fail ... page) なら、いままでどおり困ったものだけを
/// 殺す (init はやりなおす)。ほかが返したあとなら、だれも殺さずにやりなおす
pub fn on_fault() -> bool {
    let me = crate::proc::current().tgid;
    if crate::debug::fail_page_hit() {
        return me == 1;
    }
    if crate::kalloc::nfree() >= crate::kalloc::wmark_min() {
        // もう足りている (ほかが返したか、足りないのはページではない)
        let _ = crate::proc::sleep_killable_until(0, crate::timer::ticks_after(10_000_000));
        return true;
    }
    relieve()
}

/// 書き出しを待っても空かないとき、殺すまでの長さ (秒)。書いているあいだ、min まで空けばはじめから
const DRY_SECS: u64 = 5;
/// min を割ったまま、書き出しを待ちはじめた時刻 (0 ならいまは足りている)
static DRY: AtomicU64 = AtomicU64::new(0);

/// まだ書いていないもの (書けば空く) があれば、書き出しのスレッドの次の回か 0.1 秒を待って true (Linux の
/// should_reclaim_retry の、書いているものが多ければ待つところ)
pub fn wait_writeback() -> bool {
    let (dirty, writing) = crate::vfs::dirty_bytes();
    if dirty + writing < 32 * crate::memlayout::PGSIZE as u64 || crate::proc::current().killed || !crate::vfs::kick_flusher_clean() {
        return false;
    }
    let _s = crate::proc::memstall();
    crate::proc::sleep_killable_until(crate::vfs::flush_done_chan(), crate::timer::ticks() + crate::timer::HZ / 10).is_ok()
}

/// 空きが min を割っていて、回収しても空かなかった (何も借りていないところから。眠る): 書き出しを待つ。それでも空かなければ、
/// いちばん大きいものを殺して、少し待つ。true なら、呼ぶ人はやりなおす。false なら、もう取れない (殺されたのは自分)
pub fn relieve() -> bool {
    crate::cell::may_sleep("may wait for memory");
    let me = crate::proc::current().tgid;
    if crate::kalloc::nfree() >= crate::kalloc::wmark_min() {
        DRY.store(0, Relaxed);
        return true;
    }
    let _s = crate::proc::memstall();
    if let Some(v) = dying() {
        if v != me {
            let _ = crate::proc::sleep_killable_until(0, crate::timer::ticks_after(10_000_000));
        }
        return v != me;
    }
    // スワップへ追い出しているものがあれば、書き終わると空く
    if crate::vm::swap_wait() {
        DRY.store(0, Relaxed);
        return true;
    }
    let now = crate::timer::coarse_ticks().max(1);
    let since = match DRY.load(Relaxed) {
        0 => {
            DRY.store(now, Relaxed);
            now
        }
        t => t,
    };
    if now < since + DRY_SECS * crate::timer::HZ && wait_writeback() {
        return true;
    }
    if crate::vm::swapoff_give_up() {
        return crate::proc::sleep_killable_until(0, crate::timer::ticks_after(10_000_000)).is_ok();
    }
    DRY.store(0, Relaxed);
    let Some(best) = biggest() else {
        if !NOBODY.swap(true, Relaxed) {
            crate::println!("oom: no free page and there is nothing to kill (only init)");
        }
        let _ = crate::proc::sleep_killable_until(0, crate::timer::ticks_after(10_000_000));
        return me == 1;
    };
    let victim = best.0;
    kill(best, format_args!("pid {} found no free page", crate::proc::current().pid));
    if victim != me {
        let _ = crate::proc::sleep_killable_until(0, crate::timer::ticks_after(10_000_000));
    }
    victim != me
}

/// 水位の min を割っても、ユーザーのページを取ってよいか: 殺されて終わるところのもの (取れないと終われない) と、ほかに殺す
/// もののない init
// [lockless]
pub fn may_dip() -> bool {
    let me = crate::proc::current();
    me.killed || me.tgid == VICTIM.load(Relaxed) || me.tgid == 1 && NOBODY.load(Relaxed)
}

/// 前に殺したもので、まだ終わっていないもの。ゾンビになっても、終わったもののページをまだ返している途中
/// (vm::releasing: exit は表を外して、CPU が大きなロックを放してから返す) なら、まだとみる。前はそのすきに
/// フォルトしたものが、小さなもの (シェル) まで殺していた
fn dying() -> Option<u32> {
    let v = VICTIM.load(Relaxed);
    (v != 0 && (crate::proc::find_where(|p| p.tgid == v && !p.zapping).is_some() || crate::vm::releasing())).then_some(v)
}

/// 全部のページ (Linux の totalram_pages + total_swap_pages)
fn total_pages() -> i64 {
    (crate::memlayout::ram_size() / crate::memlayout::PGSIZE + crate::vm::swap_totals().0) as i64
}

/// メモリを借りているだけの vfork の子で、その持ち主がまだいるか (Linux 7.5 の in_vfork)
fn in_vfork(p: &crate::proc::Proc) -> bool {
    let Some(id) = p.mm.as_ref().filter(|_| p.vfork_child).map(|m| m.get().id) else { return false };
    crate::proc::find_where(|q| q.is_leader() && !q.vfork_child && !q.kthread && q.has_mm(id)).is_some()
}

/// Linux の oom_badness: 持っているページに oom_score_adj × 全部のページ / 1000 を足す。init とカーネルのスレッド、
/// -1000 のもの、もうメモリを手放したもの (PID の namespace の 1 番の終わり)、親のメモリを借りているだけの vfork の子 (殺すなら、その
/// メモリの持ち主。持ち主がみな終わっていれば、ふつうに数える: Linux 7.5) は選ばない (None)。(Linux はスワップに出したページとページ表の分も足す: aios は持っているページだけ)
fn badness(p: &crate::proc::Proc, total: i64) -> Option<(i64, usize)> {
    let adj = crate::proc::oom_adj(p).0;
    if p.tgid == 1 || p.kthread || p.zapping || adj == -1000 {
        return None;
    }
    let mm = p.mm.as_ref()?;
    if in_vfork(p) {
        return None;
    }
    let pt = &mm.get().pt;
    let _h = pt.hold();
    let rss = pt.rss();
    Some((rss as i64 + adj as i64 * total / 1000, rss))
}

/// /proc/PID/oom_score (proc_oom_score): (1000 + badness × 1000 / 全部のページ) × 2 / 3。選ばないものは 0
pub fn score(p: &crate::proc::Proc) -> i64 {
    let total = total_pages().max(1);
    badness(p, total).map_or(0, |(b, _)| ((1000 + b * 1000 / total) * 2 / 3).max(0))
}

/// いちばん badness の大きいもの (init とカーネルのスレッドと oom_score_adj -1000 のほか): (tgid, rss, comm)
fn biggest() -> Option<(u32, usize, [u8; 16])> {
    pick(|_| true, total_pages(), crate::heap::hoard(|_| true), false)
}

/// 箱 (memcg over と子孫) の中で殺すもの (Linux の select_bad_process の memcg の道: mem_cgroup_scan_tasks で oom_evaluate_task)。
/// total はその箱の全部のページ (memory.max とスワップ)。カーネルのヒープが 1/8 より多ければ、いちばんためているものに、そのぶんも足す
/// (Linux は rss だけで選ぶので、カーネルにためこんだものより先に、ほかのものから殺される)
pub fn pick_in(over: u16, total: i64) -> Option<(u32, usize, [u8; 16])> {
    use crate::memcg;
    let m = memcg::get(over)?;
    let mut h = crate::heap::Hoard::default();
    if m.stat[memcg::S_SLAB].load(Relaxed).max(0) as u64 > m.usage.load(Relaxed) / 8 {
        let mut inside = [0u64; memcg::NSLOT / 64];
        memcg::subtree(over).for_each(|s| inside[s as usize / 64] |= 1 << (s % 64));
        h = crate::heap::hoard(|s| inside[s as usize / 64] >> (s % 64) & 1 != 0);
    }
    pick(|p| memcg::descends(p.memcg, over), total, h, true)
}

/// inside が true のプロセスで、badness (h がそのものなら、ためているヒープのぶんも足して) のいちばん大きいもの。同じなら、later ならあとのもの
/// (Linux。箱の中)、でなければ先のもの: fork したばかりの子は、親と同じページを分けあっているので、殺しても何も空かない
fn pick(inside: impl Fn(&crate::proc::Proc) -> bool, total: i64, h: crate::heap::Hoard, later: bool) -> Option<(u32, usize, [u8; 16])> {
    let mut best: Option<(u32, usize, [u8; 16], i64)> = None;
    crate::proc::each_leader(|p| {
        if !inside(p) {
            return;
        }
        let Some((mut b, rss)) = badness(p, total) else { return };
        if p.tgid == h.tgid {
            b += (h.bytes / crate::memlayout::PGSIZE) as i64;
        }
        if best.is_none_or(|x| b > x.3 || later && b == x.3) {
            best = Some((p.tgid, rss, p.comm, b));
        }
    });
    best.map(|(t, r, c, _)| (t, r, c))
}

/// tgid と、同じアドレス空間のほかのプロセス (CLONE_VM の子、vfork の子。init のほか) を殺す: ひとつでものこるとメモリは空かない
/// (Linux の __oom_kill_process)
fn kill_all(tgid: u32) {
    let id = crate::proc::find_leader(tgid).and_then(|p| p.mm.as_ref().map(|m| m.get().id));
    crate::proc::kill_group(tgid, crate::signal::SIGKILL);
    let Some(id) = id else { return };
    crate::proc::each_leader(|q| {
        if q.tgid != tgid && q.tgid != 1 && !q.kthread && q.has_mm(id) {
            crate::proc::kill_group(q.tgid, crate::signal::SIGKILL);
        }
    });
}

/// cgroup の memory の OOM で殺す (Linux の oom_kill_process の "Memory cgroup out of memory")
pub fn kill_memcg((tgid, rss, comm): (u32, usize, [u8; 16]), path: &str) {
    let name = core::str::from_utf8(&comm).unwrap_or("?").trim_end_matches('\0');
    crate::println!("Memory cgroup out of memory: Killed process {} ({}) holding {} pages, in {}", tgid, name, rss, path);
    kill_all(tgid);
    MEMCG_KILLS.fetch_add(1, Relaxed);
}

/// memory.oom.group で、入れものの中のプロセスをみな殺す (Linux の oom_kill_memcg_member)。メモリを借りているだけの vfork の子は、
/// それだけを: 持ち主は、入れものの外か、殺さないもの (-1000) かもしれない (Linux 7.5)
pub fn kill_member(tgid: u32) {
    if crate::proc::find_leader(tgid).is_some_and(|p| in_vfork(p)) {
        crate::proc::kill_group(tgid, crate::signal::SIGKILL);
    } else {
        kill_all(tgid);
    }
    MEMCG_KILLS.fetch_add(1, Relaxed);
}

/// 頼まれて (SysRq の f: Linux の moom_callback)、いちばんメモリを持っているものを、足りていても 1 つ終わらせる。いなければ false
pub fn manual() -> bool {
    let best = biggest();
    if let Some(b) = best {
        kill(b, format_args!("SysRq"));
    }
    best.is_some()
}

fn kill((tgid, rss, comm): (u32, usize, [u8; 16]), why: core::fmt::Arguments) {
    let name = core::str::from_utf8(&comm).unwrap_or("?").trim_end_matches('\0');
    crate::println!("oom: killed pid {} ({}) holding {} pages, to free memory: {}", tgid, name, rss, why);
    kill_all(tgid);
    VICTIM.store(tgid, Relaxed);
    KILLS.fetch_add(1, Relaxed);
}
