//! キャッシュのページの列 (Linux の struct page の lru と、入れものごとの lruvec: mm/swap.c)。
//!
//! ページどうしが手をつなぐ: 前と次のページの番号を、ページごとの表 (kalloc::link) に書く。足す、抜く、後ろへ回すが、列の長さに
//! よらず 1 歩で、ヒープも使わない。前は (ブロックの番号, ページ) を VecDeque に入れ、外したものの古い印は列に残して、たまったら
//! みな見て作りなおした: 入れものの中で 700 MB のファイルを読んで捨てるたびに、大きなロックを持ったまま 0.2 秒 (列の長さに比例)。
//!
//! 列は、持つ人 (ext4 のキャッシュ) のロックの中でだけ変える。列に入れたページは、返す前にかならず抜く。

use crate::kalloc::{link, page_at, page_index, row, set_link, set_row};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// 列の種類: ページは、種類ごとに 1 つの列にだけ入る。古い順の列と、memory の入れものごとの列
pub const AGE: usize = 0;
pub const GROUP: usize = 1;
/// 種類の数 (kalloc の表の大きさ)
pub const KINDS: usize = 2;

/// 番号は 1 から (0 は「いない」)。表の 1 つは、前 32 ビット、次 32 ビット
const MASK: u64 = 0xffff_ffff;
const NEXT: usize = 32;

/// 1 つの列: はじめ (いちばん古い) と終わり
pub struct Row<const K: usize> {
    first: u32,
    last: u32,
    n: usize,
}

impl<const K: usize> Row<K> {
    pub const fn new() -> Self {
        Row { first: 0, last: 0, n: 0 }
    }

    /// いちばん古いもの
    // [lockless]
    pub fn first(&self) -> Option<*mut u8> {
        (self.first != 0).then(|| page_at(self.first as usize - 1))
    }

    /// 後ろへ足す。もう入っているものは、足さずに false: 2 度足すと、列が輪になる
    // [lockless]
    fn push(&mut self, page: *mut u8) -> bool {
        let i = page_index(page) as u32 + 1;
        let e = link(K, i as usize - 1);
        if e != 0 || self.first == i {
            crate::println!("BUG: pagelist: page {:#x} is already in list {} ({:#x})", page as usize, K, e);
            return false;
        }
        set_link(K, i as usize - 1, self.last as u64);
        match self.last {
            0 => self.first = i,
            l => set_link(K, l as usize - 1, link(K, l as usize - 1) & MASK | (i as u64) << NEXT),
        }
        self.last = i;
        self.n += 1;
        true
    }

    /// 抜く。つながりが合わなければ (だれかが表をこわした) さわらない (Linux の CONFIG_LIST_HARDENED と同じ考え)
    // [lockless]
    fn remove(&mut self, page: *mut u8) {
        let i = page_index(page) as u32 + 1;
        let e = link(K, i as usize - 1);
        let (prev, next) = (e as u32, (e >> NEXT) as u32);
        let ok = match prev {
            0 => self.first == i,
            p => link(K, p as usize - 1) >> NEXT == i as u64,
        } && match next {
            0 => self.last == i,
            q => link(K, q as usize - 1) & MASK == i as u64,
        };
        if !ok {
            crate::println!("BUG: pagelist: page {:#x} is not in list {} ({:#x})", page as usize, K, e);
            return;
        }
        match prev {
            0 => self.first = next,
            p => set_link(K, p as usize - 1, link(K, p as usize - 1) & MASK | (next as u64) << NEXT),
        }
        match next {
            0 => self.last = prev,
            q => set_link(K, q as usize - 1, link(K, q as usize - 1) & !MASK | prev as u64),
        }
        set_link(K, i as usize - 1, 0);
        self.n -= 1;
    }
}

/// ext4 のキャッシュの列: 入った順 (age) と、memory の入れものに charge したものは、その入れものの列 (Linux の lruvec)。入れものの中の
/// 回収は、その入れものと子孫の列だけを見る: 機械ぜんぶのキャッシュを古いものから見ると、小さな入れもの 1 つが上限に当たるたびに、
/// 何万ものブロックをめぐる
pub struct Pages {
    age: Row<AGE>,
    by: BTreeMap<u16, Row<GROUP>>,
}

impl Pages {
    pub const fn new() -> Self {
        Pages { age: Row::new(), by: BTreeMap::new() }
    }

    // [lockless]
    pub fn oldest(&self) -> Option<*mut u8> {
        self.age.first()
    }

    // [lockless]
    pub fn add(&mut self, page: *mut u8) {
        self.age.push(page);
        self.join(page);
    }

    // [lockless]
    pub fn remove(&mut self, page: *mut u8) {
        self.age.remove(page);
        self.leave(page);
    }

    /// 古い順の列の後ろへ (また古くなったら見る)
    // [lockless]
    pub fn again(&mut self, page: *mut u8) {
        self.age.remove(page);
        self.age.push(page);
    }

    /// 入れものの列の後ろへ。持ち主が変わっていれば、いまの入れものの列へ
    pub fn again_in_group(&mut self, page: *mut u8) {
        self.leave(page);
        self.join(page);
    }

    // [lockless]
    fn join(&mut self, page: *mut u8) {
        let s = crate::memcg::owner(page);
        if s != 0 && self.by.entry(s).or_insert(Row::new()).push(page) {
            set_row(page_index(page), s);
        }
    }

    // [lockless]
    fn leave(&mut self, page: *mut u8) {
        let i = page_index(page);
        let s = row(i);
        if s == 0 {
            return;
        }
        set_row(i, 0);
        if let Some(r) = self.by.get_mut(&s) {
            r.remove(page);
            if r.n == 0 {
                self.by.remove(&s);
            }
        }
    }

    /// 入れもの s とその子孫のうち、列のあるもの (と、その長さ)
    pub fn groups(&self, s: u16) -> Vec<(u16, usize)> {
        self.by.iter().filter(|(c, _)| crate::memcg::descends(**c, s)).map(|(c, r)| (*c, r.n)).collect()
    }

    /// 入れもの c の列の、いちばん古いもの
    pub fn oldest_in(&self, c: u16) -> Option<*mut u8> {
        self.by.get(&c)?.first()
    }
}
