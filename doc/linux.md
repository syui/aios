# Linux との答えあわせ

aios は Linux と同じふるまいを手本にして、ちがいを道具で見つける。ここには、手本にする Linux、出すだけのテストをくらべる
ldiff、システムコールの並びをくらべる sysdiff とそれで合わせたふるまい、aios がえらんだちがい、手本の Linux のまちがい、
Linux よりよくする候補をまとめる。

## 手本の Linux

手本は kernel.org の Linux を arm64 で小さな設定で作り、aios と同じ QEMU の virt で起こしたもの (test/linux-vm.sh)。
いまの手本は 7.4 (最新の安定版 `latest`)。ldiff と aish の sysdiff の既定も `latest`、CI の sysdiff の答え (test/sysdiff/。
版は linux.sum) も 7.4 のもの。7.5 で足されるもののうち、いまの答えとぶつからないものは先に合わせた (下の「7.5 から」)。

- `test/linux-vm.sh version|build|run|exec|rootexec [latest|mainline|X.Y.Z|X.Y-rcN] ...`: version は kernel.org の
  latest_stable か mainline の版 (rc の tarball は git.kernel.org から、sha256 なしで HTTPS で取る)。build は版ごとに
  一度 (build/linux/VER/Image)。run は sysdiff を、exec はテストのプログラム (aarch64 の静的なもの) を nobody で、rootexec は
  root で動かす。/init は test/linux-init.c (lo も上げる)、/work は 4 KiB のブロックの ext4、/tmp は tmpfs
- 環境変数: LINUX_FILES (initramfs に足すもの)、LINUX_NET (virtio-net)、LINUX_EFI と LINUX_ACPI、LINUX_CPU (既定 max)
  と LINUX_SMP (既定 1)、LINUX_WORK_SIZE と LINUX_WORK_DIR、LINUX_QEMU_ARGS
- 設定は make tinyconfig に test/linux.config を足したもの (変えると作りなおす)。テストが使う機能が手本にないと、ENOSYS
  や EINVAL が答えにかくれて同じに見えるので、ここに足す (NET、UNIX と AF_UNIX_OOB、INET、USER_NS、CHECKPOINT_RESTORE など)

### 新しい版に移るとき

1. 前の版からの差分 (git.kernel.org の rawdiff) を、ドライバ、ほかの CPU、KVM、bpf、trace をのぞいて読み、aios に
   かかわるものを合わせる
