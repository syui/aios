# 速さ (大きなロックの外へ)

速さの測りかた (bench、/proc/ai/prof、/proc/bkl、lockbench) と、大きなロック (BKL) の外へ出した道 (ファイル、メモリ、
眠りと起こし) がいまどう動くか、守る決まりと確かめかた。測った記録の全部は doc/bench/ (fs.md、net.md、smp.md と
.jsonl)。のこりの課題は doc/todo.json の bkl-file。

## 測る

速さは **測る → 記録する → くらべる → いちばん遅いところを見つけて直す → また測る** のくりかえしで上げる。

### 測るプログラム

aios でも Linux でも動く (同じ libc の静的なもの)。1 行 1 つの JSON で、op ごとの 1 回の µs か MB/s。

- test/fsbench.c: ファイルのよくある操作 (create、stat、open、4 KiB の書き読み、readdir、rename、unlink、mkdir、16 MiB
  の書き読み、fsync など。中身は doc/bench/fs.md)
- test/netbench.c: ループバック。パイプ、AF_UNIX、TCP、UDP の 1 バイトの往復 (2 つのプロセスの `*_rr` と、1 つの
  `*_local`)、epoll で待つ往復、流しこみ、connect から閉じるまで、`futex_rr` (2 つのスレッドが futex で起こしあう)。パ
  イプの往復はくらべるための土台。`-r RUNS` でくりかえし、`-o OP,...` で選ぶ
- test/smpbench.c: getppid、stat、open、4 KiB の読み書き、作って消す、パイプ、AF_UNIX、mmap、fork など (中身は
  doc/bench/smp.md) を、1 つのプロセスと CPU の数だけのプロセス (それぞれ自分のファイルなど) で。伸び (1 つのときの何
  倍まわせたか) と、op ごとに大きなロックを待った割合と長く持ったシステムコール。1 つの op を prof で分けるときは
  `-a -o OP`
- test/appendbench.c、test/zbench.c、test/workload.sh (下の「ファイルの終わりへの書きたし」「本物のビルド」「ふだんの
  しごと」)、test/append.c と test/trunc.c (書き足し・上書き・切りつめ)
- test/fsyncstall.c: `fsync` を回すあいだ (`-n` は fsync しない書き手のあいだ) に、別のプロセスの `uname` (大きなロッ
  クを取る) が何 ms 止まるか。おそいディスクのまねは `AIOS_DISK_OPTS=throttling.iops-write=N bin/run.sh`
- test/readstall.c: キャッシュにない読みと、作る・消す・名前を変えるなどが、書き出しのあいだにどれだけ待つか。待つあ
  いだの sys (回って待っていないか) も。おそい USB のディスクのまねは `AIOS_DISK_BUS=usb
  AIOS_DISK_OPTS=throttling.bps-write=N AIOS_CMDLINE=root=/dev/sda2`
- test/fsyncsmall.c: 大きいファイルを書いたすぐあとに、同じディスクの小さいファイルを fsync して、待つ時間
- test/fsyncmany.c: いっしょに fsync するスレッドが、人数ぶん待たされないか (1 人のときと 16 人のときの 1 回の ms)

### aish の bench

aish-vm の `bench` (shell/vm/src/bench.rs) は、`kind` (fs、net、smp) のプログラムを VM (`-snapshot`、`smp` 個の CPU。
smp は 4、ほかは 1 が既定) で n 回動かして op ごとのまんなかをとり、`prof on` にした回で /proc/ai/prof の part ごとの
割合と時間の多い区間を出す。`against` で 2 つの aios のカーネルを、`linux` で同じプログラムを手本の Linux
(test/linux-vm.sh の latest) でくらべる (どちらも QEMU の cortex-a72、同じ CPU の数、2 GiB: `LINUX_CPU` と
`LINUX_SMP`)。`record` は doc/bench/KIND.jsonl に 1 回 1 行 (いつ、コミット (作業中なら dirty)、VM とホスト、op ごとの
値と比、part と区間) を足し、doc/bench/KIND.md (表と「直すところの候補」: Linux より遅いもの、前より 1 割より遅くなっ
たもの) を作りなおす。記録はリポジトリに入れる (コミットしてから測って記録し、記録をコミットする)。前の記録からの変わ
りかたはいつも `since_last` に出る。`show` は測らずに記録を見る。

### /proc/ai/prof

ctl に `prof on` から `prof off` まで、区間 (`part:what`。part は kernel.json の名前で、test/kernel-json.py が確かめ
る) ごとの `count` `total_us` `self_us` `avg_us` と、part ごとの `self_us` と割合 (`pct`: いちばん多いものがボトルネッ
ク)。self_us は CPU を使った時間で、眠っていた時間 (proc.rs の sched で CPU を手放してから戻るまで) は、いちばん内側の
区間の `wait_us` に分ける (往復の bench で、相手を待つ時間が read に見えないように)。区間はシステムコール (syscall.rs
の sys_span)、inet:*、unix:*、file:pipe_*、proc:* (wakeup、fork_*、exit_*)、vfs / extfs / vm / block / jbd2 など。TCG
では区間 1 つに 10 µs ほどかかるので、どこが重いかは prof で分け、速さは prof を切ってくらべる。

### /proc/bkl (大きなロックの統計)

`/proc/bkl` (`/proc/ai/bkl` も同じ。`echo > /proc/bkl` か ctl の `bkl reset` で数えなおす):

- CPU ごとの待った時間と持った時間 (100% は CPU 1 つぶん)、デバイス (ディスク、GPU) とスケジューラを待った時間、フォル
  トの種類
- 長く持ったシステムコール。1 つめの引数が fd のもの (syscall::FD_SYS) は、開いたものの種類 (file::CLASSES: file、
  pipe、unix、inet、tty …) ごとに `read pipe` のように分ける。`(kernel thread)` は書き出しのスレッドが 1 回まわるあい
  だ持っていた時間
- 放さずに持ちつづけた、いちばん長い時間 (原因ごとに、長いものから 8 つ、0.5 ms から)。ほかの人の待ちの上限はこれで決まる。くじで
  えらんだ回だけを見るので、1 度も逃さないなら `echo all > /proc/bkl` (ctl の `bkl all`) でみな測る
- 大きなロックなしの道ごとの、答えた数と、ふつうの道へ行ったわけごとの数 (stat、open / close、作る・消す、pwrite、書き
  たし、getdents64、read、パイプと AF_UNIX)
- `unlocked FILE:LINE`: 大きなロックのものに、持たずにさわったところ (doc/kernel.md の「だれが守るか
  (kernel/src/cell.rs)」)

時計 (cntvct) を読むのは TCG で 1 回 150 ns ほどなので、待った・持った時間 (大きなロック、ext4 のロック) とフォルトの
時間は、くじ (smp::SAMPLE。xorshift で 8 回に 1 回: 決まった順だと、交互に呼ぶものの片方だけが測られる) にあたったもの
だけ測って 8 倍する。回数はいつも数える。

### lockbench と trapbench

`echo lockbench > /proc/ai/ctl` (kernel/src/lockstat.rs) は、スピンロック、ヒープの取って返す、大きなロックを放して取
りなおす、時計を読む (uptime_ns)、物理ページを 1 枚・1024 枚取って返す (kalloc)、64 KiB の memcpy (1 バイトずれたもの
も) と 4 KiB の memset (mem.S) の 1 回の ns を kmsg に出す (kernel.json の `bench` の spinlock、heap、smp、mem)。aish
の `bench` はこれも 5 回動かし、まんなかを `lock` に出す。2 行めの trapbench (trap.rs の bench) は、偽の TrapFrame で
trap_handler をそのまま呼んで、速い道 (getppid)、大きなロックを取る道 (umask)、その中の dispatch だけ、ユーザーへ戻る
まえ (resched、killed、signal) だけ、ESR を 1 回読む、CPU の番号を読む、の重さ (ベクタの asm のほか)。

### はかるときに気をつけること

- VM は QEMU の TCG (x86 の上で aarch64 をまねる) なので、本物の機械とは比がちがうことがある。QEMU も例外のたびに自分
  のロックを取るので、いちばん軽い getppid でも 4 つの CPU では 1 つより遅い (Linux も): くらべるのは伸びより、4 つの
  ときの時間の比。時計を読むのも QEMU の BQL を取るので、同時に読むと 1 つずつ (110 ns が 4 つで 1.1 µs)。ほかの CPU
  の TLB を消させると全部の CPU を止める (1 ページ 40〜80 µs)
- ホストがいそがしいと伸びが小さくなり、日によってゆれる。くらべるものは同じ日に同じホストで、かわりばんこに何回か
- aish の vm の `run` を bg で動かすと、外の道具がシリアルの端末で cat・wc・tail を動かし、その `write tty` (1 回 566
  µs) が大きなロックの数をふくらませる。はかるものは前で動かす
- Linux の VM (test/linux-vm.sh exec: `LINUX_WORK_DIR` で道具とデータを /work に、`LINUX_WORK_SIZE`) の init は、/now
  があれば時計をそれに合わせる (RTC を読まないので、ファイルの時刻が未来になり zig cc がキャッシュを信じない)

### いまの数

doc/bench/smp.md のいちばん新しい記録 (2026-10-30、8f103ad、cortex-a72 × 4 の TCG) の、4 つのプロセスのとき:

| op | aios | Linux 7.3 | aios / Linux | 伸び aios (Linux) |
|---|---|---|---|---|
| stat | 3.4 µs | 4.1 µs | 0.82 | 1.77 (2.15) |
| open-close | 7.1 µs | 7.8 µs | 0.91 | 0.71 (2.25) |
| read-4k | 3.2 µs | 3.3 µs | 0.99 | 0.92 (1.68) |
| write-4k | 2.9 µs | 4.1 µs | 0.70 | 1.41 (2.11) |
| create-unlink | 49.1 µs | 134 µs | 0.37 | 2.35 (4.20) |
| pipe | 7.8 µs | 7.2 µs | 1.09 | 0.60 (1.03) |
| unix | 7.5 µs | 9.7 µs | 0.77 | 0.99 (2.49) |
| mmap | 15.3 µs | 473 µs | 0.03 | 1.20 (1.10) |
| fork | 328 µs | 1156 µs | 0.28 | 1.47 (2.54) |

1 つのプロセスなら、どの op も aios が速い。4 つでは pipe のほかは同じか速い (pipe は getppid と同じく、TCG で遅くなる
ところに Linux といっしょにはりついている)。mmap の差は、Linux が munmap で 1 ページずつ全部の CPU の TLB を消すから。
1 つの CPU のファイルの操作 (doc/bench/fs.md、2026-10-24) は、どの op も Linux 7.3 より速い。

大きい木 (2026-12-24、25 万 5710 のファイルと 3 万 7243 のディレクトリを 1 TB の ext4 に。M の Mac の HVF の VM、4 CPU、4 GiB、
`dhash_entries=524288`。かわりばんこに 2 回。1 つの操作は 25 万 5710 回ぶんの ms):

| 操作 | スレッド | Linux 7.3 | aios | aios (前) |
|---|---|---|---|---|
| stat (2 回目から) | 1 | 286 | 335 | 2980 |
| stat (2 回目から) | 4 | 79 | 177 | 2990 |
| open、fstat、close (2 回目から) | 1 | 440 〜 620 | 870 〜 1070 | 3250 〜 4130 |
| open、fstat、close (2 回目から) | 4 | 130 | 550 | 3300 |
| open、fstat、4 KiB の read、close (2 回目から) | 1 | 590 〜 1330 | 1310 〜 1340 | 4020 |
| open、fstat、4 KiB の read、close (2 回目から) | 4 | 175 | 770 〜 840 | 4090 |
| ない名前の stat (2 回目から) | 4 | 61 | 174 | 2350 〜 2580 |
| stat (ディスクから) | 1 | 2330 〜 3540 | 2345 | 4900 |
| stat (ディスクから) | 4 | 880 〜 910 | 1000 〜 1040 | 5230 |
| read (ディスクから) | 1 | 12600 〜 13000 | 14400 〜 14700 | 35800 |
| read (ディスクから) | 4 | 5600 〜 6200 | 7000 〜 7200 | 36600 |
| stat (NVMe から) | 4 | | 1120 | 5240 |
| read (NVMe から) | 4 | | 8190 | 36100 |
| stat (SATA から) | 4 | | 1200 | 5930 |
| read (SATA から) | 4 | | 9480 | 38000 |

「ディスク」は virtio-blk。NVMe と SATA (AHCI) も QEMU のもので、1 回だけ (Linux のほうは測っていない)。

ディスクから読むものは、下の「要求を並べて出す」と「読んだ時刻の書き出し」で縮んだ (その前は、4 スレッドでも 1 スレッドと同じ
stat 2400、read 33000)。キャッシュから 4 スレッドの差は、同じ fd の表 (門と、とっておく fd) をみなで書くところに残っている。

### 要求を並べて出す

virtio-blk、NVMe、SATA (AHCI) のドライバは、要求をいくつも並べて出す (kernel/src/blkq.rs。Linux の blk-mq の札)。深さは virtio 64、
NVMe 63、SATA はディスクの言う NCQ の深さ (32 まで)。前は 1 度に 1 つで、来た順にしか終わらなかった: スレッドを増やしても読みは
速くならず、おそい書きのあいだは、読みがみなそのうしろに並んだ。

- 重なるところを触るもの (どちらかが書き) だけ、来た順に 1 つずつ。ほかはどの順に終わってもよい。順がいるもの (ジャーナル) は、
  書いた人が終わりを待って、flush を出してから次を書く (前からそうしている)
- 書きは札の 3/4 まで: 書きがいくつたまっても、読みの札がのこる
- 1 つの fsync や書き出しのスレッドも、離れたところへの書き (飛び飛びに書きかえた大きいファイル、散らばったメタデータ) は 8 つまで並べて出し、
  みな終わってから次の段 (中身 → ジャーナル → コミット → 本当の場所) へ進む (`blkq::many`。Linux の blk_plug)。スレッド (flush-io) が 1 つずつ
  受けもつので、しくじりとやりなおしは 1 つずつのときと同じ。書き 1 回に 3 ms かかるディスク (test/widewrite.py) で、飛び飛びの 1024 ページの
  fsync は 3.6 → 0.63 秒。もっと並べないのは、あとから来た読みがみなのうしろで待つから (Linux の blk-wbt)
- 眠って待つ人は、来た順に。眠れない人 (大きなロックを持ったまま回る) は、まだ出していない人を待たない (その人は、大きなロックが
  ないと出せない)

書きを 5 MB/s にしぼったディスクに 100 MB を書きつづけながら、キャッシュにないものを読む・作る・消すのは (test/readstall.c -w 100)、
みな合わせて virtio で 0.1 秒、NVMe と SATA で 0.5 〜 0.6 秒。前は virtio で 95 秒の時間切れまでに終わらなかった (1 回ずつ)。USB のストレージ (BOT) は決まりで 1 つずつ。
たしかめは test/diskmix.c (重なる読み書きと fsync。前の書きより古いものを読まないか。読めないセクタを読むものだけが EIO か) と、
test/everycut.py、test/latecut.py (どこで電源が切れても)。

### 先読み (ExtFs::window)

キャッシュにないところを読むとき、どれだけまとめて読むか。開いた口に位置を覚えず、すぐ前のブロックがキャッシュにあるかを見て
決める (Linux の try_context_readahead):

