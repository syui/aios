// CPU の種類ごとに書くところ。同じ名前の部品と関数を、種類ごとのディレクトリ (aarch64) が持つ。ほかのファイルは
// CPU の命令やレジスタをじかに書かず、ここの名前で呼ぶ (test/kernel-json.py が見はる)
#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "aarch64")]
pub use aarch64::*;
