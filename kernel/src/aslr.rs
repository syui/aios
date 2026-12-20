// ASLR (Linux の PF_RANDOMIZE): exec ごとに、プログラム (PIE)、ld.so、mmap のはじまり、スタック、vDSO、brk の番地を乱数でずらす。
// 番地が分かっていると、メモリのこわれをつく攻撃がやさしくなるので。fork した子は親と同じ (写しなので)
//   - kernel.randomize_va_space: 0 はずらさない、1 は brk のほか、2 (既定) は brk も。起動の引数 norandmaps は 0 と同じ
//   - personality の ADDR_NO_RANDOMIZE (setarch -R、gdb): そのスレッドの exec はずらさない。setuid / setgid やファイルの
//     capability で権利の上がる exec では消えるので、ふつうの人が root のプログラムの番地を決めることはできない
// ずらす幅は 22 ビット (16 GiB を 4 KiB きざみ。vDSO は 16 ビット、brk は Linux と同じ 1 GiB)。Linux の既定は mmap が arm64 で
// 18、x86_64 で 28 ビット。番地は下から、プログラムと brk、mmap、ld.so、vDSO、スタックの順で、ページ表の枚数は変わらない
use crate::memlayout::PGSIZE;
use core::sync::atomic::{AtomicUsize, Ordering};

pub static RANDOMIZE: AtomicUsize = AtomicUsize::new(2);
const ADDR_NO_RANDOMIZE: u32 = 0x004_0000;

/// PIE を置くところ (brk はそのうしろから)
const PIE: usize = 0x5555_0000;
/// mmap で渡しはじめるところ
pub const MMAP: usize = 0x10_0000_0000;
/// ld.so を置くところ (ずれてもスタックの下)
const INTERP: usize = 0x38_0000_0000;
/// スタックの上の端 (ここから下へずらす)
pub const STACK_TOP: usize = 0x40_0000_0000;
/// vDSO はスタックの上の端からこれだけ下 (スタックは引数を足しても 32 MiB にとどかない。同じ 1 GiB の中なら、ページ表が
/// 1 枚ふえるだけ)
const VDSO_GAP: usize = 32 << 20;
const BITS: u32 = 22;

pub struct Layout {
    pub pie: usize,
    pub interp: usize,
    pub mmap: usize,
    pub vdso: usize,
    pub stack_top: usize,
    /// プログラムの終わりから brk のはじまりまで
    pub brk_gap: usize,
    /// スタックの、引数の文字列の下にあけるところ (16 バイトきざみ、8 KiB まで: Linux の arch_align_stack)
    pub sp_gap: usize,
}

/// 起動の引数の norandmaps
pub fn init() {
    if crate::dtb::bootargs().is_some_and(|a| a.split_whitespace().any(|w| w == "norandmaps")) {
        RANDOMIZE.store(0, Ordering::Relaxed);
    }
}

/// personality は exec のあとのもの
pub fn layout(personality: u32) -> Layout {
    let mode = if personality & ADDR_NO_RANDOMIZE != 0 { 0 } else { RANDOMIZE.load(Ordering::Relaxed) };
    let mut b = [0u8; 24];
    if mode != 0 {
        crate::rand::fill(&mut b);
    }
    let r = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
    let pages = |v: u64, bits: u32| (v & ((1 << bits) - 1)) as usize * PGSIZE;
    let stack_top = STACK_TOP - pages(r(1), BITS);
    Layout {
        pie: PIE + pages(r(0), BITS),
        interp: INTERP + pages(r(0) >> 32, BITS),
        mmap: MMAP + pages(r(2), BITS),
        vdso: stack_top - VDSO_GAP - pages(r(1) >> 32, 16),
        stack_top,
        brk_gap: if mode > 1 { pages(r(2) >> 32, 18) } else { 0 },
        sp_gap: (r(1) >> 48) as usize & 0x1ff0,
    }
}
