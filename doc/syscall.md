# システムコールとプロセス (Linux にそろえたもの)

プロセス、シグナル、/proc、メモリ、時計、IPC、namespace、ptrace、perf のシステムコールを、Linux と同じ順と答えにしたもの。
ファイルとファイルシステムの口は doc/fs.md。Linux にあって aios で ENOSYS のシステムコールは、もうない (test/sysnos.c が
0〜499 の番号をみな引数 -1 で呼び、ENOSYS のものを Linux 7.4 とくらべる)。

たしかめは test/NAME.c を `test/ldiff.sh [--root] NAME` で手本の Linux と aios の両方で動かしてくらべる (doc/linux.md の
「ldiff」)。「Linux と N 行同じ」はその最新の答え。「aios がえらんだちがい (NAME)」のわけは doc/linux.md の「aios が
えらんだちがい」に。ファイルの名前は、ことわりがなければ kernel/src/ の下のもの。

## シグナル

### スレッドに来たものとプロセスに来たもの

signal.rs。Linux の pending と shared_pending と同じく別にためる (proc.rs の sig_pending と sig_shared)。プロセスに来たものは
send_group が選んだスレッド (ブロックしていないものか、sigwaitinfo などでそれを待っているもの: Linux の wants_signal) に
預ける。預かっているだけで、プロセスのもの: みながブロックしているときに来たものは、あとでブロックをやめたスレッド、
sigtimedwait や signalfd や sigpending をしたスレッドが、預かっているスレッドから受けとる (claim)。預かっているスレッドが
ブロックしたり終わったりすれば、受けとれるほかのスレッドへ移す (retarget: Linux の retarget_shared_pending)。どのスレッドも
見ないですむよう、ブロックしたまま預かっているものがありそうな印を代表に置く (sig_held)。マスクを変えるのは set_mask だけ。
test/leaderexit.c。ppoll / pselect6 / epoll_pwait の sigmask をもとにもどして受けとれるようになったものは、すぐ受ける
(test/pollmask.c)。ふつうのシグナルは、もう来ていれば、はじめのものの情報を残す (legacy_queue)。RT シグナル
(32 から) は同じ番号も値も順も 4096 こまでためる (sig_more)。受けとる順はスレッドに来たもの、フォールトのもの (SIGSEGV など:
SYNCHRONOUS_MASK)、番号の小さいもの (dequeue_signal)。siginfo の形は si_code で決める (siginfo_layout)。/proc/PID/status に
SigQ、SigPnd、ShdPnd、SigBlk、SigIgn、SigCgt。test/sigstatus.c は Linux と 10 行同じ。ユーザーに戻る前に受けられる
ものはみな受ける (deliver_now: ハンドラのわくを重ね、マスクはそのハンドラのもの。システムコールのやり直しは
1 つめだけ)。test/sigpend.c は Linux と 15 行同じ。

### signalfd と sigqueue

signalfd.rs (extra)。signalfd4 で、ブロックしたシグナルを fd から struct signalfd_siginfo (128 バイト) として読む (欄は
signalfd_copyinfo と同じく si_code で決める。POSIX タイマーは ssi_overrun も)。読むのは、読むスレッドに来たものと、プロセスに
来たもの (どのスレッドに預けたものでも)。read はまとめて読み、なければ待つ (O_NONBLOCK
なら EAGAIN)。poll と epoll は、待つスレッドに mask のシグナルが来ていれば読める (ブロックしたまま来たシグナルは send_thread が
poll_wake で起こす)。signalfd の fd をわたすと mask を変える。fdinfo は sigmask。PostgreSQL 17 / 18 はラッチ (epoll) で SIGURG
をこれで待つ。rt_sigqueueinfo と rt_tgsigqueueinfo (値つきのシグナル。カーネルの si_code を名のれるのは自分へだけ) も。
test/signalfd.c は Linux と 49 行同じ。

### 端末のジョブ制御 (SIGTTOU)

tty.rs の check_change: うしろのジョブが端末の設定を変える (TCSETS*、TCFLSH、TCXONC、TCSBRK、TIOCSPGRP) と SIGTTOU で止める
(無視かブロックしていれば通る)。前に出して続ければ ioctl をやりなおす (tty_check_change と ERESTARTSYS)。test/ttou.c は手本の
Linux (UNIX98_PTYS と /dev/pts を足した) と 12 行同じ。

TIOCSPGRP は、その端末を制御端末にしているセッションの人だけが、自分のセッションのグループを前に出せる (ほかの端末なら ENOTTY、
ほかのセッションのグループは EPERM、ないものは ESRCH)。TIOCGPGRP と TIOCGSID も自分の制御端末だけ (pty の親の口からは
どれでも)。TIOCSIG は SIGINT、SIGQUIT、SIGTSTP だけ。孤児のグループのうしろのジョブは、読むのも設定を変えるのも EIO。pty の親が
読まないまま子の側がエコーで出力をためつづけても、入れ物 (OUTQ) まで (あふれたエコーは捨てる)。test/ptyctl.c (Linux と同じ答え)。

devpts.rs (extra): `mount -t devpts` は、いつも新しい端末の組 (Linux の fs/devpts。番号は組ごとに 0 から、オプションは uid、gid、
mode、ptmxmode、max)。aibox の部屋と --image の /dev/pts に使う。番号 (136:N) だけではどの組のものかわからないので、開くのは
装置の番号でなく inode から (Inode::own_dev)。閉じた端末の口を bind や O_PATH で取っておいても、あとで同じ番号になったものは
開けない (EIO)。機械の /dev/pts は、これまでどおり /dev の tmpfs の中 (tty.rs)。組をあわせて 3072 まで。
/dev/ptmx は、となりの pts に devpts がマウントしてあればその組に作る (Linux の devpts_acquire。なければ機械の
/dev/pts に: Linux は ENODEV)。test/devpts.c。

TIOCGPGRP、TIOCSPGRP、TIOCGSID と /proc/PID/stat の tpgid の番号は、いまのプロセスの PID の namespace のもの (find_vpid と
pid_vnr)。グループの先頭が終わって回収されたあとも、グループに人がいれば、その番号で前に出し、シグナルを送れる
(ns::Pid の gone。`a | b` の a が先に終わったとき)。test/ttyns.c。

カノニカルの入力は 4096 文字まで。読める行があるうちにいっぱいになれば、書く側 (pty の親) を待たせる。改行がなく、読めるものも
なければ、入りきらない分は捨てる (n_tty_receive_buf_common の overflow)。

端末の設定は termios2 (速さを数でも) で持ち、TCGETS と TCSETS* は前の 36 バイト、TCGETS2 と TCSETS2* は 44 バイト。glibc は 2.42 から
tcgetattr も isatty も TCGETS2 だけを使う。test/termios2.c。

### fcntl の持ち主と O_ASYNC (SIGIO、SIGURG)

fasync.rs (core。Linux の fs/fcntl.c)。

- 持ち主 (Fown) は開いたファイルごと (dup と fork でいっしょ): F_SETOWN、F_GETOWN、F_SETOWN_EX / F_GETOWN_EX、
  F_GETOWNER_UIDS、F_SETSIG / F_GETSIG、ソケットの FIOSETOWN / SIOCSPGRP / FIOGETOWN / SIOCGPGRP
- O_ASYNC (F_SETFL、FIOASYNC) は fasync のあるもの (パイプ、ソケット、端末、inotify、/dev/random と /dev/urandom、perf の fd)
  だけ。open(2) にわたした O_ASYNC も効く (aios がえらんだちがい open-async)。端末は、持ち主がなければ前にいるグループを
  持ち主に (__tty_fasync)
- 知らせ (send_sigio) は F_SETSIG のシグナルなら si_code POLL_IN … と si_band と si_fd (siginfo は SIL_POLL)、なければ SIGIO。
  送ってよいのは持ち主をつけた人の uid / euid が合うとき (sigio_perm)。送るところは Linux と同じ (パイプ、AF_UNIX、TCP、UDP、
  端末、inotify)。MSG_OOB と TCP の urgent は、O_ASYNC がなくても持ち主に SIGURG
- O_ASYNC の口のあるパイプと AF_UNIX のソケットは、大きなロックなしの読み書きをしない
- F_DUPFD_QUERY、F_CREATED_QUERY、F_GET_RW_HINT / F_SET_RW_HINT も

ちがい: 持ち主は番号で覚える (Linux は struct pid。aios の pid は使いまわさない)。読む人がソケットで待っているときにも POLL_IN
を送る (Linux は SOCKWQ_ASYNC_WAITDATA で送らない)。test/fasync.c は Linux 7.4-rc3 と 24 行、test/fasync2.c (ソケットと端末) は
32 行同じ。リースと dnotify の知らせは doc/fs.md の「リースと delegation」と「dnotify」。

## プロセス

### rlimit

proc.rs の rlimit、syscall.rs の do_prlimit。16 の表をスレッドグループで 1 つ、fork と exec で受けつぐ。はじめは Linux の
INIT_RLIMITS、aios の init は NOFILE を systemd と同じ 1024:524288 に。getrlimit、setrlimit、prlimit64 は Linux と同じ順と答え、
/proc/PID/limits も同じ形。守るもの (aish の ulimit -t -f -u -v -d が効く):

- NOFILE: fd の表 (65536 まで)
- CPU (posix_timers::rlimit_cpu): ハードで SIGKILL、ソフトから 1 秒ごとに SIGXCPU。ソフトの上限は上げない (aios がえらんだ
  ちがい rlimit-cpu-raise)
- FSIZE (vfs::fsize_write と fsize_grow): write の仲間は上限までで短く、上限から先は SIGXFSZ と EFBIG。truncate と fallocate も
- NPROC (proc::clone): 同じ本当の uid のタスク (スレッドもゾンビも) が上限なら EAGAIN (root、CAP_SYS_RESOURCE、CAP_SYS_ADMIN は
  こえてよい)。ぜんぶの数の上限は、Linux と同じ max_threads (RAM から。2 GiB で 16384) か NPROC (32768) の小さいほうで、root でも
  EAGAIN。スタックや表のメモリが取れなければ ENOMEM。test/manytasks.c
- AS と DATA (syscall.rs の may_expand): mmap、brk、mremap、書けるようにする mprotect で ENOMEM (DATA のソフトが 0 ならハード
  まで: Valgrind のため)
- ほか (STACK、RTTIME、MSGQUEUE、LOCKS、CORE など) は覚えて見せるだけ

上限があれば、大きなロックなしの書く道と mmap はふつうの道へ。test/rlimit.c は Linux 7.4 と 52 行、test/ulimits.c は
Linux 7.4-rc5 と、えらんだちがいの 1 行のほか 6 行同じ。

### prctl と personality

PR_GET_AUXV は exec で積んだ auxv (/proc/self/auxv と同じ)。prctl の知らないもの (手本の設定にないものも) は EINVAL。

