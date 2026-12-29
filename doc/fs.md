# ファイルとファイルシステムの口

拡張属性、chattr、atime、ファイルハンドル、chroot、リース、dnotify、fanotify、FUSE、loop 装置と、マウントの口 (mountinfo、新しい mount の
API、statmount、pivot_root、umount、tmpfs のオプション) を Linux にそろえたもの。プロセスやシグナルの口は doc/syscall.md。

たしかめは `test/ldiff.sh [--root] NAME [@home] [/tmp]` (@home は ext4、/tmp は tmpfs のところで動かす。doc/linux.md の
「ldiff」)。「Linux と N 行同じ」はその最新の答え。ファイルの名前は、ことわりがなければ kernel/src/ の下のもの。

## ファイル

### open の新しいフラグ

sysfile.rs の open_flags (openat は知らないフラグを捨て、openat2 は EINVAL) と check_open_flags (Linux の build_open_flags:
組み合わせは、パスも dirfd も見る前に確かめる)。

- O_EMPTYPATH (1 << 26。Linux 7.4): 名前が空なら dirfd のファイルそのもの (AT_FDCWD はいまのディレクトリ) を開きなおす。O_PATH
  の口から読む口を、読む口から書く口を、/proc がなくても。許可は inode でもう 1 度見る。名前のないもの (パイプ、端末) は
  そのもの (open_same)、ソケットと eventfd などは ENXIO
- OPENAT2_REGULAR (1 << 32。Linux 7.4。openat2 だけ): ふつうのファイルでなければ、開く前に EFTYPE (134): FIFO で止まらず、装置を
  動かさない。O_CREAT で作ってもよい。O_DIRECTORY といっしょは EINVAL
- O_CREAT | O_EXCL | O_DIRECTORY (Linux 7.5): ディレクトリを作って、そのまま開く。mkdir と open のあいだに、ほかの人のものと
  すりかわらない。O_EXCL がないか、書く口か、O_TRUNC なら EINVAL。FUSE では EOPNOTSUPP (Inode::no_atomic_mkdir)
- test/openempty.c は Linux 7.4 と同じ。test/linux75.c の mkdir_open は、7.5 でなければ「old」

### rename の印 (renameat2)

NOREPLACE、EXCHANGE (Inode::exchange) と、WHITEOUT (Inode::rename_whiteout): 名前を変えて、元の名前に文字の装置の 0:0
(overlayfs の「消した」の印) をのこす。fuse-overlayfs などが使う。

- 1 つの操作で: 印の inode を先にとり、なければ (ENOSPC) 名前も変えない。ext4 は元の項目を印に向けかえる (Linux の
  ext4_rename と同じ)。だれでも作れて (CAP_MKNOD はいらない)、持ち主は呼んだ人、許可は 0。inotify に作った知らせはない。
  landlock では、元のところに MAKE_REG
- EXCHANGE とほかの印はいっしょに使えない (EINVAL)。vfat も EXCHANGE はできる (Linux の vfat_rename_exchange: エントリの
  名前のほかを入れかえる。いっぱいでも。test/fatfull.c)。WHITEOUT は EINVAL
- FUSE: 印があれば RENAME2 (7.23 から) で頼む。サーバーが知らなければ (ENOSYS)、二度と頼まずに EINVAL
- test/whiteout.c は Linux 7.4 と同じ

### 拡張属性 (xattr)

setxattr、getxattr、listxattr、removexattr と l・f のもの、setxattrat などの *xattrat (Linux 6.13)。

- VFS (sysfile.rs) は Linux の fs/xattr.c と同じ順と答え: 名前は 1〜255 バイト (でなければ ERANGE)、値は 65536 まで (E2BIG)、
  XATTR_CREATE と XATTR_REPLACE、xattr_permission (trusted.* は CAP_SYS_ADMIN、user.* はふつうのファイルとディレクトリだけ、
  chattr +i / +a は EPERM)、それから inode の許し
- ext4 (extfs.rs) は Linux の fs/ext4/xattr.c と同じ置き方: まず inode の中 (128 + i_extra_isize から)、入らなければ i_file_acl
  のブロック (項と値のハッシュ、ブロックのハッシュとチェックサム)。空になればブロックを放し、共有のブロック (数え > 1) は写して
  から変える。名前空間は user.*、trusted.*、security.* (ファイルの capability: doc/security.md の「capability」)。ACL は
  手本の Linux と同じく持たない (EOPNOTSUPP)、値を別の inode に持つ ea_inode もない (ブロックに入らなければ ENOSPC)。aios が書いたものを e2fsck -fn は直す
  ものなしと見、debugfs の ea_list で読める
- tmpfs は手本の Linux と同じく持たない (EOPNOTSUPP)
- POSIX ACL (system.posix_acl_access と _default。vfs.rs の acl。Linux の fs/posix_acl.c): xattr_permission を通らず、
  ファイルシステムの get_acl / set_acl へ。書くのは形を先に見て (版 2 の頭のあとに tag、perm、id の 8 バイトずつ。版が
  ちがえば EOPNOTSUPP、半端や知らない tag、USER と GROUP の id が -1 なら EINVAL、頭だけなら消す。id は呼ぶ人の
  namespace から)、chattr +i / +a は EPERM、delegation をこわし、ACL を持たないファイルシステムは EOPNOTSUPP、ディレクトリ
  でないものの default は EACCES (消すのは何もせずに 0)、持ち主か CAP_FOWNER でなければ EPERM、posix_acl_valid (順、rwx
  だけ、USER か GROUP があれば MASK が要る: EINVAL)。XATTR_CREATE と XATTR_REPLACE は見ない。読むのは見せる形にしなおし
  (USER と GROUP のほかの id は -1)、なければ ENODATA。ACL で許しを見るのは FUSE だけ (下)

test/xattr.c は Linux と ext4 で 19 行、tmpfs で 6 行同じ。

### chattr の印と file_getattr / file_setattr

FS_IOC_GETFLAGS / SETFLAGS、FS_IOC_FSGETXATTR / FSSETXATTR と file_getattr / file_setattr (Linux 6.17)。ext4 の inode の印
(i_flags) を Linux の fs/ext4 と同じに: 見えない印は EOPNOTSUPP、変えられない印は落とし、種類に合わない印 (ファイルの DIRSYNC
など) は EOPNOTSUPP、+i のあいだにほかの印を変えるのは EPERM。持ち主か CAP_FOWNER、+i と +a を変えるのは CAP_LINUX_IMMUTABLE
(vfs_fileattr_set)、読むだけのマウントは EROFS。新しいものは親の印を受けつぐ (EXT4_FL_INHERITED)。file_getattr の大きさは 24 から
4096 (のこりは 0 でなければ E2BIG)、知らない xflags は EINVAL (ioctl は EOPNOTSUPP)、projid は project の機能がないので 0 だけ。

- +i (変えられない): 書くための open、前に開いた口からの write、truncate、fallocate、unlink、rename、link、chmod、chown、
  utimensat、xattr が EPERM。ディレクトリなら中に作る・消すのも
- +a (足すだけ): O_APPEND のない書く口、O_TRUNC、O_APPEND を外す F_SETFL、切りつめ、穴あけ、消す・名前を変える・リンク、chmod、
  時刻を決める utimensat が EPERM、書ける口での共有の mmap が EACCES。書きこみはどの口・pwrite でも終わりに (Linux の IS_APPEND。
  aios がえらんだちがい pwrite-append は印のないものだけ)。ディレクトリの +a は作るのはよく、消すのは EPERM
- +A は atime を変えない (下の「atime」)。+S と +D は印だけ。JOURNAL_DATA と EXTENTS を変えるのは EOPNOTSUPP
- tmpfs は手本の Linux の設定 (TMPFS_XATTR なし) と同じく印を持たない (ENOTTY / EOPNOTSUPP)

test/chattr.c は root で ext4 と tmpfs で Linux と 40 行同じ。

### 時刻

ext4 は inode の i_atime / i_ctime / i_mtime (秒) と、その extra (ns と、2038 年より先の秒の上 2 ビット: Linux の
ext4_encode_extra_time) に持つ。128 バイトの inode には extra がないので秒まで。つける時刻は粗い時計 (tick ごとに進む。Linux の
current_time): 同じ秒のうちに書いても mtime がちがうので、make と cargo が作りなおす。同じ tick のうちの、大きさの変わらない
書きかえは inode を書かず、大きなロックなしの pwrite (vm::write_fast) も tick ごとに 1 度ふつうの道を通る。時刻だけが変わった inode は
Cache の times に覚え、fdatasync (O_DSYNC も) は、それだけならコミットしない (Linux の i_datasync_tid)。fsync はする。
tmpfs も粗い時計で、stat が時刻を見たあとの書きだけ細かい時計で (Linux の mgtime): 見て、すぐ書いて、また見れば、かならず進んでいる。
粗い時計は、tick のほかに、CPU が眠りから起きたときにも進める (timer::idle。Linux の tick_irq_enter): 眠っては少しだけ動く CPU には
tick が来ないので、cpu0 が割り込みを止めて長くいるあいだ (シリアルの端末に字を出すなど)、時計が 0.2 秒ほど止まり、30 ms ずつあけて
書いたファイルの mtime が同じになっていた。
作った時刻 (i_crtime と、その extra) は inode を作るときにほかの時刻と同じものを書き、statx の STATX_BTIME で頼まれたときだけ答える
(ext4、tmpfs、vfat。Linux と同じ)。大きなロックなしの statx の覚え (statc) も持つ。ほかのファイルシステム (/proc、FUSE など) にはない。
test/fstime.c が ext4 と tmpfs で見る。

### atime

ext4 は inode に、tmpfs は自分の属性に持ち、stat と statx に出す。utimensat は atime も決め、ctime をいまに。

- 読んだら (read、pread、readv、mmap、getdents、splice、exec のプログラムと ld.so) vfs::file_accessed (Linux の touch_atime) が
  relatime の決まりで変える: atime が mtime か ctime より前 (同じも) か、1 日より前のときだけ。いまと同じなら書かない
- strictatime のマウントはいつも変える。noatime、nodiratime のマウントのディレクトリ、O_NOATIME、chattr +A、読むだけの
  マウントは変えない。書くのも stat も変えない
- 大きなロックなしの read、pread、getdents、mmap は、変えるかもしれなければふつうの道へ: ext4 の inode ごとに「変えなくてよい
  (いつまで)」を表に覚え (statc::atime_learn。inode を書けば古くなる)、なければ inode の時刻をロックなしで読んで (peek_meta)
  決まりを見る。そのファイルシステムを strictatime でマウントしたことがあれば (Inode::marks) 覚えを使わない

test/atime.c は root で ext4 と tmpfs とマウントの印で Linux と 5 行同じ。

### ファイルハンドル (name_to_handle_at、open_by_handle_at)

Inode の encode_fh / decode_fh (Linux の export_operations)。

- ext4 は FILEID_INO32_GEN (番号と generation の 8 バイト。AT_HANDLE_CONNECTABLE なら親も入れた 16 バイトの
  FILEID_INO32_GEN_PARENT)、tmpfs は 12 バイト (generation 0: aios の tmpfs は番号を使いまわさない。親つきは EOPNOTSUPP)、ほか
  (/proc など) は AT_HANDLE_FID のときだけ番号の 8 バイト (ほかは EOPNOTSUPP)
- name_to_handle_at は Linux の do_sys_name_to_handle と同じ順 (入らなければ要る大きさと種類 255 で EOVERFLOW)。mount_id は statx
  と同じ番号
- open_by_handle_at は CAP_DAC_READ_SEARCH (EPERM) が要り、mount_fd のあるマウントで解く: ext4 は番号から (予約、数をこえる、
  消したもの、generation のちがいは ESTALE)、tmpfs は根から名前をさがす。開いたものにつけるパスは、tmpfs はさがしたもの、ほかは
  パスの覚え、ディレクトリは .. をたどってマウントの根まで (名前を変えたあとも新しいパス)
- pidfd (pidfd.rs の from_handle: 番号の 8 バイト、FILEID_KERNFS) と nsfs の口 (ns.rs の from_handle: struct nsfs_file_handle) も。
  mount_fd は、その仲間の口か、FD_PIDFS_ROOT (-10002) と FD_NSFS_ROOT (-10003: Linux 6.17)。権利は要らず、見えるものだけ
  (片づけられたプロセス、使われていない namespace は ESTALE)。test/fdroot.c は Linux 7.4 と同じ
- まだないもの: ユーザーの namespace の中の CAP_SYS_ADMIN でよい場合 (may_decode_fh の HANDLE_CHECK_SUBTREE)

fanotify の FID も同じハンドル。test/fhandle.c は ext4 と tmpfs で Linux と 22 行同じ (root でも)。

### cwd と getcwd

- cwd からの相対パスの許可: Linux は cwd (と開いているディレクトリ) から先だけを通れればよい。aios のパスの覚えとロックなしの
  stat の表は根からのパスで引くので、根からたどって EACCES になったときだけ、cwd の inode (vfs::cwd_inode) から 1 つずつたどり
  なおす (lookup_resolve: .. も通るディレクトリごとに x を見る)。unlink と rmdir は、親に書けなくても、ないものは ENOENT。
  test/cwdperm.c は root で ext4 と tmpfs で Linux と同じ