- つづけて読んでいる (すぐ前まである): その長さの 2 倍、512 KiB まで
- ファイルのはじめから: 128 KiB
- とびとび: 頼まれた分だけ (read)。写したところのフォルトなら、まわりの 128 KiB (Linux の read-around)
- POSIX_FADV_RANDOM (開いた口に覚える) と MADV_RANDOM: いつも頼まれた分だけ
- readahead(2)、POSIX_FADV_WILLNEED、MADV_WILLNEED: 眠って読んでおく

ディスクからは、キャッシュに覚えるページへじかに読む (block::read_pages。1 つのバッファをとって写すことはしない)。

前は、どの読みもまわりの 128 KiB だった。つづけて読むと、うしろ半分はもうあるので 64 KiB ずつの要求になり、とびとびの 4 KiB の
read は頼んだものの 30 倍を読んだ。読みをしぼったディスク (QEMU の throttling) で:

| | 1 秒に 300 回、40 MB まで: つづけて | 1 秒に 100 MB まで: とびとびの 4 KiB | grep -r (39 MiB。1000 回、100 MB まで) |
|---|---|---|---|
| 前 | 19 MiB/s | 3.9 MiB/s | 0.60 秒 (607 回) |
| いま | 38 MiB/s | 80 MiB/s | 0.35 秒 (165 回) |

プログラムの冷たい起動は、回数も量も同じ。読む量は test/readahead.c が見る (Linux でも同じ答え)。

### 読んだ時刻の書き出し

ファイルをたくさん読むだけで、読んだ時刻 (relatime) の入った inode の表のブロックがたまる。前は 512 ブロックごとに、同じブロックを
何度も、ジャーナルと本当の場所へ書いた: 25 万 5710 のファイルを読むあいだに 24 万回、2 GB。いまは 5 秒ごとにまとめて 500 回、
150 MB (Linux は 76 回、72 MB: 本当の場所へは、もっとあとで)。doc/fs.md の「時刻だけの変わったところ」、test/atimes.c。

## 大きなロックと、その外の道

大きなロック (smp.rs。Linux 2.0 と同じ 1 つのロック) の中を通るものは、いくつもの CPU でも 1 つずつしか動けない。そこ
で、よく通る道から、大きなロックを取らずに答える道 (速い道、ロックなしの道) を作っている。入口は trap.rs で、大きな
ロックを取る前に呼ぶ syscall::fast と vm の fast_fault、放したあとに呼ぶ vm::free_deferred など。どの速い道も書きかえ
る前にみな確かめ、だめなら何も変えずにふつうの道 (大きなロックの中) へ行く。答え (しくじりのわけも) はふつうの道が出す
ので、Linux と同じ。

### Rc の数を変えない ([lockless] と test/lockless.py)

Rust の Rc の数は atomic でない。大きなロックなしの道で Rc を写したり落としたりすると、ほかの CPU が大きなロックの中で
同じ数を変えたときに片方が消え、まだ持っている人のいる inode などが返る (heap poison では「write after free」に見える:
doc/debug.md の「メモリこわれを調べる道具 (heap / page poison、とりおき)」。test/rcrace.c)。なので、**大きなロックなし
の道では Rc を写さない・落とさない (動かすだけ)**。落とすものはあずけておき、次に大きなロックを取ったシステムコールか
フォルトのはじめに落とす (閉じた OpenFile は file::CLOSED から file::drop_closed が、外したファイルの写しの領域は
vm::UNMAPPED から drop_unmapped が。Linux の delayed_fput の考え)。

大きなロックなしで動く関数には fn の上に `// [lockless]` の印をつけ、test/lockless.py (CI) が見る:

- 印のある関数の中に、Rc と Weak の数を変えるもの (`.clone()`、`Rc::new`、`Rc::clone`、`Rc::downgrade`、`.upgrade()`、
  `Weak::new`) を書かない。印のないカーネルの関数を呼ばない。数を変えないもの・大きなロックを取ってから呼ぶものは、そ
  の行か上の行に `lockless-ok: わけ`
- 入口 (ROOTS: syscall::fast、vm::fast_fault、uart::intr_fast、vm::free_deferred など。関数のポインタや dyn の向こうの
  ものも) に印があり、印のあるものはみな入口からたどりつく (古い印をためない)

名前で引くので、同じ名前の関数がいくつもあればおおまか。かくれた drop (None を入れる、Vec を落とす) は見ないので、印の
ある関数を書くときに見ること。印は大きなロックなしの道の地図にもなる (いま 590 ほどの関数)。

### 大きなロックとすれちがう形

- **ページ表**: ロックなしの側は fast_users を増やしてから mutators を見て、0 でなければふつうの道へ。大きなロックの側
  は mutators を増やしてから fast_users が 0 になるのを待つ。ほかのプロセスの表を読むだけのもの (/proc/PID/maps など、
  oom の大きさくらべ) は `hold` で止める。スレッドで分けた表は、書き手の印も (下の「無名の mmap / munmap」)
- **fd の表と cwd** (スレッドで分けているもの): 門 (proc::Gate)。読む人は users に入り、変える人は書く側で通る
  (Gate::try_write。大きなロックの中の set と add、seccomp の addfd も)。chdir、fchdir、chroot も門を通す
  (Files::set_cwd)
- **大きなロックの持ち主の表**: スケジューラと lock は、大きなロックを持つ CPU の使っているページ表 (smp::bkl_pt) と
  fd の表 (smp::bkl_files) を置く。ロックなしで変える側は印 (fwriter、smp::FILES_WRITING) を立ててからそれを見て、自分
  の表なら待つ。大きなロックの側は置いてから印が消えるのを待つ。どちらかがかならず相手を見る
- 「自分の印を立ててから、相手の印を見る」の印は、store の SeqCst でなく cell::StoreMb の `store_mb` (Linux の smp_store_mb) か、fetch_add
  などで立てる。QEMU の TCG は、ARM の STLR のあとの LDAR を先に読むことがあり (12 回に 1 回)、ext4 のロックを、ひとりで持つ人といっしょに持つ
  人が両方取って、rename と open を重ねると数分で panic した (本物の CPU と x86_64 では起きない)。store の SeqCst は test/lockless.py がとめる
- 相手を待つのは 1 度だけ少し (vm::spin_until、500 µs まで) で、だめならふつうの道へ
- 起こしは smp::defer_wake (次に大きなロックを放すものが起こす)。大きなロックを放してする仕事は smp::unlocked (中は
  ロックなしの道のものだけ)
- 時計: ファイルの時刻 (ext4 は秒まで)、パイプとソケットの時刻、書き出すころかには粗い時計 (timer.rs: tick のたびに覚
  える。Linux の current_time) を使い、ロックの中で時計を読まない。細かい時計でつけた時刻 (utimensat の NOW、
  ftruncate、見られたあとの tmpfs) は床に覚え、粗い時刻はそれより前にならない (Linux の multigrain の floor)

### 長くいるものと、ユーザーのメモリを写すところ

- カーネルは割り込みを止めて動くので、大きな長さの 1 回の呼び出し (1 TiB の mincore、2 GiB の getrandom) が大きなロックを
  持ちつづけると、ほかの CPU はカーネルに入れず、cpu0 ならタイマも止まる。proc::give_way (Linux の cond_resched) が、2 ms より
  長く持っていれば放し、来ている割り込みを受けて、ゆずる。使った時間は順番と cpu.max にもつける
- 呼ばれるのは、ユーザーのメモリを写すところ (vm の with_page: 64 ページに 1 度見る) と、先に写す道 (MAP_POPULATE、mlock)、
  ファイルからファイルへ写す道。QEMU (TCG) で、ほかの人が待ついちばん長い時間は、mincore で 7580 → 53 ms、getrandom
  (256 MiB) で 5700 → 39 ms (同じ VM の Linux は 89 と 250 ms)
- fd や領域の数だけ見て回るところも: poll と select は 256 fd ごと、epoll は 256 こ知らせるごと、maps と smaps は 32 KiB と 4096 ページ
  ごと。ゆずっているあいだに起こされたら (proc::Polling の hit)、poll は眠らずにもう 1 度見る。2 つのプロセスが fd 2 万の poll、epoll、領域 6 万の
  smaps を全力でくりかえすあいだの、ほかの人の 200 µs の眠りののび (いちばん長いもの) は 9 → 2 ms、24 → 3 ms、238 → 4 ms
- ロックは短く放していても、割り込みは止めたままなので、give_way とスケジューラは、この CPU のタイマの時刻が過ぎていれば
  (timer::late)、すぐ割り込みを受ける。前は、この CPU で期限を決めて眠っているものが、ほかの CPU の tick まで待った。mprotect、select、
  epoll のとなりで、200 µs の眠りののびの 99% めが 1.6 → 0.8 ms、2.7 → 0.9 ms、2.6 → 1.1 ms
- だから、ユーザーのメモリを写す (copy_in、copy_out、get_user、put_user、user_str) と、そこで眠ることがある (はじめからそう:
  FUSE のページは、サーバーの答えを待つ)。写すあいだ、RefCell の借りも、表 (Bkl) の中への参照も持たない: 先に写してから借りる、
  借りを放してから写す、写したあとに引きなおす。守られているかは `AIOS_YIELD=1` のカーネルで見る (doc/debug.md)

### ext4 のロック (extfs.rs の fs_lock)

ext4 の中は ext4 のロックで守る。ext4 に入るところ (Inode のメソッド、ExtInode を捨てるところ、ExtFs の外から呼ぶ関数)
はみなこれを取る。入れ子にでき (持ち主はスレッド)、眠るときは放して、起きたら取りなおす。順は 大きなロック → ext4 の
ロック → fd の表のスピンロック。ExtFs の Rc の数もこの中でだけ変える。読み書きロックで、ふつうの道 (大きなロックの中)
はひとりで持ち、大きなロックなしの道 (open、作る・消す、書きたし、getdents64、ExtInode を落とすだけの close) はいっ
しょに持つ。いっしょに持つものどうしは:

- ディレクトリと inode ごとのロック (dir_lock、64 本: Linux の i_rwsem)
- inode とブロックを取る・返すロック (ALLOC: ビットマップ、グループディスクリプタとスーパーブロックの数)
- 帳簿のロック (BOOK、META_BOOK、NAME_BOOK: キャッシュの書いた印、ExtInode の数、meta() と名前の覚え)。少し回ってから
  wfe で待つ (回りつづけると、TCG では持っている CPU まで遅くなる)

ExtFs の RefCell は Shared (いっしょに持つときだけ帳簿のロックを取る) に、Cell は atomic にしたので、ふつうの道のコー
ドはそのまま。ロックは順 (rank) の小さいものから取り、まちがえると panic。ブロックのキャッシュの表は、いっしょに持つも
のどうしは帳簿なしで引き、変えるのは map_edit の中で (引く人は数を足してから印を見る、変える人は印を立ててから数が 0 に
なるのを待つ)。いっしょに持っているあいだに捨てるのは、だれも使っていないファイルを消したときの中身のブロックだけ (ほか
は、ほかの CPU が引いたページを使っているかもしれない)。放したブロックは、ビットマップの印を消す前に「まだ取らないもの」
(freed) に入れるので、キャッシュの片づけはそのあとでよい。ブロックをとるたびに見る数 (root の分、空き) は ExtFs::sizes に
写してあり、ALLOC なしで読む。ひとりで持つものだけが変える表 (orphans など) も Shared::still で帳簿なしに見る。

### システムコールの入口

速い道 (syscall::fast) で答えるもの: getppid、getpgid(0)、getsid(0)、umask (fd の表をだれとも分けていなければ)、lseek
と開いていない fd の close (fd の表と開いたファイルをだれとも分けていなければ)、set_robust_list、fcntl の
F_GETFD・F_SETFD・F_GETFL、getcwd (chroot の中はふつうの道)、readlinkat (statc の表で、リンクでなければ EINVAL、なけれ
ば ENOENT)、伸ばせない mremap、それと下のファイル・メモリ・パイプ・ソケットの道。ユーザーへ戻るときは、届けるものがな
ければ見るだけ (止まっているグループの数 STOPPED_GROUPS が 0 なら探さない)。1 つの CPU で getpgid 1.0 µs、close(-1)
1.1、lseek 1.1、fstat 2.3 (Linux 7.3 は 1.6、1.6、1.7、2.4)。

### x86_64 の入って戻る重さと vDSO

getppid 1 回の中身 (サイクル。入口と出口のアセンブリに時計を読む印を入れてはかった。印のぶんも入っている):

| | 3.4 GHz の Zen 3 | 1.8 GHz の Sandy Bridge (KPTI) |
|---|---|---|
| syscall、swapgs、レジスタを積む (KPTI は CR3 も) | 102 | 372 |
| srso_alias_untrain_ret | 68 | - |
| 中の Rust | 170 | 148 |
| TLB の頼みと sysret の決まりを見る | 68 | 96 |
| レジスタをおろす、swapgs、verw、sysret | 544 | 720 |
| みんなで | 1020 (265 ns) | 1380 (650 ns) |

出口の重さは、ほとんどが `verw` (CPU のバッファを消す手当て: TSA と MDS)。Zen 3 では 588 サイクル (173 ns) で、ユーザーの
プログラムが呼ぶ verw (46 サイクル) では、この重さは見えない (カーネルで呼んだときだけ消す)。セレクタや、読むところの置き場所を
変えても同じ。Linux も同じところで同じものを呼ぶので、削らずに、入る回数のほうをへらす。`tsa=off` や `mitigations=off` で外せる。

- vDSO (doc/syscall.md): 時計の読みが、Zen 3 で 334 → 19 ns (同じころの Linux の PC で 19 ns)、Sandy Bridge で 830 → 33 ns。
  プロセスを起こすのは、写すぶん 1 µs おそくなる (空のプログラムが 91 → 92 µs)
- カーネルの uptime_ns は割り算 2 つから掛け算 1 つに: 64 ビットの割り算 2 つは Sandy Bridge で 91 サイクル、Zen 3 で 26、
  掛け算はどちらも 11

### namespace と seccomp の中 (aibox の部屋)

部屋の中でも同じ道で答える。まちがえないために:

- **seccomp**: フィルタをかけたとき、引数を見ずにいつも許すシステムコールの番号を調べておく (seccomp::const_allow: 番号と arch
  だけを知っているものとして BPF を動かす。Linux の seccomp_cache_prepare と同じ)。その印 (Proc::seccomp_allow) のある番号は
  フィルタを動かさない。引数で決めるもの、断るもの、記録するものは、ふつうの道で毎回聞く
- **ユーザーの namespace**: 番号の写し (ns::Maps) は 1 度だけ書ける Once なので、ロックなしで読む。getuid などと stat の持ち主は
  中の番号に読みかえて返す
- **PID の namespace**: getpid と gettid はいちばん内の番号 (Proc::vpid)。getppid、getpgid、getsid はふつうの道へ
- **マウントの namespace**: 下の statc の表は、パスに namespace の番号を足したものが鍵 (vfs::mnt_tag: 部屋の /etc と外の /etc は
  べつのもの)。マウント先か (vfs::is_mount_at) は、namespace ごとの写し (vfs::View: seqlock、64 こまで。多ければふつうの道) を見る