- PDEATHSIG: 親のプロセスが終わり、みなし子をわたすときに送る (aios がえらんだちがい pdeathsig-thread: Linux は子を作った
  スレッドが終わったとき)
- CHILD_SUBREAPER: 終わったプロセスの子は、いちばん近い生きている SUBREAPER の先祖へ、なければ init へ (find_new_reaper)
- MDWE (Memory-Deny-Write-Execute。systemd の MemoryDenyWriteExecute): つけると、書けて実行もできるメモリを作らせない。mmap と
  shmat は書けて実行もできる写しを、mprotect はそれと、実行できなかったところを実行できるようにするのを断る (EACCES。前の領域までは
  変わる: vm.rs の mdwe_in)。一度つけたら変えられず (EPERM)、fork と exec で受けつぐ (NO_INHERIT なら受けつがない)。書けて実行も
  できるセグメントのあるプログラムは、exec すると SIGSEGV (Linux の elf_load と同じ。無視していても)。大きなロックなしの mmap は通らない。test/mdwe.c
- SYSCALL_USER_DISPATCH (x86_64 だけ。ほかは Linux と同じく EINVAL): スレッドのシステムコールを動かさずに SIGSYS で返す (sud.rs)。Wine が
  Windows のプログラムのじかのシステムコールに答える口。呼んだ番地が決めた範囲の中か、selector の 1 バイトが 0 なら、ふつうに動かす
  (大きなロックなしの道のまま)。ptrace、seccomp、監査より先で、横取りしたものはどれにも見えない。fork と exec ではずれる。ptrace の
  GET / SET_SYSCALL_USER_DISPATCH_CONFIG と、つまみの kernel.syscall_user_dispatch (0 なら、あたらしくはかけられない)。
  test/sud.c は x86_64 の Linux と同じ
- THP_DISABLE (fork と exec で受けつぐ。EXCEPT_ADVISED の印も覚える)、TIMING、TSC、MCE_KILL (覚えるだけ)、IO_FLUSHER と SET_MM (CAP_SYS_RESOURCE)、
  GET_TID_ADDRESS、TIMERSLACK (/proc/PID/timerslack_ns も。はじめ 50000 ns。aios のタイマーは使わない)
- KEEPCAPS、SECUREBITS、CAPBSET_*、CAP_AMBIENT は doc/security.md の「capability」、DUMPABLE は「dumpable と /proc/PID の
  持ち主」、TASK_PERF_EVENTS_* は「perf_event_open」

personality はスレッドごと、fork で受けつぎ、exec で READ_IMPLIES_EXEC を、権利の上がる exec (setuid / setgid のビット、
permitted がふえる capability) で PER_CLEAR_ON_SETID を外す。PER_LINUX32 は CPU に 32 ビットの EL0 があれば受ける。
効きめがあるのは ADDR_NO_RANDOMIZE だけ (doc/security.md の「番地をずらす」)。ほかは覚えて返すだけ。
test/prctl.c は Linux 7.4 と 13 行同じ。

### nice とスケジューラの決まり

getpriority / setpriority と sched_set* / sched_get* は Linux の set_one_prio と __sched_setscheduler と同じたしかめ
(RLIMIT_NICE、RLIMIT_RTPRIO、CAP_SYS_NICE、SCHED_RESET_ON_FORK、sched_attr の大きさ)。Proc::nice、policy、slice_ns などは
スレッドごと。test/nice.c は Linux と 11 行同じ。
SCHED_FLAG_KEEP_PARAMS でほかの決まりにするのは EINVAL (7.5)。

### だれをつぎに走らせるか (kernel/src/sched.rs)

- 順番を待つのは、スレッドか組。組は、cgroup の cpu の入れものごとと、それのないところではセッション (setsid) ごと (Linux の
  CONFIG_SCHED_AUTOGROUP)。root でない人のセッションは、その人の組の中に並ぶ (aios がえらんだちがい user-share)。根から順に、使った時間 ÷ 重み (Linux の vruntime) のいちばん小さいものを選んでおりる。セッションが何百
  スレッドを作っても、ほかのセッションの取り分は変わらない
- 使った時間は、本当に走った ns で (切りかえと tick でつける)。tick の直前にいつも眠るものも、使っただけ数えられる
- 待つものがいれば、1 度に走るのは 3 ms まで (`kernel.sched_timeslice_ms`。Linux の base_slice_ns も、4 から 8 CPU で 2.1 から
  2.8 ms)。切りかえるときに、この CPU のタイマを番の終わりにも鳴らす (timer::turn)。待つものがいなければ鳴らさない。前は tick
  (10 ms) ごとに見ていたので、128 人が 4 つの CPU を取りあうと、1 まわりに 320 ms かかった
- 同じ組の平均から、2 スライスと 1 tick (16 ms) ぶんより離れない。長く眠っていたものは 1 スライスぶん前に入り、起きたらすぐ走れる。
  走っているものより 1 ms ぶん以上前なら割りこむ (`kernel.sched_wakeup_preempt`)
- 終わった子の使いすぎは、作ったもの (スレッドなら代表) が引きつぐ。子が setsid していれば、作ったもののセッションと、その中の
  作ったものに付ける (セッションだけに付けると、同じセッションのほかの人が 1% しか取れなかった)。新しいスレッドとセッションは、作ったものより前には入らない。
  だから、短い子やセッションを次々に作っても、取り分はふえない
- 並びは CPU みんなで 1 つ。走ってよい CPU の組みあわせごとに分けてあり、出し入れは log n
- 起こす CPU は、まるごと空いているコアから (Linux の select_idle_core)。1 つのコアの 2 つのスレッド (SMT) は、いっしょに働くと、1 つずつは
  6 割ほどの速さなので。同じなら前に走った CPU。あとからコアが空いたら、こみあったコアの 1 つがそちらへ移る (proc::crowded: active
  balance)。速さのちがうコア (P コアと E コア、AMD の preferred core) があれば、はっきり (1/8 より多く) 速いものから使い、空けばそちらへ移る
  (Linux の ITMT と SD_ASYM_PACKING。速さは arch の pstate::rank。試すときは `aios.rank=41,41,68,68`)。ひまな CPU が受けた割り込みで起きたものは、その CPU が走らせる (前は、ほかの CPU にも割り込みを送った)
- 待つものを見つけても、1 ms はゆずらない (proc::turn_over)。前は、起こされた CPU が取りにくるまでのあいだに tick が来ると、計算しているものが
  ゆずって、空いている CPU へ引っこした (test/smtpick.c)
- 大きなロックは来た順 (smp.rs)。VM の中では、番の来た CPU をホストが止めていることがあるので、空いたまま 3 µs たったら、動いて
  待っている CPU がその番で取り、札をとりかえる (Linux の qspinlock_paravirt.h の、追いこしのある列)。`aios.trade=0` で来た順だけに
  (test/lockturn.c、`/proc/bkl` の「札をとりかえて」)
- 人は、実の uid (ns::payer。ユーザーの namespace の中は、作った人)。変わったら (setuid、unshare、setns)、同じセッションの中の、
  その人の組へ移る。番号と nice はセッションのもの
- `/proc/PID/autogroup` (nice を書ける。負は RLIMIT_NICE か CAP_SYS_NICE、CAP_SYS_ADMIN がなければ 100 ms に 1 度) と
  `kernel.sched_autogroup_enabled` は Linux と同じ
- ちがい: Linux (7.x) は、組の重みを、中で同時に走れる数だけ (CPU の数まで) ふやす。aios は、どの組も同じ
- test/fair.c は Linux と 24 行同じ

### 実時間 (SCHED_FIFO と SCHED_RR)

音 (PipeWire、JACK、ゲーム) のスレッドが「いつもほかより先に」と頼むもの。Linux の rt_sched_class と同じ順で走る (kernel/src/rt.rs):

- 優先度の高いものから。同じなら列の順: 起きたもの、sched_yield、100 ms (kernel.sched_rr_timeslice_ms) を使いきった RR はうしろへ、
  割りこまれたものは前へ。sched_setscheduler で優先度を上げると列のうしろ、下げると前。FIFO は自分からゆずるまで走る
- 起きたものは、何もしていない CPU へ、なければ、いちばん低いものを走らせている CPU にすぐ割りこむ (rt::place: push_rt_task)。
  割りこまれた FIFO / RR も、もっと低いものの CPU があればそこへ。長いシステムコールの途中でも、give_way が 100 us ごとに見る
- ふつうのものが待っていて、CPU ごとに 950 ms のあいだに 50 ms 走れていなければ、のこりを渡す (Share: Linux の fair server)。
  まちがって回りつづける FIFO があっても、シェルから止められる
- cgroup の cpu.max と cpu.weight は、ふつうのものだけ
- PI の futex: 待つもののいちばん高い優先度まで、持ち主を上げる (futex.rs の adjust: rt_mutex_adjust_prio_chain)。持ち主も
  ほかの PI の futex を待っていれば、その持ち主も。放さずに exec しても、待つものにゆずる (語に OWNER_DIED)。/proc/PID/stat の
  priority は上げた値。futex は優先度の高いものから起こす
- RLIMIT_RTTIME: 眠らずに走りつづけた時間で SIGXCPU と SIGKILL (rtkit がこれを求める)
- DEADLINE は覚えて答えるだけで、ふつうのもののように回す (doc/todo.json の sched-deadline)

test/rtsched.c は Linux 7.4 と同じ。

### CPU の割りあて (sched_setaffinity)

Proc::affinity (Linux の cpus_mask。fork とスレッドで受けつぎ、exec でも変えない)。get / set は Linux と同じ答えと順。走れる
列はひとつだが、走ってよい CPU の組みあわせごとに分けてあり、起こすときは走ってよい CPU のうち眠っているものを
(smp::wake_idle_in)。ほかの CPU で走っているスレッドを外したら、その CPU に EL0 へ戻るときにゆずる印 (migration_cpu_stop の
かわり)。/proc/PID/status の Cpus_allowed と Cpus_allowed_list。getcpu は CPU の番号と節 0。test/affinity.c は 4 CPU の
Linux 7.4-rc3 と 10 行同じ。

### rseq (いまの CPU の番号と、やりなおせるひと続きの命令)

rseq.rs。スレッドが置いた struct rseq (glibc は起動とスレッドを作るたびに置く) に、ユーザーへ戻る前に書く。

- cpu_id: いまの CPU。glibc の sched_getcpu は、システムコールも vDSO もなしで読む
- mm_cid: 同じアドレス空間で同時に走っているスレッドどうしで重ならない、小さな番号 (0 から)。スケジューラが選んだときに、いちばん
  小さい空いた番号を取り、離れるときに返す (Mm::cids)。走っているスレッドの数より大きくならない。node_id はいつも 0
