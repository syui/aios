# 調べる道具 (/proc/ai、aiwatch、メモリこわれ)

止まった・遅い・こわれたものを調べる道具: カーネルの中の様子 (/proc/ai)、カーネルの見張り (aiwatch)、メモリこわれを見
つける poison ととりおき。速さを測る道具 (bench、/proc/ai/prof、/proc/bkl、lockbench) は doc/perf.md の「測る」。

## カーネルの中を見る (/proc/ai)

AI が読むので、どれも 1 行 1 つの JSON。読み書きできるのは root と wheel の人だけ (aibox の中でも。`aibox --root` の中
は不可)。pid はいつも本当の番号。

箱 (ユーザーの namespace) の中でマウントした /proc には、aios だけのもの (ai、bkl、strace、sysstat、threads) がなく、Linux の /proc と
同じに見える (procfs.rs の OURS)。/proc/kmsg も読めない。外の /proc を箱の中から読んでも、`why` と `crash` は、その箱のものだけ
(aiproc::Who): 箱の中のものは、箱を動かした人の uid のままなので、uid だけでは、外のその人のものがみな見える。test/boxlogs.c。

| ファイル | 中身 |
|---|---|
| `/proc/ai/threads` | すべてのスレッド: 状態、最後のシステムコール、走った回数。眠っていれば `slept_s` (眠りつづけている秒) と `wait`: futex (アドレス、待つ値、いまの値) / poll (見張っている fd) / chan |
| `/proc/ai/fd/PID` | そのプロセスの fd: 何か、読める・書ける・閉じた、読まれずに残っているもの (`pending`) |
| `/proc/ai/stack/TID` | スレッドのレジスタ、スタック (sp から 64 KiB まで)、ファイルを写している地図 |
| `/proc/ai/crash/N` `last` | 落ちたプログラムの、終わるまぎわの記録 (フォールト、abort、seccomp。新しい 8 つ)。`aios crash` が並びにして見せる (doc/tools.md の「落ちたプログラム」)。`last` はいちばん新しい番号で、ふえると poll の POLLPRI |
| `/proc/ai/bkl` | `/proc/bkl` と同じ大きなロックの統計 (doc/perf.md の「/proc/bkl (大きなロックの統計)」) |
| `/proc/ai/kernel` | kernel/kernel.json そのもの。だれでも読める (doc/kernel.md の「カーネルの地図 (kernel/kernel.json)」) |
| `/proc/ai/mem` | メモリの中 (aish の `mem`): RAM の全部と空き (`min_free` を切ると取りもどす。`blocks` は空きの 2^k ページのかたまりの k ごとの数、`hot` はまだまとめていない 1 枚ずつのもの)、カーネルのヒープとスタック、ページキャッシュ (`pages` は表にある数、`fs_pages` は ext4 が自分のブロックのキャッシュに持つ数、`fs_only` はそのうち表にないもの。ファイルごとの数は多い順)、MAP_SHARED の書いたページ、tmpfs、スワップ、ページフォルト、メモリを多く使っているプロセス。数はページ (4 KiB) かバイト |
| `/proc/ai/fs` | ファイルシステムの中 (aish の `fs`): マウントごと (ext4: ブロックキャッシュ、まだ書いていないメタデータと中身、書き出した回数 (眠って書いた `slept_flushes`、飛ばした `skipped_flushes`、中身だけの回 `data_rounds` とコミットにゆずった `yields`、中身のまだのところをかくしたコミット `late_commits` とそのブロックの数 `late_blocks`)、ジャーナル、inode と名前の覚え、片づけ待ち、空き。tmpfs: ページ)、パスの覚え、開いているファイルの数、区画ごとのディスクの読み書き |
| `/proc/ai/fail` | わざとしくじらせる決まり (フォルト注入。aish の `fail`)。`ctl` に `fail pid N\|name NAME sys NR\|all ERRNO [TIMES]` でそのプロセスのシステムコールを動かさずに -ERRNO に、`heap [TIMES]` でカーネルのヒープの alloc を、`page [TIMES]` で物理ページを取れないことに、`io [TIMES]` でそのプロセスが書かせるディスクへの書き出し (fsync の中など。書き出しのスレッドのものは別) を EIO に、`usb [TIMES]` でそのプロセスが USB の装置をリセットしてもどすときの制御転送に、装置が答えないことに (既定 1 回)。`fail off` でやめる。読むと決まりと、残り (`left`)、効いた数 (`hits`)、さいごに効いたところの呼び出し (`at`)。プログラムが ENOMEM や EIO にどう耐えるかと、カーネルの「取れなかった」道を確かめる: page ならそのプロセスが out of memory で殺されてカーネルは続く。heap は耐えるところ (read の入れ物など) ならそのシステムコールが ENOMEM。`oom [TIMES]` は耐えないところで、予備から渡って次のシステムコールで oom がいちばん大きなプロセスを殺す (`-snapshot` の VM で。doc/kernel.md の「ヒープが足りないとき (足す、捨てる、ENOMEM、予備と oom)」) |
| `/proc/ai/parts` | 切れるところ (kernel.json の `off` のあるもの) の `off` と `runtime` (動かしたまま変えられるか)。だれでも読める。`ctl` の `part NAME off\|on` で、システムコールと quirk は動かしたまま切る・入れる (aish の `part`)。起動のときに起こす装置と aiproc は `aios.off=` だけ (doc/kernel.md の「カーネルの砂場 (aios.off= と aish の box)」) |
| `/proc/ai/trace` | カーネルの中の出来事の記録 (aish の `trace`)。`ctl` に `trace on [NAME]` で始め (NAME があればその名前で始まるプロセスのシステムコールとフォルトだけ。切りかえ・眠り・起こし・割り込み・ディスクはみな)、`trace off` で止め、`trace clear` で空に。8192 こまでの輪。はじめの行が様子 (`dropped`、`names`: tid → 名前 など)、あとは 1 行 1 つ: `t` (起動からの ns)、`c` (CPU)、`p` (tid)、`k` (`sys` `ret` `switch` `sleep` `wake` `irq` `blk` `blkdone` `fault` `exec` `exit`)。名前の絞りに合うかはスレッドごとに覚え (Proc::trace_mark)、絞りを変えたときと名前が変わったとき (exec、PR_SET_NAME) に版を進める (大きなロックなしの道からプロセスの表をなめないように) |
| `/proc/ai/why` | しくじったわけ (why.rs (core) が書き、whylog.rs (extra) がためる。aios だけのもの)。システムコールが errno を返したとき、errno もふるまいも変えずに、なぜかを残す: パスのどこで止まったか (`missing`、`not_dir`、`loop`、`name_too_long`、パスの覚えの「ない」は `missing_cached`)、足りなかった許し (`perm`: ほしかった r/w/x、mode と持ち主、呼んだ人の uid と gid、答えを決めた組)、seccomp、landlock (足りなかった権利)、`fail`、切ったところ、aios にないシステムコール、`not_link`、`bad_fd`、EINVAL は断ったソースの場所 (`where`)。パスを知らないところでは、プログラムがたのんだパス (`asked`)。1 行 1 つで新しい順 (`pid` `comm` `syscall` `errno` `path` `why` (人と AI が読む 1 文) など)。さがしもの (`probe`: stat のなかまの ENOENT と ENOTDIR、ioctl の ENOTTY、readlink の EINVAL、fcntl と close の EBADF、getxattr の ENODATA) は別の輪 (256 こずつ)。EAGAIN、EINTR、ETIMEDOUT は入れない。root と wheel でない人には自分のものだけ。aish は対話でコマンドが 0 でなく終わると (シグナルのぞく)、そのわけを 1 行出す。`why` でみな (`why -a` は残っているものみな) |
| `/proc/ai/prof` | カーネルの中の区間ごとの回数と時間 (ctl の `prof on` から `prof off` まで。doc/perf.md の「/proc/ai/prof」) |
| `/proc/ai/ctl` | 書くスイッチ (root:wheel の 0664): `kick PID` (futex で眠っているスレッドをみな起こす。起こしが消えたのか、だれも起こしていないのかを見分ける)、`raw TID` (レジスタとスタックを kmsg に)、`pcmiss on\|off`、`strace NAME`、`bkl reset`、`bkl selftest` (doc/kernel.md の「だれが守るか (kernel/src/cell.rs)」)、`heap trace on\|off`、`heap check` / `page check` (ヒープ・物理ページの空きの決まりを確かめて kmsg に)、`heap hog N`、`page cycle` (空きの物理ページをみな取って返す)、`heap poison on\|off`、`heap quarantine SIZE`、`page poison on\|off` (下の「メモリこわれを調べる道具」)、`prof on\|off`、`lockbench` (ロックなどの 1 回の時間を kmsg に)、`lockup` (大きなロックを持ったまま回りつづける。`lockup wait` はほかのロックを待って、`lockup silent` は何も持たずに。下の「カーネルが落ちたとき」)、`panic TEXT` (わざと落とす)、`stack exhaust` (カーネルのスタックをわざとあふれさせて、ガードで止まって panic するかを見る。doc/kernel.md の「カーネルのスタック (ガードのページ)」)。`trace`、`part`、`fail` は上のそれぞれの行 |