- getcwd: 根の外の cwd (chroot の前の cwd、failfs の根) なら ENOENT (aios がえらんだちがい getcwd-unreachable。Linux は
  "(unreachable)" をつけたパス)。消されたディレクトリにいれば Linux と同じく ENOENT: chdir と fchdir でディレクトリの inode を
  持ち (proc::Files の cwd_ino: Linux の fs->pwd のかわり)、そのリンクの数が 0 なら消えたもの。大きなロックなしの getcwd
  (file::fast_getcwd) は、ディレクトリが消えていなければ (vfs::dirs_gone) そのまま。aish の pwd も bash と同じく、消された
  ディレクトリでは -P がしくじり、-L (既定) は $PWD。test/getcwd.c は root で ext4 と tmpfs で Linux と 18 行同じ
- 名前を変えたとき: Linux は cwd、開いたもの、写したもの、マウント先を dentry で持つので、上のディレクトリの名前が変わっても
  ついていく。aios は (マウントの番号、マウントの根からのパス) で覚えている (home::Spot)。みなの覚えを直して回ると、持つ人の数だけ
  かかり、直せないもの (ソケットで送っている途中、ほかのスレッドが使っている途中) がのこる。なので直して回らずに、**変えたことを控えて
  おき** (vfs::Renames)、名前が要るときに、たしかめた版 (Spot の word) よりあとの控えを当てて読む (Spot の now、here、name)。マウント先と
  bind のもとだけは、その場で直す (vfs::refit。かかわりのない表は、通るディレクトリの印で飛ばす: Table::touched)。大きなロックなしの
  道は、変える前に進める版 (vfs::renaming) で、前の名前で引いた答えを捨てる。開いたままのファイルの名前を変えるだけの人がいても、
  cwd と開いたディレクトリからの速い道は止めない (vfs::dirs_ver)
- 控えが 512 たまるたびに、みなの覚えをすこしずつ、ゆずりながら直して (vfs::settle_names)、前に見て回ったときより前の控えを捨てる。
  変わるものがあるときだけ、ほかの CPU を安全なところに止めて (membarrier::stopped: Linux の stop_machine)。文字が 4 MiB を
  こえたら、名前を変える人が、片づくまで先へ進まない (vfs::renames_ready)。test/sentdir.c
- cwd が消されたとき (rmdir、rename の上書き): 文字のままだと、同じ名前で作りなおしたほかのディレクトリの中を見て、そこに書く。
  そこを cwd か根にしている人がいれば (proc::seated: inode ごとに数えておく)、文字に " (deleted)" をつける (vfs::removed)。相対のパスは
  その inode からたどる (vfs::dead_cwd): stat(".") と open(".") はでき、中に作るのは ENOENT、.. は上のディレクトリ。/proc/PID/cwd も
  " (deleted)" つき。大きなロックなしの道は、この印のある cwd では、ふつうの道へ
- /proc の fd、cwd、root、exe、maps の名前は、読む人の根 (chroot) から (vfs::seen: Linux の d_path)。根の外のものは、はじめの根から
- test/dirmove.c は ext4 と tmpfs で Linux と同じ
- 深いところ (64 段か 1 KiB から。vfs::deep) では、根からのパスの覚えを使わず、持っている inode (cwd、開いたディレクトリ) から
  1 つずつたどる。覚えは、通ったところをみな持ち、変わったかもみな見るので、段の数だけ重くなる。.. は、上のディレクトリを 1 度に
  集めて (vfs::chain)、段ごとには名前の終わりだけを持つ。3 万段掘る (mkdir と chdir) のに 0.9 秒、底から .. を 1360 段の stat は 10 ms
- 持つパスは根から 64 KiB まで、長いパスの合計にも上限がある (aios がえらんだちがい deep-path)。test/deeppath.c は、深く掘る、底で
  たくさん開く、底にマウントする、底へ名前を変えるのを、特権のない人で 2 度くりかえす。Linux でも通る
- aios は fs_struct を fd の表といっしょに持つので、「fs を分けている」は fd の表を分けているか (CLONE_FILES だけで分けた子も)

### chroot と fchroot

- fchroot (Linux 7.4。sysfile.rs): 開いているディレクトリ (O_PATH でもよい) を根に。Linux と同じ順 (flags は EINVAL、EBADF、
  ENOTDIR、EACCES、CAP_SYS_CHROOT がなければ EPERM)。fd が FD_FAILFS_ROOT (-10004) なら、なにも見えない根 (Linux の failfs。
  vfs::FAILFS): 絶対パスと / で始まるリンクはみな EOPNOTSUPP、cwd からの相対パスと .. はそのまま、/proc/PID/root は failfs:/。
  これは CAP_SYS_CHROOT がなくても、no_new_privs で、fd の表をほかのスレッドと分けておらず、chroot の中でなければできる
- chroot(2) のたしかめる順も Linux と同じ (引く、ディレクトリか、通れるか、CAP_SYS_CHROOT)
- / で始まるリンク: パスの覚え (vfs の PATHS) の鍵にプロセスの根は入っていないので、/ で始まるリンクを通った覚えに印 (abs) を
  つけ、chroot の中では使わず、chroot の中でたどったものは覚えない (test/chrootlink.c)

test/fchroot.c は root で Linux と 8 行同じ。

### fsync、sync_file_range と vmsplice

- fsync、fdatasync: ext4 は、そのファイルの中身とコミットだけを待つ (下の「中身を待たないコミット」。Inode::sync_this)。
  syncfs は、そのファイルシステムをまるごと (vfs::sync_one_wait)。ext4 と tmpfs (書くものがない) のほか (vfat、ディスク
  そのもの、FUSE など) は、どれもみなを書いて待つ (vfs::sync_all_wait。Inode::sync_alone)。
  ディスクへ書けなければ、そのファイルのファイルシステムのものならエラー。書けなかったページはのこって次の書き出しでまた書くので、
  書けるまで毎回エラー、書けたら 0 (aios がえらんだちがい fsync-error-sticky。doc/linux.md の「aios がえらんだちがい」)。
  sync_file_range (WRITE)、msync (MS_SYNC)、O_SYNC / O_DSYNC と RWF_SYNC / RWF_DSYNC の write も同じ (write は書いた数でなく
  エラー)。sync(2) は何も返さない。たしかめは /proc/ai/ctl の fail io (doc/debug.md) と test/chosen.c。
  装置がしくじった要求は、Linux の blk_print_req_error と同じはじまりの行で dmesg に (block.rs の failed。virtio-blk、NVMe、SATA、
  USB のどれも。5 秒に 10 こまで): `I/O error, dev vda, sector 200000 op 0x0:(READ)`。sector は区画でなくディスクの番号。
  Linux がそのあとに書く flags、phys_seg、prio class は書かない。`aios health` の `io` がこの行を見る。test/diskerr.py
  ほかの書き出しのとちゅうに来た fsync は、それが終わったあとに始まる 1 回でみなすむ (extfs の flush_seq と flush_done。
  Linux の jbd2 の group commit)。test/fsyncmany.c
- 時刻だけの変わったところ (読んだ時刻、大きさの変わらない書きの更新の時刻) は急がない (extfs の Times): 書き出しのスレッドが 5 秒
  ごと (Linux のコミットの間隔) に、1024 ブロックずつのコミットに分けて書く。ほかの書き出しと、ほかのファイルの fsync には入らない
  (どれがのこっても、ディスクの上の時刻が古いだけ)。そのファイルの fsync には入り、sync はみな待つ。メモリが足りなければすぐ。
  test/atimes.c
- **中身を待たないコミット** (kernel/src/extlate.rs): data=ordered では、コミットに入る extent の指すブロックの中身を、先に
  書いておかないといけない (書かないと、落ちたあとに、前の持ち主の中身がファイルに見える)。Linux は、ブロックを取るのを書き
  出しのときまで遅らせて (delalloc)、ほかのファイルの書き残しがコミットに入らないようにする。aios は write のときに取るので、
  かわりに、**コミットに入れる写しのほう**を直す: 中身がまだのブロックは、写しの中では未初期化の extent (0 として読む) に、
  ファイルの大きさは中身のあるところまでに。メモリの中の木はそのままで、中身を書いたあとのコミットが、ほんとうのものを書く
  - 落ちたあとに見えるのは、Linux と同じ、短いファイル。終わりに足していくファイルは、書いた順に見える (もう見せた大きさを
    inode ごとに覚え (State::shown)、ディスクの並びの都合で後ろが先に書かれていたら、あいだも書いてからコミットする)
    extent の木が 3 段からのファイル (すきまだらけの大きなもの) だけは、大きさはそのままで、まだのところが 0 に見える: 大きさより
    先に木の節があると、e2fsck がまちがいと見る
  - 先に中身を書くもの: fsync を頼まれたファイル、先にあった名前に rename で置いたファイルと、0 に切りつめて書きなおして
    閉じたファイル (Linux の auto_da_alloc)、extent でないファイル、シンボリックリンク、切りつめと穴あけのはし
  - 書き残しが 1 MiB までなら、みな先に書く (1 回ですむ)
  - 書きなおして閉じたファイルがたまると、fsync をする人が待つ: さいきん fsync をした人がいれば、閉じた人がそこで書く (0.1 秒ぶんまで)
  - ジャーナルのない ext4 と ext2 も同じ書き出し (extfs.rs の flush_sleeping) で、コミットのかわりに、写しをそのまま本当の場所へ。
    前は、書き出しのスレッドも大きなロックを持ったままみな書いた (10 MB/s のディスクで、ほかの人が 15 秒待った)
  - 分けた extent が入りきらないときは、根なら 1 段深くし、葉なら、その extent ののこりを先に書く
  - たしかめは test/latecut.py (書いているとちゅうで電源を切り、e2fsck と、起こしなおして中身を見る)、test/slowdisk.py (おそい
    ディスクにたくさんの人が書く。写しに書く人も)
- **ジャーナルと回復の印** (kernel/src/jbd2.rs): Linux と同じく、はじめて書くときにスーパーブロックに needs_recovery を立て、
  きれいに止めるとき (`mount -o remount,ro`、reboot(2)) に、ジャーナルを空にしてから消す。だから、動いているあいだの像を外から
  見ると、いつも印がある (e2fsck -n は journal recovery をとばすと言う)。ジャーナルは輪のように使い、頭は、次に書くところを
  先に指しておく。ジャーナルに入れたもの、コミットのブロック、本当の場所へ書いたもの、の順がディスクのキャッシュの中でも
  守られるように、あいだに FLUSH を入れる
  - **本当の場所へは、あとで** (Linux の jbd2 の checkpoint): fsync は、コミットがディスクに着けば戻る。コミットした写しは
    `Cache::ckpt` に (ブロックごとに、いちばん新しいもの)、書き出しのスレッドが 30 秒たつか、たまったときに、あいだにコミットを通しながら
    書く (ckpt_pass)。ジャーナルに場所がなければ、コミットの前にみな。書くまで、そのブロックはキャッシュから捨てない。のこりの数は
    /proc/ai/fs の `unplaced_meta`。test/flashsync.py。`sync` と `syncfs` は、Linux と同じく本当の場所まで書いて戻る (ckpt_sync。
    ジャーナルを読まずにディスクを見る debugfs などのため。test/x86-vm.py の sysdiff は、sync のあとの像からファイルを取り出す)
  - ジャーナルに残っているブロックは、放してコミットしても、ジャーナルの後ろがそこを過ぎるまで取らない (`Cache::logged`、committed)。
    すぐほかのファイルの中身に使うと、落ちたあとの再生が、古いメタデータをその上に書く (Linux は revoke を書く)。空きが足りなければ、先に
    みな本当の場所へ (commit_freed)。e2fsck には見えないこわれなので、test/logreuse.py が中身をくらべる
  - たしかめは test/everycut.py: ディスクへの書きこみをみな記録し、書いた順のどこで切れても、さいごの FLUSH からあとのものが
    でたらめに半分消えても、e2fsck -fy がジャーナルの再生と orphan の片づけのほかに何も直さないこと