- rseq_cs: ひと続きの命令 (CPU ごとの表を atomic なしでさわる: tcmalloc、jemalloc、librseq) の途中で、切りかわるか、シグナルか、
  membarrier の PRIVATE_EXPEDITED_RSEQ が来たら、abort_ip へ飛ばす。そのすぐ前の 4 バイトが登録したときの印とちがえば SIGSEGV
- 長さ 32 の古い形は切りかえのたびに番号を書き、長い新しい形 (auxv の AT_RSEQ_FEATURE_SIZE は 33、AT_RSEQ_ALIGN は 64) は変わったとき
  だけ書く。新しい形で、読むだけのところ (cpu_id など) を書きかえていれば SIGSEGV
- fork は受けつぎ、CLONE_VM と exec では消える。PTRACE_GET_RSEQ_CONFIGURATION で見える
- 新しい形は、割り込みかフォルトで入ったときだけやりなおす (Rseq::irq)。システムコールの番号では見ない: 番号は tracer が書きかえられる
- 番地 0 への頼み (CAP_SYS_RAWIO があれば写せる) は 0 を返すが、頼んでいないのと同じ
- 時間を少しのばす頼み (CONFIG_RSEQ_SLICE_EXTENSION) はない: prctl の PR_RSEQ_SLICE_EXTENSION は ENOTSUPP (524)

書くのは大きなロックを放してから (rseq::leave)、切りかわったときだけ。test/rseq.c は Linux 7.4 でもみな合格。

### dumpable と /proc/PID の持ち主

root から uid を変えたプロセスの中を、もとの人が見たり書いたりできないようにするしくみ (Linux の commit_creds、
begin_new_exec、task_dump_owner、__ptrace_may_access)。dumpable は持ちもの (mm) ごと (CLONE_VM の相手と分けあう)。

- euid か egid (fsuid、fsgid) が変わると `fs.suid_dumpable` (既定 0) に。exec では 1 にもどるが、exec の前の euid と uid が
  ちがう、プログラムか ld.so が読めない (would_dump)、setuid / setgid の exec なら `fs.suid_dumpable`。PR_SET_DUMPABLE は 0 と 1
- /proc/PID の持ち主はそのプロセスの euid と egid で、dumpable が 1 でなければ root。なので uid を変えたあとは、自分の
  loginuid や uid_map を書けず、environ を読めない (`prctl(PR_SET_DUMPABLE, 1)` でもどる)。/proc/PID/fd は自分のプロセスなら
  入れる (proc_fd_permission)
- ほかのプロセスの environ、maps、cwd、root、exe、fd、fdinfo、ns の口、pidfd_getfd と pidfd の ioctl、ptrace、kcmp、perf、
  get_robust_list、setns は、自分の id が相手の 3 つの uid と gid とみな同じ (でなければ相手のユーザー namespace での
  CAP_SYS_PTRACE)、相手が dumpable (でなければ、相手が exec したときのユーザー namespace での CAP_SYS_PTRACE)、同じユーザー
  namespace なら相手の permitted が自分のものにふくまれる (でなければ CAP_SYS_PTRACE) ときだけ (cred.rs の ptrace_may_access)。
  それから Landlock と AppArmor の ptrace。maps、environ、fdinfo/N は開くときに見る
- /proc/PID の exe、cwd、root は、開くと名前をたどらずそのものに行く (Linux の magic link)。消えたものは読むと " (deleted)" が
  つく。自分を起動しなおすプログラムは、更新のあとでも新しいものを起こすように、それをとる (user/src/lib/place.rs の me)
- environ と stack は 0400、comm は 0644 で書ける (同じスレッドグループから)、fd/N のリンクの mode は開いた口しだい

test/dumpable.c (root で) は Linux 7.4-rc1 と 82 行同じ。

### fsuid と fsgid

ファイルの許しと、作るものの持ち主に使う id (cred.rs)。set*uid / set*gid と exec で euid / egid にそろう。setfsuid / setfsgid は
uid・euid・suid・fsuid のどれかへか CAP_SETUID で変え、答えはいつも前の値。setreuid の実 uid は、いまの uid か euid へだけ。

- ファイルの capability (CAP_CHOWN、DAC_OVERRIDE、DAC_READ_SEARCH、FOWNER、FSETID、LINUX_IMMUTABLE、MKNOD、MAC_OVERRIDE:
  CAP_FS_SET) は Cred の `fs_caps`: fsuid を 0 からほかにすると外れ、0 にもどすと permitted から入る。euid が 0 にもどったときと、
  euid 0 の exec でも入る。Linux と同じくせ: euid が 0 のまま setresuid で fsuid を 0 にもどしても、もどらない
- fsuid / fsgid で見るもの: ファイルの許し (access(2) は実の id)、組、作るものの持ち主、sticky、chown / chmod / utimes /
  O_NOATIME / FS_IOC_SETFLAGS の持ち主、AppArmor の owner、ほかのプロセスの /proc の口 (PTRACE_MODE_FSCREDS)、/proc/PID/status の
  Uid / Gid の 4 つめ、PIDFD_GET_INFO、audit の fsuid= fsgid=

test/fsuid.c (root で) は Linux 7.4-rc1 と 55 行同じ。

### pidfd

pidfd.rs (core)。aios の pid は使いまわさない (NEXT_PID がふえるだけ) ので、pidfd は番号だけを持つ。

- pidfd_open: PIDFD_THREAD (O_EXCL) でスレッドを指せる (代表でないスレッドを PIDFD_THREAD なしで指せば ENOENT)。終わって
  まだ片づけられていないものも開ける。poll は終わったら POLLIN、片づけられたら POLLHUP も。st_ino は番号そのもの
- pidfd_send_signal: PIDFD_THREAD ならそのスレッドに、ほかはプロセスに。flags (THREAD、THREAD_GROUP、PROCESS_GROUP) と
  siginfo のたしかめは Linux と同じ。PIDFD_SELF_THREAD (-10000) と PIDFD_SELF_THREAD_GROUP (-10001) も
- pidfd_getfd: 相手の fd を写して close-on-exec で受けとる。ptrace で ATTACH できる相手だけ (「dumpable と /proc/PID の持ち主」)
- CLONE_PIDFD (clone、clone3): pidfd は子を作る前に取って書く (proc::clone)。fd がいっぱい (EMFILE) か書けない場所 (EFAULT)
  なら子を作らない。vfork でも、子が走る前に親から見える
- clone3 だけの印 (Linux 7.1 から。`test/clone3flags.c`): CLONE_AUTOREAP の子は、終わるとひとりでに片づき、親には SIGCHLD も wait も
  来ない (終わりは pidfd で待つ)。CLONE_NNP は子だけ no_new_privs に。CLONE_PIDFD_AUTOKILL は、作ったときの pidfd (dup や fork で
  ふえたものも) がみな閉じると、その子を SIGKILL する (親が落ちても残らない。CLONE_AUTOREAP といっしょに。CLONE_NNP でなければ
  CAP_SYS_ADMIN)。CLONE_EMPTY_MNTNS と unshare の UNSHARE_EMPTY_MNTNS は、根のマウントだけのマウントの namespace に (cwd と根も /)。
  その根は nullfs (doc/fs.md)。
  CLONE_CLEAR_SIGHAND はハンドラを既定に。知らない印は EINVAL (前は受けて何もしなかったので、使えるかを試すプログラムが
  まちがえた)。set_tid はない (EINVAL: aios の pid は使いまわさない)
- waitid の P_PIDFD: O_NONBLOCK (PIDFD_NONBLOCK) の pidfd は、まだなら EAGAIN (WNOHANG をつけていれば 0)。si_uid は子の実 uid
- PIDFD_GET_INFO (大きさは 64、72、80、88 の版): 番号 (pid、tgid、ppid)、資格情報、CGROUPID、頼まれれば COREDUMP と
  SUPPORTED_MASK。片づけられたあとは EXIT だけ (exit_code は wait の status で、それまでに pidfd を開いていたものにだけ覚える)。
- PIDFD_GET_*_NAMESPACE: 相手の namespace の fd。/proc/PID/ns と同じく相手を見てよいときだけ。time namespace はないので
  EOPNOTSUPP
- PIDFD_GET_EXE / CWD / ROOT (Linux 7.5): 相手のプログラム、cwd、root を O_PATH で。/proc がなくても、番号が使いまわされても
  まちがえない
- PIDFD_GETFD_NO_SHARED_FILES (7.5): 相手が自分と fd の表を分けていれば ELOOP。ほかの pid namespace で見えない相手は EREMOTE
- process_mrelease: 相手が死にかけていて、同じメモリを使うほかのものも死にかけているときだけ (でなければ EINVAL)
- /proc/PID/fdinfo/N の `Pid:` と `NSpid:` (片づけられたら -1)。systemd の pidfd_get_pid は PIDFD_GET_INFO を、なければこれを
  読む。AF_UNIX の相手の pidfd は「相手を pidfd で見る (SO_PEERPIDFD、SCM_PIDFD)」

test/pidfdinfo.c (fdinfo を 13 種類の fd で、PIDFD_GET_INFO、pidfd_getfd、pidfd_send_signal) は Linux 7.4-rc1 と 176 行同じ。
test/pidfdget.c (namespace、exe、cwd、root の fd、getfd、mrelease) は time namespace のほか、7.5 の merge window の木と同じ。

### execveat

Linux の do_execveat_common と同じ (syscall.rs の `sys_execveat`、sysfile.rs の `exec_open`、exec.rs の `Target`)。空の名前は
AT_EMPTY_PATH のときだけ (fd そのもの。O_PATH も)、flags は AT_SYMLINK_NOFOLLOW、AT_EMPTY_PATH、AT_EXECVE_CHECK だけ。fd からの
名前は /dev/fd/N か /dev/fd/N/NAME (AT_EXECFN と #! のインタプリタにわたす名前。dirfd が O_CLOEXEC なら #! のスクリプトは
ENOENT)。comm はその名前の終わりの部分 (comm_from_dentry)。AT_EXECVE_CHECK (Linux 6.14) は Landlock、x があるか、AppArmor の
移りかたまでをたしかめて 0。#! のインタプリタと ld.so は cwd から開き (open_exec)、audit の PATH に名前を足す。test/execveat.c
(23 の場合) は Linux 7.4-rc1 と 46 行同じ。

### kcmp と CHECKPOINT_RESTORE のもの

手本の Linux は CHECKPOINT_RESTORE を入れている (ふつうの配布と同じ)。

- kcmp (kcmp.rs): 2 つのスレッドが開いたファイル、アドレス空間、fd の表、cwd と root、シグナルのハンドラ、SEM_UNDO、epoll に
  入れたもの (KCMP_EPOLL_TFD) を分けているかを、番地を起動ごとの乱数でまぜてくらべる (kcmp_ptr)。見てよいかは ptrace の
  READ_REALCREDS。CRIU と、Mesa の DRM の fd くらべが使う。ちがい: aios は fd の表と cwd・root を 1 つ (proc::Files) に持つので
  FILES と FS は同じ答え、KCMP_IO はいつも同じ