- **読むだけのマウント**: 表の答えは、着いたところのマウント (vfs::mount_word: 番号、書けないか、その根か) も持つ。作る・消す・
  書く open はそれを見て、ext4 のロックの中で全体の版が引く前と同じかをもう一度見る (fastdir::still)。マウントの表を変える人は、
  写しと版を変えてから ext4 のロックをひとりで 1 度取るので (vfs::mounts_changed)、「読むだけにした」が戻ったあとに書くものはない
- chroot、landlock、AppArmor のプロファイル、ptrace はふつうの道のまま

test/nsbench.c は部屋の外と中の速さをくらべる。M1 の Mac の VM で 4 つのプロセスが同時に呼ぶとき (1 回の ns。外は前と同じ):

| | 外 | 部屋 (前) | 部屋 |
|---|---|---|---|
| getpid | 64 | 1083 | 64 |
| futex wake | 66 | 1008 | 63 |
| stat | 387 | 2563 | 301 |
| open + close | 1906 | 7879 | 1790 |
| read 4 KiB | 682 | 4145 | 695 |
| mmap + munmap | 283 | 2896 | 283 |
| create + unlink | 9035 | 22952 | 9081 |

test/nsfast.c は、namespace と seccomp の中で速い道がまちがった答えを出さないか (root でない人で、ext4 の上で)。

## ファイル

### stat (statc の表)

Linux は RCU-walk で、ロックを取らずにパスをたどる。aios は答えをロックの外から読める表に写して、同じ考えで答える
(kernel/src/statc.rs):

- ふつうの道の newfstatat (と openat、opendir) が答えたら、その答えと、それが正しいあいだの印 (通ったディレクトリの
  版、inode の版、だれでもは通れないディレクトリの許し、全体の版) を seqlock の表 (AtomicU64 の並び。Rc にもヒープにも
  さわらない) に書く。次の newfstatat と statx は速い道で、印がみないまと同じで、呼んだ人がその許しで通れれば、それを
  返す。「ない」(ENOENT) も覚える (PATH さがし、ライブラリさがしで、いちばん多い stat。/proc/ai/why には
  `missing_cached`)
- 版は (ディレクトリ, 名前) ごと (65536 の箱。Linux の dentry ごとの d_seq)。inode の版は ext4 が inode を書くたびに進
  み、ディレクトリの chmod と chown、マウントは全体の版を進める。表は 4-way で、大きさは RAM から (statc::init: 64 KiB
  に 1 つ、8192 (4 MiB) から 524288 (256 MiB: RAM が 32 GiB から) まで。起動の引数 `dhash_entries=数` で決められる。Linux
  と同じ名前)。組がいっぱいなら、ディレクトリでないものから追い出す。通ったディレクトリは 19 段まで。書く人は場所ごとの seq を CAS で取
  り、取れなければ書かない (覚えなので)
- はじめて引く名前 (statc::learn_lookup。Linux の lookup_slow): 親が表にあれば、ext4 のロック (いっしょに) とそのディ
  レクトリのロックの中で名前を 1 つ引き (ExtFs::fast_lookup)、答えて表にも書く。大きなロックなしで作ったファイルは、
  作ったときに書く (statc::learn_new。Linux の d_instantiate: 作る前の箱の版が、ちょうど 1 つだけ進んでいれば)。親が表
  になければ、表にあるいちばん近い先祖から 1 段ずつ引き、途中のディレクトリもみな書く (statc::learn_dirs。Linux の
  link_path_walk)
- ブロックがキャッシュになくて速い道をやめたときは、ロックをみな放し、そのブロックだけを大きなロックを取って読んで (眠って
  待つあいだは放す)、速い道をはじめからやりなおす (proc::fast_want、entry::fast_fetch)
- 書いたあと (表の stat が古い): 名前と inode の番号は正しいので、ext4 の inode の覚えからいまの stat を読み
  (statc::now_stat、ExtFs::fast_meta)、表も書きなおす。読んだあとで seq と通ったところの版が同じなら、名前はいまもその
  inode をさす (inode を返すものは、みな先に (ディレクトリ, 名前) の版を進める)
- 開いているディレクトリからのもの (fstatat と openat の dirfd) は、その OpenFile のパスがいまも表でそのディレクトリを
  さすときだけ、パスをつないで引く (statc::dir_base)。/ や . で終わるパスは、Linux の LOOKUP_DIRECTORY と同じく、た
  どったディレクトリの答えだけを返す (statc::Tail)。マウント先は、かぶせたものの根 (vfs::is_mount_at の表)
- fstat と newfstatat の AT_EMPTY_PATH (glibc の fstat) は、fd から ext4 の inode の覚えを読む (file::fast_fstat)
- ふつうの道へ: ext4 でないファイル (「ない」はどのファイルシステムでも)、chroot の中、/dev と /proc、..、リンクをたどる
  もの、呼んだ人が通れないディレクトリの下、`fail` の決まり

test/statc.c (変える人と見る人を別の CPU にして、古い答えが出ないか。stat と statx で)、test/pathcache.c、
test/openfast.c、test/openrace.c (ほかのファイルの大きさを答えないか)、test/bigtree.c (深いパスと、表に入りきらない木)。どれも
Linux でも通る。

### open と close (閉じたファイルの棚)

aios の開いたファイル (OpenFile) は inode を Rc で持つので、作れば Rc の数が変わる。そこで:

- **棚** (file::Shelf。Linux にはないしかけ): 読むだけの口 (O_RDONLY と O_CLOEXEC、O_LARGEFILE、O_NOCTTY だけ) で開い
  た ext4 のふつうのファイルを閉じるとき、自分だけが持っていて (dup も fork も epoll もしていない)、ファイルのロックを
  置いたことがなく、IN_OPEN / IN_CLOSE の見張りもなければ、OpenFile を落とさずに fd の表の棚 (8 つまで) にしまう。同じ
  パスを同じ口で開くとき、statc の表がいまも同じ inode をさすと答えれば、棚から出して位置を 0 にし、いちばん小さい空い
  た fd に置く (動かすだけ)。表の stat が古ければ、いまのものに書きなおしてから棚を見る (statc::open_now)
- **新しく開く** (fastdir::fast_open → ExtFs::fast_open): 棚になければ、表がリンクをたどらずに ext4 のふつうのファイル
  に着くと答えたら、ext4 のロック (いっしょに) と親のディレクトリのロックの中で、名前がいまもその inode をさし、読める
  (書ける) ことを確かめて、ふつうの道と同じ OpenFile を置く。書く口の ETXTBSY は、アドレス空間を作る・落とすたびに数え
  る inode の箱で見る (proc::maybe_executing。Linux の i_writecount)。opendir も、表がディレクトリと答えれば開く。表が
  「ない」と答える openat (O_NOFOLLOW も) は ENOENT
- 消すものとはすれちがわない: ロックなしの unlink は同じディレクトリのロックの中でだれも使っていないことを確かめてから
  消し、ふつうの道の unlink と rename は ext4 のロックをひとりで持つ
- スレッドで分けた fd の表: Linux の alloc_fd と fd_install のように、門の中でいちばん小さい空いた fd をとっておき
  (file::reserve。表ごとに 32 まで)、開いてから門の中でそこへ置く (file::place)。とっておいた fd はふつうの道の add
  がとばし、dup2 / dup3 は EBUSY。門には ext4 のロックより先に入る: ext4 のロックを持って門を待つと、門の中で ext4 の
  ロックを待つ人 (fstat、stat) と、ひとりで持とうとする人、close の 4 つで輪になって止まる (test/gaterace.c)
- 棚のものを捨てるのは大きなロックの中だけ: リンクが 0 になるとき (inode の id のハッシュの 256 の箱で、棚にありそうな
  ときだけなめる)、umount、IN_OPEN / IN_CLOSE の見張りを置くとき、exec と exit。棚がいっぱいのときに閉じれば、いちばん
  前にしまったものを、下の「その場で」落とす
- **close**: 自分だけの表なら棚へ。opendir のディレクトリも閉じられる (file::quiet_dir)。外したものは、参照がそれだけで、
  ロックもリースも見張りも持ち主もない ext4 の消されていないものなら、その場で落とす (file::fast_drop。Linux の __fput)。
  ほかは CLOSED にためて、次に大きなロックを取った人が落とす。前はみなためて 256 こずつ落としていて、そのあいだ同じ表の
  ほかのスレッドが待った。スレッドで分けた表は file::fast_close_shared で、読むだけの口の ext4 のふつうのファ
  イルを外し、OpenFile は CLOSED に移す。同じ表を大きなロックの中で読む人とは smp::FILES_WRITING と bkl_files で、ロッ
  クなしで読む人とは門で、ほかのプロセスの表を読む procfs と pidfd_getfd とは棚のロックで、すれちがわない。書いた口な
  ど棚にしまわないものは、その場で落とせると確かめてから外し (file::put_down)、先取りしたブロックもここで返す
- その場で落とすとき (Drop for OpenFile) は、リースと見張りの印を見なおさない: 確かめたあとで置かれたものは、このファイルの
  ものではなく、見なおすと大きなロックなしでその表をさわる (test/closewatch.c)

test/openfast.c、test/openrace.c (4 つの CPU で開くのと消す・置きかえる)、test/opencache.c (棚)、test/cwdrace.c、
test/gaterace.c、test/closeshared.c、test/bigtree.c (木をたどるスレッド)。どれも Linux でも通る。

### getdents64

大きなロックなしで読む (file::fast_getdents、ExtFs::fast_readdir)。ふつうの道と同じ名前のハッシュの順と位置 (d_off は
次の項目の位置、終わりは i64::MAX) で、ext4 のロック (いっしょに) とディレクトリのロックの中で、ブロックのキャッシュか
ら読む。読んで写すあいだは fd の表の門の外 (同じ表のほかのスレッドの close を待たせない) で、位置を進める前に、いまも同じ
口か (OpenFile の serial) を見る。位置は位置の札を取って進め、ふつうの道の覚え (OpenFile の dirents) にはさわらない。名前が UTF-8 でないもの、
ハッシュの順に読まないディレクトリ、キャッシュにないブロック、IN_ACCESS の見張りがあるときはふつうの道へ。どちらの道も、位置の
ハッシュから索引をたどって、葉を 1 つずつ読む (ExtFs::dir_from)。名前がいくつあっても、葉 1 つぶんしか持たない。
1 回に返すのは 32 KiB まで (file::DENTS_MAX。glibc の入れ物の大きさ): 前は入れ物の大きさだけ読んだので、名前が 5 万のディレクトリを
大きな入れ物で並べる人がいると、ほかの人の rename が 1 回 3 ms (tmpfs は 15 ms) 待った。いまは 0.1 ms と 0.2 ms。
test/dentsfast.c (IN_ACCESS の見張りのあるときとバイトまで同じか)、test/extdents.c (大きなディレクトリ)。

### read と pwrite (上書き)

- **read**: ふつうのファイルの read は、fd の表や開いたファイルをほかと分けていても速い道で。開いたファイルの位置の札
  (file::pos_fast。Linux の f_pos_lock) を取って読み、位置を使うふつうの道 (syscall::pos_guard。Linux の fdget_pos)
  は、札を持つ速い道が終わるのを待つ。test/posrace.c (同じ fd を読んで、どのブロックもちょうど 1 回ずつ読めるか)
- **pwrite** (file::fast_pwrite、vm::write_fast): aios の ext4 は、ページキャッシュ (vm.rs の PRIV) のページがブロック
  のキャッシュのページそのもので、時刻は秒までなので、同じ秒の中で大きさを変えない書きかえは inode を変えない (ext4 は
  時刻が変わったときだけ inode を書く)。そこで ext4 がふつうの道で書いたあと、そうなる inode (setuid / setgid なし、
  IN_MODIFY の見張りなし、RWF_DONTCACHE でない) なら、その秒の許し (vm::WritePermit: 秒と版) を表に置く。次の pwrite64
  は、許しがいまの秒 (粗い時計) で新しく、大きさの中で、ページがみな表にあれば、ファイルごとの書くロック (64 本: Linux
  の i_rwsem) だけを持ってユーザーから直接そのページに写す。PRIV は許しを確かめてページの参照を取るあいだだけ
- 写したページは「書いた」列 (vm.rs の written、512 ページまで) に入れ、ext4 は書き出す前に列を受けとって
  (take_fast_writes)、中身のブロックとして書き出す印をつける。列がいっぱいか 5 秒より古ければふつうの道へ (少しずつ印
  をつける)
- 許しを捨てるのは、ext4 がそのファイルを変えるとき (write_op の入り口: write_permit_drop)、ページを捨てるとき
  (file_changed)、IN_MODIFY の見張りを置くとき (write_permits_revoke)。そのファイルの書くロックをみな取って、写してい
  る途中のものを待つ。O_DSYNC / O_DIRECT、`fail` の決まりがあればふつうの道へ。test/pwfast.c

### 作る・消す・名前を変える (fastdir.rs)

O_CREAT の openat と unlinkat は大きなロックを取らずに、親のディレクトリを statc の表で引き (ふつうの道が
statc::learn_dir で覚えさせる)、ext4 のロック (いっしょに) の中で、そのファイルシステム (st_dev から: vfs::dev_fs) をさがし、
ディレクトリのロックの中で ExtFs::fast_create / fast_unlink を呼ぶ (Linux も、ちがうディレクトリなら同時に動く)。書きかえる前にみな確かめ (ブロックがみなキャッシュに
ある、名前がある / ない、すき間がある、消すものが使われていない、書けて通れる)、だめならふつうの道へ。書きかえたあとは
vfs::name_changed で知らせ、statc に書くふつうの道は、statc の版を読んでからパスの覚えがいまも正しいかを確かめる
(vfs::fast_stat_trail)。

- 索引つき (htree) のディレクトリも、入る葉にすき間があれば葉を 1 つ書きかえるだけ (dx_new_slot。分けるのはふつうの
  道)。消すのも見つけた葉から (dx_entry_at)
- 消すものを自分の棚が持っていれば、先に手放す (file::shelf_let_go)。作って、読んで、すぐ消すもの (コンパイラや git の一時ファイル) は、
  前はいつもふつうの道で消していた
- いっしょに持って消すのは、リンクが 1 つで 512 KiB まで、拡張属性のブロックのないものだけ。ほかは ext4 のロックをひとり
  で持ちなおして消す
- 小さいファイルは、プロセスごとに (16 の箱)、500 ブロックつづいて空いたところへ作った順に詰める。新しいところをさがすと
  きは、ほかの箱がこれから使うところをさける (さけないと、いくつものプロセスがたがいのすぐあとをとりあい、作るたびにグル
  ープをなめる)。500 つづくところがなければいちばん長いところへ、空きがみな消したばかりのものなら書き出しのスレッドを起
  こす (コミットすれば、また取れる)
- ふつうの道へ: 作る・消すのできごとを待つ inotify の見張りがいまある、砂場 (landlock)、読むだけのマウント、.. のある
  パスや /dev と /proc、開いたディレクトリからのもの、O_CREAT だけでもうあるもの、ないものを消す、ディレクトリ、開いて
  いるもの。見張りとマウントの表を変える人は、印 (版) を立ててから ext4 のロックを取りなおし、いま書きかえているものが
  終わるのを待つ

ふつうの道も: ディレクトリのブロックと extent の葉のチェックサム (crc32c) は「まだ」の印 (Cache の lazy_csum) をつけ、
ジャーナルやディスクへ写す直前に 1 回だけ計算する (写すところごとなので、眠ってほかが書きかえてもずれない)。unlinkat
は消すもののパスの覚えを先に捨て、引けない古い覚えもリンクを 0 にするところで inode の id から捨てる (vfs::forget_ino:
のこると orphan になる。test/orphan.c)。上書きの rename は、先の項目の inode をその場で書きかえる (set_entry。Linux の
ext4_setent)。