- **こわれた ext4** (だれかがわざと作ったものも): ディスクの数は、確かめてから使う。見るところは Linux と同じ
  - マウントのとき: スーパーブロックの形 (Geo::of。ブロック、グループ、inode の大きさと数、区画に入るか)、グループの表の指す
    ところ (read_groups)、メタデータが重ならないか (meta_zone)、ジャーナルの長さとはじめ、チェックサム。だめなら使わない
    (initramfs で起きる)。ジャーナルの再生で形が変われば、はじめからもう 1 度
  - 使うとき: ブロックの番号は、ファイルシステムの中で、メタデータとジャーナルのところでないか (ExtFs::valid。Linux の
    block_validity)。inode の番号と中身 (check_inode)、extent の節の印と深さと親のキー (ext_head、ext_sorted)、
    ディレクトリの項目 (dirent) と索引、拡張属性。だめなら EUCLEAN (Linux の EFSCORRUPTED) で、dmesg に
    `extfs: error: corrupted file system (場所)` (5 秒に 10 こまで)。次の書き出しで、スーパーブロックにも書きのこす
    (note_broken。Linux の ext4_update_super と同じ s_state の EXT4_ERROR_FS、s_error_count、はじめとさいごの時刻と場所):
    e2fsck は -f がなくても全部を調べて直し、直すまでは、マウントのたびに dmesg で言う。`aios health` の `fs`。
    スーパーブロックの s_errors か `errors=` が remount-ro なら、もう書かせない (EROFS)。panic のものも、機械は止めずに
    remount-ro と同じ。test/diskerr.py、test/extmount.c
  - 「まだ使っていない」の印 (BLOCK_UNINIT、INODE_UNINIT) は、空きの数がグループの覚えている数と合い、はじめのグループでないときだけ信じる
    (uninit_checked)。うその印を信じると、使っているブロックを配って、動いているプログラムの上にも書く。合わないグループからは取らない
  - たしかめは test/badext.py (正しい像を、チェックサムを合わせなおしながらこわして、1 つずつ起こす。落ちない、止まらない、
    区画の外に書かない。`--data` は、ルートでなく loop でマウントして、外して、もう 1 度) と、逆の test/goodext.py (mke2fs の作りかたを変えた正しい像を、こわれていると言わない。使ったあとも
    e2fsck がきれい。手で書いたジャーナルの再生が e2fsck と同じ)、test/extindex.py (e2fsck がつけた索引を、名前で引く)、test/hugeext.py (1 TB の
    像: グループの数だけ大きくなるもので、スタックやヒープがあふれない)
  - 索引の名前のハッシュ (kernel/src/dirhash.rs) は、ai/lang の kernel/dirhash から書き出したもので、証明がある (doc/ailang.md)
- **ブロックを放すとき**: とちゅうでしくじっても (読めないディスク、キャッシュにないブロック)、放したブロックを指したままの inode を
  のこさない。のこすと、次にそのブロックを取ったファイルと、2 つで持つ。だから、放す前にビットマップがみな読めるかを見て
  (free_blocks)、しくじったら、放したところまでを木と inode に書いてから、エラーを返す (ext_trunc_node、release、truncate)
  - 大きなロックなしの消す道 (fast_unlink) は、読むブロックがみなキャッシュにあるときだけ (release_cached: inode のビットマップ、
    中身のブロックのビットマップ、拡張属性のブロックとそのビットマップ)。どれかがなければ、ふつうの道へ
  - たしかめは test/dropcache.py: キャッシュを捨てながら、書く、足す、切る、消す、名前を変える、拡張属性、穴などをでたらめにして、
    中身があるはずのとおりで、e2fsck がきれいと言うこと (ext4 の形 4 つ。手本の Linux でも動く)
- FIEMAP (ファイルのブロックがディスクのどこにあるか。filefrag と、眠る前にスワップファイルの場所をしらべる systemd など): ext4 の
  ふつうのファイルとディレクトリ。Linux の ext4_fiemap と同じ順で答える (extfs.rs の pieces が、葉を 1 つずつ眠って読む)。とっただけの
  ところは UNWRITTEN、ext3 のブロックの表のものは MERGED、いちばんあとは LAST。XATTR は拡張属性のところ。ほかのファイルシステムは
  EOPNOTSUPP。aios はブロックを write のときにとるので、DELALLOC はない。となりどうしの extent は、つなげずに木のとおり (Linux は、
  覚えのぐあいでつながることがある)
- どのファイルにもある ioctl: FIGETBSZ (ブロックの大きさ)、FIOQSIZE (とっている大きさ)、FICLONE と FICLONERANGE (reflink のできる
  ファイルシステムはないので EOPNOTSUPP。その前のしらべは Linux の vfs_clone_file_range の順)。前は、どれも ENOTTY。
  たしかめは test/fiemap.c (手本の Linux でもそのまま通る。装置から読んで、教えた場所に中身があるかも見る)
- sync_file_range: Linux の fs/sync.c の答えと順。書き出しは fsync と同じ (PostgreSQL の initdb と checkpointer が使う)。
  test/syncrange.c は Linux と 20 行同じ
- vmsplice (splice.rs、extra): Linux の fs/splice.c と同じ順で flags、fd (O_PATH や読めも書けもしない口は EBADF)、iovec (1024
  まで) を見て、長さの和が 0 なら 0、パイプでなければ EBADF。書ける口なら手もとのメモリをパイプへ (入れ物の 1 ページの中の
  かけらごとに足さない箱ひとつ、とちゅうでさわれなければそこまで、読み手がいなければ EPIPE と SIGPIPE)、読める口ならパイプ
  から手もとへ。待つのは SPLICE_F_NONBLOCK がないときだけで、fd の O_NONBLOCK は見ない。入れるのはそのときの写し (aios が
  えらんだちがい vmsplice-snapshot)。test/vmsplice.c は Linux と 23 行同じ
- パイプからファイルやソケット、手もとへ (splice、vmsplice): 先頭を写して、書いてから、書けた分を読み減らす (書くのはさわれなかったり、
  とちゅうまでだったりするので)。そのあいだ、同じパイプのほかの読む人は待つ (splice.rs の Taking: Linux は pipe->mutex を持った
  まま書く)。大きなロックなしの read も、印を見てふつうの道へ。test/splicelock.c は 5 人で取り出して、どのバイトも 1 度だけ

### 場所をとる (fallocate)

ext4 の fallocate は、つづいた空きをまとめて未初期化の extent にするだけで、キャッシュには何も作らない (0 のページは、書くときに。
前の持ち主の中身は、そこで消える)。0.5 ms ごとにロックを放してゆずり、大きさは、そこまでとれたところまで (Linux の
ext4_alloc_file_blocks)。すきまだらけなら、いま見つかる長さのものをつづけてとる。放したばかりのブロックがないと足りないときは、
先にコミットする。test/bigfalloc.c

### 場所を返す (切りつめ、穴あけ、消したファイル)

どれも extent の数だけ時間がかかるので、0.5 ms ごとに ext4 のロックを放してゆずる (test/longcut.c。前は 6 万に分かれたファイルで
20 〜 50 ms、ほかの人がカーネルに入れなかった):

- 切りつめ (ExtInode::cut) は、先に大きさを変えて orphan の並びに入れ、それから、いちばん後ろの葉から外す (ExtFs::tail。Linux の
  ext4_setattr と ext4_truncate)。見えるのは前か後の大きさだけで、電源が切れても、次のマウントが外しおわる (walk_orphans)。
  1 回 (0.5 ms) で終わるものは、並びに入れない。さわるのは、外すところのある葉だけ。大きさが同じでも、終わりの先にとって
  ある場所は返す (Linux と同じ)
- 切りつめのとちゅうのファイル (ExtFs::cutting) の中身を変えにきた人は、のこりを自分で外しおえてから書く (ExtInode::finish)。
  Linux は i_rwsem で待たせるけれど、ここでは、待つ人が仕事をする: ロックがふえず、行きづまらない
- 穴あけと 0 うめ (punch_some) は、はしから葉 1 つぶんずつ。写しているところから外すのとブロックを外すのは、同じロックの中で。
  ブロックの表のファイル (ext2 と ext3 のディスク) も、穴あけはできる (ほかの mode は EOPNOTSUPP。Linux と同じ)
- 消したファイルの中身 (32 MiB か、葉 3 つより大きいもの) は、名前を消したところや最後の close の中では返さず、vfs::later に
  わたす。返すのは、手放した人がシステムコールから戻る前 (vfs::tidy。Linux の fput の task_work と、unlinkat の iput): 戻ったときには
  場所が空いている。そのあいだはディスクの orphan の並びに入っているので、電源が切れても次のマウントで返る。手放した人がもう
  いなければ (プロセスの終わり、長く待つ呼び出しの中)、書き出しのスレッドが返す。tmpfs と memfd の 16 MiB より大きいものも、同じところで

### いっぱいのディスクと上限

しくじった操作が、もうあるデータや名前をなくさない (test/fsfull.c、test/fatfull.c。Linux と同じ答え):

- ext4 の extent の木: 分けるのに要る新しいブロックは、木を書きかえる前にみなとる (extfs.rs の ext_need と ext_spares。余れば
  返す)。とれなければ ENOSPC で、木はもとのまま (未初期化の extent のとちゅうへの書きこみ、PUNCH_HOLE)
- ext4 の索引つき (htree) のディレクトリ: 索引がいっぱいなら、葉を分ける前に索引を広げる (htree.rs の dx_grow。Linux の
  ext4_dx_add_entry)。葉は長さで半分に分ける (do_split)
- 作るとちゅうでしくじれば、とった inode とブロックを返す。親のリンクの数は、名前がついてから
- vfat の O_TMPFILE (Linux 7.5): 名前のないファイルに書いて、できあがってから linkat で名前を 1 度だけつける。名前がディスクにのるのは、
  中身と FAT のあと: 起動の区画に置くファイルが、書きかけの姿で見えることがない。ほかのリンクは EPERM (FAT にハードリンクはない)
- vfat: rename は新しい名前を作ってから古いほうを消す。mkdir は中身を先に書き、しくじればクラスタを返す。write は入る分だけ

上限 (test/fslimits.c): ファイルの大きさは s_maxbytes (Inode::max_bytes: ext4 は 4 KiB のブロックで 16 TiB - 4 KiB、vfat は
4 GiB - 1)。そこから先への書きこみ、ftruncate、fallocate は EFBIG、またぐ書きこみは上限まで、lseek は EINVAL。ext4 の
リンクは 65000 まで (EMLINK)。シンボリックリンクは 40 こまで (ELOOP)、パスは終わりの 0 もふくめて 4096 バイトまで (ENAMETOOLONG)。ディレクトリの数は、索引つきで 65000 をこえると 1 (数えない: RO_COMPAT の dir_nlink)。

区画の表 (ptable.rs) の読みかたは Linux と同じ: GPT は見出しと項目の CRC を見て、はじめの表がこわれていれば (sync の前に電源が
切れたなど) ディスクの終わりの予備の表を使う (Linux は、起動の引数に gpt があるときだけ)。MBR は拡張区画の中 (5 番から) も。区画の
ない FAT の USB メモリは、ディスク全体 (/dev/sda) をマウントする。sfdisk や partx は、書いた表を BLKRRPART と BLKPG で、つなぎ
なおさずに見せられる。区画のどれかを使っていれば BLKRRPART は EBUSY (根のディスクなど) なので、1 つずつ足す (partx -a)。O_EXCL で開くのと
マウントと swapon は、ひとりじめ: mkfs が、使っている区画をこわさない。test/ptable.py が見る。

vfat (vfat.rs) は FAT12、FAT16、FAT32 (どれかは、Linux と同じに、FAT の大きさの書いてあるところとクラスタの数から)。inode の番号はエントリの場所から決めるが、使っているあいだ (開いた口、cwd) は、名前を変えても、消しても
そのまま (Slot)。開いたまま消したファイルのクラスタは、閉じるまで返さない。マウントできるのは、ディスク、区画と
loop (mount -o loop)。fsync と sync は、ディスクの書きこみのキャッシュも (loop なら、もとのファイルも) 出す。test/fatfull.c は loop で、test/badfat.py は
それを区画で動かし、そのあとこわれた FAT を test/badfat.c でためす。

### NTFS (読むだけ)

ntfs.rs は、Windows のディスクや USB のメモリの NTFS を読むだけで見せる: mount -t ntfs3 DEV DIR (ntfs でも)。名前、日時、大きさ、
印 (uid、gid、umask、fmask、dmask、nohidden、showmeta、nocase、iocharset=utf8)、リンクの行き先、inode の番号 (MFT の番号) は Linux の
ntfs3 と同じ。書くときの印 (discard、prealloc など) は、受けるだけ。

- **書く道がない。** 装置に書く関数を持たず、変える操作はみな EROFS。rw と言われても読むだけでマウントし、remount,rw でもそのまま
  (Linux の squashfs と同じ。Linux の ntfs3 は書ける)。きれいに外していないディスクは、記録 ($LogFile) をやりなおさずに読み、
  そう知らせる (さいごの変更は、ないことがある)
- 読めるもの: 圧縮 (LZNT1)、すきま、書いていないところ (valid より先は 0)、分かれた属性 (属性の一覧)、512 バイトから 2 MiB の
  クラスタ、1 KiB と 4 KiB のレコード、日本語や絵文字の名前。短い名前 (8.3) は、引けるが、ならべたときには出ない
- リンク: シンボリックリンクは、見せる名前の \ を / に。ジャンクションは、マウントしたところからのパスに (ドライブの字は捨てる)
- 読めないもの (EOPNOTSUPP): 暗号 (EFS)、compact /exe のもの (WOF)、重複除去。名前つきの中身 (ADS) と ACL は見せない
- 覚え: 中身が変わらないので、パスの覚え (PATHS) にも、大きなロックなしの stat の表 (statc.rs) にも入れ、外すときに捨てる。ほかに、
  近ごろ読んだ 64 KiB ずつ (RAM の 64 分の 1、128 MiB まで) と、使ったレコードと名前の木のかたまりだけ (RAM の 64 分の 1、512 MiB
  まで)。レコードは番号の順にばらばらにあるので、64 KiB ずつの覚えだけでは、大きな木をたどるたびに装置から読みなおしていた:
  4 万 4 千のディレクトリと 23 万のファイル (VM、4 つの CPU、8 GiB) で、2 回目からが 4.3 秒 (4 万 6 千回の読み) から 0.93 秒 (0 回) に、
  stat が 228 us から 22 us に (覚えに入る小さい木なら 12 us から 0.9 us)