- /proc/PID/timers (POSIX タイマーを新しいものから)。timer_create の ID は使いまわさずに増やす (next_posix_timer_id)
- /proc/PID/task/TID/children (ちがい: aios は子の並びを代表スレッドに持つ)
- /proc/sys/kernel/ns_last_pid (書くのは CAP_CHECKPOINT_RESTORE か CAP_SYS_ADMIN。ちがい: aios は番号を使いまわさないので、
  いまより前の値は受けて何もしない)

test/kcmp.c は Linux 7.4-rc3 と 44 行同じ (root でも)。

### syslog (klogctl)

kmsg.rs の輪から Linux の do_syslog と同じに。dmesg_restrict (既定 1。Linux の CONFIG_SECURITY_DMESG_RESTRICT と同じ) が 0 なら READ_ALL と SIZE_BUFFER はだれでも、ほかは
CAP_SYSLOG。行は "<6>[秒.µs] 本文" (aios のメッセージはレベルを持たないので KERN_INFO)。CONSOLE_OFF / ON / LEVEL は
/proc/sys/kernel/printk の 1 つ目に (aios はシリアルにはいつもみな出す)。/proc/kmsg は読んでも消えず、dmesg_restrict が 1 なら root と wheel
だけ (ほかの人は EACCES)。test/syslog.c は
Linux と root でない形 4 行、root の形 6 行同じ。

### 小さなもの

brk はユーザーの外 (-1 など) をいまの brk のままに。restart_syscall はやりなおすものがないので EINTR。setdomainname と
/proc/sys/kernel/domainname (既定 "(none)"、UTS の namespace ごと)。vhangup は CAP_SYS_TTY_CONFIG がなければ EPERM (持って
いても端末はまだ切らない)。test/sysmisc.c は Linux と 9 行同じ。

## /proc/PID

/proc/self は手本の Linux (test/linux.config に CGROUPS や TASKSTATS などを足したもの) と同じ 46 こ、task/TID は 40 こで、
test/procpid.c がならびと種類と許可を Linux 7.4 とくらべる (stack は手本にないので見ない)。ディレクトリのリンクの数も Linux と
同じ (task は 2 + スレッドの数: Chromium はこれでスレッドが 1 つかを見る)。fd の大きさは開いている fd の数。/proc/self/fd/N の
行き先、stat、開きなおし (ソケットは ENXIO、eventfd などは EACCES) は、絶対の名前でも、/proc や fd の口からの相対の名前でも
同じ (test/fdlink.c が 26 種類を Linux とくらべる)。まだないもの: /proc/kallsyms。
cgroup は doc/kernel.md の「cgroup」。

### status、stat、statm

status は Linux の proc_pid_status と同じ行と順 (NSpid ほか、VmPeak から VmSwap、Cap*、Cpus_allowed、切りかえの数 …)。
Landlock (層の数) は aios が足したもの (aish が読む)。RssAnon、RssFile、RssShmem はページキャッシュのページを写しているかで
分ける。表をたどらずに、数えておいたものを読む (Linux の rss_stat: PTE を置く・消すところが vm::PageTable::recount を通る。
種類は PTE の空いたビット PTE_FILE と PTE_SHMEM で)。1 コマごとに自分の status を何度も読むゲーム (Unreal Engine) があり、
3.7 GB を持つと、たどるのに 1 回 5 ms かかっていた。VmHWM はページ表の hiwater (下の「getrusage と CPU の時間」)。aios はスタックの 8 MiB を
はじめから領域にするので VmStk は Linux より大きい。stat の 25〜52 番目も do_task_stat と同じく、場所はメモリを読んでよい人に
だけ。test/procstatus.c は Linux と 57 行同じ。

### maps と smaps

maps (vm.rs の maps_text) は major:minor と inode、73 けた目までのそろえ、[heap]、[stack]、[vvar]、[vdso]。smaps と
smaps_rollup (vm.rs の smaps_text) は Linux と同じ欄と形。何人で写しているかは kalloc の参照の数、Pss は 12 ビットの端数で
足す。KSM、LazyFree、透明な大きいページ、hugetlb は aios にないので 0。test/madvfree.c は Linux 7.4 と Referenced の 1 行の
ほかは同じ: Linux は fork のとき子の PTE を old にする (pte_mkold) が、aios は AF をハードウェアで立てない (TCR.HA なし) ので
子は AF のまま。

どちらも、読んだぶんずつ作る (vfs::Inode::text_part: 32 KiB ごとに、つづきの番地を開いたファイルが持つ。Linux の seq_file)。
smaps と smaps_rollup は、ページ表を 4096 ページぶんたどるごとに表を放して大きなロックをゆずる (vm::walk と proc::give_way)。前は 1 度に
みな作ったので、領域 6 万のプロセスが自分の smaps を読むと、ほかの人を 238 ms 待たせた。

### mem、pagemap、map_files

mem、pagemap、maps、smaps、smaps_rollup、environ、auxv の口は、開いたときのメモリのもの (procfs.rs の opened_mm と opened_task。
Linux は開くときに mm をつかむ)。開いてから相手が exec しても、新しいプログラムのメモリは見えない: 読めば 0 バイト
(smaps_rollup は ESRCH、auxv は開いたときのまま)。test/memexec.c は Linux と同じ。

mem は FOLL_FORCE なし (手本の Linux は PROC_MEM_NO_FORCE): 領域の許しのとおり読み書きし、だめなところは EIO。開くのは ptrace の
ATTACH ができる人。pagemap の PFN は CAP_SYS_ADMIN だけ。map_files の readlink はだれでも、たどって開くのは CAP_SYS_ADMIN。
ちがい: aios の tmpfs のページは、ファイルシステムと写しの両方が参照を持つので、pagemap の exclusive がずれることがある。
test/procmem.c は Linux 7.4 と 12 行同じ。

pagemap の ioctl の PAGEMAP_SCAN (procfs.rs の pagemap_scan、vm.rs の scan_pages): 見たい様子 (PAGE_IS_PRESENT、SWAPPED、FILE、GUARD) の
ページを、続きごとに {はじめ, 終わり, 様子} でまとめて返す。広くて空の領域は飛ばすので、1 TiB の中の 1 ページもすぐに見つかる。
大きなページ (2 MiB) で写しているところは HUGE も。ゼロのページ、soft-dirty、userfaultfd の書きこみの見張りは aios にないので、その様子は
出ない (PM_SCAN_CHECK_WPASYNC は EPERM)。ちがい: Linux 7.4 は 512 個をこえて返すと walk_end が古いまま残る。aios は見終わったところ。test/pagemapscan.c

### io、schedstat、wchan、coredump_filter

- io (proc.rs の IoAc: スレッドごと。ptrace で読める人だけ): rchar / wchar と syscr / syscw は read と write の仲間が運んだ
  バイトと回数 (出口の 1 か所 syscall.rs の io_account で)。read_bytes はディスクから読んだバイト、write_bytes は ext4 の
  キャッシュのブロックを dirty にしたとき (tmpfs は数えない)、cancelled_write_bytes は切りつめで捨てた dirty のブロック。
  /proc/PID/io はスレッドグループ (終わったスレッドと回収した子も)、task/TID/io はスレッドのもの
- schedstat: 走った時間、走れるようになってから待った時間、走らせた回数
- wchan: 眠っていれば Linux 7.4 の関数の名前を、いま入っているシステムコールから (nanosleep は hrtimer_nanosleep、wait4 は
  do_wait、futex は futex_wait_queue、epoll は ep_poll …)
- coredump_filter: 既定 00000033、fork と exec で受けつぐ。aios は core を作らないので、覚えて見せるだけ (落ちたわけは `aios crash`: doc/tools.md の「落ちたプログラム」)

test/procio.c は Linux 7.4 と同じ答え。

### fdinfo

`/proc/PID/fdinfo/N` (読めるのは ptrace で READ できる人): `pos`、`flags` (8 進)、`mnt_id` (doc/fs.md の「マウントの番号と
st_dev (mountinfo、statx)」)、`ino` と、ものごとの行 (pidfd の `Pid:` と `NSpid:`、eventfd、timerfd、epoll の `tfd:`、inotify の `inotify wd:`、
AF_UNIX の `scm_fds`、signalfd の sigmask、fanotify の印)。inotify の file handle (`fhandle-bytes` など) は出さない。`flags` と
F_GETFL は、64 ビットの Linux がいつも足す O_LARGEFILE を見せる。epoll に poll のできないもの (ディレクトリ、ふつうの
ファイル、/dev/null など) を入れるのは EPERM。

### oom_score_adj

/proc/PID/oom_score_adj (-1000..1000) と下限 (signal->oom_score_adj_min)、oom_adj (-17..15、kmsg に deprecated)、oom_score。
下限より下げるのは CAP_SYS_RESOURCE。変えると、アドレス空間を分けあうほかのプロセス (CLONE_VM の子) も同じになる。OOM のとき (oom.rs) も Linux と同じく badness (持っているページ + oom_score_adj × 全部の
ページ / 1000) のいちばん大きいものを選び、-1000 は選ばない (Linux はスワップに出したページとページ表も足す)。殺すときは、アドレス空間を分けあうプロセスもいっしょに。
親のメモリを借りているだけの vfork の子 (Proc::vfork_child。exec するまで) は、選ばず (oom_score は 0)、oom_score_adj も自分の
もの。持ち主がみな終わっていれば、ふつうに数える。memory.oom.group で入れものごと殺すときも、その子だけ (Linux 7.5)。test/oomshare.c。
test/procknobs.c は Linux 7.4 と 15 行同じ。

### ほかのファイル

procfs.rs。auxv (Linux の create_elf_tables と同じ順と中身)、syscall (いま入っているシステムコールの番号と引数と sp と pc)、
sched (PELT の平均はないので 0)、mountstats、projid_map、timens_offsets (時間の namespace はないので init のもの)、clear_refs
(受けつけるだけ)、/proc/PID/net (/proc/net は self/net へのリンク)。test/procfiles.c は Linux 7.4 と 21 行同じ。

## メモリ

### madvise

syscall.rs の sys_madvise、vm.rs の advise。Linux の do_madvise と同じ順と答え。DONTNEED は捨てる、FREE は私有の無名だけ
(aios は捨てずに中身を残す: Linux もメモリが足りるうちは)、DONTFORK / DOFORK (Vma::dontcopy)、WIPEONFORK / KEEPONFORK
(Vma::wipe)、POPULATE_READ / WRITE は先に写す、NORMAL / RANDOM / SEQUENTIAL は写しのフォルトの先読みの知らせ (Vma::ra:
VM_RAND_READ と VM_SEQ_READ。smaps の VmFlags に rr と sr。先読みを自分でする FUSE が見る)、WILLNEED は写したファイルの
そこを fadvise の WILLNEED (Inode::fadvise)、REMOVE は共有で写したファイルのそこに穴をあける (sysfile::punch)、COLD は
アクセスフラグを落とし (回収がそこから出す)、PAGEOUT は無名のページをいまスワップへ出す (vm.rs の cool。スワップがなければ何もしない)。HUGEPAGE / NOHUGEPAGE
は大きなページ (Vma::huge、vm/huge.rs。手本の Linux の設定にはないので EINVAL) を使うか、COLLAPSE はいますぐまとめる (vm/collapse.rs の collapse_now。これも手本では EINVAL)。MERGEABLE、HWPOISON などは EINVAL。test/madvise.c は Linux 7.4 と 8 行同じ。