test/createrace.c (いくつもの CPU で作って消し、読む人が名前を数える) と test/closefast.c (中身のちがうファイルを作る・書く・
閉じる・読みなおす・消す) は Linux でも aios でも同じ答えで、したあとのディスクのコピーは e2fsck -fn できれい。4 つの CPU
が 4 KiB のファイルを作る・書く・閉じる・消すのは 1 回 20.5 → 12.5 µs (1 つなら 5.2 → 4.1 µs)。

### ファイルの終わりへの書きたし

ファイルを伸ばす write (と、ちょうど終わりからの pwrite) も大きなロックの外で (file::fast_write_file、
file::fast_pwrite から ExtFs::fast_append)。ext4 のロックをいっしょに持ち、書きかえる前にみな確かめて (append_fits: 最
後の extent のすぐあとの物理ブロックが空いていてそのまま伸ばせる、読むブロックがみなキャッシュにある)、だめなら何も変
えずにふつうの道へ。

- 同じ inode の書きたしは dir_lock で 1 つずつ (Linux の i_rwsem)。ブロックをとるところ (take_bits) だけ ALLOC の中
  で、extent をその場で伸ばす (ext_extend_leaf) のと中身を写すのは、ほかのファイルの書きたしといっしょに進む
- 使えるもの: fd の表と開いたファイルが自分だけ、1 回 1 MiB まで (ExtFs::FAST_APPEND_MAX)、O_DSYNC / O_DIRECT でない、
  LSM のラベルがない、IN_MODIFY の見張りがない。O_APPEND のファイルへの pwrite は off を見ずに終わりに書く
- 大きなロックを持っていても、ファイルの大きさは止まっていない。終わりの先を 0 にするもの (mmap、写しの書き出し) は、
  Inode::size_held の中で大きさを読んで 0 にする。読んだあとで伸びると、足したばかりの中身が 0 になる (test/eofzero.c)

### tmpfs (/tmp、/run、/dev/shm、memfd)

tmpfs の開く・読む・閉じる・stat・getdents・作る・消す・書く (どの位置でも) も、大きなロックの外で (tmpfs.rs の Fast と TmpInode の fast_…)。
前はみな大きなロックの中で、4 人で読んでも 1 人分より進まなかった。

- inode の中身 (属性と、ページか名前) は inode ごとの読み書きロック (spinlock::RwSpin。Linux の i_rwsem) が守る。取るのは写したり引いたり
  するあいだだけで、持ったまま眠らない・ゆずらない。ディレクトリを引くときは、親のロックの中で子のロックを取る
- 名前を変えるふつうの道 (rename、link、mkdir ...) はファイルシステムのロック (smp::fs_lock) をひとりで、速い道はいっしょに持つ
  (fs_lock_shared)。いっしょに持つ人は自分の CPU の印を立てるだけで、同じキャッシュの行を取りあわない (ひとりで持つ人が、みなの印が
  おりるのを待つ)
- ユーザーのメモリへ写すのは、写しているページ表の門 (PageTable::reading) を先にくぐってから、inode のロックの中で: 写っていなければ
  何もせずにふつうの道へ
- 一度も写されて (mmap、exec) いないファイルのものはページキャッシュの表にないので、書いても知らせない (Inner の framed。表のロックは機械に
  1 つ)
- 書いた時刻は粗い時計で、stat が見たあとだけ細かい時計で (Inner の asked。Linux の mgtime): 見られた時刻は 2 度つけない。atime も粗い
  時計なので、書いてすぐ読んでも同じ tick の中ならふつうの道へ行かない
- strictatime と noexec の印はファイルシステムごと (Inode::marks): 箱の /dev が strictatime でも、ほかの /tmp は速い道のまま
- 切りつめや穴あけで外したページは、ロックを放してから返す。たくさんなら少しずつ
- のこり: mmap のはじめのフォルト、名前を変えるもの、シンボリックリンクはふつうの道

1 回の ns (aarch64、4 CPU。1 人と、4 人がちがうファイルで):

| | 前 1 人 | 前 4 人 | いま 1 人 | いま 4 人 |
|---|---|---|---|---|
| 開く・4 KiB 読む・閉じる | 2650 | 7170 | 1040 | 1000 |
| 作る・4 KiB 書く・閉じる・消す | 3200 | 17200 | 1890 | 2200 |
| pread 4 KiB | 430 | 2700 | 154 | 162 |
| pwrite 4 KiB | 450 | 3850 | 241 | 250 |
| 100 バイトの書きたし | 430 | 2280 | 155 | 152 |
| stat | 500 | 1960 | 176 | 205 |
| getdents64 (3 つの名前) | 1780 | 9000 | 443 | 461 |
| 書いてすぐ読む | 940 | 6700 | 380 | 399 |

いっしょに分けたもの: 速い道が 1 回ごとに足す数 (/proc/bkl) は CPU ごとに (cell::Tally)、ヒープの CPU ごとの置き場は 1、2、4 KiB ちょうどの
ものも持つ (doc/kernel.md)。どちらも 1 つを取りあって、4 KiB の pwrite と getdents が 4 人でも 1 人分だった。

test/tmprace.c (中身が切れて見えない、書きたしがなくならない、名前と数がもどる、並べるとどの名前も 1 度) は ext4 と tmpfs で、Linux でも
同じ。
  (doc/linux.md の「aios がえらんだちがい」の pwrite-append)。空のファイル (cp や tar が作ったばかり) へのはじめての
  write も、つづいて空いたところをさがして (first_free) extent を根に足す
- 先取り (Resv。Linux の mballoc の inode の preallocation): ALLOC を取ったとき、あとにつづく空きを 1 回の書きたしの
  32 回分 (64 から 8192 ブロック = 32 MiB まで) とっておき、次は ALLOC なしで使う。空のファイルは 256 KiB の書きこみか
  ら。だれのものでもないブロックなので、書き出しのはじめにみな返す (コミットに入らず、電源が落ちてもビットマップにのこ
  らない)
- とる場所は Linux の mballoc のように: ひとつ前の隣 (goal) をねらい、使われていたら、ファイルの大きさ (2 のべき、8
  MiB まで) くらいつづいて空いているところをとる (alloc_block_run)。空きはべきにそろえ (buddy)、ファイルのはじめはプロ
  セスごとにずらす (colour)。aios は delalloc がない (nodelalloc と同じ)
- 小さいファイル (はじめの write が 64 KiB より少ないもの) は、inode の場所によらず、2 MiB ほどつづいて空いたところに作っ
  た順に詰める (ExtFs::small。プロセスの番号で 16 に分ける。Linux の mballoc の locality group)。先取りは、書ける口を閉
  じたら返す (resv_close。Linux の ext4_release_file)。前は 1 つずつグループのはじめからさがしたので、使いこんだディスク
  では 1 ブロックの穴に 1 つずつ入り、何回かに分けて書いたファイルのあとは 64 ブロックずつあいた。書き出しは番地の順にな
  らべてとなりあうものを 1 回にするので、書きこみの回数はこの置きかたで決まる: vim の 2093 ファイル (34 MiB) を広げて
  sync するまでが、新しいディスクで 223 回から 108 回、使いこんだディスク (ファイルの 3 つに 1 つを消したあと) で 1510 回
  から 140 回。1 回の書きこみに 0.1 秒以上かかる USB メモリでは、これがそのまま待ち時間。test/smallfiles.c
- kalloc のページは CPU ごとの列で (Linux の pcp)。キャッシュの印は CPU ごとにためて終わりに 1 度だけつける
  (MarkBatch。作る・消すも、いっしょに持っているときは: 4 つの CPU で 20 → 12 us)。書いていない中身がたまったら、書き出しのスレッドを起こして (vfs::kick_flusher_lockless) そのまま書く

守ること:

- O_APPEND の終わりは、ファイルシステムが書くときにロックの中で読む (Inode::write_append)。大きなロックの中で読んでか
  ら ext4 のロックを取ると、そのあいだのロックなしの書きたしに上書きする
- ふつうの道は 1 回の write を 16 MiB まで 1 回でファイルシステムに渡す (入れ物がとれなければ 64 KiB ずつ)。分けると、
  大きな O_APPEND の write のあいだに書きたしが入って記録がまざる (Linux は 1 回の write のあいだ i_rwsem を持つ)。
  pwrite も同じ
- splice / sendfile / copy_file_range の copy-append (doc/linux.md の「aios がえらんだちがい」) は、書きおわるまでロッ
  クなしの書きたしを止める (file::SlowAppend)
- 穴の 0 のページを引きとる表 (vm::adopt_hole) は大きなロックのもの。ロックなしでとるのは終わりの先 (写せない) だけな
  ので見ない
- extent の木は、いちばん後ろの extent を根か葉の上で伸ばすだけ (ext_insert_run のはじめ)。ALLOC はもう放しているので、
  新しいノードのブロックをとってはいけない (ほかの CPU とビットマップと空きの数がこわれる: test/fullroot.c。ALLOC なしで
  数を変えると、debug_assert の入ったカーネルは gd_add_cnt で panic)

test/appendrace.c (4 つの子が同じ O_APPEND のファイルに大きさのちがう記録を書きたす)、
`AIOS_POWERCUT_LOAD=appendrace test/powercut.sh`。test/appendbench.c (8 MiB ごとに ftruncate しながら書きたす。aios と
test/linux-vm.sh exec の Linux で) の 1 回の write (µs、1 つ / 4 つで合わせて):

| 1 回の write | Linux | aios |
|---|---|---|
| 4 KiB | 22〜24 / 7〜7.8 (7.4) | 16.7 / 13.8 |
| 256 KiB | 1019 / 294 (7.4-rc3) | 466 / 412 |
| 1 MiB | 4228 / 1092 (7.4-rc4) | 1622〜2016 / 1288〜1479 |

1 つなら Linux より速い。4 つの伸びが小さいのは、Linux は delalloc でブロックをとらず、切りつめるので一度もディスクに
書かないが、aios は書き出しのスレッドがすぐ書き、そのあいだ ext4 のロックで止まるから。ふつうの道に落ちる 6% ほど (ま
だ使っていないグループのはじめと、放してまだコミットしていないブロックにぶつかる) は doc/todo.json の bkl-file。

### 切りつめと消す (extent ごとに放す)

切りつめ、消す、穴あけ (PUNCH_HOLE) は extent 1 つぶんをまとめて放す (free_blocks。Linux の ext4_free_blocks): ビット
マップも数もグループごとに 1 度 (clear_bits)。ページキャッシュとブロックのキャッシュの表からは範囲をまとめて抜く
(extract_if)。ロックをひとりで持つあいだを短くするため、ページキャッシュはロックの前にいちど捨て (ロックの中の
file_changed は、そのあいだに入ったものだけ)、ブロックのキャッシュの片づけはロックの中では範囲を覚えるだけ
(forget_later) にして、ロックを放してから 64 ブロックずつ片づける (drain_forgets。放したブロックはコミットまでだれも取
らないので、flush のはじめにものこりを片づける)。そのあいだは大きなロックも放す (smp::unlocked)。64 MiB の切りつめは
22〜41 ms、消すのは 31〜38 ms (Linux 7.3 は 85〜90 ms と 86〜96 ms)。fsx の frag で深い extent の木を切りつめ・穴あけ
したあとも e2fsck -fn はきれい。

短くするとき (穴をあけるときも) は、そのファイルを写しているところから、なくなるページを外す。写している領域の数を、inode の番号の
hash ごとに持つ (vm.rs の MAPPED: Linux の mapping_mapped) ので、だれも写していなければ、何も見ない。前は、いつもすべての
アドレス空間の領域を見ていた: 8000 プロセスいるときの ftruncate が 1 回 7.0 ms → 1.5 µs (大きなロックを持ったままなので、
みなが待った)。写しているものがいれば、いまもすべてを見る (8000 プロセスで 1 ms。前は 7 ms)。

### 書き出し (眠って書く、書き出しのスレッド)

ext4 の書き出し (ジャーナルへのコミットと、もとの場所への書きこみ) は、大きなロックを持ったままディスクを待たない。
眠ってよいところ (fsync、fdatasync、syncfs、sync、RWF_SYNC / RWF_DSYNC、O_DSYNC と O_SYNC の write、reboot。システム
コールのいちばん上だけ: proc::flush_sleepable) からは ExtFs::flush_sleeping で、書くものを先に写してから大きなロックを
放して眠って書く (block::write_wait)。決まり:

- **同じときの写し**: データのページとジャーナルに入れるメタを同じときに写す。データが先、そのあとコミット
  (data=ordered)。書いているあいだに変わったものは、汚れたままにして次で書く
- **書いているブロックは追い出さない** (writeback)。そのあいだに消されたページは書き終わるまで放さない (wb_held)。ペー
  ジの参照数は増やさない (増やすと inode が放されず orphan がのこる)
- **回復の印** は、最後にコミットしたスーパーブロックの写し (sb_disk) に立てる。コミットでは、印を立ててからジャーナル
  の頭 (s_start) を書く (あいだで切れても「印があってジャーナルが空」で、e2fsck もマウントもだまって消す)
- **書き出しは 1 つずつ** (flushing)。眠れないところ (メモリが足りないとき、maybe_flush) は飛ばして次にまかせる
  (/proc/ai/fs の skipped_flushes)。入れ子 (vm::sync_shared の中の write) は眠らない。reboot は最後に眠らずに全部書く
- **放したブロックは、それがコミットされるまで取らない** (Cache::freed と freed_wb。Linux の ext4 と同じ)。中身はコ
  ミットより先に書くので、放したばかりの extent の葉をほかのファイルの中身に使うと、電源が切れたとき invalid extent
  node になる。ほかに空きがないときだけ取る
- **ディスクの書きこみのキャッシュ** (virtio-blk の FLUSH、NVMe の VWC: block::flush) は順を入れかえるので、ジャーナル
  の中身を書いて flush してからコミットのブロック、回復の印と頭を書いて flush してからもとの場所へ、ジャーナルを空にする
  前にも flush (Linux のコミットの REQ_PREFLUSH と REQ_FUA、jbd2_cleanup_journal_tail)。fsync はコミットがなければ
  (中身だけ、ジャーナルのないもの、ディスクに直に書いたもの) 最後に flush (ext4_sync_file の blkdev_issue_flush)。
  ほかの人の flush が出ているあいだに来た flush は、終わるのを待ち、自分の書きが入っていなければ次を出す。待っていた人たち
  の分は 1 つですむ (block::flush_cache。どのドライバも同じ数えかた)。前は virtio-blk、NVMe、USB のストレージが、出たところで
  「済んだ」と返していて、8 人がいっしょに fdatasync すると、半分ほどがディスクに着く前に返った (test/flushwait.py)。SATA は
  1 人 1 つずつ出していたので、待つ時間が 834 → 350 ms (100 ms の flush で)。
  キャッシュのないディスク (cache_type が write through、SD) は前と同じく、コミットも中身といっしょに書く。TCG の
  QEMU では要求ひとつに 0.25 ms かかり、4 KiB の O_DSYNC の書きこみは 1 回 2.6 ms から 3.6 ms に (要求 10 が 14 に:
  flush 3 つとコミット)。そのかわりホストの fdatasync は 10 回から 3 回に (ほんもののディスクでは、そちらが重い)

