paths: kernel/src/extfs.rs kernel/src/extlate.rs kernel/src/extmount.rs kernel/src/jbd2.rs kernel/src/htree.rs kernel/src/dirhash.rs kernel/src/fastdir.rs kernel/src/file.rs kernel/src/sysfile.rs kernel/src/vfs.rs kernel/src/ntfs.rs kernel/src/fuse.rs kernel/src/block.rs kernel/src/blkq.rs kernel/src/splice.rs
symbols: fs_lock fs_lock_shared gate_wait
# aios: ファイルシステム

- ロックを取る順: 大きなロック → ext4 のロック → DIR_LOCKS → ALLOC → BOOK → META_BOOK → NAME_BOOK → fd の表ごとのスピンロック
  (kernel/src/extfs.rs のはじめ)。逆に取れば行きどまり。
- fd の表の門 (`proc::Gate`) は、ext4 のロックより外。ext4 のロックを持ったまま門を待たない (`file::gate_wait`)。
- ext4 のロックをいっしょに持って (`fs_lock_shared`) いるあいだは、眠らない、ひとりで持とうと (`fs_lock`) しない: どちらも panic
  (kernel/src/smp.rs)。ひとりで持っているときに眠ると、そのあいだは手放される: ほかのスレッドが ext4 を変えてよい。
- ディスクの中身は信じない: こわれた ext4、NTFS、FAT、GPT や、だまる・しくじる装置で、panic しない、止まらない、範囲の外を読まない。
- 電源がいつ切れても、ジャーナルから戻せる順で書く。メタデータの本当の場所への書き出しは、そのコミットがディスクに着いたあと。
  fsync が戻ったものは残る。
- しくじったとき (ENOSPC、EIO) に、とちゅうまで変えた inode、数、予約が元にもどるか。