mlock をかけたところは捨てない (DONTNEED、FREE、COLD、PAGEOUT は EINVAL。DONTNEED_LOCKED なら捨てる)。装置のページの写し
(Backing::Pages: VM_PFNMAP) も。vDSO と [vvar] (Vma::special: Linux の special mapping) は DONTNEED でも中身がなくならない (前は
0 のページになり、つぎの clock_gettime で落ちた)。FREE、DOFORK、DODUMP、見張りは EINVAL。mremap で vDSO を動かせば、シグナル
から戻る番地 (Mm::vdso) も移る。

#### 見張り (MADV_GUARD_INSTALL / REMOVE)

Linux 6.13 から (ファイルの写しは 6.15 から)。glibc 2.42 がスレッドのスタックの端に使う。領域を分けずに、さわれば SIGSEGV
(SEGV_MAPERR。システムコールは EFAULT) のところをおく。Linux は PTE に印 (PTE_MARKER_GUARD) を置く。aios は領域が覚え
(Vma::guard の Guards: はじめ → 終わりの表)、ページを作るところが見る: フォルト (大きなロックの道も速い道も)、fault-around
(見張りのある領域では、まわりを写さない)。置くときにページを捨てるので、そこに PTE はない。

- DONTNEED、FREE、切りつめ、mprotect では外れない。munmap すればなくなる。領域を分ければいっしょに分かれ、mremap ではいっしょに
  移り、fork の子にもある (WIPEONFORK の子にはない)
- mlock をかけたところ (外すのはよい)、カーネルか装置のページには置けない (EINVAL)。封じた読むだけの無名の領域には EPERM
- 見張りの数と領域の数の和は vm.max_map_count まで (guard_room。Linux はページ表の分だけ)。こえれば ENOMEM
- pagemap の 58 ビットめ、smaps の VmFlags の gu (1 度置いた領域には、外しても残る)
- test/guard.c は Linux 7.4 と同じ

### mlock

mlock、munlock、mlock2 (MLOCK_ONFAULT)、mlockall (MCL_CURRENT、MCL_FUTURE、MCL_ONFAULT)、munlockall、mmap の MAP_LOCKED と
MAP_POPULATE。Linux の mm/mlock.c と同じ順と答え (RLIMIT_MEMLOCK と CAP_IPC_LOCK)。Vma::locked と onfault、Mm::def_lock
(MCL_FUTURE)。mlock した領域はスワップへ出さず、ファイルのページも外さない。fork と exec では受けつがない。status の VmLck、
smaps の Locked と VmFlags の lo・lf。test/mlock.c は Linux と 20 行同じ。

### 書けるようにできない写し (Linux の VM_MAYWRITE)

vm.rs の Vma::nowrite。読むだけで開いたファイルの MAP_SHARED、書くのを封じた memfd (F_SEAL_WRITE、F_SEAL_FUTURE_WRITE) の
MAP_SHARED、SHM_RDONLY の shmat は、あとから mprotect で書けるようにするのも EACCES (fd を閉じたあとも、fork した子でも。前の
領域までは変わる)。封じた memfd を書けるように写すのは EPERM。test/maywrite.c は Linux 7.3 と同じ

memfd の封 (tmpfs.rs の add_seals、Linux の mm/memfd.c): 書ける (mprotect で書けるようにできる) 共有の写しが、どのプロセスにでも
残っているあいだ、F_SEAL_WRITE は EBUSY (F_SEAL_FUTURE_WRITE はよい)。F_SEAL_EXEC のあとは実行のビットを変えられず (EPERM)、
実行できるものにかければほかの封もつく。F_SEAL_GROW のものへの write は、伸びないところまでのページは書く。memfd でない tmpfs の
ファイルは F_SEAL_SEAL だけ。test/seals.c は Linux 7.4 と同じ

### mincore、mseal、process_madvise、remap_file_pages

- mincore: PTE にページのあるものと、ファイルの写しでページキャッシュにあるもの (Inode::resident) が 1。書けないほかの人の
  ファイルの写しはみな 1 (can_do_mincore)。test/mincore.c は Linux と 7 行同じ
- cachestat (sysfile.rs、vm.rs の cache_step): ファイルの範囲のページのうち、メモリにあるもの、まだ書いていないもの、書いている
  ものの数。1024 ページのまど (vfs.rs の CacheBits) ごとに、ファイルシステム (Inode::cache_bits。ext4 はブロックのキャッシュを
  extent ごとに、tmpfs と FUSE は自分のページの表) と写しの表が印をつけて数え、穴は飛ばす。見てよいのは、書けるように開いた口か、
  持ち主か、書いてよい人 (ほかの人が何を読んだかがわかるので)。捨てたもの (nr_evicted) は覚えていないので 0。test/cachestat.c
  (手本の Linux は CONFIG_CACHESTAT_SYSCALL がない: x86_64 の Linux 6.18 で通る)
- mseal (Linux 6.10): Vma::sealed。封じた領域は munmap、mprotect、mremap、MAP_FIXED の mmap、brk で縮めるのが EPERM、読む
  だけの私有の無名の領域は捨てる madvise も EPERM。smaps の VmFlags に sl。test/mseal.c は Linux と 8 行同じ
- process_madvise と process_mrelease (Linux 5.10 と 5.15): ほかのプロセスには、こわさない知らせ (WILLNEED、COLD、PAGEOUT、
  COLLAPSE) だけを CAP_SYS_NICE で。process_mrelease は終わりかけなら 0 (aios はスレッドが終わるときにすぐ返す)。
  test/procmadv.c は Linux と 5 行同じ
- process_vm_readv と process_vm_writev (procvm.rs): ほかのプロセスのメモリを、止めずに写す。してよいかは ptrace の ATTACH と
  同じ。test/procvm.c は Linux と 41 個同じ (root でも)
- remap_file_pages: Linux 4.0 からと同じく mmap でまねる (MAP_SHARED のファイルの領域を、ファイルの pgoff から MAP_FIXED と
  同じ道で写しなおす)。test/remapfp.c は tmpfs と ext4 で Linux と 14 行同じ

### 写す場所と mremap

- mmap の addr (MAP_FIXED でないもの): ページに切りすてて (vm.mmap_min_addr より下ならそこに)、空いていればそこに写す。
  空いていなければいつもの場所 (syscall.rs の pick_area)。MAP_32BIT (x86_64) は 1 GiB から 2 GiB のあいだの空き
  (vm.rs の low_area。なければ ENOMEM)
- 決まった場所 (MAP_FIXED、shmat、MREMAP_FIXED: fixed_ok): 番地の終わりをこえれば ENOMEM、そろっていなければ EINVAL、
  vm.mmap_min_addr より下は CAP_SYS_RAWIO がなければ EPERM (Linux の cap_mmap_addr)。ELF のセグメントも同じで (exec.rs の
  load_elf)、そこに置くプログラムは exec すると SIGSEGV
- munmap (unmap_range): 番地の終わりをこえる長さは EINVAL
- mremap (sys_mremap): たしかめる順は Linux 6.18 の do_mremap と同じ。動かすのは vm.rs の move_area: 行き先の表を先に作り、
  もうあるページは PTE ごと移すので写さない (スワップへ出したものも)。ファイルと位置、共有か、mlock はそのまま。
  MREMAP_DONTUNMAP は古い場所を空の領域のまま残し、大きさ 0 の古い場所は共有の写しをもう 1 つ作る。大きさを変えない
  MREMAP_FIXED は、いくつもの領域を並びのまま動かせる (Linux 6.17)。伸ばした先がファイルにありえない位置なら EINVAL (7.5。mmap は
  EOVERFLOW)。test/mremapmove.c は Linux と 41 のたしかめが同じ
- MADV_POPULATE_READ / WRITE: SIGBUS になるところ (ファイルの終わりより先) は EFAULT、写していないところは ENOMEM。そこまでは写す

## 時計とタイマー

### CPU の時計 (clock_gettime、clock_getres、timer_create)

Linux の posix-timers と posix-cpu-timers と同じ。

- CPU 時間はスレッドが走った時間を ns で足す (proc.rs の `cpu_ns`: Linux の sum_exec_runtime)。終わったスレッドの分は代表へ
- 時計 (timer.rs の `clock_of`): REALTIME、REALTIME_COARSE、REALTIME_ALARM は壁、TAI は壁に ADJ_TAI の秒を足したもの、MONOTONIC、
  MONOTONIC_RAW、MONOTONIC_COARSE、BOOTTIME、BOOTTIME_ALARM は起動から、PROCESS_CPUTIME_ID と THREAD_CPUTIME_ID は自分の CPU
  時間。負のもの (`clock_getcpuclockid`、`pthread_getcpuclockid`) はその pid の CPU 時間 (スレッドの時計は同じスレッドグループ
  のものだけ)。知らない番号は EINVAL
- clock_getres: 壁と起動からの時計と CPU の時計の SCHED は 1 ns、COARSE とほかの CPU の時計は tick (10 ms)
- COARSE と x86_64 の time(2) は、さいごの tick の時刻 (vDSO でも: [vvar] の 3 番めの語。カウンタを読まない)。ファイルの時刻も同じ粗い
  時計なので、読んだあとに作ったファイルは、読んだ時刻より前にならない。前は細かい時計で答えたので、秒のかわりめに、time() のあとに
  作ったファイルが 1 秒前のものになることがあった (test/coarseclock.c)
- timer_create: MONOTONIC_RAW と COARSE は EOPNOTSUPP、ALARM は CAP_WAKE_ALARM。CPU の時計のタイマは tick ごとに見て鳴らす
  (Linux も)。timerfd の CPU の時計は aios がえらんだちがい timerfd-cputime
- clock_nanosleep: 眠れない時計は EOPNOTSUPP。プロセスの CPU の時計は、その CPU 時間になるまで tick ごとに見て眠る

大きなロックなしの速い道は、壁・起動から・自分のスレッドの CPU の時計まで。test/cpuclock.c は Linux 7.4-rc3 と 47 行、
test/cputime.c (clock_nanosleep、utime / stime、子の時間) は 7.4-rc1 と 34 行同じ。

### 時計を合わせる (settimeofday、clock_settime、adjtimex)

