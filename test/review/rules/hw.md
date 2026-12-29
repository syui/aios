paths: kernel/src/arch/ kernel/src/drivers/ kernel/src/smp.rs kernel/src/spinlock.rs kernel/src/entry.rs kernel/src/irqact.rs kernel/src/timer.rs kernel/nvidia/
symbols: store_mb
# aios: CPU と装置

- 「自分の印を立ててから、相手の印を見る」ところは、`store(SeqCst)` でなく `cell::StoreMb` の `store_mb` (kernel/src/cell.rs)。aarch64 は順が
  ゆるいので、x86_64 で動いても安心しない。
- x86_64 のアセンブリに、裸の `ret` と、レジスタやメモリからの `jmp`、`call` を書かない (doc/kernel.md の「CPU の種類ごとのところ」)。
- 割り込みの中では、眠らない、大きなロックを新しく待たない道か (入口は kernel/src/entry.rs)。
- 装置の返す長さ、番号、番地は信じない。返事が来ないときの時間切れと、そのあとに遅れて来た返事 (DMA が、もう返したページに書く) も見る。
- 書いてよいのは、root のあるディスクだけ (doc/hw.md の aios.disks=)。
