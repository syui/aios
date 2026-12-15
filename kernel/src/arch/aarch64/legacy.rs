// 古いシステムコール (open、stat、fork など): arm64 の表にははじめからないので、なおすものもない (x86_64 のものと同じ名前)

/// 番号と引数を、中で使う形に
#[inline(always)]
// [lockless]
pub fn canon(nr: u64, a: [u64; 6]) -> (u64, [u64; 6]) {
    (nr, a)
}

/// 割りこまれたときのやりなおしかたや、切るところ (aios.off=) が同じもの
#[inline(always)]
pub fn alike(nr: u64) -> u64 {
    nr
}

/// この CPU の種類だけのシステムコール
pub fn sys(_nr: u64, _a: &[u64; 6]) -> Option<Result<i64, i64>> {
    None
}