Linux と同じ順と許し (CAP_SYS_TIME。合わせられるのは CLOCK_REALTIME だけ)。壁の時計は timer::REAL_OFF (起動からの時計との
差、ns) で、set_realtime で変える。vDSO の vvar も差を 1 語で持ち、合わせればどのプロセスの vDSO もすぐ見る。adjtimex は
Linux の ntp.c の値を覚えて答える (STA_UNSYNC、maxerror、TIME_ERROR / TIME_OK)。ADJ_SETOFFSET は時計をすぐ動かし、
adjtime (ADJ_OFFSET_SINGLESHOT) は 1 秒に 500 µs ずつ動かす (timer::slew。tick ごとに、たったぶんだけ)。起動が 1970 年より前に
なる時刻は EINVAL。まだないもの: 時計の進みを変えること (ADJ_FREQUENCY と ADJ_OFFSET の PLL)。
起動して 1 回めの tz だけの settimeofday は、RTC がその土地の時刻だったとみて時計をずらす (timekeeping_warp_clock)。init は systemd と
同じく、/etc/adjtime の 3 行めが LOCAL なら (Windows といっしょに使う PC) それで UTC に直し、ちがえば 0 を渡しておく。
test/settime.c は Linux と root でない形 9 行、root の形 15 行同じ (adjtime の行はあとから足したので、まだくらべていない)。

時計を合わせたら、壁の時計 (と TAI) の時刻で待つものは、合わせた時計で起きる (Linux の clock_was_set): 期限を「どの時計の
何 ns」で持ち (timer::Due、mono_of)、合わせたとき (timer::was_set) に、眠っているもの (proc::clock_was_set: clock_nanosleep、
futex の FUTEX_CLOCK_REALTIME) と、timerfd と POSIX タイマーの期限を見なおす。長さで待つものは変わらない。timerfd の
TFD_TIMER_CANCEL_ON_SET は、合わせられたら read と settime が ECANCELED (systemd の timer と cron はこれで決めなおす)。
test/clockset.c は root で 26 行同じ (CLOCK_TAI の timerfd は Linux 7.5 から: 7.4 では EINVAL)。

### tick より細かい眠りとタイマ

tick は 10 ms。眠りとタイマの期限は起動からの ns で持ち、CPU のタイマをその時刻にも鳴らす (Linux の hrtimer のかわり)。
timer.rs は CPU ごとに次の tick と期限を持ち、期限か番の終わりだけで鳴ったときは tick にしない (時間の数え、タイムスライス、時刻は tick
だけ)。

- 眠り: nanosleep、clock_nanosleep、poll、ppoll、select、epoll_wait、epoll_pwait2、futex の待ち、sigtimedwait の期限
  (proc::nap)
- タイマ: timerfd、POSIX タイマー、itimer (ITIMER_REAL)、キーのくり返し。くり返しの次の期限は間の目盛りの上 (hrtimer_forward)
- 期限を待つもの (timer::Hr) は、みな 1 本の並びに、時計と時刻の順に入る。タイマの割り込み (どの CPU でも) は、来たものだけを早い順に
  呼び、次の期限で鳴らしなおす (timer::hr_run)。1 度に呼ぶのは 128 こまでで、のこりは大きなロックを待つものを通してから。前は
  割り込みのたびに、眠っているものと動いているタイマをみな見ていて、ふつうの人が timerfd を 2 万こ動かすと、ほかの人の open が
  60 分の 1 になった。仕事のない CPU も、期限があればそのときだけ鳴らす
- timerfd も、期限が来たら読まれるまで次を鳴らさない (Linux の timerfd_ctx::expired)。とばした数は読むときに数える
- CPU の時計のもの (timer_create と timerfd) も同じ並びにあり、tick のときに走っているスレッドとそのプロセスの時計だけを見る
  (timer::cpu_run。Linux の run_posix_cpu_timers)
- tick のままのもの: CPU の時計のタイマ、ソケットの SO_RCVTIMEO と SO_SNDTIMEO、端末の VTIME (Linux も jiffies)

test/hrsleep.c は Linux 7.4-rc3 (HIGH_RES_TIMERS) と 12 行、test/hrtimers.c は 5 行同じ。

### POSIX タイマーと itimer のシグナル

POSIX タイマーのシグナルはタイマーごとに 1 つ。送ったら受けとられるまで止め (PosixTimer の queued)、受けとるとき
(posix_timers::dequeued: Linux の posixtimer_deliver_signal) に間の目盛りで鳴らしなおして、とばした数を si_overrun と
timer_getoverrun と signalfd の ssi_overrun に。ふつうのシグナルでも、タイマーのものはタイマーごとに並ぶ (同じ SIGALRM のタイマーが
2 つあれば 2 つとも来る)。来ているあいだに timer_settime か timer_delete されたら、そのシグナルは捨てる (signal::unqueue。
Linux は受けとるときに: it_signal_seq)。SIGEV_THREAD_ID の相手は自分のプロセスのスレッドだけ (ほかは EINVAL)、SIGEV_THREAD は
SIGEV_SIGNAL と同じ (スレッドは libc が作る)。itimer (ITIMER_REAL) も鳴ったら止め、SIGALRM を受けとったときに鳴らしなおす。無視されて捨てられた
くり返しは止まり、無視をやめたときに鳴らす (posix_timers::heard。Linux 6.13 からの posixtimer_sig_unignore)。test/timersig.c は
Linux と 14 行同じ。test/timerovr.c と test/itimerq.c は Linux 7.4-rc3 と 8 行と 6 行同じ。

ITIMER_VIRTUAL (プロセスのユーザーの時間で SIGVTALRM) と ITIMER_PROF (ユーザーとシステムの時間で SIGPROF) は代表スレッドの
cpu_itimers にあり、tick ごとに見る (posix_timers::cpu_itimers)。早く鳴らないように 1 tick 足すのは Linux と同じ。fork した子は
受けつがず、exec では残る。test/cpuitimer.c。

### getrusage と CPU の時間

- ユーザーとカーネルの時間 (proc.rs の `sys_ns`): 大きなロックの道と割り込みの入口から出口までをカーネルの時間に、のこりを
  ユーザーの時間にする (Linux の VIRT_CPU_ACCOUNTING_GEN のように)。大きなロックなしの速い道は測らずユーザーの時間に入る
  (QEMU (TCG) では時計を読むのに 200 ns ほどかかるため)。getrusage、times、/proc/PID/stat の utime / stime はこれから
- ほかの欄 (proc::usage): ru_minflt / ru_majflt、ru_nvcsw / ru_nivcsw、ru_inblock / ru_oublock (io の read_bytes と
  write_bytes を 512 バイトで)、ru_maxrss (ページ表が数える rss と、外す前に合わせる hiwater から)。終わったスレッドの分は
  代表へ、回収した子 (と孫) の分は親へ。SIGCHLD を無視して自動で片づいた子はつかない
- ru_ixrss、ru_idrss、ru_isrss、ru_nswap は Linux と同じく 0。ru_msgsnd、ru_msgrcv、ru_nsignals は BSD と同じく数える (aios が
  えらんだちがい getrusage-fields)

test/rusage.c は Linux 7.4-rc5 と 16 行同じ。

### vDSO

形 (名前、hash、版の表、注釈) を組み立てて写すのは kernel/src/vdsoelf.rs、コードと名前は CPU の種類ごとの vdso.rs。

arm64 は Linux の arm64 のものと同じ形: soname `linux-vdso.so.1`、DT_HASH と DT_GNU_HASH、版の表 (名前はみな `LINUX_2.6.39`。
Go の runtime は版の表があるつもりで読む)、`__kernel_clock_getres` (いつもシステムコール)、`__kernel_rt_sigreturn`、
`__kernel_gettimeofday`、`__kernel_clock_gettime` (時計は 0、1、4〜7)、`__kernel_getrandom`。PT_NOTE の「Linux」の注釈に
手本の Linux の版 (7.4.0: ns::LINUX_VERSION。glibc は起きるときにここからカーネルの版を読む)。値は、すぐ前の読むだけの
ページ ([vvar]) に。

`__kernel_getrandom` (vgetrandom。glibc 2.41 から使う) は状態の大きさ (144) と mmap の印 (MAP_DROPPABLE | MAP_ANONYMOUS) を
返すが、乱数はいつも getrandom のシステムコールで作る (Linux は vDSO の中の ChaCha20)。mmap の MAP_DROPPABLE は無名だけ、fork
した子では 0 から (aios はメモリが足りなくても捨てない)。mmap の型 (MAP_SHARED、MAP_PRIVATE、MAP_SHARED_VALIDATE、
MAP_DROPPABLE) のほかは EINVAL。test/vdso.c (Go と同じ読み方) は Linux 7.4 と 36 行、test/vgetrandom.c は 8 行同じ。

x86_64 は版が `LINUX_2.6` で、`__vdso_clock_gettime` (時計は 0、1、4〜7。TAI はシステムコールで)、`__vdso_gettimeofday`、`__vdso_time`、
`__vdso_getcpu`、`__vdso_clock_getres` (いつもシステムコール) と、`__vdso_` のつかない WEAK の別名。`__vdso_getrandom` と
`__vdso_sgx_enter_enclave` はない (libc は getrandom のシステムコールにする)。

- 時刻は `lfence; rdtsc` と掛け算: ns = TSC * mult >> 60。カーネルの uptime_ns (arch の counter_ns) も同じ式と同じ mult なので、
  システムコールの答えとまぜて使っても時計は戻らない (test/vdso.c が、4 つのスレッドでまぜて読んで見る)。mult は切り上げ: 期限より
  早い時刻を答えて、タイマーが 1 回鳴りそこねないように
- CPU の番号は RDTSCP の TSC_AUX (Linux と同じ形: 下の 12 ビットが CPU、上が node)。RDTSCP のない CPU ではシステムコール
- 置く番地はスタックの 32 MiB 下: スタックと同じ 1 GiB の中なので、プロセスごとのページ表は 1 枚だけふえる

## IPC

### System V の IPC の持ち主と許し

ipc.rs (shm.rs、msg.rs、sem.rs がみな使う。Linux の ipc/util.c)。番号と鍵の表 (Table) は IPC の namespace ごとで、鍵からも番号からも
木で引く: 何千こあっても、1 つの操作は遅くならない。namespace がなくなれば、中のものは、手放した人のシステムコールの終わりに返す
(vfs::later)。待つ人は席 (Seat) で眠り、できるようにした人が代わりにして、その人だけを起こす。番号は見る人のユーザーの namespace のもの、CAP_IPC_OWNER と
CAP_SYS_ADMIN は、その IPC の namespace を作ったユーザーの namespace のもの (コンテナの root は、中のみなのものを使えて、外のものには
使えない)。その namespace に写っていない人が作るのと、IPC_SET で持ち主にするのは EOVERFLOW (Linux 7.5 から)。test/ipcuser.c は Linux と同じ

