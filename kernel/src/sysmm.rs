// /sys/kernel/mm (Linux の mm/ の下の sysfs): いまは透明な大きいページ (vm/huge.rs) のものだけ。
//
//   /sys/kernel/mm/transparent_hugepage/enabled         [always] madvise never を、書いてえらぶ。always でも、置くのは順に触って
//                                                       いるところだけ (Linux は、はじめて触ったところみな)
//   /sys/kernel/mm/transparent_hugepage/defrag          いつも never (続いた空きがなければ、すぐ 4 KiB で)
//   /sys/kernel/mm/transparent_hugepage/hpage_pmd_size  2 MiB
//   /sys/kernel/mm/transparent_hugepage/use_zero_page   0 (読むだけでも、はじめから自分のページ)
//   /sys/kernel/mm/transparent_hugepage/khugepaged/*    あとからまとめる係 (vm/collapse.rs) のしたこと。決まりは変えられない: max_ptes_none は
//                                                       0 (1 ページでもないところは、まとめない)
// sysfs.rs は Node::Mm で入口と親だけをつなぎ、中はここが決める (sysmisc.rs と同じ形)
use crate::vfs::*;
use crate::vm::huge::MODE;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

const EACCES: i64 = 13;
const DIR: &str = "transparent_hugepage";
const FILES: [(&str, u32); 4] = [("defrag", 0o644), ("enabled", 0o644), ("hpage_pmd_size", 0o444), ("use_zero_page", 0o644)];
const KFILES: [&str; 5] = ["full_scans", "max_ptes_none", "max_ptes_shared", "max_ptes_swap", "pages_collapsed"];
/// enabled のえらびかた (MODE の番号は、うしろから)
const MODES: [&str; 3] = ["always", "madvise", "never"];

#[derive(Clone, Copy, PartialEq)]
pub enum T {
    /// /sys/kernel/mm
    Mm,
    Thp,
    /// FILES の番号
    File(u8),
    /// khugepaged/ と、その中 (KFILES の番号)
    Khuge,
    KFile(u8),
}

pub fn is_dir(t: T) -> bool {
    !matches!(t, T::File(_) | T::KFile(_))
}

pub fn ino(t: T) -> u64 {
    1 << 59
        | match t {
            T::Mm => 0,
            T::Thp => 1,
            T::Khuge => 2,
            T::File(i) => 0x100 + i as u64,
            T::KFile(i) => 0x200 + i as u64,
        }
}

/// 親 (None なら /sys/kernel)
pub fn parent(t: T) -> Option<T> {
    match t {
        T::Mm => None,
        T::Thp => Some(T::Mm),
        T::File(_) | T::Khuge => Some(T::Thp),
        T::KFile(_) => Some(T::Khuge),
    }
}

pub fn mode(t: T) -> u32 {
    match t {
        T::File(i) => FILES[i as usize].1,
        _ => 0o444,
    }
}

pub fn children(t: T) -> Vec<(String, T)> {
    match t {
        T::Mm => alloc::vec![(DIR.into(), T::Thp)],
        T::Thp => {
            let files = (0..FILES.len()).map(|i| (FILES[i].0.into(), T::File(i as u8)));
            files.chain([("khugepaged".into(), T::Khuge)]).collect()
        }
        T::Khuge => (0..KFILES.len()).map(|i| (KFILES[i].into(), T::KFile(i as u8))).collect(),
        T::File(_) | T::KFile(_) => Vec::new(),
    }
}

pub fn read(t: T) -> Result<Vec<u8>, i64> {
    let i = match t {
        T::File(i) => i,
        T::KFile(i) => {
            let (done, rounds) = crate::vm::collapse::counts();
            let n = match KFILES[i as usize] {
                "pages_collapsed" => done,
                "full_scans" => rounds,
                _ => 0,
            };
            return Ok(alloc::format!("{n}\n").into_bytes());
        }
        _ => return Err(-EINVAL),
    };
    let pick = |all: &[&str], on: usize| {
        let mut s = String::new();
        for (k, m) in all.iter().enumerate() {
            let (a, b) = if k == on { ("[", "]") } else { ("", "") };
            s += &alloc::format!("{}{a}{m}{b}", if k == 0 { "" } else { " " });
        }
        s + "\n"
    };
    Ok(match FILES[i as usize].0 {
        "enabled" => pick(&MODES, 2 - MODE.load(Ordering::Relaxed) as usize),
        "defrag" => pick(&["always", "defer", "defer+madvise", "madvise", "never"], 4),
        "hpage_pmd_size" => "2097152\n".into(),
        _ => "0\n".into(),
    }
    .into_bytes())
}

pub fn write(t: T, b: &[u8]) -> Result<usize, i64> {
    let T::File(i) = t else { return Err(-EACCES) };
    let s = core::str::from_utf8(b).map_err(|_| -EINVAL)?.trim_end_matches('\n');
    match FILES[i as usize].0 {
        "enabled" => {
            let k = MODES.iter().position(|m| *m == s).ok_or(-EINVAL)?;
            MODE.store(2 - k as u8, Ordering::Relaxed);
            crate::vm::collapse::kick();
        }
        "defrag" if s == "never" => {}
        "use_zero_page" if s == "0" => {}
        _ => return Err(-EINVAL),
    }
    Ok(b.len())
}