Claude は aish-sys の `threads` (絞りこみと fd の中身つき)、`hang` (なぜ止まっているかの見立て: 長く眠っているスレッド
と待っているもの、残っているデータ、kick して眠りなおすか。pid がなければ、みなを起こさずに見てあやしいものだけ)、
`stack` (呼び出しの並び) で使う。`stack` は `.eh_frame` (DWARF の CFI) でたどり、CFI のないところ (musl の libc) はス
タックから戻り先 (前の命令が bl / blr の値) を探して、CFI で 3 段つながる sp を当てる (`how`: pc / cfi / lr / scan、つ
ながらなければ guess)。名前は `.symtab` か `.dynsym`、名前のないもの (strip した libxul など) はその関数のあたりで使っ
ている文字列 (`strings_near`。adrp + add が指すもの) を手がかりに出す。

## カーネルの見張り (aiwatch)

`aiwatch.service` (root) が 5 秒ごとに `/proc/ai` を見て、カーネルのまちがいや詰まりを見つける。

| kind | 見つけるもの |
|---|---|
| `lost_wakeup_poll` | ppoll / select で 10 秒より眠っているのに、待っているもの (読める、書ける、閉じた) がもう来ている (epoll は、エッジトリガーではふつうのことなので見ない) |
| `lost_wakeup_futex` | futex で 10 秒より眠っているのに、値がもう待つ値でない (変えた人が起こしそこねた) |
| `wake_storm` | 待つシステムコールで、眠っては起きるのを 1 秒に 300 回より (関係ないものに起こされているか、本当に仕事が多いか) |
| `bkl_busy` | 大きなロックが 90% より使われている |
| `fan_loud` | ファンが、いちばん遅いときと速いときのまん中より速い (`/sys/class/hwmon` のある機械。熱いところと、CPU を使っていたスレッドも残す) |