### System V の共有メモリ

shm.rs (extra)。shmget、shmat、shmdt、shmctl と /proc/sysvipc/shm (ipcs が読む)。Linux の ipc/shm.c と同じ答えと順 (番号は
seq << 15 | 位置)。中身は名前のない tmpfs のファイル (memfd と同じ) で、shmat はそれを MAP_SHARED で写す (/proc/PID/maps では
/SYSV%08x (deleted))。shm_nattch は、そのファイルを写した領域をみなのアドレス空間で数える (Linux の shm_open / shm_close と
同じ: fork で増え、munmap で領域が分かれれば増える)。ほかのプロセスの領域の木は、hold でロックなしの書き手を止めてから読む。
つないだまま IPC_RMID すると SHM_DEST がつき、さいごの写しが外れると中身が消える。shmdt は、写したファイルから引く (PLACES): ほかの
namespace へ移っても、その namespace がなくなっても、はじめのページだけ外してあっても外せる。大きさは mmap と同じ約束 (commit.rs)
の中で、こえれば ENOMEM (SHM_NORESERVE なら数えない)。表は IPC の namespace ごと (CLONE_NEWIPC。
aibox --image は docker と同じくコンテナごとに分ける)。ちがい: Linux は fork と終わりでも shm_lpid と shm_dtime を変える (aios は
shmat と shmdt でだけ)。PostgreSQL は前の postmaster がまだつないでいるかを shm_nattch で見る。test/shm.c は手本の Linux
(SYSVIPC を足した) と 58 行、test/ipcns.c (IPC_NS) は 13 行同じ。

### System V のメッセージの列とセマフォ

msg.rs と sem.rs。Linux の ipc/msg.c と ipc/sem.c と同じ順と答え (IPC の namespace ごとの表)。msgrcv の型と MSG_EXCEPT、
MSG_NOERROR、IPC_RMID は待っているものを EIDRM で起こす。semop はみなできるときだけみなする、GETNCNT と GETZCNT、SEM_UNDO は
プロセスが終わるとき (proc::register_exit_hook) と、IPC の namespace を移るとき、unshare の CLONE_SYSVSEM で足す。semop で値が変わると、
変えた人が、そのセマフォで待つ人のうちできるものを来た順に代わりにする。msgsnd は待っている人へじかに渡す: どちらも、あとから来た人に
横から取られず、ほかの値や型を 1500 人が待っていても、semop も msgsnd も同じ速さ (test/semcrowd.c、test/ipccrowd.c)。/proc/sysvipc/msg と sem も。MSG_COPY は手本の設定にない (ENOSYS)。
test/sysvipc.c は Linux と 21 行同じ。

### futex2

Linux 6.7 の futex_wake、futex_wait、futex_requeue。futex.rs の待ち行列をそのまま使う。flags は FUTEX2_SIZE_U32 だけ (NUMA の
印は受けてノードは見ない)、futex_wait の時間は絶対で CLOCK_MONOTONIC と CLOCK_REALTIME だけ。test/futex2.c は Linux と 5 行
同じ。

## namespace

### setns と nsfs

/proc/PID/ns/X を開くと nsfs の口 (ns.rs の NsInode: その namespace を持っておく。inode の番号が namespace の番号、statfs は
NSFS_MAGIC)。setns は Linux の nsproxy.c と同じ順: nsfs の口ならその種類、pidfd なら入るものの組 (ユーザー、mnt、uts、ipc、
pid、net の順)。入るには持ち主のユーザーの namespace の CAP_SYS_ADMIN (aios は uts、ipc、net、pid にも持ち主を持たせた)。mnt は
CAP_SYS_CHROOT も要り、入ると cwd と root はその /。pid はいまのものか、その下のものだけ。みな入れられたときだけ変える
(nsset)。test/setns.c は Linux と 16 行、root では 19 行同じ。

### PID の namespace

ns.rs の Pid (Linux の struct pid_namespace)。入れ子にでき (32 段まで。こえれば ENOSPC)、プロセスは、いる namespace とその外のそれぞれの
段に番号を持つ (いちばん内が Proc の vpid、途中が vpids、はじめのところが pid)。どの番号も、見る人の namespace の番号にする
(ns::nr_in: Linux の task_pid_nr_ns)。/proc/PID/status の NSpid と NStgid と NSpgid と NSsid、pidfd の fdinfo は、見る人の段からの
番号をみな並べる。/proc に出るのは、読む人の namespace から見えるもの (todo の proc-pidns)。

- 1 番 (child reaper): はじめに作った子。みなし子は、同じ namespace の中のいちばん近い PR_SET_CHILD_SUBREAPER の先祖か、1 番が
  ひきとる (外の subreaper へは行かない: find_new_reaper)
- 1 番は、ハンドラのないシグナルでは終わらず、止まらない (SIGNAL_UNKILLABLE)。中からは SIGKILL も届かない。外側の namespace の人と
  カーネルからの SIGKILL と SIGSTOP は届く。逃げられないもの (フォールト、seccomp の TRAP) が来れば、守りは外れて終わる
  (force_sig_info_to_task)。はじめのところの init (1) も同じで、SIGKILL と SIGSTOP はだれからも届かない
- 1 番が終わると (zap_pid_ns): もう中にはプロセスを作れず (fork は ENOMEM)、中のものをみな SIGKILL し、みないなくなってから、親に
  終わりを知らせる (wait が返ったら、中にはだれもいない)。前はシグナルを送るだけで、待たなかった
- unshare と clone の CLONE_NEWPID、setns は、これから作る子から。もう変えていて自分のものとちがえば、もう 1 度の unshare とスレッドは
  EINVAL。setns で入れるのは自分のところか、その内だけ (外へは EINVAL)
- 中の reboot(2) は、その namespace の持ち主の CAP_SYS_BOOT で、1 番を終わらせる: 親には RESTART なら SIGHUP、POWER_OFF と HALT なら
  SIGINT で終わったように見える (reboot_pid_ns)
- kill(-1) は、見えるもののうち自分と 1 番のほかみなに。だれも許されなくても、だれかいれば 0
- 外から setns で入った人の子は、その人が wait するまで片づかないが、1 番の終わりは、それが終わる (ゾンビになる) まで待つだけ (Linux は
  片づくまで待つ。doc/linux.md)。待っている 1 番は、もうメモリとファイルを手放している (OOM は選ばない)

test/pidnslife.c は Linux と同じ。

### listns と nsfs の ioctl

listns (Linux 6.19、7.4 の形。spare2 も 0 でなければ EINVAL なのは 7.5 から)。namespace の番号 (ns::ns_id) は、はじめのものが Linux と同じ 1〜8 (ipc 1、uts 2、user 3、pid 4、
cgroup 5、net 7、mnt 8)、新しいものは作った順に 10 から (unshare の作る順も Linux の create_new_namespaces と同じ)。listns は
使われている namespace (はじめのもの、プロセスが入っているもの、nsfs の口が開いているもの、その持ち主) を番号の順に。見える
のは自分のいまのものか、はじめの pid の namespace の CAP_SYS_ADMIN ならみな。nsfs の口の ioctl は NS_GET_NSTYPE、NS_GET_ID、
NS_GET_MNTNS_ID、NS_GET_OWNER_UID。statmount の mnt_ns_id も同じ番号。まだないもの: time の namespace (その種類でしぼると
EINVAL)、NS_GET_USERNS と NS_GET_PARENT (口を返すもの)、プロセスも口もないのに Linux が「使っている」と見るもの (ソケットが
持つ net など)。test/listns.c は root で Linux と 21 行同じ。

## ptrace と perf

### ptrace

tracer のたのみは ptrace.rs (extra)、止まるところは core (signal::ptrace_stop と proc::ptrace_sleep)、arm64 のデバッグの
しくみは core の hwdebug.rs (Linux の debug-monitors.c と hw_breakpoint.c)。

- つなぐ: TRACEME、ATTACH (SIGSTOP を送る)、SEIZE (止めない)。uid と gid がみな同じで dumpable か CAP_SYS_PTRACE。
  /proc/PID/status の TracerPid。tracer が終われば離れる (PTRACE_O_EXITKILL なら殺す)
- 止まる: 受けとるシグナルごと (無視するものも)、exec のあと、PTRACE_SYSCALL の入口と出口 (ptrace されているあいだは大きな
  ロックなしの道を通らない: CRED_PTRACE)、グループの止まり (do_jobctl_trap)、INTERRUPT と LISTEN (SEIZE したもの)。子でない
  tracee も wait でき、その終わりは tracer が先に受けとり、それから本当の親に SIGCHLD
- スレッド: tracee はスレッドごと。子のスレッドも番号で wait でき、終わりの値も tracer が受けとる (それまではゾンビで残り、
  代表の終わりも知らせない)。代表でないスレッドの execve は、代表の番号で PTRACE_EVENT_EXEC (GETEVENTMSG は前の番号)。
  tracer が受けとらずに終わっても、離して片づける (test/ptrace5.c)
- 知らせ: TRACEFORK / VFORK / CLONE (新しい子も同じ tracer に)、TRACEVFORKDONE、TRACEEXEC、TRACEEXIT、TRACESECCOMP
  (SECCOMP_RET_TRACE で止まり、tracer が番号を -1 にしたら呼ばない。tracer がいなければ ENOSYS)
- 止まっているものに: PEEK / POKE (/proc/PID/mem と同じ道。書けない写しにも書く: FOLL_FORCE)、GETREGSET / SETREGSET の
  NT_PRSTATUS、NT_PRFPREG と、arm64 の NT_ARM_TLS、NT_ARM_SYSTEM_CALL、NT_ARM_HW_BREAK、NT_ARM_HW_WATCH、x86_64 の
  NT_X86_XSTATE (形は arch の regs.rs)、GETSIGINFO / SETSIGINFO (SEIZE していないもののグループの止まりには siginfo がなく
  EINVAL)、PEEKSIGINFO、GETSIGMASK / SETSIGMASK、SETOPTIONS、DETACH。知らないものは EIO。x86_64 には PEEKUSR / POKEUSR
  (struct user のレジスタとデバッグレジスタ)、GETREGS / SETREGS、GETFPREGS / SETFPREGS、ARCH_PRCTL も (セグメントの番号は
  覚えない: cs と ss のほかはいつも 0)
- システムコールを見て変える: 入口の止まりで番号 (Proc の sysno: Linux の regs->syscallno と orig_ax) と引数を変えれば、それを呼び、
  番号を -1 にすれば呼ばない。CPU の種類によらない形は PTRACE_GET_SYSCALL_INFO と SET_SYSCALL_INFO (strace の --inject。まちがいの
  印と errno でない戻り値は、Linux 7.5 と同じく ERANGE)。GETEVENTMSG は入口 1、出口 2。x86_64 の入口では rax が -ENOSYS、arm64 では
  止まりのあいだ x7 が 0 (入口) か 1 (出口)。PTRACE_SYSEMU と SYSEMU_SINGLESTEP は、入口で止まって呼ばない (gVisor や User-mode
  Linux の道)