- 続けて読まれていれば 512 KiB まで先に読む。写したもの (mmap) は、プロセスのあいだで分けあわない

ディスクの中身は信じない (長さ、番号、場所、輪)。test/badntfs.py は、Windows が作った像 (test/ntfs.img.xz。作りかたは
test/mkntfs.ps1) を、Windows から見た大きさ、sha256、日時の表 (test/ntfs.tsv) とくらべ、並べているディレクトリをほかの人が閉じるのも、覚えが古いまま答えないか
(ちがう印で付けなおす、上にかぶせる、入れない人、使っているあいだに外す) もためし、そのあと像をこわしながらためす。

### ルートのほかの ext4

`mount -t ext4 DEV DIR` (ext3、ext2 も) は、区画、ディスクまるごと、loop の上のものを、ルートと同じ作り (ExtFs) でマウントする
(kernel/src/extmount.rs)。コンテナのデータを、ルートと分けたディスクに置くため。

- 装置はひとりじめする (O_EXCL の口や、ほかのマウントがあれば EBUSY)。書けない装置は、読むだけでなければ EACCES。同じ装置をもう
  1 度マウントすると同じもの (ro と rw がちがえば EBUSY)
- 途中でやめたマウント (マウント先がディレクトリでない、fsconfig で作っただけで口を閉じた) も、装置をすぐに放す (vfs::unused)
- 外す (umount) と、みな書いて、ジャーナルを空にし、きれいに止めた印をつけてから、装置を放す。だから、すぐに mkfs や e2fsck が使える。
  開いたままの MNT_DETACH では、さいごの 1 つを閉じたとき。使っている人には、つないでいる loop と、スワップファイルも入る
- 電源が切れたものや、引きぬいたものは、次のマウントがジャーナルを再生する (読むだけのマウントでも。書けない装置なら EROFS で、
  `noload` なら再生しないで読む)
- オプション: `noload` (`norecovery`)、`errors=continue | remount-ro | panic` (panic は remount-ro と同じ)。同じことしかしない
  `data=ordered` と、5 秒より長い `commit=`、速さのための印 (delalloc、barrier など) は受けて、何も変えない。ほかは EINVAL
- 種類を言わない mount(2) は ext3、ext2、ext4 の順にためす。ext3 と ext2 の名前では、そのころにあった機能だけのもの (Linux の
  CONFIG_EXT4_USE_FOR_EXT2 と同じ)
- ジャーナルのないもの (ext2) は、書きはじめるときに s_state の「きれいに外した」印を消し、外すときに戻す: 書いているあいだに電源が
  切れたら、次の e2fsck が全部を調べる
- USB のディスクを抜かれたら、読むのも書くのも fsync も EIO (Linux の bdev_mark_dead)。外せて、つなぎなおせばまたマウントできる
- x86_64 では、ルートのほかのディスクは、言わなければ書けない (aios.disks): `blockdev --setrw /dev/sda` のあとで。でなければ EACCES
  (mount のコマンドは、読むだけでやりなおす)
- ときどきの書き出しは、ファイルシステムごとのスレッドが (`[flush-disk]`。doc/perf.md の「書き出しのスレッド」): 遅い USB のメモリに
  書く人がいても、ルートの書き出しは遅れない
- 1 台が黙っても、ほかは待たない: ディスクを待つあいだは、どのロックも持たない。2 台めが 6 秒ずつ黙るあいだ、ルートに書く人の
  いちばん長い待ちは 0.25 秒 (たくさん書くとき)、ふつうは数 ms (test/datadisk.py の silent)
- キャッシュ (読んだブロック) は ext4 ごとに持ち、空きが少なくなれば、みなから放す。書き残しの上限は、空きメモリの割合なので、台数が
  増えても増えない
- 大きなロックなしの作る・消す・開く・stat (fastdir.rs) は、どのディスクのものも。umount と remount,ro は、使っている人を数えてから外す (止める)
  まで、新しく開かせない (file::Quiet): 数えたあとに開かれると、umount は 0 なのに、ディスクは使われたままになる

しないもの: loop の上のファイルを swapon (EINVAL)。メモリを空けるために書くのに、loop のもとのファイルを書くメモリが要る。

たしかめは test/extmount.c (root。loop。同じ番号の inode のある 2 つを重ねる、使っている人のいるあいだに外す、も。Linux でも同じ答え)、test/datadisk.py (USB: 使う、黙る、引きぬいてさし直す、電源切れ。
`--bus=nvme` と `--bus=virtio` で 2 台めの NVMe と virtio-blk も)、
test/badext.py の `--data`、test/ext4disk.c (Linux でも同じ答え) と test/ext4disk.py (x86_64 の USB と SATA: e2fsck、電源を切る、抜く)、
`AIOS_SECOND=1` の test/goodext.py と test/badext.py (いろいろな形の像と、こわれた像を 2 つめのディスクにして)、test/twodisks.py。

### さいごの空き

ext4 は、root のためにブロックをとってある (mkfs の -m。既定は 5%。df の「使える」は、それを引いたもの)。だれがどこまで使えるかは
extfs::keep が決める (Linux の ext4_has_free_clusters と同じ。箱だけがちがう: doc/linux.md の box-disk-reserve):

| だれ | 残すもの |
|---|---|
| root (s_def_resuid)、s_def_resgid の組の人、CAP_SYS_RESOURCE の人 | カーネルのぶん (全部の 2% か 4096 ブロックの小さいほう) |
| ふつうの人 | そのうえに、root のぶん |
| 箱の人 (はじめのでないユーザーの namespace。中の root も) | そのうえに、root のぶんをもう 1 つ |

箱の人は、inode も全部の 1/20 を残す (空のファイルだけでも、本体が何も作れなくなる)。

カーネルのぶんは、extent の木のノードのため: fallocate してあったところに書くのは、いっぱいでもしくじらない (extent が分かれて、
ノードが増えるとき)。データベースが先に場所をとるのは、このため。たしかめは test/diskreserve.c (root、ext4)。

### ディレクトリの木ごとの上限 (project quota)

箱の volume は本体の ext4 の上のディレクトリなので、上限がなければ、1 つの箱が本体のディスクを使いきれる。Linux の project quota と
同じ口で、ディレクトリの木ごとに、ブロックと inode の数の上限をつける (kernel/src/quota.rs。考えは Docker の overlay2.size と同じ)。

- 番号: ディレクトリに project の番号と PROJINHERIT (FS_IOC_FSSETXATTR の projid と FS_XFLAG_PROJINHERIT) をつけると、中に作る
  ものはみな受けつぐ。番号を変えられるのははじめのユーザーの namespace の人だけ (箱の中の root は EINVAL)
- 上限と量: `quotactl_fd(fd, QCMD(cmd, PRJQUOTA), id, &dqblk)` の Q_SETQUOTA / Q_GETQUOTA / Q_GETNEXTQUOTA (CAP_SYS_ADMIN。uid 0 で
  ないユーザーの namespace からは EPERM)
- こえると EDQUOT: write、fallocate、mmap した穴に書く (SIGBUS)、大きな xattr、作るもの (open、mkdir、symlink、mknod、O_TMPFILE、
  rename の whiteout)。inode の中に入る小さなものと、ディレクトリや extent の表のブロックは数えるが、断らないので、上限をすこしこえる
  ことはある。はじめの namespace の CAP_SYS_RESOURCE の人は、数えるだけで断らない
- 持ちこめない: 番号のちがうものを、PROJINHERIT のディレクトリに rename、RENAME_EXCHANGE、link すると EXDEV (mv は写しなおす)
- df: そのディレクトリの statfs は、上限と残りを見せる (箱の中の `df` と、空きを見て動くデータベースのため)
- 割りあてが 1 つもなければ、量は数えない (ブロックを取るときに見るのは、数 1 つだけ)

Linux とちがうところ (project-no-feature、quota-in-memory) は doc/linux.md。たしかめは test/quota.c (root、ext4)。

### fstrim (FITRIM)

ext4 の FITRIM (Linux の ext4_trim_fs): ファイルシステムのどのファイルの口からでも、struct fstrim_range の
start から len バイトのうち、空いていて minlen バイト以上つづくところをディスクで捨てる (block::discard_free。
virtio-blk の DISCARD、NVMe の Dataset Management の deallocate)。CAP_SYS_ADMIN がなければ EPERM、捨てられないディスクは EOPNOTSUPP、len がブロックより
小さい、start が終わりをこえる、minlen がグループより大きければ EINVAL (len は書き戻さない)。minlen は捨てる単位
(discard_granularity) より小さくしない。len に捨てたバイト数を返す。放したことがまだコミットされていないブロックは
使っているものとみる (Linux の buddy と同じ)。空きをみな見たグループは覚えておき、そこで放したことがコミットされる
まで (Cache::untrim)、前より小さい minlen でなければまた見ない (Linux の EXT4_MB_GRP_WAS_TRIMMED と
s_last_trim_minblks)。tmpfs は ENOTTY。test/fstrim.c は root で Linux と 13 行同じ

## 知らせとリース

### リースと delegation

locks.rs (Linux の fs/locks.c)。F_SETLEASE / F_GETLEASE と F_SETDELEG / F_GETDELEG (struct delegation)。開いたファイルごとに 1 つ。

- 読むリースは書く口がどこにもないとき、書くリースはほかに開いた口がないとき (lease_open_conflict: 生きているプロセスの fd の
  表で数える)。持ち主か CAP_LEASE でなければ EACCES。つけると O_ASYNC の印がつき、持ち主がまだなければ自分のプロセスに
  (doc/syscall.md の「fcntl の持ち主と O_ASYNC (SIGIO、SIGURG)」)
- ほかの人が開く (書く口はみな、読む口は書くリースと) か truncate すると、持つものに POLL_MSG (si_band 0x441、si_fd) を送り、
  外すか読むリースに下げるまで待つ (O_NONBLOCK なら EWOULDBLOCK)。/proc/sys/fs/lease-break-time (既定 45 秒) で時間切れ。
  leases-enable が 0 なら新しいリースは EINVAL。閉じたら (最後の参照) 外れる
- delegation はディレクトリにも読むものを置ける (書くものは EINVAL、F_SETLEASE はディレクトリに EINVAL)。名前と属性を変える
  もの (中に作る、消す、名前を変える、link、chmod、chown、utimes、setxattr、removexattr) は、その前に delegation をこわして
  待つ (Linux の try_break_deleg と break_deleg_wait: sysfile.rs の break_deleg)。見るだけのものと、下のディレクトリの中を変える
  のはこわさない。F_SETLEASE のリースはこれではこわれない
- リースがあるあいだは、ロックなしの open と、作る・消す (fastdir) をしない (file::LEASES)。リースをつける人は、先にそれを
  上げてから、ほかの人の口を数える。ロックなしの open は、開くとちゅうの印 (file::Opening) をつけてからリースを見て、口を
  fd の表に置いたらもう一度見る。なので「リースはついたのに、知らない口がもうある」ことはない (test/leaserace.c: 6 つの組を
  ぶつける)

ちがい: exec で開くプログラムは書くリースをこわさない。test/lease.c は Linux 7.4-rc3 と 14 行、test/deleg.c は tmpfs と ext4 で
24 行同じ。

### dnotify

inotify.rs (Linux の fs/notify/dnotify)。fcntl の F_NOTIFY をディレクトリの fd に (ほかは ENOTDIR、dir-notify-enable が 0 なら
EINVAL、同じファイルにもう一度なら DN_* を足す)。inotify のできごとを届けるところで、中のものかディレクトリ自身のできごとなら、
DN_CREATE、DN_DELETE、DN_MODIFY、DN_ACCESS、DN_ATTRIB、DN_RENAME の持ち主に POLL_MSG。DN_MULTISHOT がなければ 1 度で外れる。
置いたプロセスがそのファイルの fd を閉じると外れる (dup したほうでも: dnotify_flush)。見張るあいだは、ロックなしの読み書きと
作る・消すをしない。test/dnotify.c は Linux 7.4-rc3 と 20 行同じ (手本の Linux に DNOTIFY を足した)。

### fanotify

fanotify.rs (Linux の fs/notify/fanotify)。手本の Linux に FANOTIFY と FANOTIFY_ACCESS_PERMISSIONS を足した。

- fanotify_init (CAP_SYS_ADMIN。FID と MNT のグループは root でなくても) と fanotify_mark (ファイル、ディレクトリ、マウント、
  ファイルシステム、マウントの namespace の印。ADD / REMOVE / FLUSH、ONDIR、EVENT_ON_CHILD、IGNORE の決まり、EVICTABLE) は
  Linux と同じ決まりと順。口は anon_inode:[fanotify] の O_RDWR|O_NONBLOCK
