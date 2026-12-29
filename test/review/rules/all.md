# aios: どの commit でも

aios は、Linux のシステムコールと同じふるまいをする、Rust で書いた小さな OS (カーネルは kernel/、`no_std`)。Linux そのものではない。

- commit の文の形は見ない: Signed-off-by、Fixes、Cc、題の書き方の決まりは aios にない。なくても指摘しない。文は日本語で書く。
- Linux の道具の決まり (Kconfig、kernel-doc、checkpatch、GFP のフラグ、RCU の API、devm、lockdep の注釈) は aios にない。Linux の C の
  関数の名前が注釈に出てくるのは、手本を示しているだけ。
- ユーザーから見えるふるまいの手本は Linux (doc/linux.md)。errno、フラグの確かめ、確かめる順がちがえば本物のバグ。ただし、わざとちがえた
  ところには、ソースに「aios がえらんだちがい (名前)」の印と doc/linux.md の表がある。それは指摘しない。
- CPU は aarch64 と x86_64 の 2 つ。どちらかだけを直した、片方の arch に同じ関数がない、というものは指摘する (kernel/src/arch/mod.rs)。
- 主に動いているのは実機の x86_64 (複数の CPU、USB から起動)。QEMU でしか起きないものより、実機で起きるものを重く見る。
- 答えの文は、やさしい日本語で。