- 1 命令ずつ (PTRACE_SINGLESTEP): arm64 は SPSR.SS、x86_64 は RFLAGS の TF で、1 命令ごとに SIGTRAP の TRAP_TRACE。システムコールの
  命令を進めると出口で疑似のステップ (user_single_step_report)。シグナルをつけるとハンドラの 1 命令目で止まる。TF は tracer が
  立てた印をつけ (TIF_FORCED_TF)、見せず、CONT や DETACH や fork した子では消す
- ハードウェアのブレークポイントとウォッチポイント: 切りかえで MDSCR_EL1 と有効なものを前から詰めて CPU に載せる。スロットは
  cortex-a72 で 6 と 4。番地と長さのたしかめは Linux 7.4 と同じ (hwdebug::parse: perf のものといっしょ)。当たると SIGTRAP の
  TRAP_HWBKPT、ウォッチポイントは書く前に止まる。fork した子にはわたさず、exec で消える。x86_64 は PEEKUSR / POKEUSR の
  u_debugreg (DR0〜DR3 の番地、DR6 の当たったもの、DR7 の種類と長さ): 実行と書きと読み書きが 4 つのスロットを分けあい、実行は命令の
  前、読み書きは命令のあとに止まる。戻るときは RFLAGS の RF で、同じ命令ではもう止まらない。カーネルが書いたもの (read(2) など) では
  止まらない (カーネルはユーザーの番地では読み書きしない)。#DB は別のスタック (IST) で受ける: mov ss のすぐあとの syscall や int3 では、
  #DB がカーネルの入口の 1 命令めで来るので (CVE-2018-8897)

test/ptrace.c (root) は Linux と 18 行、test/ptrace2.c (知らせ) は 10 行、test/ptrace3.c (siginfo、グループの止まり、seccomp)
は Linux 7.4-rc3 と 7 行、test/ptrace4.c (ハードウェアのもの。手本の Linux に PERF_EVENTS を足した) は 10 行同じ。
test/ptrace6.c (システムコールを変える、SYSEMU、レジスタ) は、どちらの CPU の Linux でもみな合格。test/hwbp.c (x86_64 の
ブレークポイント) は x86_64 の Linux でみな合格。

### スレッドごとのレジスタ

- TLS (arm64 の TPIDR_EL0、x86_64 の FS と GS の土台: arch の cpu.rs の Tls) は切りかえで持ち、fork で受けつぎ、exec で 0 に。x86_64 の
  GS は arch_prctl の ARCH_SET_GS / ARCH_GET_GS か、wrgsbase で (前は CPU に 1 つで、プロセスのあいだで混ざった)
- 浮動小数のレジスタと設定 (丸めかた) は、exec ではじめの形に (flush_thread)。x86_64 ではシグナルのハンドラも、はじめの形から
  (fpu__clear_user_states。もとのものは sigreturn でもどる)

test/execregs.c は、どちらの CPU の Linux でもみな合格。

### perf_event_open

perf.rs (extra)、PMU は pmu.rs (Linux の drivers/perf/arm_pmuv3.c)。手本の Linux は PERF_EVENTS、HIGH_RES_TIMERS、ARM_PMU、
ARM_PMUV3 を入れてある。

- 種類: ソフトウェア (task-clock、cpu-clock、page-faults、context-switches、cpu-migrations ほか)、PERF_TYPE_BREAKPOINT、PMU の
  もの。トレースポイントと知らない種類は ENOENT。ソフトウェアの数はイベントごとに数えず、スレッドの数 (cpu_ns、フォルト、
  切りかえ、移り) を読んだときの差で出す
- attr は perf_copy_attr、開く順は perf_event_open のとおり (perf_event_paranoid は 2)。fd は anon_inode:[perf_event]。read と
  ioctl (ENABLE、DISABLE、RESET、ID、REFRESH、PERIOD、SET_OUTPUT …) は Linux の形。グループ、inherit、enable_on_exec、
  remove_on_exec、prctl の PR_TASK_PERF_EVENTS_DISABLE / ENABLE。/proc/sys/kernel の perf_event_* と /sys/bus/event_source
- ブレークポイント: hwdebug.rs で ptrace のものといっしょに CPU に載せ、当たったら数えて 1 命令越える。スロットはスレッドごとに
  ptrace と perf を合わせて数える (reserve_bp_slot)。exec で消えるのは ptrace のものだけ
- サンプリング (perf record の形): 輪は perf の fd の mmap (MAP_SHARED、1 + 2^n ページ。頭は perf_event_mmap_page)。
  PERF_RECORD_SAMPLE は perf_output_sample の順 (CALLCHAIN は x29 の frame record をたどる)、LOST、FORK と EXIT、COMM、MMAP と
  MMAP2 (attr.build_id なら ELF の NT_GNU_BUILD_ID)、THROTTLE と UNTHROTTLE。きっかけはページフォルト、時計、ブレークポイント、
  PMU のあふれ。sigtrap は SIGTRAP の TRAP_PERF。perf の fd は O_ASYNC を持て、あふれると POLL_IN。IOC_REFRESH(n) は n 回
  あふれたら止めて POLL_HUP。サンプリングか記録をとるものがあるあいだ、フォルトと mmap は大きなロックの道で
  (proc::PERF_SAMPLING、PERF_MMAP)
- サンプリングの間: Linux の sample_period・period_left と同じ。freq のものは 1 秒に freq 回になる間へ差の 1/8 ずつなおす
  (perf_adjust_period)。時計のものは 1e9 / freq ns の決まった間で、tick より短ければ CPU のタイマを期限にも鳴らす (10 us より
  短くしない)。あふれすぎは 1 tick に perf_event_max_sample_rate / HZ でグループごと止め、次の tick で動かす
- CPU ごとのもの (pid -1、cpu >= 0: perf stat -a、perf top、perf record -a): その CPU のみなの数 (proc::CPU_SW)。paranoid が
  0 より上なら CAP_PERFMON。ちがい: 仕事のない CPU (idle) では数えない (exclude_kernel なら Linux も同じ)
- PMU: DTB の arm,armv8-pmuv3 があるか ACPI の機械 (割り込みは MADT の GICC の Performance Interrupt) で、PMUv3 なら使う
  (QEMU はカウンタ 6 つ)。perf の種類は armv8_pmuv3 (ACPI では Linux と同じく armv8_pmuv3_0) の 8。HARDWARE /
  HW_CACHE / RAW は Linux の __armv8_pmuv3_map_event と同じ。数えるのはスレッドが走っているあいだだけ (走らせる前にカウンタに
  わりあて、止まったら読んで足す: HW_RUNS。CPU ごとのものが先)。カウンタが足りなければグループごとに入れて tick ごとに回す
  (merge_sched_in と perf_rotate_context。Linux は 4 ms ごと、aios は 10 ms ごと)。QEMU (TCG) の cycles は 1 ns に 1。
  test/pmu.c は ACPI (test/acpi-boot.sh と LINUX_EFI=1 LINUX_ACPI=1 の Linux) でも 17 行同じ
- rdpmc: /proc/sys/kernel/perf_user_access (既定 0)。config1:1 のものは mmap のページに cap_user_rdpmc、index、offset を書き、
  perf_user_access が 1 でカウンタにいるあいだは PMUSERENR_EL0 を立てる (使わないカウンタは 0 にして、ほかのスレッドの数を
  見せない)

| テスト | 見るもの | Linux 7.4-rc3 と |
|---|---|---|
| test/perf.c | ソフトウェアの数、attr、ioctl、グループ、inherit | 15 行同じ |
| test/perf2.c | PERF_TYPE_BREAKPOINT | 7 行同じ |
| test/perf3.c | サンプリング (輪と記録) | 11 行同じ |
| test/perf4.c | PERF_RECORD_MMAP / MMAP2 | 11 行同じ |
| test/perf5.c | あふれの SIGIO と IOC_REFRESH | 12 行同じ |
| test/perf6.c | MMAP2 の build id | 10 行同じ |
| test/perf7.c | CPU ごとのもの (root) | 8 行同じ |
| test/perf8.c | サンプリングの間 | 9 行同じ |
| test/perf9.c | あふれすぎの止め (root) | 7 行同じ |
| test/pmu.c | PMU | 17 行同じ |
| test/pmucpu.c | CPU ごとの PMU (root) | 7 行同じ |
| test/perfmux.c | カウンタが足りないときの回し | 6 行同じ |
| test/rdpmc.c | rdpmc (root) | 6 行同じ |

## ソケット

### TCP がつながりの表から外れたあと

Linux 7.4 と同じく、ソケットが表から外れるときの状態を覚え (Inet の unhashed: Linux の unhashed_state)、つながろうとした・
つながったものはもう listen できず、listen していたものはもう connect できない (EINVAL)。accept した子は新しく。
test/tcpunhash.c は Linux 7.4-rc3 と 18 行同じ。ソケットとネットワークのほかのことは doc/net.md。

### 相手を pidfd で見る (SO_PEERPIDFD、SCM_PIDFD)

systemd や dbus-broker は、AF_UNIX の相手を番号 (SO_PEERCRED の pid) ではなく pidfd で持つ。Linux 7.4 の af_unix.c と同じ:

- SO_PEERPIDFD (77): 相手 (connect した、listen した、socketpair を作った人) を指す pidfd を返す (いつも close-on-exec)。相手が
  いなければ ENODATA。相手がもう片づけられていても作る (PIDFD_STALE)。SO_PEERPIDFD_THREAD (87、7.4) は、つないだスレッドを
  指す PIDFD_THREAD の pidfd
- SO_PASSPIDFD (76) と SO_PASSPIDFD_THREAD (86、7.4): 受けたものに SCM_PIDFD (4) と SCM_PIDFD_THREAD (5) を足す (並びは
  SCM_CREDENTIALS、SCM_RIGHTS、SCM_PIDFD、SCM_PIDFD_THREAD。入らなければ MSG_CTRUNC)。stream は SO_PASSPIDFD_THREAD なら、
  別のスレッドが書いたものをつなげない (unix_skb_scm_eq)
- SO_PASSCRED_THREAD (88、7.5): 受けたものに、番号が送ったスレッドの struct ucred (SCM_CREDENTIALS_THREAD、6) を足す
  (SCM_CREDENTIALS の次)。stream はこれでも、別のスレッドが書いたものをつなげない。`test/credthread.c`
- メッセージと相手の資格情報 (unix::Cred) は、送った・つないだスレッドの番号を持つ
- AF_INET と netlink: SO_PEERPIDFD は (AF_INET は) ENODATA、ほかは EOPNOTSUPP

test/peerpidfd.c は Linux 7.4-rc1 と 71 行同じ。pidfd そのものは上の「pidfd」。