- できごとは vfs::notify の 2 つめの口から (inotify と同じところ。どちらかが見ていれば、ロックなしの道をとおらない)。同じ
  ものはまとめ、max_queued_events をこえたら Q_OVERFLOW。read はできごとごとにファイルを開いて fd を渡す (知らせで開いたものと
  O_PATH は知らせない: FMODE_NONOTIFY)。REPORT_TID、REPORT_PIDFD、REPORT_FD_ERROR、FIONREAD、poll、SIGIO、fdinfo、
  fs.fanotify.* の sysctl も
- 許しを待つできごと (CLASS_CONTENT と PRE_CONTENT のグループ): OPEN_PERM、ACCESS_PERM (Linux の rw_verify_area と同じ読み)、
  OPEN_EXEC_PERM。優先の高いグループから 1 つずつ聞き、答えまで眠る (kill でだけ起きる)。答えは FAN_ALLOW / FAN_DENY、
  FAN_DENY_ERRNO (PRE_CONTENT だけ)、FAN_AUDIT (AUDIT_FANOTIFY の記録)。グループを閉じると待っているものは許す。開いたときに
  許しを待てる印がなかった口は、あとで印が置かれても ACCESS_PERM を聞かない (FMODE_NONOTIFY_PERM。Linux はファイルシステム
  ごとに数え、aios はみなで 1 つ: vfs::notify::PERM_WATCHED)
- exec: プログラム、#! のインタプリタ、ld.so は本当の口で開き (exec::exec_open)、許しのあと OPEN | OPEN_EXEC。exec の中の読み
  (exec::kread) は 1 つごとに ACCESS_PERM と ACCESS。CLOSE_NOWRITE は、アドレス空間 (proc::Mm::files: Linux の mm->exe_file と
  写した vm_file) を最後に持っていたものが終わるか exec したとき
- mmap で写したもの: 写した領域が開いたものを持つ (vm::Vma::file: Linux の vm_file) ので、CLOSE_WRITE / CLOSE_NOWRITE は fd と
  写しのどちらも閉じて外したとき (munmap、上に写す、fork した子が終わる、exec、終わる)。分けた領域 (mprotect、一部の munmap)
  も持つ。inotify の IN_CLOSE も、flock と OFD ロックとリースを外すのも同じ。大きなロックなしの mmap (vm::fast_mmap_file) は
  Rc の数を変えないので持たない: 開く・閉じるの見張り (file::OPEN_WATCHED)、ロック、リースのどれかがあればふつうの道へ。持つ
  写しは大きなロックなしの munmap もしない (閉じるのを次に大きなロックを取るときまで遅らせない)
- O_TMPFILE で開くものも OPEN_PERM と OPEN。入っているディレクトリの子として名前 "#番号" で知らせる (d_tmpfile)
- FID で知らせるグループ (FAN_REPORT_FID、DIR_FID、NAME、TARGET_FID): fd のかわりに f_fsid とファイルハンドル (上の「ファイル
  ハンドル」の AT_HANDLE_FID と同じもの)。fd を渡せないできごと (CREATE、DELETE、RENAME、MOVED_FROM / TO、MOVE_SELF、
  DELETE_SELF、ATTRIB) もこれで。知らせる形は Linux の fanotify_alloc_event と copy_info_records_to_user のとおり。f_fsid は
  statfs と同じ (ext4 は s_uuid の前と後ろの xor、tmpfs は起動ごとの乱数とファイルシステムの番号から)。f_fsid が 0 の
  ファイルシステム (FUSE) のマウントとファイルシステムの印は ENODEV、ハンドルを解けないもの (proc など) は EOPNOTSUPP
- マウントの知らせ (FAN_REPORT_MNT): 印はマウントの namespace (FAN_MARK_MNTNS、/proc/PID/ns/mnt の fd) にだけ、できごとは
  MNT_ATTACH と MNT_DETACH (mount、bind、rbind、move_mount、pivot_root、umount、はなれたマウントを置く: Linux の mnt_notify)。
  マウントの番号 (STATX_MNT_ID_UNIQUE のもの) の情報つき。aios のマウントはいつも private なので、伝わったマウントの知らせはない
- 中身の前の許し (FAN_PRE_ACCESS: PRE_CONTENT のグループ、HSM を許すファイルシステム (aios は ext4) だけ。tmpfs は
  EOPNOTSUPP): 開いたときに印があった口 (OpenFile::hsm: FMODE_FSNOTIFY_HSM) の読む・書く・写す (mmap) の前と truncate。
  ファイルのどこかを fanotify_event_info_range で (ページの境目に切りさげ・切りあげ)。答えの FAN_DENY_ERRNO の errno も返す

aios がえらんだちがい fanotify-read-error と fanotify-fd-perm。test/fanotify.c は root で Linux 7.4-rc5 と 901 行同じ
(`test/ldiff.sh --root fanotify @home /tmp`)。

### FUSE

fuse.rs (Linux の fs/fuse)。/dev/fuse (10, 229、0666: Linux は udev の規則で 0666 にする。aios には udev がないのでカーネルが) を
開いた口を mount -t fuse (fuse.NAME も) の fd= にわたすと、その下のシステムコールが要求 (fuse.h の 7.47 の形) になってサーバーに
読まれ、サーバーが書いた答えで返る (libfuse、fuser (mcpfs)、sshfs …)。

- マウントのオプション: fd、rootmode、user_id、group_id は要る、default_permissions、allow_other、max_read、subtype。ほかと
  blksize (fuseblk のほか) は EINVAL、fd が /dev/fuse でなければ EINVAL、閉じていれば EBADF。MS_RDONLY ならファイルシステムも
  読むだけ。mountinfo の形は Linux と同じ
- INIT はマウントのときに送って答えを待たず、ほかの要求は INIT の答えまで待つ (SIGKILL でだけ起きる)。INIT で知らせる機能は
  aios が受けられるものだけ: ASYNC_READ、BIG_WRITES、HAS_IOCTL_DIR、DO_READDIRPLUS、READDIRPLUS_AUTO、NO_OPEN_SUPPORT、
  PARALLEL_DIROPS、MAX_PAGES (256 ページまで)、NO_OPENDIR_SUPPORT、WRITEBACK_CACHE、POSIX_ACL、SETXATTR_EXT (と flags2
  のための INIT_EXT)。SPLICE、passthrough、io_uring はない
- /dev/fuse の read: 割りこみ (INTERRUPT) が先、次に FORGET、入れ物が max(8192, 80 + max_write) より小さければ EINVAL、入らない要求は待つ人に
  EIO、マウントの前は EPERM、切れたら ENODEV (read と readv は sysfile の 64 KiB ずつに分けない: FileOps::readv)。write は答え
  1 つ (短い、長さがちがう、error が正か -512 以下は EINVAL、知らない unique は ENOENT、形のまちがいは書いた人に EINVAL で待つ人に
  EIO、割りこみの答えの ENOSYS と EAGAIN)、unique 0 は知らせ (下)
- 知らせ (Linux の fs/fuse/notify.c。知らない code と 0 以下は EINVAL、知らない nodeid は ENOENT):
  POLL (kh の口を起こす: 下の poll)。INVAL_INODE (属性と、off から len のページを捨てる)。
  INVAL_ENTRY / DELETE (親がディレクトリでなければ ENOTDIR、覚えていない名前は ENOENT。名前の覚えを捨てて親の属性を古くする。
  FUSE_EXPIRE_ONLY なら期限を切るだけ。DELETE は子の nodeid がちがえば (捨てたあとで) ENOENT、同じなら nlink 0)。
  STORE (キャッシュのページに書き、ファイルの大きさをのばして属性を古くする。キャッシュにないページは、0 から始まって 1 ページ
  まるごとかファイルの終わりまでのときだけ覚える。写したページにも書く。ふつうのファイルでなければ EINVAL)。RETRIEVE
  (キャッシュから、はじめのないページの前までを NOTIFY_REPLY (41) の要求で返す。unique はサーバーがえらんだもの、uid / gid /
  pid は書いた人、答えはない)。RESEND (読まれて答えていない要求を、unique に 1<<63 をつけて待っている要求の先頭へもどす)。
  INC_EPOCH (それより前に覚えた名前は、つぎに使うとき見なおさずに捨てて LOOKUP しなおす: Linux の d_invalidate。使われて
  いない inode は FORGET で返す)。PRUNE (count と nodeid の並び。使われていない名前の覚えを捨て、inode を FORGET で返す:
  Linux の d_prune_aliases)。名前は 1024 (MAX_PAGES で max_pages が 1 より大きければ 4095) まで (LOOKUP と INVAL_ENTRY /
  DELETE の名前、長ければ ENAMETOOLONG)。INVAL_INODE は写した (mmap) ページは捨てない (Linux は写しを外して捨てる)
- 待つのは 3 つの段: どのシグナルでも起きて INTERRUPT を送る、SIGKILL でまだ読まれていなければ取りさげて EINTR、あとは答えまで。
  SIGKILL を受けていれば 5 秒まで (aios がえらんだちがい fuse-killed-wait)。遅れて来た答えの inode と開いた口は、サーバーに返す
- 名前と属性は entry_valid と attr_valid のあいだ覚える (0 は覚えない、nodeid 0 の答えは「ない」を覚える)。READ、READDIR、
  READLINK のあとの stat は GETATTR で聞きなおす (Linux の inval_mask の atime)。期限の切れた名前は LOOKUP で見なおし、同じ
  nodeid ならそのまま、ちがえばそれを FORGET で返して覚えを捨てる (Linux の fuse_dentry_revalidate)。名前を変えたら覚えも動かす
- FORGET: サーバーが名前を知らせた数 (LOOKUP、MKNOD、MKDIR、SYMLINK、LINK、CREATE、READDIRPLUS の答え。Linux の nlookup) を inode ごとに数え、だれも
  持たなくなったら (名前の覚えを捨てた、消した、drop_caches) その数を FORGET で返す (答えはない)。たまっていれば BATCH_FORGET
  (サーバーが 7.16 から) にまとめ、要求が待っていても 16 回は FORGET を先に読ませて 8 回ゆずる (Linux の forget_batch)。根と、
  umount のあとは返さない (Linux は SB_ACTIVE を落としてから inode を捨てる)。期限の切れた名前も使っていなければ覚えたまま
  (Linux も、すぐ捨てるのは virtio-fs の delete_stale だけ)。/proc/sys/vm/drop_caches の 2 で、使われていない名前と inode を
  捨てる (開いた口、cwd、マウントのあるものは残す)
- O_CREAT は (名前を覚えていなければ LOOKUP のあと) CREATE 1 つで作って開く (答えは entry_out と open_out。O_EXCL なら
  O_TRUNC は送らない。サーバーの EEXIST は覚えた「ない」を捨てる)。CREATE が ENOSYS なら、それからは MKNOD と OPEN (Linux の
  fuse_atomic_open: vfs::Inode::create_open)。O_CREAT と O_EXCL の名前と rename の行き先は、覚えていても LOOKUP で見なおす
  (Linux の LOOKUP_EXCL と LOOKUP_RENAME_TARGET: Inode::lookup_fresh)。作ったものの持ち主はサーバーが決める (要求の uid と
  gid で。ほかのファイルシステムのように作ったあとで chown しない: Inode::owns_new)
- 開いた口ごとに OPEN / OPENDIR の fh (vfs::Inode::open_file が開いた口の inode を作る)。close のたびに FLUSH (その答えが close の
  答え: Inode::flush。dup3 と close_range で閉じたもの、exit と exec の O_CLOEXEC で閉じたものも: Linux の filp_close。exit では
  出ていくプロセスから)、最後の口で RELEASE (待たない)
