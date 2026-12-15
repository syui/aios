// CPU の種類ごとに書くところ。同じ名前の部品と関数を、種類ごとのディレクトリ (aarch64 と x86_64) が持つ。ほかのファイルは
// CPU の命令やレジスタをじかに書かず、ここの名前で呼ぶ (test/kernel-json.py が見はる)
// システムコールの番号の表から: 番号 (nr::READ など)、名前 (name)、名前から番号 (number)。表は種類ごとの sysno.rs
macro_rules! nrs {
    ($($name:ident = $n:literal,)*) => {
        pub mod nr {
            $(pub const $name: u64 = $n;)*
        }
        /// 番号から名前 (大文字。知らない番号なら None)
        pub fn name(n: u64) -> Option<&'static str> {
            #[allow(unreachable_patterns)]
            match n {
                $($n => Some(stringify!($name)),)*
                _ => None,
            }
        }
        /// 名前 (大文字でも小文字でも) から番号 (fail.rs の ctl)
        pub fn number(name: &str) -> Option<u64> {
            $(if name.eq_ignore_ascii_case(stringify!($name)) { return Some($n); })*
            None
        }
    };
}

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "aarch64")]
pub use aarch64::*;
#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use x86_64::*;