**fsync はほかのファイルの中身を待たない** (extlate.rs。しくみは doc/fs.md の「中身を待たないコミット」)。たくさん書くとき (sync、
書き出しのスレッド、大きいファイルの fsync) は、中身だけを 8 MiB までずつ書き (data_round)、コミットと交代する (State::turn):

- 中身の番は、前のコミットにかかった時間だけ (20〜200 ms)。書いたすぐあとのコミットは、ディスクの中のキャッシュを出しきるのを
  待つ (SATA の SSD で 8 MB のあと 130 ms): 短く切ってゆずると、400 MB の後ろで O_DSYNC の 4 KiB を 300 回するのが 12 秒、
  いまは 6.3 秒 (みなを先に書いていた前は 4.6 秒。そのかわり、はじめの 1 回が 1.8 秒)
- 測るのは test/fsyncsmall.c (大きいファイルを書いたすぐあとの、小さいファイルの fsync)。SATA の SSD の x86_64 で、
  平均とかっこの中がいちばん長いもの (ms):

  | 大きいファイル | 前 | いま |
  |---|---|---|
  | なし | 7.1 | 7.1 |
  | 新しく 64 MB | | 7.5 (7.6) |
  | 新しく 256 MB | 1701 | 22 (170) |
  | 新しく 400 MB | | 179 (205) |
  | 上書き 256 MB | 1647 | 39 (174) |
  | 上書き 400 MB | | 192 (225) |

  4 MB/s の USB メモリで、新しい 64 MB の後ろは 17 秒 → 4 回計って平均 0.1〜3.7 秒 (いちばん長い 1 回は 5.8 秒)、上書き
  の後ろは 14 秒 → 0.1〜2.2 秒 (3.3 秒)。ばらつくのは、ほかに何も書いていない fsync も同じで、平均 0.1〜0.9 秒 (2.2 秒)。大きくなると待つのは、書き出しのスレッドがもう書いているから。書き足し、上書き、小さいファイル 3000、sync の速さは、前と
  同じ (ばらつきの中)

**書き出しのスレッド** (vfs::flusher): カーネルのスレッド (proc::kthread) で、スケジューラから受けとった大きなロックを
持って走り、眠るあいだは放す。init のすぐあとの pid 2 (Linux の kthreadd のところ)、ppid 0、アドレス空間も fd もない。
ps は `[flush]` (PF_KTHREAD)、/proc/PID/exe は ENOENT、シグナルは効かず、OOM に選ばれない。

- 書いたものがたまる (メタはジャーナルの 1/4 か 512 ブロック、中身は使えるメモリ (Linux の global_dirtyable_memory) の
  1/10、少なくとも 16 MiB) か 5 秒たつと、書き手は書かずに頼む (vfs::kick_flusher)。
  スレッドは頼まれなくても 5 秒ごとに書く
- ルートのディスクのほかに書くもの (USB のメモリの ext4 と vfat: Inode::own_flusher) は、回ごとに、手つだいのスレッド
  (`[flush-disk]`。ファイルシステムに 1 つ、要るときに作る: vfs::hand_over) に渡す。前は 1 つのスレッドが順に書いたので、3 MB/s の
  ディスクに 4 人が書きつづけると、速いルートに書いたものがディスクに届くまで 60 秒かかった (いまは 1 秒より前。test/twodisks.py)。
  fsync も、自分のファイルシステムの写し (MAP_SHARED) だけを書く
- 1.5 倍から 2 倍までたまったら、書いた人だけを眠らせる (vfs::balance_dirty と ExtFs::brake。Linux の balance_dirty_pages)。
  書いたブロックの数に、測っておいた 1 ブロックの時間 (block_ns) をかけた長さを、2 倍に近いほど長く (200 ms ごとに見なおす)。2 倍を
  こえたら、下がるまで。やめるのは SIGKILL だけ。待つのは、システムコールの終わり (entry.rs) と、長い write の 16 MiB ごと。
  大きなロックなしの書きたし (fast_append) も、2 倍までは速い道のまま、書いたぶんだけ待つ (vfs::throttle_fast)。
  少しだけ書く人 (1 行ずつのログなど) は、2 倍をこえていても待たない: 新しく書いていないものにしたのが 8 ブロックになるまで
  (Linux の balance_dirty_pages_ratelimited_flags)。待つ前に終わったプロセスのぶんは、次に書いた人が待つ
- メタデータが 2 倍か、中身が 3 倍をこえていれば、次に書きかえる操作は減るまで始めない (extfs.rs の make_room: Inode::ready の中
  なので、何も持たずに眠れる。ほかの書き出しを待つか、自分で眠って書く。Linux の jbd2 の start_this_handle)。前は 3 倍で書き手が
  大きなロックを持ったまま書いた: 128 人が 1 秒に 150 回しか書けないディスクに書くと、26 秒で見張りが「CPU が 20 秒止まった」と機械を
  落とした (test/slowdisk.py。いまは、ほかの人の待ちは 165 ms まで)。中身も 2 倍で止めていたときは、大きなファイルを書きつづける 4 人が
  いると、1 行足すだけの人が 5 秒待った (いまは 2 ms。同じテストの wide)
- 写し (MAP_SHARED) に書く人も同じに待つ (ExtFs::mapped_write。Linux の fault_dirty_shared_page): きれいなページにはじめて書いたフォルトから
  ユーザーへ戻る前に。前は待たせなかったので、メモリの分だけたまり、3 MB/s のディスクで、小さなファイルを作る人が 17 秒待った (いまは
  73 ms。1 GiB の RAM で。同じテストの map)
- ジャーナルのないディスク (ext4 の ^has_journal、ext2) も同じ書き出しで: 前は、書き出しのスレッドも大きなロックを持ったまま書いた
  (10 MB/s のディスクに 64 人で、ほかの人の待ちは 14.8 秒 → 0.7 秒。QEMU の TCG)。make_room で待つ人は、だれかが書き残しをつづけて
  書いていれば、それを待つだけ (みなが自分の一覧を作らない)。ブロックをとるとき、放したばかりのブロックかは近くから少しずつ引く (前は
  グループの一覧を、1 ブロックごとに集めて並べた)
- 書くブロックは、ページを番号の順に表といっしょに歩いて拾い、書いている印はつづいたところ (Ranges) で持つ。中身は写さ
  ずにキャッシュのページをそのまま virtio-blk に渡す (scatter-gather: キュー 256、1 つの要求に 254 ページ、seg_max まで)
- すぐに切りつめたり消したりする一時のファイルは、ディスクに行かない (切りつめは書いていない印を捨てる)

O_DSYNC と O_SYNC の write / pwrite / writev / pwritev は、書けたらディスクまで書いてから戻る (sysfile::write_sync。
Linux の generic_write_sync)。/proc/meminfo の Dirty と Writeback は vfs::dirty_bytes から。test/osync.c は Linux
7.4-rc5 と、setfl-sync の 2 行のほかは同じ。

確かめるのは test/flushrace.c (書くものと sync / fsync を回すものを同時に動かし、中身を確かめる。`-v` で起こしなおした
あと)、`test/powercut.sh [KERNEL] [N]` (おそくしたディスクで flushrace を回すとちゅうに QEMU を SIGKILL して、外から
e2fsck -fy: 12 回ともこわれない)、`python3 test/latecut.py [N]` (x86_64。空きをごみで埋めたディスクで、いろいろな書き方の
とちゅうに切り、fsync できたものがみなあるか、ごみや 0 が見えないかも、起こしなおして見る)。1 秒に 50 回書けるディスクで、fsync を回すあいだも uname はいちばん長くて 8 ms
(fsyncstall)、fsync しない書き手のあいだは 25〜61 ms。test/append.c の上書きでいちばん長く止まる 1 回は、CPU 1 つで
2〜3.5 ms (Linux 7.3 は 0.3〜1 ms)。

## メモリ

### ページフォルト (fast_fault)

ほとんどのフォルトは大きなロックなしの vm::PageTable::fast_fault で片づける。途中のテーブルもロックなしで作る
(walk_fast: 0 にしたページを compare-exchange でつなぎ、負けたら返す)。空になったテーブルを返すものとは mutating です
れちがう。

- **TLB**: 無効な PTE とアクセスフラグの落ちた PTE は TLB に入らないので、新しいページを入れるときは消さない (Linux
  も)。消すのは入っているかもしれない PTE を変えたときだけ (flush_changed) で、ほかの CPU がその表を載せていなければこ
  の CPU の分だけ (flush_va_unlocked: PTE を書いてから ACTIVE_ROOT を見る)。aios は ASID を使わない。ほかの CPU にも消
  させるときは、起動のあとに 1 ページの時間を測り (calibrate_tlbi)、5 µs をこえれば (TCG) 2 ページから全部消す
- **ページの入れかえ** (コピーオンライト): 「入れかえ中」の印 (PTE_BUSY。無効) にする → みなの TLB を消す → 新しいページを置く、の
  順 (Linux の wp_page_copy の ptep_clear_flush、aarch64 の break-before-make)。先に新しいページを置いていたころは、消しおわるまで
  新しいページに書く CPU と古いページを読む CPU がいて、スレッドのあるプロセスが fork すると、書いたものが消えた (musl の malloc
  がこわれ、cargo build が 3 回に 1 回落ちた)。印を見たスレッドは待つ。test/cowrace.c
- **まわりも写す**: ファイルを読むフォルトでは、まわり (64 KiB: Linux の fault_around_bytes) のページも、キャッシュに
  あればいっしょに写す (ディスクは読まない。ファイルの終わりより先と .bss の始まりは写さない)。ページキャッシュの木は
  1 回の range で引く。読むブロックがなければ、まわりの 32 ブロックをつながっているぶんずつ 1 回で読む (Linux の
  read-around)

- **順に触るものは先回り**: 無名のメモリを下から順に触っていて、すぐ前の 16 ページがみなあれば、64 KiB の境目までの空きにも
  0 のページを置く (anon_ahead)。つぎの 15 ページのフォルトがいらない。小さいもの、飛び飛び、上から下 (スタック) は、いままで
  どおり 1 ページずつで、よけいに持つのは 1 つづきに 15 ページまで。空きが high の水位を割っていれば、しない。2 MiB に
  足りない領域と、大きなページ (下) にとどくまでのもの: mincore や RSS でそれが見えるのも、THP と同じ
- **fork のあとも**: 子がいなくなったあとに順に書くときは、自分だけのものになった先のページも、まとめて書けるようにもどす
  (reuse_ahead。写さないので、メモリはふえない)。許しがふえるだけのとき、ほかの CPU の TLB は消さない: 古い項目でフォルト
  したら、その CPU が自分で消す (Linux の flush_tlb_fix_spurious_fault)

128 MiB を 1 ページずつ (aarch64、QEMU の TCG。µs/ページ、かっこは Linux 7.4 の 4 KiB):

| | 前 | いま | |
|---|---|---|---|
| はじめて、順に | 3.9 から 5.1 | 2.7 | (10 から 12) |
| fork した子が終わってから、順に書く | 2.2 | 0.8 | (4.7 から 5.1) |
| はじめて、1 ページおきに | 3.9 から 4.3 | 同じ | (10 から 11) |
| malloc(60000) を 2000 回 | 4.0 から 4.6 | 3.5 | (10 から 11) |

どちらも test/touchahead.c。

32 MiB のファイルを写して 1 ページずつさわると 1 ページ 0.7 µs (Linux 7.3 は 2.2 µs)、4 つで 1.9 µs (2.6)、MAP_SHARED
は 4.0 µs (2.0)。

### 大きなページ (vm/huge.rs、vm/collapse.rs)

無名のメモリを 2 MiB ずつ、2 段目の 1 つの項目で写す (Linux の透明な大きいページ、THP)。TLB の 1 つで 512 ページぶんとどき、
触るたびのフォルトもへる。

- **置くとき**: MADV_HUGEPAGE のところは、はじめて触ったとき。ほかは、順に触って前の 2 MiB から来たとき。飛び飛びに触るものは、
  いままでどおり触ったページだけ (Linux の always は、1 バイト触るたびに 2 MiB を持つ)。空きが少ないとき、memory の上限の
  近く、続いた空きがないときは、4 KiB で。0 にするのは、大きなロックの外で、表を読む門の外で
- **影**: 4 KiB の表 (512 の項目がみなうまっている) も、いつもいっしょに持つ。/proc、カーネルが写すとき、数えるときは、影を読む
  ので、大きなページを知らなくてよい。munmap、mprotect、スワップの前に小さくもどすのは、2 段目の項目を影の表にかえるだけ:
  メモリがいらないので、しくじらない。ページの参照も memory の charge も 1 枚ずつのままなので、まん中の 1 ページを捨てれば、
  その 4 KiB がすぐ空く (Linux は、2 MiB のみなが使われなくなるか、足りなくなって分けるまで持つ)
- **あとからまとめる** (khugepaged): 512 ページがみなあって、自分だけのものの窓を、うしろで大きくする。もう続いているもの
  (fork や mprotect で小さくもどしたもの) は写さない。ばらばらなら、大きなロックを放して写す。そのあいだに書く人は、
  待たずに自分のページへ写して進み、まとめるほうがやめる。穴があれば、まとめない (Linux の既定の max_ptes_none は 511: 1 ページ
  しかない窓も 2 MiB にする)
- **fork** (vm/hugefork.rs): 分けずに、2 段目の項目を写すだけ。512 ページの参照は影の表が 1 つだけ持ち、影の表の参照を、写している
  人の数にする。書いた人のところだけ、小さくもどしてから、いつものコピーオンライトで 1 ページずつ (Linux も同じ)。そのとき要る表は
  fork がとっておくので、しくじらない。ほかの人がいなくなれば、書いたときに大きいまま書けるようにもどす
- mmap は、2 MiB の倍数の無名の領域を、2 MiB の境目に置く
- /sys/kernel/mm/transparent_hugepage/enabled (always、madvise、never)、起動のときの transparent_hugepage=、PR_SET_THP_DISABLE、
  MADV_NOHUGEPAGE でやめられる。見るのは meminfo と smaps の AnonHugePages、vmstat の thp_*。RAM が 512 MiB より小さい機械では、
  はじめから使わない (Linux と同じ)

256 MiB の無名のメモリ (test/thp.c の `thp bench 256`、aarch64、QEMU の TCG、4 CPU。小は MADV_NOHUGEPAGE、大は MADV_HUGEPAGE。
同じ QEMU の Linux 7.4 とくらべた、2 回の真ん中):

| | aios 小 | aios 大 | Linux 7.4 小 | Linux 7.4 大 |
| --- | ---: | ---: | ---: | ---: |
| はじめてうめる (MB/s) | 840 | 1320 | 196 | 880 |
| 飛び飛びに読む (ns) | 460 | 361 | 580 | 497 |
| fork と wait (ms) | 10.3 | 2.3 | 70 | 6.4 |
| そのあと全ページに書く (ms) | 47 | 25 | 430 | 31 |
| munmap (ms) | 19 | 5.5 | 273 | 15 |

munmap が速いのは、つながった 2 MiB を、1 ページずつでなくまとめて返す (kalloc::put_block) から。

test/thp.c (置くところ、分けるところ、fork、書きつづけるスレッドのよこで分けてまとめる。`thp bench MB` で上の表)。

