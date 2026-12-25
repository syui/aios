// 装置の割り込みを、番号ごとに、呼ぶものへ渡す表 (CPU の種類によらない)。番号と、割り込みを有効にするところは arch の irq.rs
use crate::irq::enable;
use crate::spinlock::SpinLock;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// 装置の割り込みの表 (Linux の request_irq: 番号と、来たときに呼ぶもの)。装置を起こすとき (起動のときか、modprobe の
/// とき) に request で置く。タイマ、IPI、uart は entry.rs が自分で見る (いつもある core のもの)。番号 0 (IPI) は空き
const NR_ACTIONS: usize = 64;
static ACTIONS: [(AtomicU32, AtomicUsize); NR_ACTIONS] = [const { (AtomicU32::new(0), AtomicUsize::new(0)) }; NR_ACTIONS];
/// 置くほうだけ (同時に modprobe されても同じところに置かないように)。割り込みのほうはロックなしで読む
static REQUEST: SpinLock<()> = SpinLock::new(());

/// ほかの番号へまわす割り込み (from, to)。MSI-X の 2 つ目からの口 (NVMe の admin のキュー、virtio の設定の変化) を、
/// ドライバの 1 つの割り込みの handler に渡す
const NR_ALIAS: usize = 32;
static ALIAS: [(AtomicU32, AtomicU32); NR_ALIAS] = [const { (AtomicU32::new(0), AtomicU32::new(0)) }; NR_ALIAS];

/// 割り込み from が来たら to の handler を (番号 to で) 呼ぶ。from は to を request したときに有効にする
pub fn alias(from: u32, to: u32) {
    let g = REQUEST.lock();
    let has = ACTIONS.iter().any(|a| a.0.load(Ordering::Relaxed) == to);
    let Some((f, t)) = ALIAS.iter().find(|a| a.0.load(Ordering::Relaxed) == 0) else {
        println!("irq: no room for the alias of {} (more than {})", from, NR_ALIAS);
        return;
    };
    t.store(to, Ordering::Relaxed);
    f.store(from, Ordering::Release);
    drop(g);
    if has {
        enable(from);
    }
}

/// 割り込み id が来たら handler(id) を呼ぶようにして、割り込みを有効にする (id にまわす alias の番号も)。同じ番号と
/// 同じ handler はいちどだけ、同じ番号でちがう handler は並べて置く (Linux の IRQF_SHARED: PCI の INTx の線は
/// 装置どうしで分けあう。どれも自分の装置の理由を読んで、自分のでなければ何もしない)
pub fn request(id: u32, handler: fn(u32)) {
    assert!(id != 0, "irq: request of 0");
    let g = REQUEST.lock();
    let same = |a: &&(AtomicU32, AtomicUsize)| a.0.load(Ordering::Relaxed) == id && a.1.load(Ordering::Relaxed) == handler as usize;
    let slot = ACTIONS.iter().find(same).or_else(|| ACTIONS.iter().find(|a| a.0.load(Ordering::Relaxed) == 0));
    // いっぱいなら、この装置は割り込みなし (どのドライバも、タイマからも見る)
    let Some((n, h)) = slot else {
        println!("irq: no room for the handler of {} (more than {})", id, NR_ACTIONS);
        return;
    };
    h.store(handler as usize, Ordering::Relaxed);
    n.store(id, Ordering::Release);
    drop(g);
    enable(id);
    for (f, _) in ALIAS.iter().filter(|a| a.1.load(Ordering::Relaxed) == id) {
        let from = f.load(Ordering::Acquire);
        if from != 0 {
            enable(from);
        }
    }
}

/// 割り込み id に置いたものをみな呼ぶ (alias なら、まわす先のもの。なければ false: entry.rs が知らない割り込みとして
/// 出す)
pub fn handle(id: u32) -> bool {
    let id = ALIAS.iter().find(|a| a.0.load(Ordering::Acquire) == id).map_or(id, |a| a.1.load(Ordering::Relaxed));
    let mut any = false;
    for (n, h) in &ACTIONS {
        if n.load(Ordering::Acquire) == id {
            // SAFETY: request が fn(u32) だけを置く
            let f: fn(u32) = unsafe { core::mem::transmute::<usize, fn(u32)>(h.load(Ordering::Relaxed)) };
            f(id);
            any = true;
        }
    }
    any
}
