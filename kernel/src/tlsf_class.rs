// Copyright 2026 syui

// ai/lang の kernel/tlsf (68011229d) から tool/rust.py が書き出したもの。ここは直さず、あちらを直す

//! TLSF (カーネルヒープの空きの管理) の、大きさからクラスを決めるところ。aikernel の kernel/src/tlsf.rs が使う。
//!
//! 「class_for から上の、表の中のクラスの空きは、みな need 以上」と「class_of の答えは、表の中」を、契約にして証明する。
//! クラスの意味は specs/Lib.antt の `lower` (そのクラスに入る、いちばん小さい大きさ)。

/// ブロックの大きさのきざみ
pub const ALIGN: usize = 16;
/// これより小さいものは ALIGN きざみのクラス
pub const SMALL: usize = 1024;
/// 2 の累乗のあいだを 1 << SL_LOG2 に分ける
pub const SL_LOG2: usize = 4;
/// SMALL の桁
pub const FL_MIN: usize = 10;
/// いちばん大きい桁。大きさは 2 ^ 40 より小さい
pub const FL_MAX: usize = 39;
/// クラスの数
pub const CLASSES: usize = SMALL / ALIGN + ((FL_MAX - FL_MIN + 1) << SL_LOG2);

/// 大きさ size の空きを入れるクラス
pub fn class_of(size: usize) -> usize {
    if size < SMALL {
        size / ALIGN
    } else {
        let fl = (usize::BITS - 1 - size.leading_zeros()) as usize;
        let sl = (size >> (fl - SL_LOG2)) & ((1 << SL_LOG2) - 1);
        SMALL / ALIGN + ((fl - FL_MIN) << SL_LOG2) + sl
    }
}

/// need バイトを探しはじめるクラス: ここから上の、表の中のクラスの空きは、みな need 以上。need 以上のクラスは、みなここから上。
/// どんなに大きな need でもよい (足して usize をあふれるほどなら、答えは表の外)
pub fn class_for(need: usize) -> usize {
    if need < SMALL {
        need / ALIGN
    } else {
        let fl = (usize::BITS - 1 - need.leading_zeros()) as usize;
        class_of(need.saturating_add((1 << (fl - SL_LOG2)) - 1))
    }
}