### static-PIE の再配置 (reloc.rs)

aios のプログラムは static-PIE で、musl の始まりのコード (rcrt1.o の _dlstart_c) が、起きるたびにポインタをみな書きかえていた
(R_*_RELATIVE: 番地を足すだけ)。coreutils は 115 ページの 21680 個で、true がそのあとさわるのは 13 ページだけ。それを、ふれた
ページだけ、カーネルがページフォルトでする (arXiv:2612.23814 の page-in linking)。論文はリンカとローダーを変えて mfixup という
システムコールを足すが、静的なプログラムは置くのがカーネルなので、カーネルだけでできる。バイナリは同じで、Linux でも動く。

- はじめの exec で DT_RELA を読んで、ページごとの書くところの表を作る (ファイルの版ごとに覚える: reloc::attach)。領域につけ
  (Vma::fix)、再配置のあるページは、読むだけのフォルトでも自分のものに写して書きかえる。まわりを写すときは、そのページをとばす
- 始まりのコードが見る DT_RELASZ は、同じしかけで 0 に見せるので、何もしない。見ないで自分で書きかえるものも、答えは同じ
  (RELA は足すのでなく置く)
- しないもの (いままでどおり自分で): ld.so を使うもの、RELATIVE でない再配置 (glibc の IRELATIVE) や RELR や REL のあるもの

x86_64 の実機 2 つで、posix_spawn から終わりまで (600〜1000 回のまん中の値。`part reloc off` と `on` をかわるがわる 3 回ずつで、どの回も
同じ)。「なし」は、先に番地を書いておいて再配置のいらない同じプログラム:

| 1.8 GHz の Sandy Bridge (KPTI) | off | on | なし |
|---|---|---|---|
| true | 844 µs | 562 µs (-33%) | 549 µs |
| find /etc/hosts | 380 µs | 254 µs (-33%) | 247 µs |
| ls / | 1673 µs | 1374 µs (-18%) | 1353 µs |
| sh -c : | 339 µs | 299 µs (-12%) | 281 µs |
| rg | 3140 µs | 2831 µs (-10%) | 2765 µs |

| 8 コアの Zen 3 | off | on | なし |
|---|---|---|---|
| true | 281 µs | 186 µs (-34%) | 183 µs |
| find /etc/hosts | 130 µs | 90 µs (-30%) | 89 µs |
| ls / | 554 µs | 462 µs (-17%) | 453 µs |
| sh -c : | 117 µs | 105 µs (-11%) | 101 µs |
| rg | 1111 µs | 1025 µs (-8%) | 1009 µs |

ページごとのコピーと書きかえは、のこりの 1〜67 µs。再配置をなくしても coreutils の true は 540 µs かかる (空のプログラムは 93 µs)。
そのわけはまだ見ていない (doc/todo.json の coreutils-start)。test/staticpie.c が、ふれていないページがないことと、syscall・fork・
mremap・スレッド・ファイルの書きかえのあとの中身をたしかめる (Linux でも通る)。

### 番地をずらす (aslr.rs) 値段

`randomize_va_space` の 0 と 2 をかわるがわる、posix_spawn から終わりまで (2000 回のまん中の値):

| | 0 | 2 |
|---|---|---|
| true、8 コアの Zen 3 | 120 µs | 130 µs (+8%) |
| true、1.8 GHz の Sandy Bridge (KPTI) | 319 µs | 337 µs (+6%) |
| sh -c :、Zen 3 | 105 µs | 113 µs (+8%) |
| true、aarch64 の VM (ET_EXEC) | 141 µs | 142 µs |

カーネルの仕事はふえていない (フォルトの数、システムコールごとの時間は同じ)。かかるのは、プログラムの番地が毎回ちがうこと
そのもの: 同じ 64 通りの番地で、1 つにとどまって 60 回ずつなら 322 µs、毎回変えると 334 µs。2 MiB きざみにだけずらせば
320 と 321 µs で差がない。CPU が前の回に番地の下のほうで覚えたもの (分岐の予測) が使えなくなる分と見ている。2 MiB きざみに
すると、番地の下の 21 ビットが分かってしまうので、しない。長く動くものでは見えない。

### 無名の mmap / munmap

自分だけの表 (Mm をだれとも分けていない) の、名前のない MAP_PRIVATE の無名の mmap (MAP_FIXED でないもの) と、そういう
領域だけにかかり、スワップへ出したページのない munmap は、大きなロックなしで (vm::PageTable::fast_map、fast_unmap)。
ファイル、共有、名前 (Rc)、スワップのスロットがまざればふつうの道へ。同じ表を変えうるのは大きなロックを持ってほかから
来るもの (回収、procfs、oom) だけで、それとは fast_users と mutators ですれちがう。

スレッドで分けた表では、ほかのスレッドが同じ表をロックなしのフォルトや copy_*_nofault で読み、大きなロックを持ったス
レッドは vmas を読んで引いた物理アドレスに直に書く。なので、ロックなしで変える人はひとりで変える
(vm::PageTable::write_enter。fast_map_threads と fast_unmap の threads):

- fast_users に入って mutators を見る。それから fwriter を compare-exchange で立てる (ほかの書き手とは、立てたほうだけ)
- 立ててから smp::bkl_pt (BKL_PT: 大きなロックを持つ CPU がプロセスの中で使っている表。set_user_pt と lock / try_lock
  で置き、放すとき、スケジューラにもどったとき、exit で 0 に) を見て、この表なら待つ。大きなロックの側は置いてから
  fwriter を見て、書き手が終わるのを待つ (vm::wait_writer。書き手は割り込みを止めて走り、眠らず、大きなロックを取らない)
- ロックなしで読む人 (read_enter: fast_fault、copy_in / copy_out_nofault、fast_mremap_fail など) は、fwriter が立って
  いれば待つ。書き手は、もう入っている人が出るのを待つ
- ページキャッシュの表のロック (PRIV) は、この門の内側で取る。PRIV を持って門に入ってはいけない: 門の中の fast_fault が PRIV を
  待ち、書き手がその人の出るのを待ち、PRIV を持つ人がその書き手を待って、輪になる (read_fast と splice の with_cached が
  そうなっていて、機械ぜんぶが止まった)。門に入りなおしもしない (vm::PageTable::reading が返すもので読み書きする)。test/mmrace.c

これでこの表をたどる人はほかにいないので、PTE と TLB を消せばページもテーブルもすぐに返せる (unmap_fast_inner、
map_free)。大きなロックの側が表を変えている (mutating) あいだは、fast_fault と write_enter は 1 度だけ待ってからやりな
おす。test/fastmap.c、test/threadmap.c (どちらも Linux 7.4-rc1 でも 0 failed)。

### ファイルの写しの munmap と、munmap の中

- スレッドで分けていない表の、自分だけの (MAP_PRIVATE の) ファイルの写しも、まるごと外すならロックなしの fast_unmap
  で。領域が持つ Rc (inode と名前) と穴の 0 のページの写しの表 (SHARED_FILE) は大きなロックのものなので、外した領域は
  vm::UNMAPPED にあずけ、次に大きなロックを取ったシステムコールかフォルトの入口で drop_unmapped が捨てる (割り込みでは
  なくプロセスの中で: 消したファイルの inode を最後に放すとディスクにさわる)。一部だけ外す、共有、スワップのあるとこ
  ろ、あずけたものが 1024 をこえたときはロックの道。ファイルの mmap はロックの道のまま (doc/todo.json の bkl-file)
- かかる領域は start からさがす (vmas_in。Linux の vma_find)。ページの表のないところは 2 MiB か 1 GiB ずつとばし、
  MAP_SHARED の写しの表は range で引く
- 外すページと鍵は少しずつ返す (Linux の mmu_gather): ページを 128 枚ためたら TLB を消して返し (Gather)、写しの表は鍵
  の範囲 (shared_ranges) から 64 ずつ返す。ヒープを使わないので、メモリが足りないときも外せる。MADV_DONTNEED と
  drop_file_range も同じ。test/bigunmap.c
- mmap の場所は MMAP_BASE から上へ進み (mmap_next)、上の端までになければ MMAP_BASE からさがしなおす

256 MiB の MAP_SHARED の munmap は 93 µs (Linux 7.3 は 0.7 ms)、それを持ったままの fork + exec は 2.6 ms (7.6 ms)、ス
レッドのあるプロセスの 64 ページの munmap は 115 µs (4.0 ms)。

### 空になったページ表を返す (free_pgtables)

munmap のあと、外した範囲にかかる 2 MiB と 1 GiB のまどのうち、どの領域もかからないものの L3 / L2 を外して返す
(unlink_tables。Linux の free_pgtables)。返す前に walk cache を TLB ごと消し (flush_all_in)、大きなロックの道ではロッ
クなしでたどっている CPU を待つ (quiesce)。いちばん新しく写した領域の終わり (つぎの mmap が来るところ) の 2 MiB のテー
ブルは 1 つとっておく (小さな mmap と munmap のたびに作りなおさない)。/proc/meminfo の PageTables。test/pagetables.c
(Linux 7.4-rc1 と同じ)。

### fork、exit、wait4

- **fork**: 大きなロックを取る前の syscall::fast で、PTE を写した新しい表を作っておき (prefork。自分だけの表のとき)、
  clone はロックの中で領域を写すだけ (fork_from)。写すあいだは fast_users を増やしておく。表を変えている人がいる、ス
  ワップがある、メモリが足りないときはいつもの fork へ。clone が使わなかったものは、その例外のおしまいに trap.rs が捨
  てる。ロックを待つあいだに、だれかが親の表を変えていれば (PageTable::edits)、写しを捨てていつもの fork へ。共有で写した
  ファイルのページは写さず、子が触ったときに (Linux の vma_needs_copy)。前は、写したあとの fsync や穴あけが子の表には届かず、
  子の書いたものに書いた印がつかないこと (捨てられれば、なくなる) や、もうないページが見えつづけることがあった
  (test/forkmap.c: 直す前は 200 回のうち 30 回)。CLONE_CHILD_SETTID は、子がはじめて走るとき (forkret) にロックを放してから書く (Linux の schedule_tail)
- **exit と exec**: そのプロセスだけの表なら、ロックの中ではページ表の根を外すだけ (vm::PageTable::release_deferred)
  で、ページとテーブルは、その CPU がどのみちロックを放すところ (free_deferred) で返す (Linux の mmdrop)。外すのは mm
  を None にするのと同じロックの中なので、半分返した表はだれも見ない。領域 (ファイルの Rc) はロックの中で捨てる。アド
  レス空間は親の wait を待たずに終わったときに捨てる (Linux の exit_mm)
- **wait4**: 親 (代表スレッド) が子の並び (Proc::kids と Proc::sib。Linux の children / sibling) を持ち、wait4 はそれ
  を古い子から見るだけ。親が終わると、子を同じ順で init の並びへうつし (forget_original_parent)、子のスレッドみなの親
  も変える。init を起こすのは終わっている子をわたしたときだけ。ハンドラのない SIGCHLD は集めずに捨てる
  (signal::send_chld)

test/forkcow.c、test/procwait.c (Linux 7.4-rc1 と同じ 109 checks)。fork は 4 つの CPU で Linux 7.3 の 4 分の 1 ほどの
時間 (上の「いまの数」)。

### mremap

伸ばせない mremap (Firefox に多い `mremap(addr, 4096, 8192, 0)`) は、領域の表を読むだけで答える (vm.rs の
fast_mremap_fail。表を変える人がいないときだけ): 古い場所に領域がなければ EFAULT、領域の終わりでないかその先に領域があ
れば ENOMEM。ほかはふつうの道へ。sys_mremap の順は Linux 6.18 と同じ (大きさ 0 の古い場所は共有でなければ EINVAL、同じ
大きさと縮めるのは古い場所が領域をこえていても答える)。test/mremap.c (Linux とも同じ)。動かすときは、もうあるページを
写さずに PTE を移す (vm.rs の move_area。doc/syscall.md の「写す場所と mremap」)。
動かす元と先が 2 MiB の中の同じ位置なら、まるごと入る 2 MiB は L3 の表ごと入れかえる (Linux の move_normal_pmd): 256 MiB で
となりの人の待ちが 7.3 ms → 0.2 ms。

### mprotect

領域 (Vma) の許しを先にみな変え (protect)、ページのほうは 4096 ページずつ、そのときの領域の許しにそろえる (resync)。あいだに
大きなロックをゆずる: 512 MiB でとなりの人の待ちが 7.7 ms → 1.9 ms。とちゅうで PTE をそのまま写す・動かすもの (fork、mremap) は、
終わるまで眠って待つ (settled)。test/bigprot.c

### 大きなメモリを持つプロセス

何 GiB も持つもの (データベースなど) の fork、mremap、munmap、MADV_DONTNEED、上に重ねる mmap、exit、exec は、ページの数だけ仕事がある。
前は大きなロックを持ったまま (か、割り込みを止めたまま) 終わりまで進んだので、そのあいだ機械じゅうが待った。

- **外す** (munmap、MADV_DONTNEED、重ねる mmap): 2 MiB まるごと入るところは、L3 の表を親から外す (detach)。ここまではテーブルの
  数だけ。TLB を消し、ロックなしでたどる CPU を待ったら、もうだれも見ないので、中のページは、同じシステムコールのおわりに、大きな
  ロックを放して 16 テーブルずつ返す (Loose、vm::tidy)。共有で写したファイルのページは、返したあとに写しの表からも捨てる
- **捨てる** (exit、exec): 8192 ページをこえるものは、ロックを放すところ (free_deferred) でひと息に返さず、同じように少しずつ
  (free_slowly)
- **写す・動かす** (fork、2 MiB の中の位置がちがうところへの mremap): 16 テーブルずつ、大きなロックを放して。とちゅうを見せないように、
  同じアドレス空間の**ほかのスレッドだけ**が待つ (PageTable::alone): 領域を変えるシステムコールと、フォルト。だから、写したところに
  書いてから、まだのところに書いて、子にあとのものだけが見えることはない (Linux の mmap_lock と同じ)。大きなロックを持って
  この表にさわる人 (回収、切りつめ、/proc) は、いまの 16 テーブルが終わるのを待つだけ。そのあいだにファイルを切った人がいれば、
  fork はおわりに、同じところを子からも外す (dropped)
- mremap で動かす先は、大きければ、2 MiB の中の位置が同じところをえらぶ (pick_like)。テーブルごと動くので、ページの数によらない

4 GiB で、となりの人 (大きなロックの要る呼び出しをくりかえす) がいちばん長く待った時間 (aarch64 の VM):

| | 前 | いま | かかる時間 |
| --- | --- | --- | --- |
| fork (スレッドあり) | 20 ms | 0.2 ms | 23 ms (同じ) |
| mremap (位置がちがう。行きと帰り) | 45 ms | 0.2 ms | 37 ms (同じ) |
| MADV_DONTNEED | 70 ms | 1 ms | 49 → 38 ms |
| 共有で写したファイルの munmap (1 GiB、x86_64 の TCG) | 27 ms | 0.5 ms | 9 → 6 ms |
| exit | 12 ms | 0.8 ms | 同じ |

同じ 4 KiB のページどうしなら、Linux 7.4 (x86_64 の TCG、1 GiB) より短い: スレッドのある fork と wait 188 → 55 ms、munmap 357 → 90 ms、
MADV_DONTNEED 361 → 100 ms。大きなページで写していれば、もっと短い (上の「大きなページ」)。test/bigsteps.c (Linux でも通る)