どれも 2 回続けて見えたら知らせる (起動のときなど、しばらく本当に忙しいだけのものをのぞく)。記録は
`/var/log/aiwatch.service.log` (1 行 1 つの JSON、直ったら `resolved`)、いま続いているものは `/run/aiwatch.json`。ス
レッドのことなら、そのときの `/proc/ai/stack/TID` を `/var/lib/aiwatch/` に残す (64 まで。プロセスが終わっていても
aish-sys の `stack` の `file` でたどれる)。Claude は aish-sys の `watch` で読む。aish の MCP (`aish --mcp`) は、新しく
見つかったものをどのツールの答えにも 1 度だけ `[aiwatch] kind: …` の行で添える (AI が aios を触っているあいだに、カー
ネルで起きていることに気づけるように)。

`/proc/ai` のない (古い) カーネルでは起こさない (`ConditionPathExists`。それでも動けば exit 2 で、起きなおさない)。
`aiwatch --rescue` は、起こしそこねた futex のスレッドを知らせたあとで起こしなおす。`aiwatch --once` は 3 回見て結果を
出して終わる (`test/watch.c` でわざと作れる)。

## カーネルのログ (/dev/kmsg)

`dmesg` と同じログを、`/dev/kmsg` でも読み書きできる (Linux と同じ形: 1 回の read で 1 行、「優先度,番号,µs,-;文」)。ログを
集めるもの (journald など) はこちらを読む。書けるのは root だけで、頭に `<優先度>` をつけられる。書きすぎでログが
流れないように、開いたものごとに 5 秒に 10 こまで (`/proc/sys/kernel/printk_devkmsg` = `ratelimit` / `on` / `off`)。

