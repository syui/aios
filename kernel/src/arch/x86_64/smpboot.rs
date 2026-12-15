// 2 つめからの CPU を起こすところと、ほかの CPU の TLB を掃除させるところ

/// cpu 番めの CPU (APIC ID) を起こす。まだできないので、いつもしくじる (1 つの CPU で動く)
pub fn start(_cpu: usize, _apic: u64, _method: Option<&str>, _release: Option<u64>) -> Result<(), i64> {
    Err(-1)
}

/// ほかの CPU の TLB から va のページを (usize::MAX ならみな) 消させて、終わるのを待つ。CPU が 1 つなら、なにもない
// [lockless]
pub fn shootdown(_va: usize) {
    debug_assert!(crate::smp::online() == 1);
}