- 読むのはページのキャッシュ (FOPEN_KEEP_CACHE でなければ開くときに捨てる。写しのページキャッシュも: Linux の
  invalidate_inode_pages2。写しているページはそのまま) か FOPEN_DIRECT_IO。先読みは Linux の ondemand
  readahead (mm/readahead.c。large folio はない: Linux の手本も THP なし): 開いた口ごとのまど (Ra: start、size、async_size、
  前の読みの終わり) と、まどの async_size のはじめのページの印 (Linux の PG_readahead)。キャッシュにないページを読むと
  (page_cache_sync_ra)、ファイルのはじめ・前の読みの続き・ra_pages より大きな読みなら、頼んだ分を 2 のべきに上げて 4 倍か 2 倍
  (ra_pages まで) のまど、ほかは前に続いてキャッシュにあるページが頼んだ分より多ければそれだけのまど (はじめからみなあれば
  2 倍。印はのこり 1 ページ)、少なければ頼んだ分だけ (まどは変えない)。印のページに来ると (page_cache_async_ra) 次のまど
  (4 倍か 2 倍、ra_pages まで。ほかの口の印なら、その先のないページから) を、終わりを 4 ページにそろえて (Linux の
  ra->order + 2) みな先読みの分に。まどの中のキャッシュにあるページはとばし、続いたものを max_pages と max_read ずつ READ、
  ファイルの終わりまで (そこまでなら印はつけない)。しくじった READ のページは書きかけに (読むときにそのページだけ)。写しの
  フォルトでキャッシュにないページは read-around (ra_pages のまどをまん中に、のこり 1/4 に印。キャッシュにないフォルトが
  100 (MMAP_LOTSAMISS) より多くなったらしない)。ra_pages は 32 (128 KiB) と INIT の答えの max_readahead (7.6 より前は max_read)
  の小さいほう、大きな読みのまどは max_pages (Linux の io_pages) まで。先読みの知らせ (Linux の generic_fadvise と
  filemap_fault。FUSE は fadvise を持たない): posix_fadvise の RANDOM は先読みせず頼んだ分だけ (FMODE_RANDOM)、SEQUENTIAL は
  その口のまどを 2 倍、NORMAL はもとに、WILLNEED と readahead(2) はそこを max_pages か ra_pages まで印なしで、DONTNEED は
  まるごと入るページ (終わりがページの途中なら、ファイルの終わりでなければそのページはのこす) を写していなければ捨てる。
  madvise の RANDOM (VM_RAND_READ) は写しのフォルトで先読みしない、SEQUENTIAL (VM_SEQ_READ) はふつうの先読み、WILLNEED は
  写したファイルのそこを fadvise の WILLNEED で。実行の写し (VM_EXEC) は 16 ページ (arm64 の exec_folio_order) にそろえた
  ra_pages のまどを写しの中だけ印なしで (RANDOM でも)。SEQUENTIAL と実行の写しは mmap_miss を数えない。aios のちがい:
  fault-around はない (Linux は写すまわりのページで mmap_miss を減らす)。書くのはそのまま WRITE (キャッシュの口なら、書いたものはページのキャッシュ
  にも: Linux の fuse_perform_write。キャッシュになかったページの一部だけなら書きかけ (uptodate でない folio: 先読みはとばし、
  読むときはそのページだけ READ)。しくじった・短い WRITE のページも書きかけに。direct_io の口はそこのキャッシュを捨てる)。READDIR は getdents64 から (Inode::getdents。何か入れば、あとの EIO
  より入れた分を返す)、ioctl は _IOC の大きさで
  (FIONREAD は VFS が)、getxattr / listxattr は大きさのまま (ERANGE もサーバーが)、statfs は STATFS (ほかの人には種類だけ)、
  access(2) と chdir は ACCESS (F_OK も)。st_blksize はサーバーの答え。キャッシュで読むとき、終わりより先まで読むなら、覚えた
  属性が古ければ GETATTR (FUSE_GETATTR_FH) で大きさを聞きなおす (Linux の fuse_cache_read_iter。fstat の GETATTR は fh を
  つけない: Linux の fuse_getattr)。FUSE は S_NOSEC を使わない
  ので、キャッシュの口で書く・切りつめる・chown のたびに security.capability を大きさ 0 の GETXATTR で聞く (Linux の
  file_remove_privs。GETXATTR が ENOSYS になるまで。direct_io の口の書きこみは聞かない)
- mmap (Linux の fuse_file_mmap): FOPEN_DIRECT_IO の口は MAP_SHARED なら ENODEV、MAP_PRIVATE ならキャッシュを捨ててから
  ページのキャッシュで (Inode::mmap_check)。フォルトは read-around (Linux の filemap_fault: 32 ページのまどをフォルトのページを
  まん中に、終わりまで。キャッシュにない続きを max_pages / max_read ずつ READ: Inode::fault_read)。MAP_SHARED で書いた
  ページは、msync(MS_SYNC)、fsync / fdatasync、close (FLUSH の前。FOPEN_NOFLUSH なら書かない)、写しを外したとき (RELEASE
  の前) に WRITE で書き出す (write_flags は FUSE_WRITE_CACHE、flags と lock_owner は 0、uid / gid / pid は 0 の force の要求:
  Linux の fuse_writepages。続いたページは max_pages と max_write まで 1 つの WRITE に。大きさはファイルの終わりまで:
  Inode::write_page)。書き出したページは書きこみ禁止にもどす
  (つぎの書きこみでまたフォルト: Linux の page_mkclean)。msync(MS_SYNC) は書き出してから FSYNC (fsync_flags 1)、fsync は
  FSYNC 0、fdatasync は FSYNC 1 (Inode::fsync_file)。MS_ASYNC は何もしない (Linux も)。read / write は写しと同じページを
  見る (書き出す前の写しの書きこみも read で見え、write はすぐ写しに)。sync(2) と syncfs も書き出す (FSYNC は送らない。
  syncfs は書けなければそのエラー: vm::write_back_sleepy)。ときどきの書き出し (Linux の
  writeback の kupdate) は FUSE の書き出しのスレッド (fuse-writeback。はじめてのマウントで作る。答えないサーバーを待っても
  ext4 の書き出しは止まらない) が、vm.dirty_writeback_centisecs (既定 500) ごとに、書きはじめてから
  vm.dirty_expire_centisecs (既定 3000) をすぎたページのあるファイルの書いたページをみな書く (Linux の inode の
  dirtied_when)。dirty_writeback_centisecs を 0 でないちがう値にすると、すぐにみな書く (0 なら書かない)。切れたつながりの
  ページは、書けなくても書いていない印をもどさない
- 書き戻しのキャッシュ (INIT の WRITEBACK_CACHE。Linux の fc->writeback_cache): ふつうのファイルは、属性を一度覚えたら大きさと
  mtime、ctime をカーネルが持つ (サーバーの答えで変えない: Linux の fuse_get_cache_mask)。キャッシュの口の write は、覚えが
  古ければ GETATTR (fh つき) で聞き、security.capability を聞き、時刻をいまにして、ページのキャッシュに書いて汚れた印をつける
  (ファイルの終わりより前のページの一部だけなら、先にそのページを READ。終わりより先は 0。大きさはカーネルで伸ばす)。汚れた
  ページは WRITE_CACHE の WRITE (flags 0、uid / gid / pid は 0 の force の要求、fh はいちばんあとに開いた書ける口のもの。続いた
  ページを max_pages と max_write まで、ファイルの終わりまで: Linux の fuse_writepages) で、変えた時刻は SETATTR (MTIME、
  7.23 からは CTIME も、FH: Linux の fuse_flush_times) で書き出す。書き出すのは fsync / fdatasync / msync(MS_SYNC) (ページ、
  SETATTR、FSYNC の順)、close (ページと時刻のあとに FLUSH。FOPEN_NOFLUSH でも書く。そのあとの stat は GETATTR で聞きなおす:
  STATX_BLOCKS)、最後の書ける口を閉じたとき (RELEASE の前)、sync(2) と syncfs (SETATTR は書き出しのスレッドから)、ときどきの
  書き出し、1 つのファイルの汚れたページが 1024 になったとき (Linux の balance_dirty_pages)。写し (MAP_SHARED) ではじめて
  書くと時刻をいまに (Linux の page_mkwrite の file_update_time)。WRITE の答えを待つあいだに同じページに書いてもよく、
  あとでまた書き出す (汚れた印は送る前に消す。test/fusewb.c)。同じファイルに書くのは 1 人ずつ
  (Node::write_lock。Linux の inode_lock)、同じ開いた口の位置を使うのも 1 人ずつ (file.rs の pos_hold。Linux の f_pos_lock)。chmod、chown、utimes は書き出してから SETATTR (ctime は
  カーネルでいまに)。切りつめは SETATTR (SIZE、LOCKOWNER と、大きさが変わるか ftruncate なら MTIME、CTIME も) で、大きさは
  サーバーの答え。新しい終わりより先の汚れたページは捨て、のこりを書き出してからキャッシュを捨てる。書き出したあとも属性を
  聞きなおさない (Linux の fuse_writepage_end)。aios のちがい: 汚れたページの上限はファイルごと (Linux はシステムの
  dirty_ratio と書き出しの速さで決める)
- 許し: allow_other がなければ、uid / gid がみなマウントした人のものでないプロセスは EACCES。default_permissions がなければ
  mode を見ない (ふつうのファイルを動かすのだけは x がどれかに要る)。許しを見るとき (Inode::permission) は覚えた属性が古ければ
  GETATTR で聞きなおし、default_permissions で EACCES ならまだ聞きなおしていなければもう 1 度 (Linux の fuse_permission)
- POSIX ACL (Linux の fs/fuse/acl.c): FUSE はいつも ACL を持つ。読むのは GETXATTR (ページの大きさ。ENODATA と大きさ 0 と
  GETXATTR を持たないサーバーはなし、ERANGE は E2BIG)、書くのは SETXATTR (flags 0) か消すなら REMOVEXATTR。サーバーが
  POSIX_ACL と答えたら default_permissions にし (mountinfo にも出る)、許しに ACL を使う (Linux の acl_permission_check:
  みなにあるビットで ACL がないと覚えていればそれだけ、持ち主は mode、group のビットがあれば ACCESS の ACL、なければ group と
  other のビット、それから capability)。ACL は inode ごとに覚え、属性を聞きなおすとき、SETATTR、ACL を書いたとき (属性も
  忘れる)、LOOKUP の見なおし、INVAL_INODE で忘れる。POSIX_ACL がわかる前に作った inode (根) は覚えない (毎回聞く)。
  POSIX_ACL でなければ ACL は読み書きできるだけ。access(2) は Linux と同じく実の uid / gid と、root なら許された
  capability で (access_override_creds)。INIT の答えが SETXATTR_EXT なら SETXATTR の頭は 16 バイト (size、flags、
  setxattr_flags、pad) で、POSIX_ACL のサーバーに ACL を書く人がファイルのグループでも CAP_FSETID もなければ
  setxattr_flags に ACL_KILL_SGID (setgid を落とすのはサーバー: Linux の fuse_set_acl の in_group_or_capable)
- umount でどの名前空間からもなくなったら (Inode::unmounted)、/dev/fuse の口がみな閉じたら切る (待っている要求は ECONNABORTED、
  これからは ENOTCONN)。umount -f (MNT_FORCE) は外せるかを見る前に切る (Linux の fuse_umount_begin: 答えないサーバーを待って
  いる人が ECONNABORTED で出られる)。読み書き、getdents、lseek は開いたファイルを借りたまま眠らない (Inode::sleeps)
- READDIRPLUS (サーバーが DO_READDIRPLUS と答えたら READDIR のかわりに。Linux の fuse_readdir_uncached): 1 つずつの entry_out で
  名前と属性を覚える (知らせた数を足す。LOOKUP なしで stat できる)。読む人の入れ物に入らなかったものも覚え、. と .. と nodeid 0
  は覚えない。根の nodeid、おかしな属性、名前の中の NUL は覚えず、その nodeid をすぐ FORGET 1 で返す (答えのない force の要求
  として、読んだ人の uid と pid で: Linux の fuse_force_forget)。READDIRPLUS_AUTO なら、はじめから読むときと、前の読みのあとに
  LOOKUP した (見なおしでない) か READDIRPLUS で覚えた名前をはじめて使ったディレクトリだけ (Linux の FUSE_I_ADVISE_RDPLUS と
  FUSE_I_INIT_RDPLUS)
- poll / select / epoll (Linux の fuse_file_poll): ふつうのファイルは POLL (fh、kh、flags、events) で聞く。kh は開いた口の
  番号 (OPEN / OPENDIR / CREATE を送る前に、つながりごとに 1 から。しくじっても増える)。待つ人がいれば (poll と select は
  1 回目の見回りで、読めるものが見つかる前に聞いたもの。タイムアウト 0 はいない。epoll は入れているあいだ: Linux の
  waitqueue_active) SCHEDULE_NOTIFY で起こしを頼み、サーバーは NOTIFY_POLL (kh) で起こす。聞くビットは poll なら頼んだ
  ものと ERR、HUP、select なら POLLEX_SET (PRI、NVAL) と読むなら POLLIN_SET、書くなら POLLOUT_SET、epoll なら登録の
  ビットと ERR、HUP (知っているビットだけ: Linux の mangle_poll)。epoll は入れたとき・変えたときに聞き、待つたびに聞くのは
  Linux の ready list にいるもの (知らせたもの (EPOLLET と ONESHOT でなければ)、起こされたもの) だけ。サーバーのしくじりは
  POLLERR、ENOSYS ならそれからは聞かずに DEFAULT_POLLMASK。ディレクトリは聞かず (いつも読み書きできる)、epoll には入れ
  られない (EPERM)。切れたら待つ人を起こす (聞きなおすと ENOTCONN で POLLERR: Linux の fuse_end_polls)。聞くと眠るので、
  ファイルも epoll も借りずに聞く (Inode::poll)。epoll の fd の poll (入れ子) は、前に聞いたビットで答える (Linux は聞き
  なおす)