## 画面が動かなくなったとき (SysRq)

デスクトップやプログラムが固まっても、カーネルが生きていれば、キーボードから直に頼める (kernel/src/sysrq.rs。Linux の Magic SysRq と
同じ)。**Alt を押したまま SysRq (PrintScreen) を押し、Alt を押したまま字のキー**を押す。答えはカーネルの記録 (dmesg) に出る。

電源のボタンを長く押す前に、**s、u、b を、2、3 秒ずつあけて順に**: 書き出し、ディスクを読むだけにし、起こしなおす。ファイルはこわれず、
固まったときの記録も、次の起動の `/proc/ai/crash/kernel` と `/var/log/crash/` に残る (下の lastwords)。わけを知りたければ、その前に w と l と t も。

| 字 | すること |
|---|---|
| s | 書いていないものをみな書き出す (`Emergency Sync complete` まで) |
| u | ディスクのファイルシステムをみな、使っている人がいても読むだけに (`mount -o remount,rw` でもどる) |
| b | すぐ起こしなおす (書き出さない)。o は電源を切る |
| e、i | init のほかみなに SIGTERM、SIGKILL (init がサービスを起こしなおす) |
| f | メモリをいちばん持っているものを 1 つ終わらせる (OOM) |
| w、t、p | 眠って待っていて止められないもの (ディスクなど)、すべてのスレッド、プロセスの一覧 |
| l、m | CPU ごとの、いま走っているもの。メモリの使いみち |
| n | 実時間のもの (SCHED_FIFO、SCHED_RR) と負の nice を、ふつうに |
| 0 から 9 | 端末に出す記録のレベル |
| c | わざと落とす (記録が残るかのたしかめ) |

ほかの字は一覧が出る。字はほかのプログラムには行かない (Alt + SysRq だけなら行く)。aikey のように、
キーボードをひとりじめ (EVIOCGRAB) するプログラムがいても効く (aios がえらんだちがい sysrq-grab)。どれを許すかは `/proc/sys/kernel/sysrq` (0 なにも、1 みな (はじめ)、ほかは Linux の印の組: 2 レベル、
8 調べもの、16 s、32 u、64 e i f、128 b o、256 n)。キーボードがなければ、root が `/proc/sysrq-trigger` に字を書く (`echo w > /proc/sysrq-trigger`。
こちらは印を見ない)。シリアルの口では Ctrl-P が p、Ctrl-] が t。test/sysrq.py と test/sysrq.c が見る。

## カーネルが落ちたとき・止まったとき (lastwords)

落ちる (panic) と、ほかの CPU を止めて、わけと、すべての CPU がいたところを出す (kernel/src/lastwords.rs)。わけの下の行は、落ちた CPU の
スレッドの番号と名前と、入っていたシステムコール (`CPU: 1 PID: 13 Comm: sh Syscall: WRITE`)、その下はメモリの残り: 空き、ページキャッシュ、
つづいて空いているいちばん長いところ、カーネルのヒープ (止めた CPU がロックを持っていて読めないものは出さない)。ほかの CPU の行にも番号と
名前とシステムコールがつく。画面を GPU の
ドライバが持っていてシリアルの口もない PC では、それがどこにも見えないので、Linux と同じ名前でコマンドラインに書く
(x86_64 は ESP の `loader/entries/aios.conf` の options):

| 書くもの | すること |
|---|---|
| `panic=N` | N 秒たったら起こしなおす (負なら、すぐ。0 なら止まったまま)。書かなければ 10 (aios がえらんだちがい panic-reboot: Linux は止まったまま) |
| `netconsole=@こちらの番地/eth0,@むこうの番地/むこうのMAC` | 落ちたときに、記録 (dmesg) の終わりの 24 KB を UDP の 6666 番に送る (Linux の oops_only。ポートは `@` の前に書ける。MAC を書かなければ、みなに)。ふだんは何も送らない |
| `efi_pstore.pstore_disable=1` | 落ちた記録を UEFI の変数に書かない (下) |
| `softlockup_panic=0` | 止まった CPU を見つけても、`watchdog: BUG: soft lockup` と記録に出すだけ。書かなければ、落ちたことにする |
| `nmi_watchdog=0` | 計数器の NMI (下) を使わない |
| `iTCO_wdt.heartbeat=N` | Intel のチップセットの番犬 (下) の秒数。書かなければ 30、0 なら使わない |
| `sp5100_tco.heartbeat=N` | AMD のチップセットの番犬の秒数。書かなければ 60、0 なら使わない |
| `wdat_wdt.timeout=N` | ACPI の表 (WDAT) の番犬の秒数。書かなければ 30、0 なら使わない |
| `acpi_no_watchdog` | ACPI の表の番犬を使わず、チップセットのものを使う |

