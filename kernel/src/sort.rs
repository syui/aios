//! 数が、ディスクの大きさや、プログラムのわたすもので決まる列の並べかえ (Linux の lib/sort.c と同じヒープソート)。
//!
//! core の sort_unstable は、入れかえながら自分を呼ぶ (quicksort): 1 段に 850〜1700 バイトで、深さは数の log2 の 2 倍まで。カーネルの
//! スタックは 16 KiB なので、1 TB の ext4 をマウントするだけで (グループが 8000、並べるものが 24000) あふれて panic した。
//! こちらはスタックもヒープも使わず、どんな並びでも n log n で終わる。数が決まっている (小さい) 列は core のままでよい

/// 小さい順に (同じもののあいだの順は決まらない)
// [lockless]
pub fn heap<T: Copy + Ord>(v: &mut [T]) {
    heap_by_key(v, |x| *x)
}

/// key の小さい順に (同じもののあいだの順は決まらない)
// [lockless]
pub fn heap_by_key<T: Copy, K: Ord>(v: &mut [T], key: impl Fn(&T) -> K) {
    // もう並んでいることが多い (ディスクの前から順に集めたもの)
    if v.windows(2).all(|w| key(&w[0]) <= key(&w[1])) {
        return;
    }
    // root から下へ、大きい子を上げながら x の入る所をさがす
    let sift = |v: &mut [T], mut root: usize| {
        let x = v[root];
        let k = key(&x);
        loop {
            let mut child = 2 * root + 1;
            if child >= v.len() {
                break;
            }
            if child + 1 < v.len() && key(&v[child]) < key(&v[child + 1]) {
                child += 1;
            }
            if key(&v[child]) <= k {
                break;
            }
            v[root] = v[child];
            root = child;
        }
        v[root] = x;
    };
    for root in (0..v.len() / 2).rev() {
        sift(v, root);
    }
    for end in (1..v.len()).rev() {
        v.swap(0, end);
        sift(&mut v[..end], 0);
    }
}