### メモリが足りないとき (写したファイルのページ)

スワップの前に、写しているファイルのページでしばらく触れていないものを外して捨てる (PageTable::reclaim_file。swap_out
と同じ clock。外すのは書いていない写しのページと、書きこみ禁止のまま写したページキャッシュのページだけ)。ほかに写して
いるものがなければ、そのページを、写しの表からも、ページキャッシュからも、ext4 のブロックのキャッシュからも、その場で捨てる
(drop_unmapped_pages。ext4 の番号はページごとの札 (kalloc::set_tag) から引く)。
それでも取れないフォルトは、いちばんメモリを持っているプロセス (init のほか) を SIGKILL で終わらせ、困ったスレッドは少
し待って同じ命令からやりなおす (oom::on_fault。Linux の pagefault_out_of_memory)。

- 水位は Linux と同じ min、low、high (kalloc.rs の WMARK: min は √(KB × 16) KB)。カーネルに入るたびに、low を割っていれば
  回収する (vm::balance: kswapd の役。何も空かないのが 16 回つづいたら 1 秒に 10 回)。前は RAM によらず 4 MiB を割ると
  16 MiB まで回収していた。小さい機械で、捨てられないものが多いと、そこまでは空かず、動いているプログラムのページまで毎回
  みな捨てて、読みなおしつづけた (160 MB で 1 秒に 14000 回、100 から 290 MB の読み)
- ユーザーのページは、min を割っていれば取らない (PageTable::alloc_page)。のこりは、カーネルがディスクやページ表に使う。
  回収しても 1 枚も空かなければ、くりかえさずにもどって、フォルトの外で眠って待つ。大きなロックを持ったままくりかえしても、
  書き出しも進まず、だれも返せない: 前は 16 回くりかえし、そのたびにキャッシュを何周もみな見て、空けられるもののない機械では、
  だれもが何秒も待った
- 1 回の回収で数枚しか空かないときは、1 回ごとに、ページ表から手をはなして、ほかの人にゆずる (Sleepy::again、proc::give_way。フォルトと
  free_room)。前は、足りるまで大きなロックを持ったままくりかえした: 1 ms ずつ眠るだけの人が、1.4 秒待つことがあった (いまは
  0.4 秒まで。test/usbfreeze.py の silent。QEMU の TCG)
- 捨てる係 (Cache::evict_within) は、写されているページを、ブロックの表を引かずに後ろへ回す
- 1 回の回収で見る数は、空けたい数の何倍かまで (ページキャッシュの表は、前にやめたところの続きから: shrink_cache_look)。前は、写しを
  外したあとで、どのページだったかを表と列のはじめからさがした。32 MB までの入れもので 40 MB のファイルを写してくり返しさわると、
  32 枚空けるたびに 8000 枚をめぐり、列で先に見つかる、先読みしたばかりのページから捨てて、ファイルの 2.8 倍を読みなおした。いまは
  0.94 倍で、1 周 2.9 秒 → 0.32 秒 (手本の Linux 7.4 は 1.25 倍と 2.0 秒。QEMU の TCG。test/workingset.c)
- 捨てる順の列は、ページごとの前と次の番号でつなぐ (pagelist.rs。Linux の struct page の lru と、入れものごとの lruvec): 足すのも
  外すのも、うしろへ回すのも 1 枚ぶんだけ。前は、外したものの札が列に残って、たまるとまとめて片づけた: 入れものの中で 700 MB を読んで
  捨てるたびに、大きなロックを 0.2 秒持ち、ほかの人が待った (いまは箱なしと同じ、いちばん長くて 47 ms。QEMU の TCG)
- ファイルを読み書きする前とフォルトのはじめに、使うぶんの空きを作る (vm::free_room: 何も借りていないところ)。回収しても
  空かず、書いていないもの (Dirty) があれば書き出しを待ち、5 秒たっても min まで空かなければ殺す (oom::relieve)。前は、ページが
  取れないと `read` が途中で終わることがあった
- 捨てる順: だれも写していないもの、写しているが触れていないもの、スワップ。殺す前には、写しているページをみな見る
  (PageTable::reclaim_file_all)。先読みしたばかりのものは 1 度見のがす (extfs の AHEAD)
- 使っているファイルのページがみなは入らず、ページは取れるときは、読みなおしつづける (Linux の既定と同じ)
- スワップの読み書きも、大きなロックを放して、眠って待つ (kernel/src/swap.rs。Linux の swap cache と kswapd と同じ形):
  - 追い出すページは、PTE を外したら置き場 (CACHE) に置き、カーネルのスレッド kswapd0 が、つづいたスロットを 256 ページまで
    まとめて書く。並べて受けとれるディスク (NVMe、SATA、virtio) なら、8 人までで並べて (block::lanes)。書いているあいだに
    触れた人は、置き場のページをそのまま写す。いちどに待つのは 4 MiB まで
  - 読むのは、フォルトの前に (PageTable::read_first)、まわりのページといっしょに。その数は、スレッドごとに、先読みしたものが
    使われた数で決める (swap.rs の window。Linux の swapin_nr_pages): 続けて触れば 8 つ (vm.page-cluster) まで、飛び飛びなら
    1 つだけ。前は、いつも 8 つだった: 書きに 1 回 3 ms かかるディスク (test/widewrite.py swap) で、48 MiB の入れものの中の
    8 人が 192 MiB に飛び飛びに書くと、読むページは 1 回に 15 万から 18 万が 4 万 8 千に (いる数だけ)、時間は 39 と 34 秒が
    27 と 28 秒に (並べて書くのもいれて)。/proc/vmstat の swap_ra と swap_ra_hit に、先読みした数と使われた数
  - 足りないときに待つ人は、書き終わるのを待つ (vm::swap_wait)。もっと追い出したり、だれかを殺したりする前に
  - フォルトは、ページが取れなければ、ページ表から手をはなして、外で待ってやりなおす (fault_page_awake)。カーネルがユーザーの
    メモリに触れるときも。前は、その場で 1 ページずつ書いた (push_now): 遅い USB のディスクの上のスワップでは、60 秒のうち 40 秒、
    どの CPU もカーネルに入れず、ディスクにさわらない人も 10 秒待った。いまは 35 ms まで (test/usbfreeze.py の swap)。その場で
    書くのは、ほかの人のメモリに触れるときと fork のとちゅうだけ
  - swapoff は、すこしずつ、続いたところをまとめて読み戻す。入りきらなければ、だれかを殺す前にやめて ENOMEM (Linux の
    oom_origin と同じ考え)
  - 前は、ロックを持ったまま 1 ページずつ待った: RAM 512 MB にスワップ 300 MB で、大きなプロセスと 8 人の仕事をのせると、
    50 ms 眠るだけの人が 3.5 秒待ち、`true` を起こすのに 12.6 秒。いまは 0.15 秒と 1.6 秒 (QEMU の TCG)
- たしかめ: test/thrash.py (水位、捨てる順、OOM) と、test/dropcache.py を小さいメモリで。test/memstorm.py (待ちの長さ。スワップの
  あるときと、ないとき)、test/memstorm.py swap (もどった中身。fork した子、スレッド、swapoff もいっしょに)

`fail ... page` なら困ったものだけを
殺す。test/bigmap.c (RAM の 1.5 倍のファイルを写して読む) と test/oomfault.c は、時間がかかるので ctests には入れない。
終わるプロセスのスワップのスロットは、葉の表ごとに 1 度だけ大きなロックを取って返す (free_level。スロットごとに取ると、
ほかの CPU のフォルトと順番を待ちあって、スワップに 1 GiB 出した hog の片づけだけで 15 分かかった。いまは oomfault ぜんぶで 4 分)。

## 眠りと起こし (futex、パイプ、AF_UNIX)

### 眠っているものの並び

Linux のように並びを持つ: chan のハッシュごとの眠っているものの並び (wait queue、1024 こ)、期限つきの並び、走れるものの
並び (runqueue)。Proc の添字でつなぐので heap を使わない。眠るときに自分を入れ、起きて走りだしたときに自分で出る (起こ
し方がいくつもあるので、起こす側は出さない。残った起こされたものは state でとばす)。Runnable にするのは make_runnable
だけ。起こしたものにゆずらせる相手は CPU ごとのいま走らせているもの (ON_CPU) から。のこりの重さは、ほかの CPU を起こす
IPI (TCG で重い)。

poll、select、epoll (知らせのないものを見張るとき) で待つ人は、chan の並びでなく、見張っているものの印からさがす (proc::POLLING:
(印, スロット) の BTreeSet。Linux は見張られるものごとの wait queue)。前は 1 本の並びで、だれかがパイプやソケットに書くたびに、機械じゅうの poll
で待つ人をみな見た。見て回るとちゅうで大きなロックを放す人 (たくさんの fd、FUSE に聞くとき) も、先にここへ入るので、そのあいだの知らせを
なくさない (test/fusepoll.c)。

### たくさんのプロセスがいるとき

生きている Proc をみな見て回る (proc::live) のは、答えがみなにかかるもの (/proc の一覧、ps) だけにする。スレッドグループ (group)、プロセス
グループ (pgrp)、cgroup (in_cgroup) は、それぞれハッシュごとの並びを持つ (Linux の thread_head、struct pid の tasks、css_set の tasks)。cgroup の
pids の数も、足し引きで持つ (recount)。眠っているだけの 4000 プロセスがいるとき (かっこの中は、いないとき) の、1 回の µs:

| | 前 | いま | |
| --- | --- | --- | --- |
| パイプを作って 1 バイト往復 | 113 | 1.0 | (1.0) |
| TCP の接続と切断 (lo) | 346 | 4.5 | (4.3) |
| fork、exit、wait | 274 | 80 | (30) |
| /proc/self/stat を読む | 134 | 4.7 | (4.6) |
| getrusage と times | 27 | 0.6 | (0.6) |
| cgroup を移る子 | 886 | 43 | (40) |
| cgroup.procs を読む | 73 | 2.0 | (2.0) |
| tmpfs のマウントと umount | 16000 | 10 | (10) |
| 写しているファイルの穴あけ | 5100 | 25 | (18) |
| 写しているファイルの fdatasync | 5400 | 150 | (190) |

ファイルのロックを待つ人は、ファイルごとの場所で眠り (locks.rs の chan)、持ち主ごとに持つロックの索引がある (OWNED)。前は、みなが 1 つの場所で眠り、だれかが
何かのロックを外すたびに、機械じゅうの待つ人が起きて見なおした: ほかのファイルを 600 人が待っていると、fcntl も flock も 1 回 3500〜4000 µs (いまは 0.7 µs)。
test/lockcrowd.c

ファイルを切る、書き出すときに、写している人をさがすのは、索引で (mappers.rs。Linux の i_mmap のかわり): アドレス空間ごとに、写したファイルの印を 256
ビット持って、1 列に並べる。印のないものは見ない。Linux は写した領域をファイルごとの木に入れるので、mmap と fork のたびに手間がかかる。印なら、はじめて
写すファイルのときに 2 ビット立てるだけで、fork は 32 バイトを写すだけ。前は、眠っているだけの 3000 プロセスが 100 こずつ領域を持っていると、だれが
した fsync も穴あけも、1 回 5 ms、大きなロックの中で、みなの領域を見た (上の表の終わりの 2 行)。

umount は、マウントを使っている数 (mntuse.rs。Linux の mnt_count) が 0 かを見るだけ。開いたもの、cwd、根、写したもの、動かしているプログラムのところ
(home::Spot) が、作るときに足し、手放すときに引く。数はマウントの番号で引く表に置き、大きなロックなしの open や close も 1 つの足し算ですむ。前は、umount の
たびに、みなの開いているものと写しているものを見て、使っている人をさがしていた: 3000 プロセスが 50 こずつ開いて 100 こずつ写していると、1 回 19 ms、マウントの
namespace が 1 つなくなるのにも 19 ms、大きなロックの中 (いまは、どちらも 0.01 ms より下)。test/mntcount.c (数えもれと数えすぎがないか)

ディレクトリの名前を変えるのは、変えたことを控えるだけ (doc/fs.md の「名前を変えたとき」)。前は、みなの開いているものと写しているものの名前を見て直した:
3000 プロセスが 50 こずつ開いて 100 こずつ写していると、1 回 7〜12 ms。rmdir は、そこを cwd にしている人をさがさない (inode ごとに数えておく): 80 µs。

どれも大きなロックの中なので、眠っている人が多い機械では、みなが遅くなっていた。test/crowd.c

### たくさん写しているファイルを切る (cuts.rs)

切りつめと穴あけは、なくなるページを、写しているすべてのアドレス空間から外す (Linux の unmap_mapping_range)。前は、大きなロックを持ったまま
一息にしていた: 写しの数 × ページの数だけかかるので、256 KiB のファイルを 8000 回写しておいて穴をあけると、機械じゅうが 8 ms 止まった (ページ
表のメモリの分だけ、いくらでものびる)。いまは、ファイルシステムが切る前に、4096 ページほどずつ、ゆずりながら外す: ほかの人の待ちは 0.4 ms。

外しているあいだに、見おわったところへページがもどらないように、同じところに触った人と、PTE を写す・動かす人 (fork、mremap) は、終わるまで眠って
待つ (Linux の invalidate_lock)。待てない人と、1 秒待っても終わらないときは、印 (again) をつけて進み、ファイルシステムが切るときに、前のように
みなを見る。test/cutmap.c (待たせるところを外すと、1 度めで前の中身が見える)。

### 共有の写しと fsync (vm::WROTE)

共有で写して書いたページには印があり、fsync がファイルシステムに渡す。前は、だれのどのファイルの fsync でも、書いたものをさがして、機械じゅうの
写しの表をみな見た。いまは、印のあるものの鍵だけの索引 (Linux の xarray の PAGECACHE_TAG_DIRTY) を見て、写しの PTE も、書いたページのところだけを
見る。たくさん書いてあれば、2048 ページごとに、写しがたくさんあれば 4096 か所ごとに、ゆずる。書いた印をもどしてから、ファイルシステムに渡しおわるまでは、
べつの印 (cuts.rs の write) があり、そのあいだに来たほかの人の fsync は待つ (Linux の filemap_fdatawait)。1 人が 512 MiB を共有で写しているときの、大きなロックを持ちつづけた時間:

| | 前 | いま |
| --- | --- | --- |
| なにも書いていないときの fsync | 2.4 ms | 0.03 ms |
| 1 ページ書いて fsync | 4.7 ms | 0.3 ms |
| 512 MiB みな書いて fsync | 17 ms | 1.4 ms |

眠っている CPU を起こす割り込みは、1 度の眠りに 1 つだけ: 送る人が、眠りの印 (smp::IDLE) をその場で外す (Linux は
TIF_NEED_RESCHED)。カーネルが割り込みを受けるところ (proc::open_air) では、1 つ受けたら、のこりがあっても先へ進む
(TrapFrame::mask_irqs)。前は、起きてくるまで何度でも送ったので、ソケットで起こしあう 2 組が、番号の若い CPU (cpu0: タイマもネットも
ここ) を割り込みの中に閉じこめた: cpu0 でしか走れないスレッドは、99% の時間走れない (いちばん長くて 0.6 秒)。直して 0%。となりの人の
200 µs の眠りののびは 9.9 → 0.4 ms。test/wakestorm.c