どの落ちかたでも、起こしなおす前に、記録の終わりの 64 KB を RAM の決まった場所 (頭から 256 MB のところ。RAM が 512 MB より小さければ
まん中) に書いておく。起こしなおしても RAM は消えないので、次のカーネルが `/proc/ai/crash/kernel` (root だけ。1 行目は `time エポック秒`) に
出し、aiosd が `/var/log/crash/kernel-時刻.log` に残す (Linux の ramoops と systemd-pstore)。電源を切ると消える。和が合わないもの (起こす
あいだにファームウェアが使った) は出さない。128 MB より小さい RAM では残さない。落ちずに固まったときのために、動いているあいだも 1 秒ごとに同じ
ことをしていて、手順どおりに止めるときに消す。だから、固まって起こしなおした機械でも、その 1 秒前までの記録と時刻が読める。

RAM のものは、電源を切ると消える。起こしなおすだけでも読めなくなる PC もある (メモリの中身をかきまぜる鍵を、起動のたびにかえるもの)。UEFI で起動した
機械では、落ちたとき (panic) に、記録の終わりの 16 KB までをマザーボードのフラッシュの中の UEFI の変数にも書く (kernel/src/efipstore.rs。名前と形は Linux の
efi-pstore と同じ `dump-type0-…`)。電源を切っても残り、次の起動で同じ `/proc/ai/crash/kernel` に出て、aiosd が残したあと、1 分で消す。フラッシュを
すりへらしたり、いっぱいにしたりしないように、書くのは落ちたときだけで、空きの半分まで。まだ片づけていないものがあれば、また落ちても書かない (はじめの
ものを残す)。test/efipstore.py

止まった CPU は、大きなロックの番が 20 秒進まないとき (持っている CPU)、ほかのロックやほかの CPU の答えを 20 秒待ったとき (待っている
CPU)、tick が 30 秒来ないとき (cpu0 と cpu1 がほかを見る) に見つける。x86_64 では、止まった CPU に NMI を送って、どこにいるかを出す。

Intel の x86_64 では、CPU ごとの計数器も見ている (kernel/src/arch/x86_64/hardlockup.rs。Linux の hardlockup detector): tick が 20 秒来ないまま回って
いると、その CPU 自身に NMI が来て、`Watchdog detected hard LOCKUP` で落ちる。どの CPU もみな割り込みを止めて回っていても見つかる。計数器は tick の
たびに巻きもどすので、ふだんは鳴らない。CPU に計数器がないところ (QEMU の TCG) と AMD では使わない。

どの CPU も hlt で止まるか、機械そのものが固まると、これらの見張りも動かない。PC のチップセットの中の番犬 (kernel/src/drivers/watchdog/) が、CPU の外で
数えて起こしなおす。cpu0 が 1 秒ごとになでていて、とぎれると鳴る。Linux は、だれかが `/dev/watchdog` を開くまで使わないが、aios はカーネルが起動の
ときから自分でなでる (`panic=0` のあいだは止める)。はじめの 1 秒に、数えるのが速すぎないかも見る (速すぎれば、使わない)。

| ドライバ | 機械 | とぎれてから起こしなおすまで |
|---|---|---|
| wdat_wdt (wdat.rs) | さわりかたを ACPI の表 (WDAT) に書いてあるもの。あれば、ほかより先に使う (Linux と同じ) | 30 秒 (中身が iTCO なら 60 秒ほど) |
| iTCO_wdt (itco.rs) | Intel の ICH6 から 9 シリーズ、100 シリーズから (SMBus の装置の中) | 30 秒の 2 回ぶん (60 秒ほど) |
| sp5100-tco (sp5100.rs) | AMD (SB600 から Ryzen まで) | 60 秒 |