- fusectl (mount -t fusectl、ふつうは /sys/fs/fuse/connections (0555 の空のディレクトリ)。Linux の fs/fuse/control.c): 1 つだけの
  ファイルシステム (magic 0x65735543) に、マウントしたつながりごとのディレクトリ (名前はマウントの st_dev をカーネルの dev_t
  (major << 20 | minor) にしたもの。0500、持ち主は user_id と group_id。新しいものから並ぶ)。消えるのは umount で切るとき
  (abort や umount -f ではまだある)。waiting (0400) は終わっていない要求の数 (FORGET のほかはみな: INIT の答えを待つ要求、
  INIT と RELEASE も)、abort (0200) は書くと切る、max_background と congestion_threshold (0600。前からは 12 と 9、INIT の答えで
  0 でなければそれに。root でないサーバーなら RAM で決まる上限 (Linux の max_user_bgreq: RAM の 1/8192 を 392 で割ったもの)
  まで) は位置 0 で kstrtoul (頭に +、0x は 16 進、0 は 8 進、終わりに改行 1 つまで、66 バイトまで。数がなければ EINVAL、
  あふれたら ERANGE) で 0 から 65535 まで (CAP_SYS_ADMIN がなければ上限まで)。abort を読む、waiting に書くのは EINVAL。消えた
  つながりのファイルは、読むと 0 バイト、書くと何もせずに長さ。作るのは EACCES、mkdir、消す、名前を変えるのは EPERM。aios の
  ちがい: ファイルの位置は動かせて write でも進む (Linux は nonseekable_open で lseek と pread / pwrite が ESPIPE、write では
  位置が進まないので同じ口で何度も書ける)、chmod と chown は EPERM (Linux は inode に残る)。max_background と
  congestion_threshold は覚えるだけ (aios はうしろの要求をためない)
- SYNCFS (Linux の fuse_sync_fs): fuseblk か、INIT の答えが HAS_SYNCFS (flags2 の 1<<12、7.47) のつながりは、sync(2) と
  syncfs でページを書き出したあとに SYNCFS (nodeid 1、8 バイトの 0、呼んだ人の uid / gid / pid) を送る。読むだけのマウントには
  送らない。ENOSYS なら、それからは送らない (syncfs は 0)、ほかのしくじりは syncfs のエラー (sync(2) は 0)。HAS_SYNCFS は
  /dev/fuse を CAP_SYS_ADMIN で開いた口でだけ知らせ、受ける (Linux の syncfs_capable: aios は名前空間ごとの capability がない
  ので、ただの CAP_SYS_ADMIN)
- fuseblk (mount -t fuseblk。fuseblk.NAME も。Linux の fuseblk_fs_type と get_tree_bdev): source はブロック装置 (ない・空は
  EINVAL、たどれなければそのエラー、nodev のマウントの上は EACCES、ブロック装置でなければ ENOTBLK: sysfile::lookup_bdev)。
  オプションは fuse と同じに blksize= (既定 512。2 のべきで 512 から 4096、装置の論理ブロックより小さくなく、fd がまだ
  マウントに使われていないこと。でなければ EINVAL。512 でなければ mountinfo に出る)。同じ装置がもうマウントされていれば、
  そのつながりを使う (読むだけかがちがえば EBUSY)。装置はマウントのあいだ開いたまま (読み書きで開けなければ ENXIO、読むだけの
  装置に読み書きでマウントすれば EACCES。loop 装置は外すと autoclear)。st_dev は装置の番号、st_blksize は属性の blksize (2 の
  べきに下げる) か blksize。umount で、INIT の答えがあってつながっていれば DESTROY (nodeid 0、uid / gid / pid は 0 の force の
  要求) を送って答えを待ってから切る (Linux の fuse_conn_destroy)。/proc/filesystems にも出る (nodev でない)
- FIBMAP (ioctl 1。Linux の ioctl_fibmap と fuse_bmap): ふつうのファイルだけ (ほかはファイルシステムの ioctl へ)。
  CAP_SYS_RAWIO がなければ EPERM、負のブロックは EINVAL (書き戻さない)。fuseblk でなければ 0、そうなら BMAP (block、
  blocksize、ブロックはサーバーの答え) を送る。ENOSYS なら、それからは送らずに 0、ほかのしくじりも 0。INT_MAX をこえれば ERANGE
  (0 を書き戻す)。bmap を持たないファイルシステムは EINVAL (0 を書き戻す)。ext4 は、書き残しを書いてから、装置のブロックの番号
  (穴、とっただけのところ、inline_data は 0)

root でない人は fuse3 のパッケージ (libfuse) の setuid の fusermount3 でマウントする (setfsuid で自分になって /dev/fuse を開き、
自分の書けるディレクトリに nosuid,nodev と自分の user_id= / group_id= で。fd は _FUSE_COMMFD のソケットで返す)。外すのは
fusermount3 -u (-z で lazy)。root は umount で (-l で lazy、-f で答えないサーバーとのつながりを切る)。/etc/mtab は Linux のディストリビューションと同じく ../proc/self/mounts へのリンク (fs.rs が起動の
ときに置く)。fusermount3 はその user_id= で自分のものかを見るので、ほかの人のものは「entry not found」。mcpfs (fuser) も root で
なければこれを呼ぶ: `mcpfs-fusefs mount stdio:// ~/mcp -- aigpt server` で、アイの記憶の MCP のツールが `~/mcp/tools/read_core`
のようなコマンドになる。サーバーが死ねば ENOTCONN で、`fusermount3 -u ~/mcp` で外す (doc/tools.md の
「MCP のサーバーをファイルに (aios mcp と ~/mcp)」)。

test/fuse.c は root で Linux 7.4-rc5 と 1297 行同じ (手本の Linux に FUSE_FS を足した。`test/ldiff.sh --root fuse /tmp`)。

## loop 装置

loopdev.rs (Linux の drivers/block/loop.c)。ファイル (かブロック装置) をブロック装置に見せる (losetup、mount -o loop、
ディスクのイメージ)。

- /dev/loop-control (10, 237): LOOP_CTL_ADD (あれば EEXIST、-1 なら空いたいちばん小さい番号)、LOOP_CTL_REMOVE (-1 は EINVAL、
  ないものは ENODEV、つないでいるか開いている人がいれば EBUSY。/dev の口も消す)、LOOP_CTL_GET_FREE (なければ作る)。ほかは ENOSYS
- /dev/loopN (7, N): 起動のときに 0〜7 (Linux の BLK_DEV_LOOP_MIN_COUNT)。LOOP_SET_FD / LOOP_CONFIGURE (ディレクトリは
  EINVAL、つないでいれば EBUSY、自分や、つないでいない loop につなぐのは EINVAL、ふつうのファイルとブロック装置のほかは
  EINVAL、offset と sizelimit が LLONG_MAX をこえると EOVERFLOW。ファイルか loop の口が書けなければ READ_ONLY)、
  LOOP_SET_STATUS / GET_STATUS (古い形と 64 の形。変えられる印は AUTOCLEAR と PARTSCAN、消せるのは AUTOCLEAR)、
  LOOP_SET_CAPACITY、LOOP_SET_BLOCK_SIZE (512〜4096 の 2 のべき)。LOOP_CHANGE_FD は EOPNOTSUPP、知らないものは EINVAL
- 大きさは (ファイルの大きさ - offset、sizelimit まで) を 512 に切り下げたもの。終わりから先は読むと 0、書くと ENOSPC。
  読むだけのものに書くと EPERM
- LOOP_CLR_FD は AUTOCLEAR の印をつけて、最後に閉じたときに外す。開いているのが 1 人だけなら、すぐに開けなくなり (ENXIO)、
  読み書きは EIO
- つなぐ先はブロック装置でもいい (loop を loop の上に重ねる。virtio-blk や mmc の区画も)
- O_EXCL で開くと、ひとりじめ (Linux の bd_holder: ほかの O_EXCL は EBUSY)。マウントもこれで持つので、マウントしている loop を mkfs は開けない
- つないでいるファイルのあるファイルシステムは、使っているもの: umount と、読むだけにするのは EBUSY

Linux とのちがい: ブロック装置のページキャッシュがない (読み書きはそのままつないだファイルへ。Linux はキャッシュに持って
fsync まで書かない)。区画を読まない (PARTSCAN は印だけで loopNpM はない)。DIRECT_IO はない (0 だけ受ける)。
/sys/block/loopN はない。

test/loop.c は root で Linux 7.4-rc5 と、tmpfs でも ext4 でも 133 行同じ (手本の Linux に BLK_DEV_LOOP を足した。
`test/ldiff.sh --root loop /tmp`)。

## マウント

### マウントの番号と st_dev (mountinfo、statx)

vfs.rs。Linux の fs/proc_namespace.c (show_mountinfo) と fs/stat.c と同じ。systemd、findmnt、psutil、コンテナの道具は、マウントを
/proc/self/mountinfo で知り、stx_mnt_id と STATX_ATTR_MOUNT_ROOT で「ここがマウントの根か」を見分ける。

- st_dev はファイルシステムごと: ブロックデバイスの上のもの (ext4、vfat) はその番号 (ルートの ext4 は 254:2)、ほかは Linux の
  名前のないものと同じく major 0 (minor はファイルシステムの番号から)。ソケット、パイプ、anon_inode、pidfd はそれぞれの中の
  dev。statx の stx_dev_major / minor、fdinfo の epoll と inotify の sdev もそれで
- マウントに番号 (21 から。namespace を写すと新しい番号: Linux の copy_tree)。`/proc/PID/mountinfo`: 番号、親 (ルートの親は
  自分)、major:minor、根 (bind マウントは、もとのファイルシステムの中のパス)、マウント先 (そのプロセスの chroot の根から。外の
  ものは出さない)、マウントの印、`-` 種類 もと ファイルシステムの印とオプション (下の「tmpfs のオプション」)。名前の空白、
  タブ、改行、\ は 8 進 (`\040`)。伝わり方 (shared: など) は、aios のマウントはいつも private なので出さない
- bind マウントのもとと種類は、もとのファイルシステムのもの (/proc/mounts も)。MS_BIND|MS_REC (rbind) は、もとの下のマウントも
  写して、新しい番号で同じところの下へ
- statx はいつも STATX_MNT_ID と stx_mnt_id (STATX_MNT_ID_UNIQUE を頼めば 2^31 + 番号)、マウントの根なら STATX_ATTR_MOUNT_ROOT。
  fdinfo の mnt_id もマウントの番号 (開いたときのパスで)
- 大きなロックなしの stat の表 (statc) も、dev と、着いたところのマウントを持つ (doc/perf.md の「namespace と seccomp の中」)

test/mountinfo.c (75 行: 行の形、親、st_dev、statx と fdinfo の番号、namespace の中の tmpfs・bind・ro・umount・空白の名前、
ほかのプロセスの mountinfo) は Linux 7.4-rc1 と同じ (`test/ldiff.sh mountinfo @home /tmp`。番号はじかに出さず、そろい方を出す)。

### マウントの木と、開いたもののマウント

home.rs と vfs.rs の Mount、Spot。Linux の struct mount と struct path と同じで、マウントは (親のマウント、その中のパス) の上にあり、
開いたもの (fd、cwd、根、map したファイル、実行ファイル) は (マウントの番号、マウントの根からのパス) を持つ。名前のパスは、そこから
作る覚え。マウントの印 (読むだけ、nosuid、nodev、noexec、atime) は、いつも開いたもののマウントのものを見る。

- 名前をたどるとき、マウント先は (いまのマウントの番号、そのディレクトリ) で引く。bind (MS_REC なし) の先には、もとの下のマウント
  は見えず、上の階にかぶせると、下の深いマウントは見えない (印も)
- 名前からマウントを引くのは、名前で見えるマウントのマウント先の表で (vfs::Table の deepest と Seen)。マウントの数にも、パスの深さにも
  よらない。番号、(親、マウント先)、(親、inode) からは Index で。表を書きかえると索引は捨て、つぎに引くときに作る。ハッシュには
  起動ごとの乱数を入れる (名前は、だれでも選べるので)
- 数の上限は 1 つの namespace に 100000 (fs.mount-max)、特権のない人は合わせた数にも (aios がえらんだちがい mount-total)。ユーザーの
  namespace で自分の中に自分を bind すると倍々になるが、17 回めに ENOSPC。65536 このマウントで、いちばん長い 1 回は 15 ms、
  mountinfo を読むのは 29 ms。test/mountmax.c は Linux と同じ
- 属性を変えるもの、link、mount は、パスを 1 度だけ読んで 1 度だけ引き (sysfile::target)、読むだけのマウントか、LSM の決まりか、
  変えるものを、みなその答えで決める。2 度引くと、あいだにほかのスレッドが文字や fd を入れかえられる
- いまの namespace で、名前のとおりに見えるものは、ふつうのパス。見えないもの (上にかぶせたあと、ほかの namespace の人の
  fd、/proc/PID/root と cwd、はなれたマウント、外したあと) だけ、パスの頭に印 (`\0mnt:番号/マウントの根からのパス`) をつけて渡す。
  `..` は Linux の follow_dotdot と同じく、マウントの根からは親のマウントへ
- 外したマウント (umount -l、なくなった namespace) は、開いたものがあるあいだ、まとまりからはなれてのこる (vfs::LIMBO。Linux の
  umount_tree)。外した木と、なくなった namespace の表は、だれも使っていなければ (ふつうは) つなぎかえずに、少しずつすてる (vfs::DEAD、sweep)。写す (bind、unshare)、/proc の mounts と mountinfo を書くのも、並び (Rc) だけを先に写して、256 こごとに大きなロックをゆずる
  だれも使わなくなれば片づけ、どこにもマウントしていないファイルシステムには知らせる (Inode::unmounted: FUSE は切る)