2. `test/sysdiff-ci.sh golden VER` で CI の答えを作りなおす (版の行のほかが同じかを見る)
3. ldiff のテスト (test/*.c のうち、頭に Linux とのくらべかたがあるもの) を前と新しい版の両方 (`--linux VER`) で動かして
   くらべる。ちがったものが、その版で変わったところ
4. test/chosen.c を新しい Linux で動かし (`SAME` が出たら、えらんだちがいの表を見なおす)、test/fsbugs.c と `sysdiff -r`
   で手本のまちがいが直ったかを見る

まだ版のないもの (merge window のとちゅう) は、木を取って同じ設定 (test/linux.config) で作った Image を build/linux/NAME/ に、
設定の sha256 を config.sha256 に置けば、`--linux NAME` でくらべられる。

### 7.5 から、先に合わせたもの

7.5-rc1 はまだ出ていない (2026-12-25。merge window の木でくらべた)。

- pidfd: exe、cwd、root の fd を返す ioctl (PIDFD_GET_EXE / CWD / ROOT)、PIDFD_GETFD_NO_SHARED_FILES、process_mrelease の
  直し、ほかの pid namespace の相手の EREMOTE (doc/syscall.md の「pidfd」。`test/pidfdget.c`)
- timerfd_create の CLOCK_TAI (doc/syscall.md の「時計を合わせる」。`test/clockset.c`)
- SO_PASSCRED_THREAD と SCM_CREDENTIALS_THREAD (doc/syscall.md の「相手を pidfd で見る」。`test/credthread.c`)
- setxattrat などは、名前が空なら O_PATH の fd でも (f*xattr は EBADF のまま)。listxattrat と removexattrat も、
  AT_EMPTY_PATH で AT_FDCWD ならいまのディレクトリ (`test/whiteout.c`)
- open の O_CREAT | O_EXCL | O_DIRECTORY (doc/fs.md の「open の新しいフラグ」。`test/linux75.c`)
- 小さい直し (`test/linux75.c`): listns の spare2、mremap で伸ばすときのファイルの位置の上限、まだつけていないマウントの
  statmount、からっぽの namespace をほかから見る statmount と listmount、sched_setattr の KEEP_PARAMS でほかの決まりにする EINVAL
- 入っていない送り元を外そうとしてしくじった (EADDRNOTAVAIL) あとも、マルチキャストの組のものは届く (`test/linux75.c`)
- TCP で終わり (FIN) のあとに来たデータは受けとらない (`test/x86-net.py`。aios の smoltcp は、もとはみな受けとっていた)
- fs.pipe-max-size の 32 ビットに入らない数は EINVAL (`test/procsys.c`)。ほかのプロセスの PAGEMAP_SCAN の PM_SCAN_WP_MATCHING は
  ptrace の ATTACH ができる人だけ (EACCES)
- OOM killer と vfork の子 (doc/syscall.md の「oom_score_adj」。`test/oomshare.c`)
- /proc/pressure のしらせは、改行をつけずに書いても、終わりの 1 字を落とさない (7.4 は `some 150000 1000000` を 100000 と読む。
  doc/kernel.md の「待ちの目もり」。`test/psi.c`)
- vfat の O_TMPFILE と、それに名前をつける linkat (doc/fs.md。`test/fatfull.c` は merge window の木でも ok)
- NVMe の物理ブロックの大きさは、2 のべきでなければ、それより小さい 2 のべきに (前の aios は論理ブロックまで下げていた)

7.4 とぶつかるもの (答えが変わる) は 7.5-rc1 を手本にするときに (doc/todo.json の linux-7.5-rc1)。

### 7.4 で変わって、aios も合わせたもの

システムコールの表は 7.3 と同じ。

- close_range: `CLOSE_RANGE_EXCEPT` (8。範囲の外を閉じる) と `CLOSE_RANGE_CLOEXEC_ONLY` (16。FD_CLOEXEC のものだけ。
  CLOEXEC とはいっしょに使えない)。知らない印は EINVAL、閉じるのは大きい番号から。CLOSE_RANGE_UNSHARE は、分けている
  fd の表なら先に自分のものにする。`test/closerange.c` (22 の case)
- pread64 / pwrite64 / preadv / pwritev: しらべる順は EBADF、負の off の EINVAL、ESPIPE (7.3 までは EINVAL が先)。off の -1
  を「いまの位置」にするのは preadv2 と pwritev2 だけ
- copy_file_range: 写すものが 0 バイトなら EFBIG を見ない
- SO_PEERPIDFD (と _THREAD) の getsockopt: 入れ物が 4 より短ければ pidfd を作る前に EINVAL (相手がいなくても)。AF_INET
  では短ければ EINVAL、でなければ ENODATA。`test/peerpidfd.c`
- UDP の bind のぶつかり: どちらも SO_REUSEPORT で同じ持ち主でも、family、IPV6_V6ONLY、SO_REUSEADDR、番地 (そのもの) が
  そろったとき (udp_sk_reuseport_match) だけ「ぶつからない」で終わり、そろわなければそのソケットはとばして続ける
  (inet.rs の conflicts と reuseport_match。`test/reuseport.c`)
- Landlock の erratum 5 (`_ERRATA` は 31): REFER を「あつかわなくても止める」のは、ファイルシステムの権利をあつかう層だけ
  (`test/landlockabi.c`)。CAPABILITY_USE は capset にもかかる (sys_capset)。mmap_addr と vm_enough_memory のフックはない
- 新しい口 SO_PASSPIDFD_THREAD / SO_PEERPIDFD_THREAD、SECCOMP_FILTER_FLAG_RESTART_BEFORE_RECV、Landlock の ABI 12 も
  入れた (doc/syscall.md の pidfd、doc/security.md の seccomp と Landlock)
- ext4 と generic_perform_write の直しで、手本のまちがい zero-range-eof と efault-extend が消えた (「手本の Linux の
  まちがい」)

手本を読んでいて合わせたもの (版の変わりめではない):

- ほかのプロセスを見てよいか (`__ptrace_may_access`) は、cred.rs の ptrace_may_access 1 つで決める: ptrace、/proc/PID、
  pidfd_getfd と pidfd の ioctl、kcmp、perf、get_robust_list、setns。前はそれぞれで見ていて、ユーザー namespace と
  capability (相手の permitted が自分のものにふくまれるか) を見ないところがあった
- 壁の時計を合わせたら、その時刻で待つものを合わせなおす (doc/syscall.md の「時計を合わせる」。`test/clockset.c`)
- リースと、大きなロックなしの open がぶつかるとき (doc/fs.md の「リースと delegation」。`test/leaserace.c`)
- PTRACE_O_SUSPEND_SECCOMP (check_ptrace_options): CAP_SYS_ADMIN がいり、呼ぶほうに seccomp がかかっているか、呼ぶほうも
  SUSPEND_SECCOMP で ptrace されていれば EPERM。印をつけたあいだは seccomp を見ない (CRIU の restore)。PTRACE_SEIZE の
  知らない印は EIO (SETOPTIONS は EINVAL)。`test/ptrace3.c`
- epoll_ctl (do_epoll_ctl): EPOLLEXCLUSIVE の MOD と、EPOLLEXCLUSIVE で入れたものの MOD は EINVAL。epoll の fd を
  EPOLLEXCLUSIVE で入れるのと、EPOLLEXCLUSIVE に EPOLLIN / OUT / ERR / HUP / WAKEUP / ET のほかの印をつけるのも EINVAL。
  自分を入れるのは EINVAL。入れ子の輪 (ep_loop_check) と、深さが EP_MAX_NESTS (4) をこえるものは ELOOP。`test/epollctl.c`
- PID の namespace を Linux と同じ形に: 入れ子、1 番の守りと終わりかた、番号 (doc/syscall.md の「PID の namespace」。
  `test/pidnslife.c`)。nsfs の口の NS_GET_PARENT、NS_GET_USERNS と、番号を読みかえる 4 つの ioctl (`test/nsget.c`)

aios にないもの、作りがちがってそのままのもの: 7.4 の OPEN_TREE_DROP_MNTNS_MOUNTS、ctnetlink の CTA_FILTER_ZONE、
RTM_GETMULTICAST (PF_PACKET) と IFA_F_GLOBAL、IFLA_PACING_OFFLOAD (aios のリンクの答えは一部の属性だけ)。TCP_DEFER_ACCEPT は
0 を返すだけ。EPOLLEXCLUSIVE は待つものをみな起こす (Linux の約束も「1 つ以上」)。TCP の bind に fastreuse の近道はなく
毎回みなくらべる。Landlock の namespace の記録はない。

### 7.4 での答え

sysdiff は 7.4-rc5 で CI の 800 case が 0 differ。ldiff の 124 のテスト (ふつうの人 98、root 26) は 7.4-rc4 で、下の
「いつもちがって見えるテスト」のほかは同じ。rc5 で Linux の答えが変わった peerpidfd、reuseport、fsbugs と、epollctl、
cgroup、pids は rc5 とも同じ。test/chosen.c は、えらんだちがいがみな 7.4 でも Linux とちがう。

## ldiff (出すだけのテストの答えあわせ)

```
test/ldiff.sh [--root] [--net] [--linux VER] [--fresh] [--kernel .|FILE|COMMIT] [--linux-only | --aios-only] NAME [ARG...]
```

aish の `ldiff` も同じ (tests か name と args、root、net、linux、fresh、kernel、linux_only、aios_only)。

1. test/NAME.c を aarch64 の静的なもの (test/bin/NAME) に作る (.c のほうが新しければ)
2. 手本の Linux (`test/linux-vm.sh exec VER`。既定は latest) で nobody で動かす。答えは build/linux-answers/ にとっておき、
   プログラムと引数と版と test/linux.config が同じなら動かさない (`--fresh` で動かしなおす)
3. いま動いている aios の VM (`test/vm.py start --www test`) で ai で、Linux と同時に動かす。`--kernel` なら、そのカーネル
   (`.` は作業中のソース) を作って `-snapshot` で起こしなおしてから
4. くらべる: 同じなら `same: N lines`、ちがえば `diff -u` (- が Linux、+ が aios) と両方の終わりの番号と aios の stderr の
   終わり。出力は build/ldiff/NAME.linux と NAME.aios。終わりの番号は、同じ 0、ちがう 1、動かせない 2、Linux が何も出さない 3
5. 手本の Linux に足りない機能 (aios にはある) を知らせる (`note: the reference Linux lacks what aios has: ...`):
   test/features.c (ENOSYS か、namespace、ソケットの family、LSM、/proc と /sys: 76 こを yes / no で) を両方でくらべる。
   `LDIFF_NO_FEATURES=1` で見ない。`test/ldiff.sh features` は一覧そのものをくらべる

`--root` は Linux の rootexec と aios の `sudo -n`。`--net` は手本に virtio-net をつなぐ (10.0.2.15/24、ゲートウェイ 10.0.2.2:
aios の VM と同じ)。`--linux-only` と `--aios-only` は片方だけ。引数の `@home` は ext4 のところ (Linux は /work、aios は
ホーム)。

`test/vm.py start --kernel .|FILE|COMMIT [--snapshot] [--off NAME,...] [--www DIR]` は aish の `vm start kernel=` と同じ
作りかたと置き場 (build/aish-vm/kernels) でカーネルを作って VM を起こしなおす (aish の MCP がつながらないときも使える)。

### いつもちがって見えるテスト

Linux は nobody、aios は ai で動くので、uid や pid の番号を出すテストはそのぶんちがう。7.4 の手本でちがったのは次だけ
(ふるまいのちがいではない):

- aios だけの行を出すもの: ns、mnt、uname、userns、pathcache、dentsfast
- 回数、CPU の数、速さ、版を出すもの: openrace、cwdrace、gaterace、statc、pci、cputime、append、appendbench、trunc、chosen
- 引数なしでは手本でしくじるもの: clone3、futex、madvfree (手本は 1 CPU)、dad6 (`--net` がいる)、cpuvuln (`LINUX_CPU` がいる)
- 手本の設定にないもの: sysnos、features。affinity は手本を 4 CPU にすれば同じ (`LINUX_SMP=4 test/ldiff.sh --fresh affinity`)

## sysdiff (Linux と答えあわせ)

### しくみ (test/sysdiff.c)

種 (seed) から決まるシステムコールの並びを、はじめの木 (a、b/、b/c、d -> b) の上で動かし、答えを 1 行ずつ出す。並びは
種だけで決まるので、同じ種なら Linux でも aios でも同じ順に動き、2 つの出力の最初にちがう行がふるまいのちがいになる。答えは
アーキテクチャによらない形 (フラグは名前、stat は種類と許可とリンクの数と大きさ。ino や時刻は出さない)。手本は syzkaller
(並びの作りかた)、gVisor の syscall テスト (本物の Linux の答えを答えに)、Csmith と C-Reduce (答えくらべと縮めかた)。

op は、ファイル (open から fallocate、copy_file_range、sendfile、splice、tee まで)、readv / writev / preadv2 / pwritev2
(iovec の形と RWF_*。NOWAIT の読みは cold か warm)、mmap / munmap / msync と写しの中の読み書き (SIGBUS / SIGSEGV も答えに)、
flock と fcntl のレコードロック (取り合いが起きるように選ぶ)、プロセスとシグナル (fork する子、kill、wait4 / waitid、
SIGCHLD の扱い、setpgid。子は kN、自分は me)、AF_UNIX (いつも SOCK_NONBLOCK)、ループバックの TCP と UDP (ポートは #j や
P1、P2 と名前で。inetpair はつながった 2 つを作る。TCP はいつも TCP_NODELAY で 4096 バイトまで、MSG_MORE なし)、スレッドと
futex (fthread を待たせ、futex の op のたびにスレッドの答えと 4 つの語を出す)、拡張属性 (set / get / list / remove の
xattr と l・f・at のもの。名前空間、値と入れ物の大きさ、XATTR_CREATE / REPLACE。fd はパイプやソケットにも)、mknodat
(FIFO、ソケット、ふつうのファイル、装置 (nobody は文字の装置の 0:0 の whiteout だけ作れる)、ディレクトリ、ない種類)、
inotify (init1、add_watch (できごとの印と ONLYDIR、DONT_FOLLOW、EXCL_UNLINK、MASK_ADD、ONESHOT、MASK_CREATE)、
rm_watch、read。読んだできごとは wd、印の名前、cookie (case の中で 1 からふりなおす)、名前で出す。inotify の fd は
ほかの op にも使う)、eventfd (eventfd2 のはじめの値と EFD_SEMAPHORE、read と write の値と長さ)、timerfd (create の時計、
settime (相対と ABSTIME、くり返し、CANCEL_ON_SET。すぐ切れるものは切れるまで待つ)、gettime、read)、epoll (create1、ctl
(ADD / MOD / DEL と ET、ONESHOT、EXCLUSIVE、入れ子)、待たない pwait / pwait2 で知らせる fd と印をその順で)。eventfd と
timerfd と epoll の fd もほかの op に使い、case の 1 割はこの 3 つとパイプと poll を多くする。
FIFO を開くときは O_NONBLOCK をつける (相手を待つ open と空の FIFO の read で止まらないように。両方で同じに見る)。

答えが動く速さや動かすところによらないように:

- プロセスの op は子が落ちつくまで (/proc/PID/stat の状態が 3 回つづけて同じ) 待つ。シグナルの扱いを決めおえた印と、
  ハンドラが受けたシグナル (handled) は同期のパイプで送る。スレッドの op は、スレッドが眠るか終わるまで待つ
- case ごとに自分のセッションを作り、op は別のグループのプロセスが動かす (孤児のグループの決まりが、端末か init かに
  よらない)。自分もいるグループには止めるシグナルを送らない
- case の終わりに、のこった子をみな SIGKILL で回収し、開いている TCP は SO_LINGER 0 (RST) で閉じる (TIME_WAIT がのこると、
  あとの case が UDP の乱数の口へ TCP を bind したとき、たまたま EADDRINUSE になる)
- つながったあとの TCP_MAXSEG は 32741 からは wnd と出す (Linux の受ける窓はページのつくりしだい)。Linux の 2 回めの NOWAIT
  の読みは、先読みが終わるまで (EAGAIN のあいだ 1 秒まで) 待つ。NOWAIT の cold の 1 回めは、Linux では EAGAIN にそろえる
  (先読みの時間しだい) が、写していて DONTNEED で外れなかったページ (mincore で見る) はそのまま (どちらも読める)

```
sysdiff [-r] [-n OPS] DIR CASE...   CASE は SEED、SEED:I,J,... (その op だけ)、FROM-TO、@FILE。OPS は 200 まで
sysdiff -l                          aios がえらんだちがい (chosen) と手本の Linux のまちがい (linuxbug) の一覧
```

`-r` は手本の Linux のまちがいをたださない (ふつうの答えと同じなら、そのまちがいは出ていない)。

### aish の sysdiff

aish の `sysdiff` (aish-vm) は、手本の Linux と VM (`-snapshot`) の aios で動かし (Linux は nobody、aios の中は ai)、
ちがいを (op、Linux の答え、aios の答え) でまとめ、多いものから、同じちがいが同じ op で出るいちばん小さな並び
(`SEED:I,J,...`) に縮める。`[chosen 名前]` と `[linuxbug 名前]` のついた行は `chosen` と `linux_bugs` に、まちがいのちがい
(`differ`) とは分けて数える。結果は build/aish-vm/sysdiff/ にも残る。

- `seeds` (既定 300)、`from` (既定 1)、`ops` (既定 30、200 まで)、`shrink` (既定 12)、`kernel` (既定 `.`)
- `fs`: ホームの ext4 (既定) か `tmp` (tmpfs)。Linux も同じ種類のところで
- `base`: `latest` (既定)、`7.3.4` のような版、`mainline` や `7.4-rc5`、`host` (このマシンのカーネル)
- `linux`: ほかの Linux で作った答えのファイル (そこで `cc -O2 -o sysdiff test/sysdiff.c && ./sysdiff -n 30 DIR 1-300`)

### CI で 0 differ をたもつ (test/sysdiff-ci.sh)

CI (.github/workflows/unix.yml の VM test) でも push のたびにくらべる。答えはアーキテクチャによらないので、CI では Linux を
起こさず、手本の Linux の答えを test/sysdiff/ に置く (`test/sysdiff-ci.sh golden [latest|mainline|X.Y.Z]`。ext4 300 × 30 op、
ext4 200 × 80 op、tmpfs 300 × 30 op の 800 case)。CI は同じ case を aios の VM で動かし (2 分ほど)、case ごとに最初にちがう
行を出す。答えは作ったときの test/sysdiff.c の sha256 といっしょに置くので、作りなおし忘れると CI はくらべる前に止まる。
CI の aios は 3 つの組を 1 つの VM でつづけて動かすので、組のあいだで前の TCP の TIME_WAIT が消えるのを待つ (70 秒まで)。

### いまの答え

- 7.4-rc7: CI の 800 case が 0 differ (rc5 からの答えは sys の行のほか同じ)
- 7.4-rc5: CI の 800 case が 0 differ (ただしをしない答えも同じ: のこる 3 つの手本のまちがいはこの 800 case に出ない)
- 7.4-rc6 (eventfd、timerfd、epoll の op を足してから): ext4 の種 1〜600 (op 80) と 1〜300 (op 30)、tmpfs の種 1〜300
  (op 30)
- 7.4-rc6 (mknodat の op を足してから): ext4 と tmpfs の種 1〜200 (op 200)、ext4 の種 1〜300 (op 30) と 300001〜300400
  (op 80)
- 7.4-rc6 (拡張属性の op を足してから、mknodat の前): ext4 と tmpfs の種 1〜200 (op 200) と CI の 3 つの組
- 7.4-rc6 (拡張属性の op を足す前): ext4 の種 20001〜20300 (op 80) と 40001〜40300、50001〜50300、70001〜70300、
  80001〜80300、100001〜100300 (op 200)、120001〜120600 (op 120)、140001〜140400 (op 180)、160001〜160400 と
  180001〜180400、200001〜200400 (op 200)、tmpfs の種 30001〜30300 と 60001〜60300、90001〜90300、110001〜110300
  (op 200)、130001〜130400 (op 150)、150001〜150400 と 170001〜170400、190001〜190400、210001〜210400 (op 200)
- 7.4-rc4: ext4 の種 9001〜9300 (op 100) と 10001〜10600 (op 150)、tmpfs の種 9001〜9300 (op 100) と 10001〜10300 (op 150)
- 7.2.11 と 7.3: ext4 で 3000 の種 (80 op)、tmpfs で 1000 の種 (80 op)

### ファイルとディレクトリ

ここから下は、sysdiff で見つけて Linux に合わせたふるまい。

- rename のしらべる順は Linux 7 と同じ (`__start_renaming`): 自分の上や下への rename (EINVAL、ENOTEMPTY) が `name/` の
  ENOTDIR より先。. や .. への EBUSY は、消したディレクトリの中の名前の ENOENT より先
- 終わりが / のリンク (`d/`) の先に O_CREAT で作るのは EISDIR。読み手のいないパイプへの splice は、ファイルの終わりでも EPIPE
- tmpfs の truncate(2) で大きさが変わらないときは時刻も変わらない (ftruncate(2) と open の O_TRUNC は、大きさが 0 の
  ままでも mtime と ctime をいまに。ext4 は truncate(2) もいつも変える)。O_CREAT で作ったばかりのものは切りつめず、
  mtime と ctime は作った時刻のまま (持ち主をつけても ctime は変えない: inode_init_owner)。test/trunctime.c でたしかめる
- ディレクトリを読む位置: ext4 (dir_index) はハッシュの順で `(hash >> 1) << 32 | minor_hash` (終わりは i64::MAX)、tmpfs は
  simple_offset (3 から、新しいものから、終わりは S32_MAX。それより先への lseek の getdents64 は 0)。1 回に返すのは
  32 KiB まで (Linux は入れ物に入るだけ。長くいてもゆずれるので: ここは割り込みを止めて読む。doc/perf.md)
- ふつうのファイルの FIONREAD は、終わりより先なら負、int に入らなければ INT_MIN か INT_MAX
- パイプは 4 KiB の箱 16 こで数え、PIPE_BUF までの write は分けない (test/pipeslots.c)。pipe(2) のパイプは書いても時刻が
  変わらない (名前つきの FIFO は変わる)。tmpfs のディレクトリの大きさは 40 + 名前ごとに 20
- パイプの ino は使いまわさない (pipefs の get_next_ino と同じ)
- 名前つきのパイプ (FIFO) の fd は、そのファイルシステム (ext4、tmpfs) の inode と開いたパス (Linux の FIFO の
  file の f_inode と f_path): fstat、statx の mnt_id、fstatfs、fdinfo の ino、fchmod、fchown、futimens、拡張属性、
  /proc/PID/fd はその inode とパス。書くと mtime と ctime をいまに (fifo_pipe_write の file_update_time。読みだけの
  マウントでは変えない)、読むと atime (relatime)。inotify と fanotify に開く、書く、読む、閉じるが届く。
  test/fifoino.c が ext4 と tmpfs でたしかめる
- 開いたまま消したファイル (FIFO も) の IN_DELETE_SELF と IN_IGNORED は、消したときでなく最後に閉じたとき (Linux
  は dentry の最後の参照がなくなったとき。消したときは IN_ATTRIB)。/proc/PID/fd の readlink は「パス (deleted)」
- pipe(2) のパイプとソケットの fd の拡張属性は pipefs と sockfs の inode のもの: パイプの user.* は書くと EPERM、
  読むと ENODATA、ほかは EOPNOTSUPP で一覧は空。ソケットは user.* を持ち (持ち主だけ書ける。128 こ、値の和 128 KiB
  までで、こえると ENOSPC)、一覧の終わりに system.sockprotoname (読むとプロトコルの名前: UNIX-STREAM、UNIX、TCP、
  UDPv6 など)
- 名前のない inode の fd (inotify、fanotify、eventfd、signalfd、timerfd、epoll、pidfd ...: Linux はみな 1 つの
  anon_inode_inode か pidfs の inode): fchmod と fchown (-1, -1 でも) は EOPNOTSUPP。futimens は、いまの時刻に
  するだけなら持ち主か書けるかを先に見て (EACCES)、ほかは EOPNOTSUPP。拡張属性は許し (user.* は読むと ENODATA、
  書くと EPERM) を見てから EOPNOTSUPP で、一覧は空 (pidfd の trusted.* はプロセスごとに持つ: pidfd.rs の ATTRS。test/pidfsxattr.c は root で Linux と 30 行同じ)。
  flock と fcntl のロックはとれて、同じ 1 つの inode のものなので、ほかの種類の fd のロックともぶつかる。inotify、
  fanotify、eventfd、signalfd、timerfd、epoll の lseek はいつも 0 (noop_llseek)。splice で読み書きできない (EINVAL。
  読むほうはパイプがあくのを先に待つ)
- inotify の名前のあるものの変化 (chmod、chown、utimensat、拡張属性) は、変える前にたどったものに知らせる ("." の x を
  落として、もうたどれなくても。リンクの先のものに)。同じ inotify の fd には、入っているディレクトリ (名前つき) が先、
  そのものがあと。Linux の fsnotify_change と同じく、chown は -1, -1 で何も落とさなければ知らせない。utimensat は両方の
  時刻なら IN_ATTRIB、atime だけなら IN_ACCESS、mtime だけなら IN_MODIFY
- mknodat は種類を名前をたどる前に見る (ディレクトリは EPERM、知らない種類は EINVAL)。装置の CAP_MKNOD は、あるか
  (EEXIST) と書けるか (EACCES) のあと。文字の装置の 0:0 (overlayfs の whiteout) はだれでも作れる。mode は 16 ビット、
  dev は 32 ビットで見る (上の 32 ビットだけの dev は 0)
- ファイルからソケットや端末への sendfile は、内側のパイプ (16 ページ) に読めるだけずつ書く: 1 回めは読みはじめの
  ページの中の位置から 16 ページめの終わりまで (SEQPACKET では 1 回が 1 つのメッセージなので、送れる数が変わる)

### 読み書きのフラグ (preadv2 / pwritev2、NOWAIT)

- flags は kiocb_set_rw_flags と同じ: 知らないビットは EOPNOTSUPP、APPEND と NOAPPEND はいっしょに使えない、NOWAIT は ext4
  とパイプと /dev/null などだけ (tmpfs は EOPNOTSUPP)、ATOMIC はできない、DONTCACHE は ext4 だけ、ext4 のバッファ書きは
  NOWAIT ではできない
- NOWAIT の読みでディスクを待つなら EAGAIN で、読もうとした範囲 (128 KiB まで) をみな読んでおく (未初期化の extent や穴も)
- 一度読んだ穴はおぼえておき (Linux のページキャッシュの 0 のページ)、あとの NOWAIT の読みは待たない
- RWF_DONTCACHE は読んだブロックも書いたページも (だれも写していなければ) 残さない。fadvise の DONTNEED は、まるごと入る
  ページだけ外す
- パイプの readv は取り出す前に入れ物をたしかめる。読み手のいないパイプへの writev は、さわれない入れ物でも EPIPE が先。
  EFAULT の write でも setuid と setgid は落とす (file_modified は写す前)
- 1 つの入れ物の途中からさわれないとき、ふつうのファイルの読み書きは、さわれるところまでをしてその数を返し、位置もその分だけ
  進む (generic_perform_write と copy_to_iter。1 バイトもさわれなければ EFAULT)。/dev/zero、/dev/urandom、/proc の読みも。
  /dev/null への write は入れ物を見ない。/proc や /sys への write は何も書かずに EFAULT。16 MiB より大きい write のあとのほうで
  しくじったら、それまでに書けた数。`test/partbuf.c`、`test/partio.c`。パイプは、まるごとさわれる
  箱 (1 ページ) まで (anon_pipe_read と anon_pipe_write。1 箱もなければ EFAULT で、中身はそのまま)。readv と writev は下の pipe-fault
- 読み書きの長さは 1 回に 0x7ffff000 バイト (MAX_RW_COUNT) まで。ユーザーの番地をこえる長さは、写す前に EFAULT (access_ok)、
  負の長さの iovec は EINVAL。64 KiB ずつ大きなロックを放し、/dev/zero と /dev/urandom の長い読みはシグナルで、ふつうのファイルの
  長い読み書きは殺すシグナルで止まる。前は、とても長い pwrite が大きなロックを持ったまま終わらなかった (`test/fuzz.py` で見つけた)
- パイプの小包モード (O_DIRECT): pipe2 か F_SETFL で書く口につけると、write 1 回が小包 (4096 バイトまで) になり、read 1 回は 1 つ
  だけ受けて入りきらない残りを捨てる。tee と splice で写しても小包のまま。splice は小包を見ない。前は O_DIRECT をだまって
  受けとって、ふつうのパイプのままだった。pipe2 の知らないフラグは EINVAL (O_NOTIFICATION_PIPE は watch_queue がなく ENOPKG)
- パイプの writev は入れ物みなで 1 回の write (PIPE_BUF までは分かれない)。前は入れ物ごとに書いたので、ほかの人の大きなロックなしの
  write があいだに入れた。readv もみなで 1 回。とちゅうまで書いて読み手がいなくなった write は、書けた数と SIGPIPE。
  `test/pipepacket.c`
- O_DIRECT で開けるのは、中身をためるふつうのファイル (ext4、vfat、tmpfs、FUSE) とディスクだけ。ほか (ディレクトリ、FIFO、装置、
  /proc、/sys) は EINVAL (do_dentry_open: 開いたあと、O_TRUNC で切りつめる前)。F_SETFL も同じで、パイプは小包モード、
  memfd はだめ。前は open がだまって受けとっていた。/dev/full (1:7) を足した。/dev/null、zero、urandom、full の lseek は
  いつも 0。`test/devfull.c`

### 読み書きの口と eventfd、timerfd、epoll

- read / write / readv / writev / preadv2 / pwritev2 は、口 (FMODE_READ / WRITE) がなければ EBADF、f_op に読み書きが
  なければ EINVAL (FMODE_CAN_READ / CAN_WRITE: epoll は読み書きとも、timerfd、signalfd、inotify、fscontext は書くのが
  ない)。名前のない inode の fd は位置を持たない (FMODE_PREAD がない) ので、pread と preadv は ESPIPE
- read_iter や write_iter のないもの (inotify、fanotify、fscontext と、eventfd の書くほう) の readv / writev は
  do_loop_readv_writev と同じ: RWF_HIPRI のほかのフラグは EOPNOTSUPP、長さ 0 の入れ物も 1 つずつ read / write に渡す
  (inotify は長さ 0 の読みで、できごとがあれば EINVAL。eventfd は 8 バイトでない書きこみが EINVAL)
- readv と preadv は、読んだのが 0 バイトでも (入れ物の長さが 0 でも、終わりでも) IN_ACCESS を知らせる (vfs_readv は
  ret >= 0 で fsnotify_access)。read と writev は 1 バイトから
- O_PATH の fd は、epoll_ctl、epoll_pwait、inotify_add_watch、timerfd_settime / gettime でも EBADF (fdget)
- timerfd_settime は、写す (EFAULT)、flags と itimerspec (EINVAL)、fd (EBADF、timerfd でなければ EINVAL) の順
- inotify_add_watch は、知らない印か、印がひとつもない (EINVAL)、fd (EBADF)、MASK_ADD と MASK_CREATE をいっしょ
  (EINVAL)、inotify でない (EINVAL)、パスの順。できごとの印がなくても (IN_ONLYDIR などだけでも) 見張りを作る
- epoll_ctl は、写す (DEL のほか。EFAULT)、epoll の fd (EBADF)、入れる fd (EBADF)、poll できない (EPERM)、epoll でないか
  自分 (EINVAL)、EXCLUSIVE の決まり、ELOOP、op (EINVAL) の順。ADD と MOD は EPOLLERR と EPOLLHUP をいつも足す。
  ONESHOT が知らせたあとは印を EP_PRIVATE_BITS (WAKEUP、ONESHOT、ET、EXCLUSIVE) だけにする (MOD するまで知らせない)
- epoll_pwait / pwait2 は、fd (EBADF)、maxevents が 0 以下か INT_MAX / 16 より大きい (EINVAL)、epoll でない (EINVAL)
  の順。知らせる順は Linux の ready list (rdllist) と同じ: ADD と MOD で準備ができていれば終わりへ、起こされたもの
  (ep_poll_callback) は起こされた順に終わりへ (proc::poll_woken_at が起こした順を覚える)。知らせたら、ET と ONESHOT
  は外し、ほかは終わりへまわす。知らせることがなくなったものは外し、maxevents で見なかったものは先頭のまま
- epoll の ioctl は EPIOCSPARAMS と EPIOCGPARAMS (busy poll の usecs、budget、prefer) だけで、ほかは EINVAL。__pad が 0
  でない、usecs が S32_MAX より大きい、prefer が 1 より大きいと EINVAL、budget が 64 より大きいのは CAP_NET_ADMIN がいる
- sendfile の読むほうは FMODE_LSEEK (lseek があれば noop_llseek でも: eventfd など) がなければ EINVAL。長さ 0 は
  そこで 0 (読めるかは見ない)

### mmap とファイルのページ

- mmap のしらべる順: だめな fd は長さ 0 より先に EBADF (O_PATH も)、読めない fd は EACCES、ディレクトリやパイプは ENODEV。
  写したファイルの終わりより先のページは SIGBUS。msync は MS_SYNC と MS_ASYNC の両方や知らないビットは EINVAL、領域のない
  ところは ENOMEM、fsync のないもの (ソケット、/dev/fb0、音) の MS_SYNC は EINVAL
- ファイルのページは 1 枚 (kernel/src/vm.rs の頭): ファイルシステムが持っているページ (ext4 はブロックのキャッシュ、tmpfs は
  ファイルのページ。Inode::page_frame) を、read() / write()、MAP_SHARED と MAP_PRIVATE の読むだけの写し、ページキャッシュが
  みなそのまま見る (Linux のページキャッシュと同じ作り)。写しに書いたページは書き出す印をつけなおす (page_mkwrite と同じく
  はじめは更新時刻も)。write() はそのページをその場で書きかえる (vm::file_writing と file_written)
- ページで持たないファイルシステム (ブロックが 4 KiB でない ext4、vfat) の写しは、読んだ写しのページを持つ (vm.rs の own)。write は、
  共有の写しのページをその場で書きかえ (own_wrote)、私有 (MAP_PRIVATE) で写して読んだだけのページを、書く・切りつめる・穴を
  あけるのが終わったときに、どの写しからも外す (vm::own_changed。次に触れたら読みなおす。私有の写しに書いたページはそのまま):
  Linux と同じく、まだ書いていない私有の写しに write がすぐ映る。読んだのに、まだ写していなかった人は、読みなおす
  (OWN_CHANGES)。test/privwrite.c が、ext4 と tmpfs と、1 KiB のブロックの ext4 と FAT の像でたしかめる (Linux 6.18 の ext4 と
  1 KiB の ext4 でも ok)。別々のページになった共有の写しへの、メモリでの書きこみは、まだ映らない (todo の own-shared-store)
- 写しで書いたページを書き出したら (ときどきの書き出し、fsync、msync、sync)、書いていないことにもどして、どの写しも書き
  こみ禁止にする (vm::sync_shared と take_dirty: Linux の clear_page_dirty_for_io と page_mkclean)。また書けばフォルトで
  印がつき、更新時刻も進む。前は印をそのままにして、写しているあいだずっと、書き出しと fsync のたびに同じページを
  ディスクへ書きなおしていた。tmpfs (memfd、System V の共有メモリ、MAP_SHARED の無名) は書き戻すところがない
  (Inode::mapped_writeback) ので、写しの表を通さず、ファイルのページをはじめから書けるように写す (Vma::shmem)。
  test/mapclean.c (`test/ldiff.sh --root mapclean @home`) がたしかめる
- 穴の写しは vm.rs が 0 のページを持ち、ブロックをとるときファイルシステムがそれを使う (adopt_hole)。切りつめたところと穴を
  あけたところは写しから外す (drop_file_pages)。終わりの先に写しで書いたものは、伸ばすときに 0 にする (tmpfs でも)
- MAP_PRIVATE に書く (コピーオンライト) ときも、ファイルのページをとってから写す (Linux の do_cow_fault)。tmpfs は
  写しで穴のページにさわると、読むだけでも MAP_PRIVATE に書いても、そのページをファイルに作る (shmem_fault の
  SGP_CACHE: SEEK_DATA と st_blocks に見える)。read(2) と、まわりのページ (fault-around) は作らない。
  test/mmaphole.c が tmpfs と ext4 でたしかめる
- MAP_SHARED の無名と /dev/zero の写しは、名前のない tmpfs のファイル (tmpfs::shared_anon。Linux の shmem_zero_setup)。
  ページはさわったときにとり、fork した子は表を受けつがずに、さわったときに写す。前は mmap のときに全部のページを作っていた。
  tmpfs の fallocate は場所をほんとうにとる (とっただけのページは、書くまで穴に見える: tmpfs::Frame)。とれなければ、とりかけた
  ものを返して ENOSPC: PostgreSQL は /dev/shm の共有メモリをこう作り、できたと言われれば SIGBUS にならないと信じる。
  test/shmem.c がたしかめる
- ブロックのキャッシュは写されているページを捨てず、RAM の半分まで覚える (足りなくなれば vm::reclaim が捨てる)。命令
  キャッシュは実行できるように写すときにだけあわせる。動いているプログラムを書くために開く、切りつめるのは ETXTBSY
- test/mmapcoh.c が ext4 と tmpfs でたしかめる (tmpfs の「伸ばしたら 0」だけ Linux がちがう: 手本のまちがい tmpfs-extend)。
  えらんだちがい mmap-eof-zero

### プロセスとシグナル

- ゾンビは回収されるまで /proc/PID (stat は Z) にいて、kill は 0、getpgid / getsid / setpgid も見つける
- 代表スレッドが終わっても、ほかのスレッドがまだ終わっていなければ (SIGKILL のあともディスクを待っているものなど)、
  親には知らせず、wait4 / waitid でも片づけず、プロセスの pidfd も読めない (Linux の delay_group_leader と
  thread_group_exited)。最後のスレッドが終わったときに知らせる (proc::threads_alive と notify_exit)。main が pthread_exit
  した (代表だけの exit) ときも同じで、ほかのスレッドは働きつづける (proc::park: 代表はファイルとアドレス空間を放して待ち、
  /proc では Z)。終わりの値は、exit_group のものか、なければ最後に終わったスレッドの exit のもの
  (test/leaderexit.c)。待っているスレッドはファイルとアドレス空間 (GPU のメモリも) をまだ持っているので、親が終わったと
  思って次を始めないように。
  test/flushwait.py の reap がたしかめる
- プロセスあてのシグナルは、受けられるどのスレッドでも受ける: あとからマスクを外したスレッドも、sigwait と signalfd も。受けた
  スレッドが受けずに終われば、ほかのスレッドへ渡す (retarget_shared_pending。signal::retarget と claim)。sigpending は
  スレッドのものとプロセスのものの和 (test/deadleader.c)
- 待つ時間 (timespec) の負の秒や 10 億からの ns は、ppoll、pselect6、epoll_pwait2、rt_sigtimedwait、timer_settime のどれでも
  EINVAL (test/badtimeout.c)
- 親をなくした子の親は、近い subreaper か、PID の namespace の 1 番 (proc::reparent_kids。subreaper も同じ namespace のものだけ:
  test/pidnswait.c)
- 代表でないスレッドの execve は、代表の番号で動きつづける。そのスレッドの cred、ファイル、マスク、スレッドに来たシグナル、
  nice や CPU の決まり、personality、ptrace は、呼んだスレッドのものを受けつぐ (proc::Takeover)
- clone の下の 8 ビットのシグナル (exit_signal) で親に知らせる: SIGCHLD でない子は、__WCLONE か __WALL の wait でだけ待てる。0 なら
  知らせない。CLONE_PARENT は自分の兄弟を作る (init と PID の namespace の 1 番は EINVAL)。exec すると SIGCHLD にもどる
- /proc/thread-self と、ゾンビの /proc/PID のファイル (stat と status はあり、mm のいるものは空か ESRCH) も Linux と同じ
- setpgid: 負の pgid は先に EINVAL、ちがうセッションの子は EPERM、exec したあとの子は EACCES、ほかのセッションの
  グループへは EPERM
- wait4 / waitid の知らない options は EINVAL (waitid の負の P_PGID も)。WSTOPPED / WCONTINUED だけで待つときはゾンビを相手
  にしない。待てる子が何人もいれば古い子から
- kill は相手 (ESRCH) が先で、それからシグナルの番号 (EINVAL)。tkill / tgkill の 0 以下の番号は EINVAL
- 送ってよい相手は、uid が合うもの、CAP_KILL のほか、自分のプロセスのスレッドと、SIGCONT なら同じセッション
- sigaltstack: 知らない flags は EINVAL、MINSIGSTKSZ (x86_64 2048、aarch64 5120) より小さければ ENOMEM、使っているあいだは
  EPERM。SS_AUTODISARM はハンドラに入るときに外し、戻るときに uc_stack から戻す (sigreturn はいつも uc_stack を使う)。x86_64
  では、別のスタックからあふれるハンドラは積まずに SIGSEGV (test/altstack.c)
- #! の行は 256 バイトまで。改行がなくても、名前が途中で切れていなければ動く (引数は切れてよい)。名前と引数は NUL でも
  終わる (test/procargs.c)
- 孤児のプロセスグループには、SIGTSTP / SIGTTIN / SIGTTOU の止める既定の動作をしない (SIGSTOP は止める)
- 止まっているあいだにハンドラのあるシグナルと SIGKILL が来たら、ハンドラは呼ばずに終わる (get_signal は
  SIGNAL_GROUP_EXIT を先に見る)
- PID の namespace の 1 番 (SIGNAL_UNKILLABLE): 受けると言っていない (SIG_DFL の) シグナルは届かない。KILL と STOP は、中から
  送られたものだけ届かない (外からと、カーネルからのものは届く)。フォールトでは終わる (force_sig_info_to_task)。
  pause と rt_sigsuspend は、ハンドラを呼ばなければやり直す (ERESTARTNOHAND)。test/pidnsinit.c
- PID の namespace の 1 番が終わったら、その中で fork と clone は ENOMEM。1 番がゾンビになるのは、中のほかのものがみな終わって
  から (zap_pid_ns_processes。proc::zap_pid_ns)。Linux は中のものが回収されるまで待つが、aios は終わるまで: 外から入ったもの
  (setns) の親がいつまでも wait しなくても、1 番の終わりは止まらない。test/deadns.c
- ユーザーに戻る前に、受けられるシグナルをみな受ける (exit_to_user_mode_loop が do_signal をくり返す): ハンドラの
  わくを重ね (番号の大きいものが先に動く)、ふつうなら終わらせるもの (SIGTERM) があればハンドラを動かさずに終わる。
  止めてためてから SIGCONT でも、マスクを外したときや sigsuspend でも (test/sigpend.c)
- test/procwait.c がじかにたしかめる (Linux と同じ答え)

### ロック (flock と fcntl のレコードロック)

kernel/src/locks.rs (Linux の fs/locks.c と同じ決まり)。POSIX のロックの持ち主はプロセス (ファイルの表)、OFD のロックは
開いたファイル。同じ持ち主どうしはぶつからず、重なるか隣りあう同じ種類はまとめ、ちがえば切り分ける。POSIX と OFD は同じ
プロセスの中でもぶつかる (F_GETLK の pid は OFD なら -1)。fd をどれか 1 つ閉じると POSIX のロックはみな外れ、OFD と flock は
最後の参照で外れる。F_SETLKW と LOCK_NB なしの flock は外れるまで眠り、POSIX どうしの行きどまりは EDEADLK (えらんだちがい
lock-deadlock と lock-clone-files)。しらべる順 (種類、範囲、口、l_pid、flock の EINVAL と EBADF) も Linux と同じ。flock は
パイプ (両方の口で 1 つ) やソケットにもかけられる。test/rlock.c が ext4 と tmpfs でたしかめる。/proc/ai/fs の locks に、
かかっているロックと待っている人の数が出る。

### AF_UNIX

kernel/src/unix.rs (Linux の af_unix.c と同じ考え):

- どのソケットも受ける行列 (skb の並び) を持つ。dgram (SOCK_RAW も) と seqpacket はメッセージの区切りを、stream は MSG_OOB の
  1 バイトと、ちがう人の資格情報をつなげない決まりを保つ。stream の MSG_OOB を長さ 0 の入れ物で受けると、そのバイトを
  なくして 1 を返す
- 送った大きさは Linux と同じ skb の truesize で数え、sndbuf をこえたら EAGAIN、4 分の 1 をこえたら POLLOUT なし。dgram は
  相手の行列が max_dgram_qlen (10) をこえたら待つ
- パスの名前は bind でソケットのファイルを作り、相手はその inode で見つける。抽象名前空間は型ごと。閉じたあとは Linux と
  同じ (読まれていないものがあれば相手に ECONNRESET)
- SCM_RIGHTS と SCM_CREDENTIALS は __scm_send と scm_recv の順と長さで。MSG_PEEK と SO_PEEK_OFF、MSG_TRUNC、MSG_WAITALL、
  SO_RCVLOWAT、SO_RCVTIMEO / SO_SNDTIMEO、SO_LINGER、SO_PEERCRED、SIOCINQ / SIOCOUTQ / SIOCATMARK も
- poll / select / epoll は、ソケットとパイプとふつうのファイルで f_op->poll と同じビット (パイプの書く口は、読み手が
  いなければ POLLERR だけ)。ソケットからパイプへの splice は sock_splice_read と同じ
- 受けとられなかった fd は、行列を捨てるときに 1 つずつ順に閉じる (put_fds。Linux の fput も、あとで順に): 口を口で送って
  つないだ長い鎖でも、カーネルのスタックを使わない。付帯データは 128 KiB まで (optmem_max: こえれば ENOBUFS)
- 送られている途中のソケットの輪は、どの fd の表からもたどれなければ片づける (えらんだちがい unix-gc-now)。輪ができるのは、
  送られている途中のソケットへソケットを送ったときだけなので、そのときに印 (CYCLIC) を立て、印がなければ閉じても見てまわらない
  (Linux の unix_graph_state と同じ考え)。前は、送られている途中のものが 1 つでもあれば、閉じるたびに大きなロックを持って
  ぜんぶのソケットを見ていた。送った人の、まだ受けとられていない fd は RLIMIT_NOFILE まで (ETOOMANYREFS)。test/unixgc.c
- MSG_OOB を読みとばしたら FIONREAD からも引く (手本のまちがい unix-oob-inq)
- test/unixsock.c が、プロセスをまたぐところ (待つ読み、fd を渡す、gc など) をたしかめる (Linux と同じ答え)

### AF_INET (TCP と UDP)

kernel/src/inet.rs (Linux の net/ipv4/ と同じ考え):

- Linux とちがう作り: ループバック (127/8、自分のアドレス、0.0.0.0) はパケットを作らず、つなぐ、送る、FIN、RST は相手の
  ソケットをじかに呼ぶ (遅らせた ACK や Nagle で待たない)。smoltcp は外 (eth0) の相手にだけ使う。表 (ポート、listen、時刻、
  fd のないもの) は端から探さないので、TIME_WAIT やつながりがいくつあっても手間は変わらない
- bind の決まりは inet_bind_conflict と udp_lib_lport_inuse。空いたポートは 32768〜60999 (TCP は bind(0) と listen が奇数、
  connect が偶数を先に: test/portparity.c)。1024 より下は root だけ
- TIME_WAIT と閉じたあとの FIN_WAIT2 は 60 秒。/proc/net/tcp と /proc/net/sockstat は Linux と同じ形 (番地の欄は root でも 0)
- 中どうしの listen の行列があふれたら SYN を落とし (外からのものは SYN cookies: doc/net.md)、つなぐほうは 1、2、4 ... 秒でやりなおす (6 回で ETIMEDOUT)
- 自分につなぐ、urgent、FIN と RST の移りかた、SO_LINGER 0、MSG_MORE と TCP_CORK、入れ物の大きさ (SO_SNDBUF 2626560、
  TCP_MAXSEG 32741 から 32768、IP_MTU 65535: Linux 7.3 で測った) も Linux と同じ。listen の前に shutdown(SHUT_WR) した口の子
  は、つながったところで FIN を送る
- 「一度つながったか」(えらんだちがい send-notconn) はソケットの印で見る (ESTABLISHED で立て、AF_UNSPEC の connect で下ろす)
- TCP の IP_MTU と IPV6_MTU は、みち (sk_dst_cache) を持つあいだ答える: connect でポートがとれたら持ち (つなぎかけ、
  ことわられたあとも)、tcp_disconnect と IPv4 の bind (__inet_bind の sk_dst_reset。IPv6 は捨てない) で捨てる。
  つなごうとしたものの listen は EINVAL (7.4 の unhashed_state) で、listen の前にポートを持っていなければとった
  ポートを返し、名前のポートは 0 (test/connfail.c)
- IP_MTU の答えはあて先へのみちの MTU: 自分あて (lo) は 65535、ほかは eth0 の 1500。UDP も bind した番地 (0.0.0.0 でも)
  にはよらない (test/connfail.c)
- O_APPEND のソケットや装置へのパイプからの splice は EINVAL (sendfile も)。ふつうのファイルへはえらんだちがい copy-append
- ソケットへの splice の SPLICE_F_MORE は MSG_MORE、ソケットの O_NONBLOCK は MSG_DONTWAIT (splice_to_socket)
- UDP: 点数での相手さがし、ICMP の port unreachable (ECONNREFUSED、IP_RECVERR と MSG_ERRQUEUE)、MSG_MORE、truesize、
  SO_PEEK_OFF、IP_PKTINFO / IP_RECVTOS / IP_RECVTTL。MSG_MORE でためているあいだは、shutdown(SHUT_WR) やたまったエラーが
  あっても足せる (はじめの skb だけ見る)。connect しなおすと、ためているものも新しい相手へ (cork.fl を書きかえる)
- TCP がデータを受けると、MSG_MORE (SPLICE_F_MORE) でためていたものを出す (tcp_data_snd_check。TCP_CORK なら出さない)
- TCP のソケットの mmap は tcp_mmap と同じ (書く・実行するは EPERM、SIGBUS)
- ping のソケット (SOCK_DGRAM の ICMP と ICMPv6) はだれでも使える (Linux は ping_group_range。aios は gid を見ない)
- test/inetsock.c が、プロセスをまたぐところ (待つ accept / read、listen があふれたときのやりなおし、RST、SIGPIPE、
  TIME_WAIT とポート、/proc/net/tcp など) をたしかめる (Linux と同じ答え)

### スレッドと futex

kernel/src/futex.rs (Linux の kernel/futex/ と同じ決まり):

- 待ち合わせの場所 (key) ごとに行列を持ち (FIFO / RR のスレッドが優先度の順に先、ほかは来た順)、起こす数はそのとおり (0 や負でも 1 つ)、bitset の重なるものだけ。key は
  3 つ: PRIVATE と自分だけの領域はアドレス空間とアドレス (PRIVATE と共有の op は会わない)、MAP_SHARED はページの物理アドレス
- REQUEUE / CMP_REQUEUE は nr_wake まで起こしてのこりを移す (答えは合計)。WAKE_OP は語を原子的に変えて、前の値をくらべた
  答えで 2 つめの語も起こす
- PI のロック: 語が 0 なら自分の番号で取り、自分のものなら EDEADLK、ほかのものなら WAITERS を立てて待つ (持ち主がいなければ
  ESRCH)。UNLOCK_PI はいちばん優先度の高いもの (同じなら前のもの) にゆずる。待たれている持ち主の優先度は上がる (doc/syscall.md の
  「実時間」)。futex_waitv はいくつもの語でまとめて待つ
- スレッドが終わるときの CLONE_CHILD_CLEARTID の起こしは共有の op で、持っていた PI のロックはゆずる。CLOCK_REALTIME の印は
  WAIT_BITSET と LOCK_PI2 だけ
- シグナルで割り込まれたら、時間のない WAIT は SA_RESTART でやり直し、時間のある WAIT はハンドラが動けば EINTR (動かなければ
  はじめの期限のまま: えらんだちがい stop-eintr)、LOCK_PI はいつもやり直す
- test/futex.c が、来た順、key、fork をまたぐ futex、時間切れ、シグナル、PI のゆずりあい、REQUEUE、futex_waitv をたしかめる
  (Linux と同じ答え)

## aios がえらんだちがい

Linux に合わせるのは最初の手本で、Linux よりよい道があれば、そちらをえらぶ。えらんだところは test/sysdiff.c の `chosen` に
名前とわけを書き (`sysdiff -l` で一覧)、Linux で動かすときは、そこだけ aios のふるまいをまねて答えにする (手本は、Linux の
答えに aios がえらんだものを足したもの)。だから aios がえらんだとおりに動かなければ、ふつうのちがいとして見つかる。それを
通った op の行の終わりには `[chosen 名前]` がつき、aish の `sysdiff` は `chosen` に、いくつの case で使ったかを、まちがいの
ちがい (`differ`) とは分けて出す。新しいちがいが見つかったら、まちがいか、もっとよい道かを決めて、よい道ならここに足す
(カーネルのソースには「aios がえらんだちがい (名前)」の印。`python3 test/kernel-json.py` が、この表と chosen と印がそろって
いるかを見る)。test/chosen.c は、表のものを 1 つずつじかにたしかめる: aios の中では aios がえらんだとおりか (vm-ctests.sh で、
CI でも)、Linux の中では Linux がまだちがうか (`test/linux-vm.sh exec latest`。Linux が aios と同じになったら `SAME` と出す
ので、表を見なおす)。

| 名前 | aios | Linux | わけ |
|---|---|---|---|
| pwrite-append | O_APPEND で開いた fd でも、pwrite64 と pwritev / pwritev2 は off に書く (pwritev2 に RWF_APPEND があれば終わりに、RWF_NOAPPEND なら Linux も off に) | off を見ずに、いつも終わりに書く | POSIX は O_APPEND が pwrite の書く場所を変えないと決めていて、Linux の pwrite(2) も BUGS にそれとちがうと書いている。終わりに足すなら write でよい |
| seek-unwritten | fallocate (場所をとる、ZERO_RANGE) でとって、まだ書いていないところ (ext4 の未初期化の extent) は、SEEK_DATA / SEEK_HOLE でいつも穴 | ext4 は、そこのページがキャッシュにあれば (一度読むと) データ、追い出されると穴 (tmpfs はいつも穴) | 答えが、読んだかどうかやメモリのぐあいで変わらない。中身はどちらも 0 なので、データとしても cp や tar が 0 を写すだけ。ロボットは Linux で、見る前に posix_fadvise(DONTNEED) でキャッシュから追い出してまねる |
| utimensat-omit | utimensat の時刻がどちらも UTIME_OMIT でも、フラグと fd とパスはほかのときと同じにしらべる (ないファイルは ENOENT、閉じた fd は EBADF)。たどれたら、何も変えずに 0 (変えないので、許可や読むだけのマウントは見ない) | パスも fd も見ずに、いつも 0 (ないファイルでも。fs/utimes.c に「パスも見ない」とある) | POSIX は、たどれないパスをエラーにすると決めている。何もしない呼び出しでも、あるはずのファイルがないことを 0 で隠さない。ロボットは Linux で、同じたどりかたの fstatat (fd なら fcntl) でまねる |
| copy-append | O_APPEND で開いたファイルへも copy_file_range と sendfile で写せる。書く位置をわたせばそこへ (pwrite-append と同じ)、わたさなければ write と同じく終わりに足し、位置は終わり + 写した分 | copy_file_range は EBADF、sendfile は EINVAL | `>>` で開いたファイルへも、read と write にもどらずにカーネルの中で写せる (cat や cp がやりなおさなくてよい)。O_APPEND は位置のない書きこみを終わりにする決まりで、写すのを止めるわけはない。splice(2) も同じ (ふつうのファイルだけ。O_APPEND のソケットや装置へは Linux と同じ EINVAL)。ロボットは Linux で、O_APPEND をはずして終わりの位置で写してまねる |
| zero-range-tmpfs | tmpfs でも fallocate の ZERO_RANGE ができる (0 にして、KEEP_SIZE でなければ大きくする。ext4 と同じ) | tmpfs (shmem) は KEEP_SIZE と PUNCH_HOLE だけで、ZERO_RANGE は EOPNOTSUPP | 使えるかがファイルシステムで変わらない。/tmp でも、穴あけと場所とりの 2 回に分けなくてよい。memfd の封は、書く封 (F_SEAL_WRITE) と大きくする封 (F_SEAL_GROW) を先に両方見る (半分だけ 0 にならない)。ロボットは Linux で、穴をあけてから場所をとってまねる |
| sendfile-self | 同じファイルの中の sendfile は copy_file_range と同じ決まり: 読みはじめたときの終わりまでを写し、読むところと書くところが重なれば EINVAL | 重なっても写す。読むのがページキャッシュのページそのもの (写しをとらない) なので、同じ回に書いたものが読みにまざり、答えが内側のくぎり (16 ページ) やページのまとまり (folio) の大きさで変わる | 答えがきちんと決まる (同じことをする copy_file_range と同じ決まり)。ロボットは Linux で、長さ 0 の sendfile でほかのしらべをしてから、長さを終わりまでに縮め、重なりを見てまねる |
| splice-snapshot | ファイルからパイプへの splice / sendfile は、そのときの中身をパイプの箱に写す。あとでファイルを書いたり切りつめたりしても、パイプの中身は変わらない | ページキャッシュのページそのものを箱に入れる (写さない)。読む前にファイルが変われば、パイプからもそれが読める。切りつめると、端のページの残りが 0 で読める | パイプに入れたものは、入れたときのもの (cat や cp が、書きかえ中のファイルのまぜこぜを送らない)。aios はもとから写す作りなので、そのぶん速くもならない。ロボットは Linux で、そのときの中身の写し (名前のないファイル) から入れてまねる |
| vmsplice-snapshot | vmsplice でパイプに入れるものは、そのときの手もとのメモリの写し。あとでそのメモリを書きかえても、パイプの中身は変わらない | ユーザーのページそのものを箱に入れる (写さない)。読む前に書きかえれば、パイプからもそれが読める (SPLICE_F_GIFT のページは読み手に移せる) | パイプに入れたものは、入れたときのもの (splice-snapshot と同じ)。aios のパイプの箱はいつもカーネルのページで、ユーザーのページを持たない。箱の数え方 (入れ物の 1 ページの中のかけらごとに 1 つ) は Linux と同じ |
| pipe-fault | パイプの readv / writev で途中の入れ物にさわれないとき、さわれる分をみな読み書きしてその数を返す (なにもできなければ EFAULT) | パイプの箱 (4 KiB) ごとに写し、途中でさわれなくなった箱は捨てる (7 バイトの writev は EFAULT、12000 バイトは 4096。readv は写した分も数えず箱に残す) | どこまでできたかがそのまま分かる。ふつうのファイルでは Linux もバイトごとなので、パイプだけ箱ごとなのは中の作りが見えているだけ |
| pipe-nowait | パイプの preadv2 / pwritev2 の RWF_NOWAIT は、そのパイプを splice や tee に使ったあとも効く | splice に使った (しくじっても) パイプの FMODE_NOWAIT を消すので、それからは EOPNOTSUPP | aios のパイプは splice でも写しを入れる (splice-snapshot) ので、読むときに待つことがない。フラグが黙って効かなくなるのは分かりにくい |
| unix-gc-now | 送られている途中の AF_UNIX のソケットの輪 (自分の fd を自分の行列に入れて閉じた、たがいの fd を持ちあって閉じた) は、fd を閉じたそのシステムコールの終わりに片づける (相手からはすぐ EOF や ECONNRESET) | ほかの AF_UNIX のソケットが閉じたとき (か、送られている途中のものが多すぎるとき) に、うしろ (kworker) で片づける。それまで輪の中のソケットは生きていて、相手からはつながったまま (読めば EAGAIN、待てばいつまでも) | 答えが、ほかのソケットが閉じたかや、うしろの仕事がいつ走ったかで変わらない。もうだれも使えないソケットに相手が待ちつづけない。ロボットは Linux で、ほかの AF_UNIX のソケットを作って閉じて片づけを起こし、終わるのを待ってまねる |
| select-ebadf | select と pselect6 で、nfds までに開いていない fd のビットがあれば、どの番号でも EBADF | fd の表の大きさ (はじめは 64、開いた数で増える) より先のビットは見ずにすてる (fd 40 は EBADF、fd 1000 は 0) | POSIX は、開いていない fd があれば EBADF と決めている。答えが fd の表の大きさ (いままでに開いた数) で変わらない。select(2) の BUGS にある。ロボットは select を使わないので test/chosen.c がたしかめる |
| lock-deadlock | fcntl のレコードロック (POSIX どうし) の行きどまりを、輪の長さによらず EDEADLK にする (待っているものの数だけたどる) | 11 たどるとやめる (MAX_DEADLK_ITERATIONS)。13 より多い持ち主の輪は見のがし、みないつまでも待つ | 行きどまりを見つけるのに、長さの決まりはいらない (待っているものは 1 つずつしか待たないので、数だけたどれば止まる)。fcntl(2) の BUGS にある。test/chosen.c が 13 のプロセスの輪でたしかめる |
| recvmmsg-timeout | recvmmsg の timeout は呼び出しの締め切り: 受けとりで眠るのはそこまで (ソケットの SO_RCVTIMEO と早いほう)。時間切れで、受けたものがあればその数、なければ EAGAIN。待つのは Linux と同じく 1 つずつ (MSG_WAITFORONE なら 2 つ目から待たない)、残りの時間を timeout に書きもどすのも同じ | datagram を受けたあとにしか timeout を見ない。vlen より少なければシグナルが来るまで待つ (timeout 0.3 秒で 1 つも来なくても) | timeout を渡すのは、そこまでで返ってほしいから。recvmmsg(2) の BUGS にある。test/chosen.c が 3 つのうち 2 つでたしかめる |
| send-notconn | 一度もつないでいない TCP (listen しているもの、connect にしくじったもの、AF_UNSPEC で切ったものも) へ send / write すると ENOTCONN (SIGPIPE はなし)。つないだあとで閉じられたものは Linux と同じ EPIPE と SIGPIPE。「一度つながったか」はソケットの印 (ESTABLISHED で立て、AF_UNSPEC の connect で下ろす) | どちらも EPIPE と SIGPIPE (sk_stream_wait_connect) | POSIX は、つながっていないソケットは ENOTCONN、もうつながっていないものは EPIPE と分けている。Linux でも AF_UNIX の stream は ENOTCONN で、TCP だけがちがう (send(2) の BUGS)。FreeBSD も ENOTCONN。つないでいないソケットに書くまちがいで、プロセスが SIGPIPE で落ちない。ロボットは Linux で、EPIPE のとき TCP_INFO の tcpi_segs_out (AF_UNSPEC で切ると 0 にもどる) が 0 なら ENOTCONN にしてまねる (ノンブロッキングの connect が RST でしくじったものは segs_out がもどらないので、CLOSE で受けた segment が RST だけのものも)。書く前からソケットにエラーが残っていた (POLLERR) ものと、inetpair と accept で作ったもの (一度つないだもの) はまねない |
| apparmor-inet | AppArmor の network_v9 の af_inet を名のり、`network inet stream ip=127.0.0.1 port=8080,` や `peer=(ip=... port=...)` の番地の決まりを効かせる (読みかたは apparmor_parser の決まりの形と Ubuntu のカーネルの af_inet.c と同じ。特権の port、deny の決まり、自分の番地の条件のない peer の決まりの 3 つは、Ubuntu の読みかたのまちがいをなおした: doc/security.md の「AppArmor」の AF_INET) | af_inet を名のらないので、apparmor_parser が ip= と port= を落として (inet, type) の決まりにする (allow は広く許し、deny は広く止める)。af_inet.c は番地を記録に書くだけ | 書いた決まりのとおりに効く (書いたよりも多く許さない、多く止めない)。パーサも Ubuntu のカーネルもこの決まりを持っていて、Linux の本体にまだ入っていないだけ。ロボットは AppArmor を見ないので、test/apparmor.c が両方でたしかめる (aios は番地の答え、Linux は広がった決まりの答えと、features に af_inet がないこと) |
| audit-field-value | audit のルールの値の決まりを見て EINVAL: LOGINUID_SET は 0 か 1、PERM は 15 まで、FILETYPE は S_IFMT のビットだけ、FIELD_COMPARE は AUDIT_MAX_FIELD_COMPARE まで、SADDR_FAM は AF_MAX より下 | 値をたしかめるところ (audit_field_valid) が、値を入れる前の f->val (0) を見るので、どれも通る。FIELD_COMPARE の知らない番号は、そのルールを合わせるたびに WARN (カーネルのスタックを kmsg に) | Linux のコードが書いてあるとおりのふるまい (値をたしかめるつもりのコードが効いていない)。root がまちがって足したルールが黙って何にも合わない (FILETYPE、PERM) か、カーネルの WARN を出しつづける (FIELD_COMPARE) のを、足すときに知らせる。test/auditrules.c が Linux ではこれをまねてくらべる |
| timerfd-cputime | timerfd_create で CPU の時計 (CLOCK_PROCESS_CPUTIME_ID、CLOCK_THREAD_CPUTIME_ID: 作ったプロセスかスレッドのもの) もとれる。その CPU 時間が期限をこえたら読める (tick の細かさ。期限とのこりはその時計の ns) | EINVAL (timerfd_create(2) の BUGS: timer_create では CPU の時計のタイマを作れるのに) | CPU を使いすぎたことを、シグナルなしで epoll などといっしょに待てる (シグナルのハンドラはライブラリの中で使いにくい)。同じ時計を timer_create と timerfd で分ける理由がない |
| recvmmsg-error | recvmmsg が 1 つ目より後でしくじったら (読めない入れ物の EFAULT など)、受けた数を返し、そのエラーはソケットのエラーとは別にとっておく: 次の受けとり (recv、recvmsg、recvmmsg、read) か SO_ERROR でかならず返して消す (それまで POLLERR)。EAGAIN はとっておかない | sk_err に書く: 次の send が持っていき (送らずにそのエラー)、ICMP のエラーが上書きし、SO_ERROR でも消えるので、受けとる側に返らないことがある (recvmmsg(2) の BUGS) | 受けとりのエラーは受けとる側に。送るほうが関係のないエラーでしくじらないように |
| stop-eintr | 待つシステムコールをハンドラなしで止めて (SIGSTOP、Ctrl-Z、strace -p) SIGCONT でつづけたら、はじめの期限のままつづける: nanosleep、clock_nanosleep (CPU の時計も)、futex、ppoll / pselect6 (poll と select)、epoll_pwait / epoll_pwait2、semop / semtimedop、rt_sigtimedwait、msgrcv / msgsnd、flock と F_SETLKW、SO_RCVTIMEO / SO_SNDTIMEO のソケット (proc::timeout_at が期限をのこし、signal.rs がやりなおす。test/stopeintr.c を ldiff で 26 の待ちをくらべる)。ハンドラが動いたときは Linux と同じ | nanosleep と futex と poll は期限をのこすが、select と ppoll と pselect6 は止まっていたぶんだけおそく、epoll_wait、semop、sigtimedwait、SO_RCVTIMEO / SO_SNDTIMEO のソケットの accept・recv・connect・send は EINTR でもどる (signal(7)、ptrace(2) の BUGS) | POSIX は止めてつづけただけで EINTR になるのをみとめていない。aish の Ctrl-Z と fg や strace -p で、EINTR を思っていないプログラムがしくじったり、待つ時間がのびたりしない |
| nft-jumps | 1 つのパケットが、1 つの基の鎖から jump と goto をたどるのは 65536 回まで。こえたら捨てる (送る人には EPERM。カーネルのログに 1 度) | 深さ (16 段) のほかに上限はなく、枝わかれが 8 つずつ 14 段なら 8 の 14 乗回たどる: パケット 1 つで CPU が戻らない (soft lockup) | まちがえて (か、作る道具のせいで) 広くわかれた決まりを入れても、機械は止まらない。ふつうの決まりは、とどかない数。test/nftdeep.c が、とどかないもの (8 つずつ 5 段) は通り、こえるもの (6 段と 14 段) は捨てるのをたしかめる |
| rlimit-cpu-raise | RLIMIT_CPU のソフトの上限をこえたら、CPU を 1 秒使うごとに SIGXCPU (SI_KERNEL)、ハードの上限で SIGKILL。上限は変えず、次に送る CPU 時間をおぼえる (posix_timers::rlimit_cpu。上限を変えたらそのソフトから) | SIGXCPU を送るたびにソフトの上限を 1 秒上げる (ハードまで)。getrlimit と /proc/PID/limits にその値が見える (getrlimit(2) の BUGS: POSIX にあわないだろう) | 上限はプログラムや aish の ulimit -t が決めた値のまま。ほかの実装もこう |
| getcwd-unreachable | chroot の外にいる (chdir せずに chroot した、failfs の根) ときの getcwd は ENOENT (sysfile::getcwd) | 本当のルートからのパスの前に "(unreachable)" をつけて返す (/ ではじまらない。getcwd(3)) | glibc と musl はそれを ENOENT にするが、システムコールをじかに呼ぶものはパスと思って使ってしまう (CVE-2018-1000001 は glibc の realpath のバッファの前を書いた)。ロボットのプログラムがパスでないものを使わない |
| nanosleep-remain | シグナルで起こされた nanosleep と clock_nanosleep (相対。CPU の時計も) の rem は、はじめに決めた期限までの差 (syscall::sys_nanosleep。渡した長さをこえない) | 期限に timer slack (ふつう 50 us、prctl PR_SET_TIMERSLACK) を足したところまでの差を返す。早く起こされると渡したより長く、シグナルがつづくと rem でやりなおすたびにのびる (nanosleep(2) の BUGS) | `while (nanosleep(&req, &req) == -1 && errno == EINTR);` のくりかえしが、シグナルが多くてもかならず終わる |
| flock-convert | flock で共有と排他を LOCK_NB で切りかえて取れなければ、もとのロックを持ったまま EWOULDBLOCK (locks::flock)。待つ切りかえは Linux と同じく外してから待つ (共有を持つふたりが同時に上げると行きどまるので) | 外してから取りなおすので、LOCK_NB で取れなければ EWOULDBLOCK で、もとのロックもなくなっている (そのすきにほかのものが取れる。flock(2)) | しくじった切りかえで、持っていたロックまでなくならない (BSD のころからのふるまいで、POSIX の決まりはない) |
| open-async | open (openat、openat2) に渡した O_ASYNC も、F_SETFL で立てたのと同じく効く: fasync のあるもの (FIFO、端末、/dev/random ...) は知らせの表に入り、F_SETOWN で持ち主をつければ SIGIO が来る (sysfile::open_async が fasync::toggle を呼ぶ) | f_flags に O_ASYNC を置くだけで f_op->fasync を呼ばない。F_GETFL には見えるが知らせは来ず、F_SETFL で O_ASYNC を立てても変わらないので、外してから立てなおすしかない (open(2) の BUGS) | open で渡したフラグが、F_GETFL に見えるのに黙って効かないのは分かりにくい |
| setfl-sync | F_SETFL で O_DSYNC と O_SYNC も変えられる: F_GETFL に出て、そのあとの write / pwrite / writev はディスクまで書いてから戻る (sysfile の F_SETFL と write_sync)。O_SYNC は O_DSYNC のビットもふくむので、F_SETFL に O_SYNC をふくめないと外れる (POSIX のとおり) | SETFL_MASK に O_DSYNC と O_SYNC がなく、黙って無視する (F_GETFL にも出ない: fcntl(2)) | POSIX では O_DSYNC と O_SYNC はファイルの状態のフラグで、F_SETFL で変えられる。黙って効かないと、同期したつもりの書きこみが同期しない |
| memcg-exact-charge | memory.current (と親の数、memory.max と memory.high のくらべ) は、使っているページの数そのもの: 触ったページを 1 枚ずつ charge し、返すと外す (memcg::charge。ページ表と tmpfs のページも)。test/memcg.c は Linux とおおまかな幅でくらべる | CPU ごとに 64 ページ (MEMCG_CHARGE_BATCH) まとめて charge して先にとっておく (per-CPU の stock) ので、memory.current は使っているより CPU ごとに 64 ページまで多く見え、とっておいたぶんで触るあいだは増えない (memory.max に近づくとまとめない) | memory.current と memory.peak が、中のプロセスが使っているページどおりになる (cgroup どうしをくらべたり、小さな memory.max を決めたりしやすい)。aios の charge はロックなしの数の足し引きなので、まとめなくても速い |
| getrusage-fields | getrusage と wait4 の ru_msgsnd と ru_msgrcv は、ソケットで送ったメッセージ (send、sendto、sendmsg と、ソケットへの write の 1 回ずつ。sendmmsg は送った数) と受けたメッセージ (1 バイト以上受けたもの。recvmmsg は受けた数)、ru_nsignals はハンドラに渡したシグナルの数 (socket::count_msgs、signal::setup_frame。スレッドごとに数え、ほかの欄と同じく終わったスレッドと回収した子の分も) | どれもいつも 0 (getrusage(2) が unmaintained とする欄。struct rusage にはある) | BSD (FreeBSD の sosend、soreceive、postsig) と同じく、プロセスがしたことが分かる。0 のままの欄は、数えていないのか、なかったのか分からない |
| panic-reboot | 起動のとき言われなければ、kernel.panic は 10 (落ちたら 10 秒で起こしなおす)、kernel.softlockup_panic は 1 (止まった CPU を見つけたら落ちたことにする。lastwords.rs)。x86_64 のチップセットの番犬 (iTCO、sp5100、ACPI の WDAT) も、カーネルが起動のときからなでる。`panic=0` と `softlockup_panic=0` で Linux と同じ | どちらも 0: 落ちたら電源を入れなおすまで止まったままで、止まった CPU は知らせるだけ (CONFIG_PANIC_TIMEOUT と CONFIG_BOOTPARAM_SOFTLOCKUP_PANIC の既定) | そばにだれもいないサーバーが、自分で戻る (サーバー用の配布はどれもこう変えている)。止まったままの機械は、LAN アダプタが PAUSE を出しつづけて、同じスイッチのほかの機械まで止めることがある。止まったカーネルは、待っても直らない |
| sendmmsg-error | sendmmsg が 1 つ目より後でしくじったら (読めない中身の EFAULT など)、送った数を返し、そのエラーはとっておく: SO_ERROR か次の送り (send、sendto、sendmsg、sendmmsg、ソケットへの write) でかならず返して消す (それまで POLLERR。file の send_err)。EAGAIN (いっぱい) と EINTR (シグナル) はとっておかない | 送った数を返し、エラーはなくす (次の send はふつうに送れ、SO_ERROR も 0: sendmmsg(2) の BUGS) | 送れなかったわけが分かる (やりなおしで同じエラーになるとはかぎらない)。recvmmsg-error と同じ考え |
| pdeathsig-thread | PR_SET_PDEATHSIG のシグナルは、親のプロセス (スレッドのみな) が終わり、みなし子をわたすときに送る (proc::reparent_kids。子は親の代表スレッドのもの)。親のほかのスレッドが終わっても送らない | 子を作った親のスレッドが終わったときに送る (親のほかのスレッドがまだ動いていて、getppid も変わらないのに: PR_SET_PDEATHSIG(2const)) | 「親が終わったら」のつもりで使われる。作ったスレッドが先に終わるだけで子が殺されない (Go の exec は、そのために LockOSThread している)。test/chosen.c が、スレッドが fork した子でたしかめる |
| mmap-eof-zero | 写しでファイルの終わりの先 (終わりのページの中) に書いたものは、書き出すとき (msync、munmap、プロセスの終わり、sync: vm::write_back) と、新しく写すとき (mmap: vm::zero_eof_tail。写しの表にそのページがあれば) に 0 にする。ファイルには書かれない (Linux と同じ) | 終わりの先に書いたものがページキャッシュに残り、閉じて munmap したあとも、あとの写し (ほかのプロセスのものも) に見える (mmap(2) の BUGS) | POSIX は、終わりのページの残りはいつも 0 で写し、終わりの先への書きこみはファイルに残らないと決めている。ほかのプロセスがいつ写しても、前の人のごみが見えない。test/chosen.c が ext4 と tmpfs で、写しているあいだのほかのプロセスの写しと munmap のあとの写しをたしかめる |
| lock-clone-files | fcntl のレコードロック (POSIX) の行きどまりは、たどる持ち主 (ファイルの表) ごとに、それを使うプロセスとスレッドがみなロックを待っているときだけ (locks::deadlock と proc::files_users)。CLONE_FILES やスレッドで表を分けあう人のうち、待っていない人がいれば、その人がロックを外せるので待つ | 持ち主 (files_struct) だけたどるので、表を分けあうほかの人が動いていても、輪に見えれば EDEADLK (fcntl(2) の BUGS) | まちがった EDEADLK は、待てば取れたロックをしくじりにする。test/chosen.c が、表を分けあう 2 つのプロセスと別のプロセスでたしかめる |
| fanotify-read-error | fanotify の read で、2 つめから先のできごとの fd を開けない (RLIMIT_NOFILE の EMFILE ほか) ときは、そのできごとをためたまま (先頭に戻す) で、写せた分の長さを返す (fanotify::read)。次の read はそのできごとから写し、またしくじればそのエラーを返す (1 つめでしくじったときは Linux と同じ: エラーを返してできごとは捨てる) | 写せた分を返し、しくじったできごとはなくなって、エラーも分からない (fanotify(7) の BUGS。Linux 7.4-rc5 で、2 つめの read が EAGAIN になるのを見た) | できごともエラーもなくさない。test/chosen.c がたしかめる |
| fanotify-fd-perm | fanotify のできごとの fd は、読む人 (read を呼んだプロセスの fsuid、組、capability) がそのファイルを event_f_flags の口 (読む、書く、読み書き) で開けるときだけ渡す (fanotify::reader_may_open)。開けなければ FAN_NOFD (FAN_REPORT_FD_ERROR なら -EACCES)。許しを待つできごと (FAN_OPEN_PERM ほか) は答える fd がいるので、開けなければ fd を開けなかったときと同じ: そのできごとは FAN_DENY で答え (開こうとしたものは EPERM)、read は EACCES | 読む人の許しを見ずに開いて渡す (fanotify(7) の BUGS。Linux 7.4-rc5 で見た) | CAP_SYS_ADMIN のまま euid を変えたプログラムに、読めないファイル (root の 0600) の fd が渡り、読めてしまうのをふせぐ。test/chosen.c がたしかめる |
| fsync-error-sticky | ディスクへの書き出しにしくじったページは、書いていない印をのこして (extfs の flush が印を戻す) 次の書き出しでまた書く。書けるまで、そのファイルシステムの fsync、fdatasync、syncfs、sync_file_range (WRITE)、msync (MS_SYNC)、O_SYNC / O_DSYNC と RWF_SYNC / RWF_DSYNC の write はいつもそのエラー (EIO など) を返し、書けたら 0 (vfs::sync_error。aios の fsync はファイルシステムをまるごと書くので、同じファイルシステムのほかのファイルの fsync もエラー) | しくじったページは書いたことにして捨て、エラーは開いたものごとに 1 度だけ知らせる (errseq)。やりなおしの fsync は 0 なのに、データはディスクにない | fsync をやりなおして書けたと思い、データをなくさない (PostgreSQL の fsyncgate)。0 が返ったら、ディスクに書けている。test/chosen.c が /proc/ai/ctl の fail io (ディスクへの書き出しを EIO に) でたしかめる (手本の Linux にはしくじらせる口がないので skip) |
| deep-path | 根からのパスが 64 KiB より長いディレクトリは、cwd、根、マウント先にできず、そこのものは開けない (ENAMETOOLONG)。持っている長いパス (256 バイトから。開いたもの、cwd、マウント) の合計がカーネルのヒープの上限の 1/8 (CAP_SYS_ADMIN なら 1/4) をこえると ENOMEM (home::may_hold)。開いたものやマウントの多いディレクトリを、長い名前に変えるときも (vfs::may_move) | 開いたものは dentry をさすだけなので、深さにも、深いところで開く数にも、上限はない (メモリは cgroup に数える) | aios は開いたものごとに、パスを文字で持つ (大きなロックなしの道が、名前からじかに引ける)。64 KiB は、255 文字の名前で 256 段、ふつうの使い方ではとどかない。上限がないと、特権のない人が mkdir と chdir だけでカーネルのメモリを使いきれる。test/chosen.c と test/deeppath.c がたしかめる |
| mount-total | マウントの数は、1 つの namespace の上限 (fs.mount-max) のほかに、特権のない人には、どの namespace のものも合わせて、カーネルのヒープの上限の 4 KiB に 1 つまで (2 GiB の機械で 131072。こえると ENOSPC: vfs::room) | 上限は namespace ごと (fs.mount-max) だけ。合わせた数は、cgroup の memory.max に任せる | cgroup に入れていなくても、ユーザーの namespace をたくさん作る人が、マウントでカーネルのメモリを使いきれない。test/chosen.c がたしかめる |
| pipe-hard | fs.pipe-user-pages-hard は、はじめから RAM の 1/8 のページ。特権のない人 (CAP_SYS_RESOURCE も CAP_SYS_ADMIN もない) の持っているパイプがこえると、pipe(2) と FIFO の open は ENFILE (file::Pipe::alloc)。soft (16384 ページ) をこえたら 2 ページのパイプになるのは同じ | はじめは 0 (限りなし)。soft をこえても、2 ページのパイプはいくつでも作れる | パイプの中身は rss に出ないので、ためる人より先に、ふつうにメモリを使っているものが oom で殺される。64 KiB のパイプなら 2 GiB の機械で 1000 をこえてから、さらに 2 万ほど作れるので、ふつうの使い方ではとどかない。0 を書けば Linux と同じ。test/chosen.c がたしかめる |
| user-share | cpu の cgroup にいないものの CPU は、まず人ごとに同じだけ分け (root のセッション、cgroup、ほかの人がそれぞれ並ぶ)、その中をセッションごとに分ける (sched.rs の User)。人は実の uid で、ユーザーの namespace の中は、いちばん外のものを作った人の分 (root が作ったものは、その namespace がまとめて 1 人: ns::payer)。setuid や su で人が変われば、そこから新しい人の分。`kernel.sched_autogroup_enabled` が 0 ならどちらも分けない | セッションごとだけ (autogroup)。人ごとにするには、systemd が user.slice に cpu の controller をつける | 乗っとられた 1 つのサービスの人が、setsid をいくつしても、ほかの人と root と箱の CPU を取れない (1 つのセッションが、ほかの人の 8 つの横で 11% → 50%)。test/chosen.c がたしかめる |
| sysrq-grab | キーボードを EVIOCGRAB でつかんだプログラムがいても、Alt + SysRq + 字はカーネルに届く (input::deliver)。字はつかんだものにも行かない。Alt + SysRq だけを押して放せば、つかんだものに行く | つかまれているあいだは、SysRq も見られない (input_pass_values は、つかんだ handle にだけ渡す) | キーを入れかえるプログラム (aikey、keyd、kanata) は、デスクトップにいるあいだずっとつかむ。Linux では、固まって SysRq がいるときに限って効かない |
| project-no-feature | ext4 の inode の project の番号 (i_projid) は、256 バイトの inode なら、ファイルシステムに project の機能の印がなくても使える (FS_IOC_FSSETXATTR、file_setattr、PROJINHERIT)。印は立てない | 印 (mkfs.ext4 -O project か tune2fs) がなければ EOPNOTSUPP | どの aios のディスクでも、そのまま箱の volume に上限をつけられる。印を立てると、それを知らない前のカーネルにもどしたとき、本体が読むだけになる。Linux と e2fsck には見えないだけで、こわれていない。test/quota.c がたしかめる |
| box-disk-reserve | はじめのでないユーザーの namespace の人 (aibox の箱と部屋) は、中の root でも、ext4 が root のためにとってあるブロック (mkfs の -m。既定は 5%) を使えず、外の人のために、もう同じだけ残して ENOSPC (extfs::keep)。inode も、全部の 1/20 を残す (extfs::inode_room)。そこから見る df の「使える」も、そのぶん少ない | ふつうの人と同じ (root のぶんだけ残す)。外の root (uid 0) が写っていれば、root のぶんも使える | 上限を書いていない箱がいくつあっても、本体のディスクを使いきれず、本体の人と、記録や鍵を書くデーモンが止まらない。数える手間も、木をたどることもいらない。test/diskreserve.c がたしかめる |
| quota-in-memory | project の割りあて (quotactl_fd の PRJQUOTA) の量と上限は、カーネルのメモリの中だけ。起動のあとはじめて使うとき、使う人 (aiosd) が木を数えて Q_SETQUOTA で量も入れる。user と group の割りあてはない (ESRCH) | かくれた inode (quota の機能) に、いつも書く | 書くたびにもう 1 つの表をディスクに書かないので、上限のない人は何もはらわず、電源が切れても、ずれた量がのこらない。test/quota.c がたしかめる |
| fuse-killed-wait | FUSE のサーバーが読んだ要求の答えを待つ人が SIGKILL を受けたら、それから (サーバーがほかの要求に答えていれば、その最後の答えから) 5 秒まで待って終わる (fuse::KILLED_WAIT。開いた口やマウントがいくつあっても 5 秒)。遅れて来た答えの inode は FORGET で、開いた口は RELEASE で返す | 答えが来るか、つながりが切れるまで、ずっと待つ | 答えないサーバーが 1 つあっても、消せないプロセスと、終わらないコンテナ (PID の namespace) がのこらない。待つ人が /dev/fuse の口を自分でも持っていると、サーバーが死んでもつながりは切れない。test/fusekill.c がたしかめる |

## 手本の Linux のまちがい

手本の Linux にまちがい (書いてあるとおりに動かないところ) があれば、aios はそれに合わせない。test/sysdiff.c の `linux_bugs`
に名前とわけを書き (`sysdiff -l` の `linuxbug` の行)、Linux で動かすときはそのあとでただして答えにする (`[linuxbug 名前]` が
つき、aish の `sysdiff` は `linux_bugs` に数える)。Linux が直ったら消す (新しい版で `sysdiff -r` (ただしをしない) とふつうの
答えが同じになれば、そのまちがいはもうない)。test/kernel-json.py が、この表とそろっているかを見る。

| 名前 | Linux のまちがい | 見た版 | ロボットは Linux で |
|---|---|---|---|
| unix-oob-inq | AF_UNIX の stream で、MSG_OOB の 1 バイトを SO_OOBINLINE なしに読みとばす (ふつうの read や recv が、印のところの OOB の skb を読まずに捨てる) と、FIONREAD (SIOCINQ) の数がそのぶん多いままになる (manage_oob が skb を外して捨てるが、unix_inq_len が使う inq_len を減らさない) | 7.3 と 7.4 | 読めないバイトを数えるのはまちがい (aios は減らす)。読む op の前に印 (SIOCATMARK) にいて、あとで印でなくなったら読みとばした数をソケットごとに覚え、FIONREAD の数から引く (印は両方で) |
| udp-cork-dst | つないだ UDP で、ほかのあて先へ MSG_MORE でためはじめる (sendto や sendmsg であて先をつけて) と、それを出したあとも、あて先なしの送り (write、send) がつないだ相手でなく、そのためたときのあて先へ行く (udp_sendmsg のつないだものの近道は、経路の覚え (sk_dst_check) があると inet->cork.fl をそのまま使い、cork.fl はためはじめたときのあて先のまま。つなぎなおすまで続く) | 7.4-rc4 | あて先なしの送りは、つないだ相手へ行くのが正しい (connect(2))。UDP のソケットごとに、ためているかと、ためはじめたときのあて先を覚え (両方で)、ためていないときにあて先なしで送る op の前に、あて先がつないだ相手とちがえば、Linux ではつなぎなおして cork.fl を相手にもどす (つなぎなおしは cork.fl を書きかえるだけ) |
| tmpfs-extend | tmpfs で、写し (mmap) でファイルの終わりの先 (同じページの中) に書いたものが、ファイルを伸ばすと (ftruncate、fallocate、終わりより先への write) そのまま中身になる (shmem_setattr と shmem_write_end はページの終わりの先を 0 にしない。ext4 は pagecache_isize_extended で 0 にする) | 7.2.11 から 7.4-rc5 | POSIX は伸ばしたところは 0 と読めると決めている (ftruncate(2)、write(2))。伸ばした op のあとで、前の終わりからそのページの終わり (op が書いたところの手前) までに 0 を書く (aios は ext4 でも tmpfs でも 0) |

7.4-rc5 で直って表から外したもの (7.3 など前の版を手本にすると、ちがいとして出る):

- zero-range-eof: ext4 の fallocate ZERO_RANGE で、範囲がファイルの終わりをこえ、終わりのブロックがもうディスクにあると、
  そのブロックの中 (ファイルの終わりまで) が 0 にならなかった (ext4_alloc_file_blocks の ext4_block_zero_eof が、落とした
  ばかりのページを読みもどす)。f0872c44e "ext4: skip eof zeroing when the zero range covers the eof block" で直った
- efault-extend: ファイルの終わりより先への write / pwrite / pwritev2 がさわれない入れ物で EFAULT になっても、ファイルが
  その位置まで伸びた (ext4 も tmpfs も: generic_perform_write が write_begin のあとに写し、0 バイトでも write_end が i_size
  を pos にする)。ext4 は e5db68ec4 "ext4: do not advance i_size on a buffered write that copied nothing"、tmpfs もふくめて
  mm/filemap.c の generic_perform_write が、終わりより先への書きこみで入れ物がまったく読めなければ write_begin の前に
  EFAULT にするようになった

`test/fsbugs.c` (`test/ldiff.sh fsbugs @home /tmp`、vm-ctests にも) は、ファイルのもの (zero-range-eof、efault-extend、
tmpfs-extend) を小さく起こす。新しい版の Linux で直ったかを、sysdiff の長い並びを待たずに見るため (7.4-rc5 は tmpfs-extend
だけ出る。aios はみな ok)。

## Linux よりよくする候補 (doc/better.json)

えらんだちがいの手前の候補は、`doc/better.json` (移行リスト。1 行 1 つ: id、area、status、since、linux (Linux のふるまい)、
aios (いまの aios)、better (aios がとる道)、why、src (手がかり)) に置く。どの AI のセッションも同じものを見て、1 つずつ
移していく:

- `idea`: 候補。手がかり (下) から Linux のふるまいを書いたもの。aios の欄はソースを読んだところ (まだ動かしてはいない)
- `seen`: 小さなプログラムで、手本の Linux (test/linux-vm.sh exec か ldiff) と aios の両方で動かして、ちがいをたしかめた
- `doing`: 移しているところ
- 移しおわったら: 「aios がえらんだちがい」の表と test/sysdiff.c の `chosen` に足し、カーネルのソースに「aios がえらんだ
  ちがい (名前)」の印、test/chosen.c (か ldiff のテスト) でたしかめて、doc/better.json の行を消す (同じ id をのこすと
  test/kernel-json.py が落ちる)
- `wait`: Linux の次の版に入るのを待つもの。手本の Linux に入ったら、合わせるしごととして doc/todo.json へ移す
- `keep`: Linux のままにすると決めたもの (why にわけ: そのふるまいに頼るプログラムがある、ABI)。あとで同じ候補を考えなおさ
  ないように残す

よい道のさがしかた: Linux 自身が「書いてあるとおりに動かない」とまとめているところを読む。man-pages の BUGS の節 (man2 と
man2const と man7 の 102 のページ。多くは古い版のことで、もう直っている)、signal(7) の「stop signals で EINTR」のような節、
カーネルのソースの TODO と FIXME、AppArmor のように Linux の本体の外 (Ubuntu のカーネル、apparmor-next) にあるもの、aios を
作っていて見つけた実装のちがい (memcg の charge のまとめかたなど)。