番犬が起こしなおしたときは、次の起動の記録に `the last restart was by the watchdog` が出る。ファームウェアや基板がこの番犬を閉じている機械もあり、
そこでは `unable to reset NO_REBOOT flag` や `Watchdog hardware is disabled` や `turned off by the firmware` と出して使わない。ACPI の表のほう
だけが閉じているなら、`acpi_no_watchdog` でチップセットのものを試せる。自分の機械でどうかは `dmesg | grep -i 'wdt\|sp5100'` で見られる。

`panic` と `softlockup_panic` は、動いているあいだも `sysctl kernel.panic=10` のように変えられる。

カーネルは落ちていないのに、起動がすすまない・プログラムが固まったときのためには、ソフトの番犬 `/dev/watchdog` (kernel/src/watchdog.rs、
Linux の softdog と同じ。10:130 で 0600)。開くと数えはじめ、決めた秒数 (60。`WDIOC_SETTIMEOUT` で変える) のあいだ書きこみがなければ起こし
なおす。`V` を書いてから閉じると止まる。コマンドラインに書けば、起動のときから数える:

| 書くもの | すること |
|---|---|
| `softdog.soft_active_on_boot=1` | 起動のときから数える (だれかが開いて `V` で閉じるまで) |
| `softdog.soft_margin=N` | 秒数 |
| `softdog.soft_panic=1` | 起こしなおすかわりに落ちたことにする (すべての CPU がいたところと netconsole が出る。そのあとは `panic=N`) |

新しいカーネルを試すとき (doc/tools.md の「新しいカーネルを試す」) は、これらを entry に足している。見るのは cpu0 の tick なので、cpu0 が割り込み
を止めたまま止まると鳴らない (それは上の装置の番犬が見る)。答えは test/watchdog.c で Linux と同じ。

受ける側は `nc -u -l 6666`。ファイアウォールが閉じている機械なら、AF_PACKET のソケットで読む。出てくる番地は、同じときに建てた
カーネルの ELF の名前で引く (llvm-nm -n)。たしかめは test/x86-net.py の終わりの 8 つ (`/proc/ai/ctl` に `panic` と
`lockup`、`lockup wait`、`lockup silent`、x86_64 だけの `lockup all`。`panic` と `lockup all` は、次の起動に記録が残ることも)。UEFI で起動した機械の
`efi fault` は、ファームウェアに悪い番地をわたす (test/efipstore.py)。

## でたらめと、借りたままの写し (test/fuzz.py、AIOS_YIELD=1)

test/fuzz.py は、でたらめなシステムコールを VM の中で走らせ、カーネルが倒れないか、返らないものがないかを見る (種を決めれば
同じ順)。`AIOS_YIELD=1` でビルドしたカーネルは、ユーザーのメモリを写す前に、2 回に 1 度ゆずり、ときどき 1 ms 眠る。
RefCell を借りたまま写したり眠ったりしていれば (そのあいだに来たほかの人の borrow_mut で機械ごと止まる)、
`borrowed: copied user memory while … is held: [借りた人の番地]` と言う (kernel/src/borrows.rs)。test/fuzz.py と test/x86-vm.py は、
この行があればしくじったことにする。眠ったときだけ見ても、中身を覚えているときや、ほかに待つ人がいないときは眠らないので、たまにしか
見つからない。だから、眠るかもしれないところ (ディスクを読む前、`proc::give_way`、FUSE に聞く前など) に
`cell::may_sleep("may …")` を置いてある (Linux の might_sleep)。何か借りていれば、こんどは眠らなくても
`borrowed: may … while … is held` と言う。眠る道を足したら、そこにも置く。ふつうのカーネルでは何もしない。
開いたファイル (FileRef) を使う共通のところでは、inode の中身を読み書きする、名前をたどる (知らせの親、装置の stat) のは、口を借りずに
(file.rs の `read_node`、`write_node`、`stat`、`tell`)。答えの遅いファイルシステムで確かめるのは test/fuseheld.c。C のテストもこのカーネルで通す:

    AIOS_YIELD=1 AIOS_INITRD=none sh bin/kernel-x86.sh
    AIOS_KERNEL=…/release/aios python3 test/x86-vm.py run ctests