順番を使いきって列にもどる人がいて、その人の行ける CPU が眠っていれば、それも起こす (proc::yield_now。Linux は tick の
nohz_balancer_kick)。前は、1 つの CPU に固定した 3 人とならんだ、どこでも走れる 1 人が、となりの CPU が眠っているのに、だれかがそこを
起こすまでならびつづけることがあった (取り分 26%)。test/fair.c

走っている CPU にゆずらせる印 (proc::resched) も、もうついていれば割り込みを送らない (Linux の resched_curr)。印は、ユーザーへ戻る
どの道でも見る。大きなロックなしの速い write などで起こしたもの (smp::defer_wake) は、ロックを放すときに起こし、ユーザーへ戻るときの
見なおしのあとなので、自分に割り込みを送って見る。前は、同じ CPU で眠っている人をパイプで起こして計算をつづけると、起こされた人は
つぎの tick まで待った (まんなかで 4 ms、いまは 25 us)。test/wakehere.c

ディスクを待つ眠り (ps の `D`): キャッシュにない ext4 のファイルを読むときは、大きなロックを放してディスクの終わりを
眠って待つ。その眠りはシグナルで起きない (proc::sleep_nointr。Linux の TASK_UNINTERRUPTIBLE): シグナルで起きると、大
きなロックを持ったまま回りつづけ、終わりを受ける割り込みも大きなロックを待つので、機械ごと止まる。シグナルはシステム
コールから戻るときに受ける。test/vm-check.sh の `disk-read-signal`。

ext4 の操作の中は大きなロックでひとつづきにしてあるので、とちゅうで眠れるのは読むだけの道 (proc::io_sleepable) だけ。
ほかは、ディスクを待つ前に全部ほどく:

- **たどる・引く** (vfs の walk、resolve、readlink): proc::io_restart の中で動かす。キャッシュにないブロックは読まずに
  書きとめて (io_want) しくじり、何も持たないところまでもどってから眠って読み、頭からやりなおす
- **書きかえるもの** (作る、消す、名前を変える、chmod、書く、切りつめる、fallocate、拡張属性): はじめに Inode::ready で、
  要るブロック (入る場所、inode とビットマップ、書きかけのブロック、拡張属性のブロック) を同じやりかたで読んでおく。許しを見るより前 (見てから眠る
  と、そのあいだに変わる)。ビットマップは、とるとき (alloc_block_run_once) と同じ順にさがして、見るものをみな
  (ready_bitmap)。それでもないもの (読んでから使うまでに捨てられた) は、前のように回って待つ: ディスクがだまると、その
  時間切れまで、ほかのプロセスもみな止まる (test/deadusb.py の files と test/usbfreeze.py が見はる)
- **読んでから使うまで、大きなロックを放さない**: 放すと、そのあいだにキャッシュが捨てられる (メモリが足りないとき、drop_caches)。
  2 つ読むもの (rename、link) は、1 度も放さずに読みおわるまでくり返す (proc::ready_together。放したかは smp::turn)。とちゅうで
  放すもの (切りつめる、fallocate) は、そのあいだにだれかが持っていれば、もう 1 度読む (ExtInode::warm と still_warm)。大きなロックなしの作る・消すが、作る inode を
  変えたときは、読まずに使える inode をえらぶ (near_inode)。test/heldread.c は、キャッシュを捨てつづける人のとなりで、ファイルの
  操作を 40 ほどして、持ったまま待った数が 0 のままかを見る: 前は 5 秒に 1500 回 (ほとんどは下の msync)
- **msync** (MS_SYNC) は fsync と同じ道で書く (vfs::sync_wait)。前は、ext4 のぜんぶの書き残しを、大きなロックを持ったまま書いていた:
  1 秒に 3 MB 書けるディスクで 4 MiB ずつ msync すると、機械じゅうが 1.3 秒止まった (いまは 0.06 秒: test/slowdisk.py msync)。
  コミットがないときに、ディスクの書きこみのキャッシュを出していないこともあった
- **書きなおして閉じたファイル** の中身は、次のコミットより先に書く (auto_da_alloc) ので、だれかが大きなファイルを書きなおしつづけると、
  ほかの人の小さな fsync が、たまったぶん (50 MB/s のディスクで 60 MB) をみな待った。Linux は、閉じるときに出し (filemap_flush)、
  ディスクの列がいっぱいなら、閉じる人が待つ (blk-wbt)。いまは、さいきん fsync をした人がいれば、たまりが 0.1 秒ぶんをこえたとき、
  閉じた人 (と、rename でかぶせた人) がそこで書く (extlate.rs の write_closed_data)。fsync の待ちは平均 / 最長で、書きなおす人が 1 人なら
  2.1 / 3.4 秒 → 0.11 / 0.34 秒 (Linux 7.4 は 0.47 / 0.96 秒)、4 人なら 2.8 / 12.3 秒 → 0.27 / 1.1 秒 (Linux は 2.4 / 5.1 秒)。
  だれも fsync をしていなければ、前と同じく、待たずにためる: test/slowdisk.py again
- **大きなディレクトリの rename と rmdir** は、中をみな読まない: ほかのディレクトリへ動かすときに書きかえる .. は、はじめのブロックだけ
  (set_dotdot)、空でないディレクトリの rmdir (パッケージを消すと、/usr/bin などにいつもする) は、はじめの名前まで (is_empty_dir)。
  前はどちらも名前をみな読んでいて、6000 個で 8 ms と 15 ms、大きなロックを持ったままだった (いまは 0.7 ms と 0.2 ms。TCG)
- **フォルト**: ページ表を変えている途中では眠れないので、写したファイルのページ、穴に書くときのブロックをとるのに読むもの、
  スワップのページは、フォルトの外で眠って読んでから、領域をさがすところからやりなおす (PageTable::read_first、vm::Sleepy)。
  読んだページは、フォルトが終わるまで持っている (メモリが足りないと、読んだそばから捨てられる)。カーネルの中からのフォルト
  (with_page、populate) も同じ
- **まるごとメモリにあるもの** (グループの表、スーパーブロック) は、キャッシュになければ、読まずにメモリのものから書く
  (whole_block)。書き出し (flush) は、はじめに、スーパーブロックのあるブロックと、書き残しのあるファイルの extent の葉だけ
  を眠って読む (ready_flush)
- **MAP_SHARED で書いたページ**を書きもどすときは、要るブロックを読んでから、書いた印を消す (vm::ready_dirty)。消してから
  眠ると、そのあいだのほかの人の fsync が、まだ書いていないページを、もう書いたと思って帰る
- **眠って読んだものは捨てない**: 読むあいだにだれかが書いたら (wgen)、やりなおすが、読んだブロックはキャッシュに入れる
  (Cache::reading: 読むあいだに表から外れたブロックだけ捨てる)。捨てると、書きつづける人がいるあいだ読みが進まない
- inode 表は、となりの 32 ブロックまでいっしょに読む (Linux の inode_readahead_blks)。新しい inode の入るブロックが、ほか
  にだれもいなければ、読まずに 0 から (Linux の __ext4_get_inode_loc)

眠らずに待った数と、そのいちばん長いものは、/proc/bkl の「ディスクを眠らずに待った」と /proc/ai/bkl の disk_held。0 か、短い
のがふつう: 長ければ、そのあいだ、どの CPU もカーネルに入れなかった (画面も音もネットも止まって見える)。ディスクが 6 秒だまると、
前は、足りなくて捨てられた inode やビットマップを読むフォルト、open、書きこみ、exec が、機械をまるごとそのあいだ止めた。

### futex の待ちの行列

Linux と同じ形: 待つもの (futex_q) は slab に置き、key のハッシュの 256 の箱 (futex_hash_bucket) に来た順につなぐ (箱
にはちがう key もまざるので key で選ぶ。REQUEUE はつなぎかえるだけ)。スレッドは Proc の表の場所ごとの chan で眠り、起
こされた印も場所ごとの表に (futex_waitv の番号)。起こすときは行列から出したそのスレッドを起こす。PRIVATE の futex で、
値がもう待つ値でない FUTEX_WAIT (EAGAIN) と、だれも待っていない FUTEX_WAKE (key のハッシュごとの待つ人の数
futex::sleepers が 0: 待つ側は数を増やしてから値を読む) は、大きなロックなしで答える。眠る・起こすのは大きなロックの中
で、Firefox (4 CPU) で 1 回 37 µs ほど (ほとんど IPI)。test/futexrace.c (いくつもの CPU で。起こしが消えれば alarm で
失敗)。

### robust futex

pthread の robust mutex (持ったまま死んだスレッドがいても、次に取ったものが EOWNERDEAD を受ける) のために、glibc は
set_robust_list に list の頭を渡す。aios は Linux 7.4 の kernel/futex/core.c と同じ: Proc の robust_list に頭を覚え
(syscall::fast で)、スレッドが終わるとき (clear_child_tid より先) と exec のときに list をたどり
(futex::exit_robust_list。2048 で止める)、自分の tid の入った語に FUTEX_OWNER_DIED をつけて (FUTEX_WAITERS はのこす)、
PI でなく待っているものがあれば 1 つ起こす (共有の key で: glibc の robust mutex は FUTEX_PRIVATE_FLAG なしで待つ)。
fork の子は 0 から。get_robust_list は自分のものと ptrace で読めるものだけ。test/robust.c は Linux 7.4-rc1 と 1 バイト
もちがわない。

取りかけの語 (list_op_pending) は、持ち主がいないか、ほかの人のもので WAITERS の印がなければ、つぎを 1 つ起こす: 起こされた
ものが、取るか印をつける前に死ぬと、のこりが眠ったままになる (Linux と同じ)。

放すときは、語を放してから list_op_pending を消すまでに殺されると、カーネルが、もうほかのものになったかもしれないメモリを
書きかえうる。Linux 7.4 からのものは、その 2 つをまとめてする:

- FUTEX_ROBUST_UNLOCK (512。WAKE、WAKE_BITSET、UNLOCK_PI に。ほかは ENOSYS): 語を 0 にして、uaddr2 の番地に 0 を書いてから
  起こす。FUTEX_ROBUST_LIST32 (1024) なら番地は 4 バイト。書けなければ EFAULT (放したまま、起こさない)
- vDSO の __vdso_futex_robust_list64_try_unlock と 32 (x86_64 だけ: Linux 7.4 の arm64 にもない): 待つものがいなければ、
  カーネルに入らずに。語を放してから印を消すまでの 2 命令に割り込みやフォルトが当たれば、カーネルがかわりに消す
  (futex::fixup_unlock: ユーザーから例外で入ったとき、番地が vDSO の中なら)
- test/robustunlock.c は Linux 7.4 (arm64) と同じ

### パイプと AF_UNIX

- パイプの眠らずにすむ read / write は大きなロックなしで (Pipe::fast_rw と PipeCell)。O_NONBLOCK で空のパイプを読むも
  の (イベントループの起こしの印) も、EAGAIN (書き手がいなければ 0) を返すだけなのでロックなしで
- AF_UNIX のソケットは Arc<UnixCell> (自分のスピンロック。同じソケットを同時に 2 度借りない)。つないだ SOCK_STREAM
  の、fd も資格情報も MSG_OOB もないバイトの read / write は速い道で (unix::fast_rw): 書く人は自分の wmem を先に足して
  相手の行列に入れ、読む人は自分の行列から写して送り手の wmem を返す。ロックはいつも 1 つずつ。眠る人、poll で見ている
  人 (file::PollWatch)、epoll に入れたもの (mark_epolled) があれば、起こしは smp::defer_wake で。fd のないメッセージは
  落ちるときに INFLIGHT (gc の数) にさわらない。読んだメッセージを落とすのは相手のものだけなので、送り手の最後の参照に
  はならない
- test/unixrace.c (別の CPU で眠ったり起きたりするとき、起こしそこねず中身がそろうか。Linux でも通る)

## 本物のしごとでくらべる

同じ VM (QEMU の cortex-a72、4 CPU、ext4) で、同じ静的な道具を aios と Linux で動かす。

### 本物のビルド (zig cc)

test/zbench.c: zig 0.17 の zig cc で test/*.c の 112 こを -c でコンパイル (102 こ通り、10 こは musl にないヘッダでどち
らも通らない)。

| | 1 つずつ | 4 つずつ | 伸び | 4 つのときの user / system / idle (CPU 秒) |
|---|---|---|---|---|
| Linux 7.4-rc2 | 215.3 秒 | 63.7 秒 | 3.38 倍 | 156 / 42 / 57 |
| aios | 146〜156 秒 | 48〜52 秒 | 3.25 倍 | 148 / 6.9 / 53 |

aios のほうが 1.3 倍ほど速く、カーネルにいる時間は Linux の 1/6。休んでいるのは、終わりのほうで動いているコンパイルが
減るところ (大きなロックを待ったのは 4%、ext4 のロックはほぼ 0)。並べるのは xargs -P (uutils の findutils の xargs は
-P をしなかったので、pkg/rust/findutils の xargs-max-procs.patch で GNU と同じく並べる)。

### ふだんのしごと

test/workload.sh: zig 0.17 の tarball (2 万のファイル) を展開して、find、du、rg -c、cp -r、rm -r、musl と zig の std
(4 千のファイル) の git、zig cc で musl の libc と compiler_rt を作る、37 のプログラムを make。道具はどちらも同じ静的
なもの (bsdtar、uutils の coreutils と findutils、rg、git、GNU make、zsh)。Linux は /work の ext4 (test/linux-vm.sh
exec に `LINUX_WORK_DIR`、`LINUX_WORK_SIZE=3G`、`LINUX_SMP=4`、`LINUX_CPU=cortex-a72`)。秒:

| | tar -x | find | du | rg | rg -j1 | cp -r | rm -r | git add | git status | git log | zig の libc | make -j1 / -j4 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Linux 7.4-rc2 | 28.1 | 0.71 | 0.74 | 0.96 | 2.40 | 19.9 | 7.40 | 11.0 | 0.07 | 3.89 | 336 | 69.2 / 20.7 |
| aios (2d9a29b) | 23.1 | 0.34 | 0.84 | 1.08 | 2.45 | 22.1 | 3.48 | 5.00 | 0.12 | 1.86 | 244 | 48.8 / 14.3 |

この表のあとに直したもの (同じ日に同じ VM で Linux や前のカーネルとくらべた): git status (2 度目から) 0.040 秒、du
0.56〜0.61 秒 (Linux 7.4 は 0.74)、はじめての rg 0.97〜1.01 秒 (0.96)、cp -r 3 回で 19.8 / 16.8 / 20.1 秒 (Linux
7.4-rc3 は 20.2 / 21.1 / 18.8)。ふだんのしごとで、Linux よりはっきり遅いものはない (cp -r には、ext4 のブロックの
キャッシュを RAM の半分までにしたのが効く)。

### Firefox と Blender

- Firefox (headless でページを 1 つ、4 CPU、前で動かして): 大きなロックを待った割合は 10〜11%。長く持っていた futex、
  munmap、mremap、ページフォルト、パイプの眠りと起こしは、上のそれぞれのところで軽くした
- Blender 5.3 の EEVEE を -b で (llvmpipe、neoverse-n1 の 4 CPU): 大きなロックを取った munmap と mmap は 0、ロックを待
  つ時間は 0.9%。時間のほとんどは llvmpipe がシェーダーを作って描くところ (TCG で重い)