- ユーザーの namespace といっしょに写したマウントは、中では外せない (Mount::fixed。Linux の MNT_LOCKED): umount、MS_MOVE、
  pivot_root は EINVAL。その下にかくれたものを見せる bind (MS_REC なし) と open_tree も (has_locked_children)
- いまの namespace のものでなければ、bind のもとにも、マウント先にもできない (Linux の check_mnt: EINVAL)。ほかの namespace の
  ものは、setuid も効かない (mnt_may_suid)。landlock は、ファイルシステムの同じところかでくらべる (vfs::beneath_far)。AppArmor
  では名前のないもの (disconnected path): attach_disconnected のプロファイルでなければ EACCES
- たどるあいだに (ディスクや FUSE で待つ)、マウントの表が変わったら、はじめからたどりなおす (vfs::steady。Linux の mount_lock の版)
- 人に見せる名前 (/proc、audit、aios health) には印をつけない (home::plain)

test/mntparent.c、test/mntlocked.c、test/nsfd.c は root で Linux と同じ。

### statfs の f_flags

マウントの印 (ST_RDONLY、ST_NOSUID、ST_NODEV、ST_NOEXEC、ST_NOATIME、ST_NODIRATIME、ST_RELATIME、ST_NOSYMFOLLOW) と ST_VALID
(Linux の calculate_f_flags。vfs::mount_st)。コンテナの道具 (runc) は、ここで見た印をつけて bind をマウントしなおす。パイプ、
ソケット、名前のない inode、pidfd は、それぞれのファイルシステムの f_type で (file::OpenFile::own_fs)。test/nsfd.c。

### /proc のオプションと、見せるプロセス

procfs.rs の Sb (Linux の struct proc_fs_info)。マウントごとに 1 つ。

- 見せるのは、マウントした人の PID の namespace のプロセスで、番号もそのもの (stat、status、children、self、fdinfo ...)。だれが読んでも
  同じ (外から中の /proc を見ると中の番号。そこにいない人の self は ENOENT)。中身を作るあいだだけ、番号の読みかえ (ns.rs の to_local) の
  向きをそのマウントのものにする (`ns::view`)。pidns=PATH (fsconfig なら口でも) で、自分の内の namespace のものも
- hidepid=: ほかの人の /proc/PID を、1 (noaccess) は中に入れず (EPERM)、2 (invisible) はあることも見せず (ENOENT)、4 (ptraceable) は
  ptrace で読める人だけに。1 と 2 は gid= のグループの人には見せる。mount -o remount で変えられる
- subset=pid: プロセスと self、thread-self だけ (マウントするときだけ)
- ユーザーの namespace の中で新しくマウントできる proc と sysfs は、いま同じものが、上に何もかぶさらずに見えているときだけ
  (`vfs::not_revealing`。Linux の mount_too_revealing。だめなら EPERM)。コンテナが /proc/sys の上にかぶせたもの、読むだけにしたものを、
  マウントしなおして見る・書くことができないように。subset=pid のものはいつでも。aibox の部屋がかくす /proc/ai なども同じ
- proc、sysfs、cgroup2 をマウントできるのは、いまいる PID、NET、cgroup の namespace の持ち主に CAP_SYS_ADMIN を持つ人だけ
  (`ns::may_mount`。Linux の mount_capable)。マウントの namespace だけを自分で作った人は EPERM

test/procopts.c、test/revealing.c。

### 新しい mount の API (fsopen、fsmount、move_mount、open_tree)

newmount.rs (extra)。

- fsopen で fs のコンテキストの口 (Kind::Ops の FsCtx)。fsconfig は Linux の順 (cmd ごとの key・value・aux のそろい、作った
  あとは EBUSY)。値は共通の印 (ro、rw、sync ...)、tmpfs の size、mode、uid、gid ほか、proc の hidepid ほか、source。知らない
  ものは EINVAL で、口を read すると "e tmpfs: Unknown parameter 'x'" (Linux と同じ書き置き)。FSCONFIG_CMD_CREATE で作る
- fsmount (印は MOUNT_ATTR_*) で、はなれたマウント (vfs::detached_*: パスは先頭が NUL の "\0mnt:N" で、ふつうのパスとまざらない。
  口が閉じたら捨てる) の O_PATH の口に。move_mount は、はなれたものなら置き、ほかはマウントの根を下のマウントごと移す (プロセス
  の cwd と root の文字も。to が from の下なら ELOOP)。mount(2) の MS_MOVE も同じもの
- open_tree は O_PATH の口、OPEN_TREE_CLONE ならそこを写したはなれたマウント (bind。AT_RECURSIVE で下のものも)。open_tree_attr
  (Linux 6.15) は open_tree と、写したマウントへの mount_setattr を 1 回で (CLONE でなければ置いてあるマウントそのものに。
  open_tree はこれを attr なしで呼ぶ)
- fspick はマウントの根のファイルシステムの口で、FSCONFIG_CMD_RECONFIGURE の ro / rw はファイルシステムのもの (Linux の
  SB_RDONLY: vfs の SB_RO。bind したほうからも書けない)
- mount_setattr はマウントの印 (Mount の attrs: 読むだけ、nosuid、nodev、noexec、atime のきまり、nodiratime、nosymfollow) を
  変える。mount(2) の MS_NOSUID ほかもそこへ。mountinfo に Linux の順で出す。まもるのは noexec (exec は EACCES、実行できるように
  写すと EPERM)、nodev (デバイスを開くと EACCES)、nosuid (exec の setuid と setgid を見ない)、atime のきまり (上の「atime」)
- ないもの: 伝わり方 (受けるだけ)、idmap のマウント、MOVE_MOUNT_BENEATH、FSMOUNT_NAMESPACE (EINVAL)、nosymfollow をまもること、
  fsmount の口が開いているあいだの umount の EBUSY

test/newmount.c は root で Linux と 40 行、test/opentreeattr.c は 9 行同じ。

### statmount と listmount

Linux 6.8 (7.4 の形)。newmount.rs。mnt_id_req を Linux の copy_mnt_id_req の順に読み (番号が 2^31 以下は EINVAL)、namespace は
mnt_ns_id、mnt_ns_fd (nsfs の口)、いまのもの。statmount は do_statmount の順に入れる: ファイルシステム (st_dev と同じ装置、magic、
SB_RDONLY)、マウント (64 ビットの番号と親、mountinfo の番号、印、伝わり方はいつも MS_PRIVATE)、文字 (種類、根、root から見た
マウント先、オプション、もと。入らなければ EOVERFLOW)、namespace の番号 (doc/syscall.md の「listns と nsfs の ioctl」)。
STATMOUNT_BY_FD は口のマウント (まだつけていないもの (fsmount、open_tree の OPEN_TREE_CLONE) も: マウント先は、根のすぐ下に
ものがなければ "/"、namespace の番号は無名のもの。ひとつだけの木で答えるのは Linux 7.5 から。test/linux75.c)。listmount はもとのマウント (LSMT_ROOT は根も) の下にあるものを番号の
順に (LISTMOUNT_REVERSE は逆)。ないもの: 伝わり方 (peer、master、propagate_from は 0)、セキュリティのオプション、subtype、
idmap。test/statmount.c は root で Linux と 27 行同じ。

### pivot_root

may_mount (EPERM)、new_root と put_old をたどり、Linux の do_pivot_root と同じ順で EBUSY と EINVAL。aios のマウントは「ディレクトリ
の id にかぶせる」もので、パスは文字なので、表を組みかえる: new のマウント (N) を根のマウント (R) のいたところへ、R を put_old に
かぶせ (重ねたもの (".", ".") は R が上)、ほかのマウントのパスも、その namespace のプロセスが覚えている文字 (cwd、root、開いたもの、maps) も書きかえる (vfs::renamed と同じしくみ)。
根が namespace の / なら、N がその namespace の根になる (vfs::MountNs の top)。bwrap や runc の pivot_root(".", ".") と
umount2(".", MNT_DETACH) が通る。そのとき、新しい根の下のマウント (/proc など) は、同じ名前でもとの根にかくれるので、印 (Mount の
below) をつけ、もとの根を外すときに残す。

ちがい: はじめの namespace の / からは EINVAL (aios がえらんだもの: Linux はふつうの / ならできるが、aios の大きなロックなしの道
(statc、fastdir) は、はじめの namespace の / を ROOT と見ているので)。
test/pivotroot.c (chroot したマウントの中) と test/pivotns.c (namespace の /) は root で Linux と 11 行、16 行同じ。

### nullfs (からっぽの namespace の根)

UNSHARE_EMPTY_MNTNS と CLONE_EMPTY_MNTNS の namespace の根は nullfs (nullfs.rs。Linux 7.0 からの fs/nullfs.c): ずっとからっぽの
ディレクトリ 1 つだけ。作るのは ENOENT、変えるのと access の W_OK は EPERM、ロックは ENOLCK、inotify と fanotify は EINVAL、読んでも
atime は変わらない (inode はすべての namespace で 1 つなので、伝わる道を作らない)。mount(2) では作れない。前の aios は、もとの
ルートのディスクを見せたままだった。使いかたは、fsopen と fsmount と move_mount で / に tmpfs などをかぶせ、その fd に fchdir して
chroot(".")。ちがうところ: かぶせてから chroot するまで、Linux の / は nullfs のまま、aios の / はもうかぶせたもの (いつもいちばん上)。
test/nullfs.c

### access(2) とマウントの印

Linux の do_faccessat と同じ順: 実行できるか (X_OK) は、noexec のマウントのふつうのファイルなら EACCES。書けるか (W_OK) は、読むだけの
ファイルシステムなら EROFS、変えられないもの (chattr +i) なら root も EPERM、それから mode、許されても読むだけのマウントなら EROFS
(装置とパイプはよい)。前の aios はどれも見ず、読むだけのマウントの中も「書ける」と答えていた (test -w、インストーラ)。test/accessro.c

### umount

vfs::umount。Linux の do_umount と propagate_mount_busy のように、下のマウントがある (重ねたものも) か、その namespace のプロセス
が中のものを使っていれば EBUSY。使っているものは proc::each_path_in_mnt: 開いたファイル (O_PATH も)、cwd と root、写したファイル
(fd を閉じた mmap、動かしているプログラム)。外すマウントはパスで決める (bind して根が同じでも)。

- MNT_DETACH は使っていても下のものといっしょに外す (開いた fd はそのまま読める: Linux の umount_tree)
- MNT_FORCE は、外せるかを見る前にファイルシステムに知らせる (Linux の umount_begin: Inode::umount_begin。FUSE はつながりを
  切る。tmpfs と ext4 は何もしない: Linux も umount_begin がない)
- マウント先そのもの (かぶせてあるディレクトリやファイル) の rename (元も先も、入れかえも)、rmdir、unlink は EBUSY (vfs::mounts_on:
  Linux の is_local_mountpoint)。同じ inode のほかの名前は消せる。ほかの namespace でだけマウント先なら、消えて、そこのマウントは
  外れる (vfs::detach_mounts)。上のディレクトリの名前を変えると、マウントもついていく (vfs::renamed)。Mount はマウント先の inode を
  持つので (Mount::on)、大きなロックなしの unlink も消さない。test/mvmount.c は root で ext4 と tmpfs で Linux と同じ
- MNT_EXPIRE は 1 回目に印をつけて EAGAIN、2 回目に外す (使っていれば EBUSY)
- UMOUNT_NOFOLLOW を見て、知らない flags は EINVAL
- ないもの: たどるたびに MNT_EXPIRE の印を消すこと (Linux の mntput)、装置 (/dev/null など)、名前のあるパイプ、bind した
  ソケットで使っているもの (パスを持たない)

test/umountbusy.c は root で Linux と 15 行同じ。

### tmpfs のオプション

tmpfs::Options。mount(2) の data も fsconfig と同じに読み (mode、uid、gid、size、nr_blocks、nr_inodes、noswap ほか。知らない
ものは EINVAL)、根の mode と持ち主にし、Linux の shmem_show_options と同じ文字 (",size=1024k,mode=755") を mountinfo の終わりの
欄と /proc/mounts と statmount に出す。/proc/mounts の印も Linux の show_vfsmnt の形 (rw,nosuid,...,relatime とオプション)。
MS_RDONLY の新しい tmpfs はファイルシステムも読むだけ (SB_RDONLY)、MS_REMOUNT は MS_BIND がなければファイルシステムも
(do_remount)。ファイルシステムを変えられるのは、それを作ったユーザーの namespace の CAP_SYS_ADMIN だけ (vfs::may_change_sb。
Linux の s_user_ns。部屋の中の root が外の ext4 を読むだけにすると、外のみなが書けなくなる)。no_new_privs で作ったマウントの
namespace からは、そこで作った tmpfs も。remount はマウントの印 (noexec、nosuid、nodev、atime) もわたされたものに置きかえ、atime の
しかたを言わなければそれだけ前のまま (path_mount)。remount するマウントもパスで決める (はじめの / も)。ファイルシステムを
読むだけにするのは、書ける口で開いたファイルか、消したのにまだ開いているファイルがあれば EBUSY (vfs::remount_sb。Linux の
sb_prepare_remount_readonly)。test/remountro.c は Linux と 21 行同じ。ちがい: size と nr_inodes の上限は見ない (どの tmpfs も RAM の半分まで)。
