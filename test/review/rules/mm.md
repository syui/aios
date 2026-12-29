paths: kernel/src/vm.rs kernel/src/vm/ kernel/src/swap.rs kernel/src/memcg.rs kernel/src/kalloc.rs kernel/src/heap.rs kernel/src/tlsf.rs kernel/src/oom.rs kernel/src/exec.rs kernel/src/procvm.rs
symbols: fast_fault copy_in_nofault copy_out_nofault
# aios: メモリ

- 領域と PTE は、大きなロックなしの道 (`fast_fault`、`fast_mmap`、`fast_munmap`) も変える。大きなロックを持って変える・読む側は `mutating()` か
  `hold()` で、それを止めて待つ (kernel/src/vm.rs)。`mutating()` のとちゅうで眠っていないか。
- ロックを取る順: WRITE_LOCKS → PRIV (kernel/src/vm.rs)。
- `copy_in_nofault` / `copy_out_nofault` は、ページが写っていなければ、いつでもしくじってよい。それはまちがいではなく、ふつうの道で
  やりなおす合図。
- 外したページは、どの CPU の TLB からも消えるまで返さない。x86_64 には、ほかの CPU の TLB を消す命令がなく、割り込みで頼む。
- `MAP_PRIVATE` に書いたページ、fork の写し (COW)、大きなページ (2 MiB) のとちゅうを切るところ、スワップに出たページを、変える道のそれぞれで。
- ページの参照の数と、memcg に数えた分は、しくじって帰る道でも合うか。