このカーネルは、大きなロックなしの道が ext4 のロックを取る前にも、8 回に 1 度、6 us まで待つ (debug::race_wait)。道に入るときに見た
印 (見張り、リース、ロック) がそのあいだに変わっても困らないかは、test/togglerace.c が見る。ふつうのカーネルでは窓が短く、20 秒を 3 つの
VM で走らせても見つからなかった穴 (closewatch) が、すぐ出る。
名前を調べてから変えるまでのすきま (sysfile.rs の Names) は、test/nametake.c が見る。CPU を多くする (8) と出やすい。
切りつめ・書く・読む、書きたし、作る・名前を変える・消す、並べるの競争は test/tmprace.c (`tmprace [-s 秒] [DIR...]`) が、1 バイトずつ見分けられる
中身で見る。

### どこを通ったかを見て育てる (AIOS_COV=1)

でたらめな呼び出しだけでは、分かれ道の 14% にしか届かない。LLVM の SanitizerCoverage で、分かれ道ごとに 1 バイトの数を入れたカーネルを
建てると (使いかたは test/fuzz.py のはじめに)、同時の数を 0 にした test/fuzz.py は、新しいところに届いた呼び出しの列 (30 こまで) をのこし、
1 つ変える、足す、消す、入れかえる、ほかの列とつなぐ、をくりかえす (Linux の KCOV と syzkaller の考え)。数え (kernel/src/cov.rs) は
ふつうのカーネルには入らない。

    python3 test/fuzz.py KERNEL 300 1 0                          # のこした列は build/fuzz/1/corpus に
    python3 test/fuzz.py KERNEL 300 2 8 --corpus=FILE            # それを 8 人でいっしょに (競争。AIOS_YIELD=1 のカーネルで)
    python3 test/fuzz.py KERNEL 20 3 0 --prog=build/fuzz/1/prog  # 倒れたときに動かしていた列だけを、ふつうのカーネルで

VM のメモリはファイルに置くので、倒れても、そのとき動かしていた列と、それまでにのこした列が拾える。

## メモリこわれを調べる道具 (heap / page poison、とりおき)

カーネルのヒープや物理ページが、返したあとに書かれていないかを見る。ふだんは切ってあり、/proc/ai/ctl に書くと入る
(root で。切っているあいだは、返す・出すたびに atomic を 1 つ読むだけ):

- `heap poison on|off`: 返したブロックを 0x6b で埋め (返したものを読むと 0x6b6b… の番地で落ちる)、72 バイトからのもの
  には +16 に返した人の呼び出し 6 段と、終わりにしるしを書く。CPU ごとの置き場から出すときに、しるしのあるものが変わっ
  ていれば `heap: write after free: block … at +N word …; freed by …`
- `heap quarantine SIZE`: poison のあいだ、中身が SIZE バイトのブロックを返さずにとりおき (2048 こ)、大きなロックを取
  るとき・放すときに頭の 16 バイトを見る。`heap: quarantine hit at unlock … pid … last syscall … path …` なら、その
  ロックを持っていたシステムコールが書いた (lock なら、ロックの外で書かれた)。0 で切る
- `page poison on|off`: 返したページを 0xa5 で埋め、頭に返した人と、しるしを書く。出すときに変わっていれば
  `kalloc: write after free`、数が 0 のページをさらに put しようとすれば返さずに
  `kalloc: put of a page with no references`、そのページを先に返した人も (最近返した 4096 のページの記録から)

呼び出しの番地は `aarch64-linux-gnu-addr2line -e build/aish-vm/kernels/work -f -C -i ADDR` で関数に (インラインになっ
たものは、外の関数になる)。

+0 の word が 1 つ減った write after free (たとえば `size 240 at +0 word 0x6b6b6b6b6b6b6b6a`) は、返した Rc の数を、あ
とでだれかが落として 1 つ減らした形。大きなロックなしの道が Rc の数を変えると出る (Rc の数は atomic でないので、ほかの
CPU が大きなロックの中で同じ数を変えると片方が消え、まだ持っている人のいるものが返る)。決まり (大きなロックなしの道で
は Rc を写さない・落とさない) と、それを見る `// [lockless]` の印と test/lockless.py は doc/perf.md の「Rc の数を変え
ない ([lockless] と test/lockless.py)」。test/rcrace.c (写して外す子と、開いて閉じる子を同じファイルで。vm-ctests.sh
で 10 秒、tmpfs で) がもどっていないかを見る。
