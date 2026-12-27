// カーネルのどこを通ったか (cfg(aios_cov): AIOS_COV=1 と、LLVM の SanitizerCoverage の inline-8bit-counters でビルドしたときだけ。
// ふだんのカーネルには 1 バイトも入らない)。test/fuzz.py --cov が、新しいところに届いた呼び出しの列をのこして育てる (Linux の KCOV と
// syzkaller の考え)。分かれ道ごとに 1 バイトの数があり、通ると 1 ふえる
use alloc::string::String;
use core::sync::atomic::{AtomicU8, Ordering::Relaxed};

unsafe extern "C" {
    static __start___sancov_cntrs: AtomicU8;
    static __stop___sancov_cntrs: AtomicU8;
}

/// モジュールごとのはじめの仕事が呼ぶもの (カーネルは呼ばない。リンクに要るだけ)
#[unsafe(no_mangle)]
extern "C" fn __sanitizer_cov_8bit_counters_init(_: *mut u8, _: *mut u8) {}
#[unsafe(no_mangle)]
extern "C" fn __sanitizer_cov_pcs_init(_: *const usize, _: *const usize) {}

/// もう見た、通った回数の段 (1、2、3、4 から 7、…、128 から: AFL と同じ 8 つ)
static SEEN: crate::cell::Bkl<alloc::vec::Vec<u8>> = crate::cell::Bkl::new(alloc::vec::Vec::new());

/// 前に読んでから通ったところのうち、まだ見たことのない (段の) 数、これまでに見たところの数、ぜんぶの数。数は 0 にもどす
pub fn take() -> String {
    // SAFETY: リンカーが置いた、数の並びのはじめとおわり。ほかの CPU がふやしているあいだも読む (すこしずれるだけ)
    let c = unsafe {
        let (a, b) = (&raw const __start___sancov_cntrs, &raw const __stop___sancov_cntrs);
        core::slice::from_raw_parts(a, b.offset_from(a) as usize)
    };
    let seen = SEEN.get();
    seen.resize(c.len(), 0);
    let mut new = 0;
    for (n, s) in c.iter().zip(seen.iter_mut()) {
        let k = n.load(Relaxed);
        if k != 0 {
            n.store(0, Relaxed);
            let step = match k {
                1..=3 => 1u8 << (k - 1),
                4..=7 => 8,
                8..=15 => 16,
                16..=31 => 32,
                32..=127 => 64,
                _ => 128,
            };
            new += (*s & step == 0) as usize;
            *s |= step;
        }
    }
    alloc::format!("{} {} {}\n", new, seen.iter().filter(|s| **s != 0).count(), seen.len())
}
