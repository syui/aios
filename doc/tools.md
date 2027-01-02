# aios の道具 (aios コマンド、設定、aibox、ローカルの AI、日本語入力、改造)

`aios` コマンド (状態を読む get と health、aiosd に頼む do、望む状態にそろえる apply、改造)、ssh の鍵、カーネルの値と
aios tune、自分のファイルの場所、砂場 (aibox) と MCP のサーバー (`~/mcp`)、aios の中の LLM、日本語入力 (aime)。しくみのぜんたいは doc/aios.md の「段階」。
コードは user/src/bin/aios.rs、user/src/lib/state.rs (状態の木と見たて)、user/src/bin/aiosd.rs。Claude は aish-sys の
ツール (`get`、`health`、`do`、`tune`) で同じことをする。

## 状態の木 (aios get)

`aios get [PATH] [--json]`。読むだけなので aiosd はいらない (呼んだプロセスの中で集める)。

| PATH | 中身 |
|---|---|
| `health` | いまの見たて (下の「見たて (health)」) |
| `host` | 名前、OS (/etc/os-release の NAME、VARIANT、base の版: `aios (aikernel) 0.0.1.r…`。aikernel は、カーネルから作った aios を Arch Linux から作ったものと見分ける) |
| `kernel` | 版、コマンドライン、起きてからの秒、CPU の数、モジュール、BKL (`/proc/bkl`)、kmsg の終わり、`sysctl` (`/proc/sys`) |
| `mem` `disk` | メモリとスワップ (KiB)、マウントごとの使った量と大きさ |
| `proc` | プロセス (pid ppid 状態 スレッド CPU 秒 メモリ コマンド) |
| `service` `pkg` `user` | ユニット (動いているか、enable か、説明)、入っているパッケージと版とリポジトリ、ユーザー (uid、ホーム、シェル) |
| `net` | `interfaces` (番地 (v4 と v6)、DHCP か、上がっているか、MAC、mtu、送り受けの数)、`routes`、`dns`、`listen` (聞いているソケットと、だれのものか。ほかの人のものは root でないとプログラムの名前が出ない)、`firewall` (下の「ファイアウォールと戻せる apply」)。外へ出られるかは `aios net` (下の「つながらないわけ」) |
| `boot` | ESP のカーネルとローダーのエントリ、`new` (試している新しいカーネルの entry)、`try` (その残りの回数)、`prev` (`/boot/Image.prev` があるか)、`last` (最後の起動の結果と、新しいカーネルで起動しなかったわけ `why`) |
| `log` | `events` (いつ、何が起きたか、新しい 20: 下の「いつ、何が起きたか」)、`aiosd` (`/var/log/aiosd.log` の新しい 20 件)、`apply` (apply と rollback の記録: 番号、時刻、うまくいったか)、`pkg` (ap がしたこと、新しい 20 回: 下の「パッケージを戻す」)、`crash` (落ちたプログラム、新しい 20: 下の「落ちたプログラム」) |

- `PATH` は点でつなぐ: `kernel.cpus`、`pkg.installed.cargo`、`service.sshd.active`。配列は番号か名前 (name / mount / pid) で
- ふだんは `PATH = 値` の行 (sysctl と同じで、grep しやすい)。`--json` で JSON
- `aios top [N]` は `proc` を CPU の時間 (起動からの秒) の多い順に N 個 (10 個) だけ出す

### 見たて (health)

`aios health [--json]` は 1 つ 1 行で出し、終わりの番号は ok と info が 0、warn が 1、crit が 2。中身は `status` (いちばん
悪いもの)、`summary`、`checks` (`name`、`status`: ok / info / warn / crit、`what`、warn からは `hint`: 次に使う道具)。
/proc/ai が読めない (root と wheel でない) ものは見ずに、そう書く。

| name | 見るもの |
|---|---|
| `service` | しくじったユニット (crit。起きては倒れるのをくりかえすものも): いつから、どうしくじって、その前に何が変わったか。hint は `aios why NAME`。1 日のうちに ap で何か変わっていれば、hint にその回と戻しかた |
| `down` | この起動の前に、電源を切る手順なしで止まっていた (カーネルのパニック、停電、リセット。1 日のうち。info) |
| `panic` | 1 日のうちにカーネルが落ちたか、固まって起きなおした (warn): いつ、なぜ。hint は、残した記録を見るコマンド |
| `crash` | 1 日のうちに落ちたプログラム: サービスなら warn、ほかは info。hint は `aios crash N` |
| `disk` | 9 割で warn、98% で crit |
| `io` | 装置がしくじった読み書き (kmsg の `I/O error, dev`): 数と、さいごのもののディスクとセクタ。マウントしているディスクなら crit、ほかは warn |
| `fs` | root の ext4 に、こわれているところが見つかった (crit): いま見つけたものと、前に見つけて e2fsck がまだのもの |
| `mem` | 使えるものが 1 割を切る・3% を切る、スワップが半分をこえる |
| `pressure` | この 1 分に、CPU、ディスク、メモリの回収を待っていた割合 (/proc/pressure: doc/kernel.md の「待ちの目もり」)。メモリを待ってだれも進めないのが 2 割をこえれば warn、ディスクは 6 割で info |
| `bkl` | 大きなロックなしでさわったところ (カーネルのまちがいなので crit) |
| `heap` `oom` | カーネルのヒープ、取りそこね、oom で殺した数。kmsg の oom: killed |
| `hung` | ディスクを待つ (ps の D) スレッドが 60 秒より長い |
| `gpu` | NVIDIA のドライバーがカーネルの記録に書いたもの: GPU が止まっている (見はりの知らせが 30 秒より新しい)・消えた (Xid 79、119、120)・始まらなかった (crit)、止まったことがある (warn)、プログラムのしくじり (ほかの Xid。info)。GPU がなければ出ない |
| `boot` | 試している新しいカーネル |
| `firewall` | aios confirm 待ち、aios の外で変えた決まり。入ってくるものを見る決まりがないのに外へひらいている口があれば、info でその口を並べる |
| `net` | 口が下がっている・番地がない・既定の道がない・ゲートウェイが答えない・DNS がない (warn)。いまの姿から見るだけで、パケットは出さない (出してためすのは `aios net`) |
| `apply` | いちばん新しい apply がしくじった |
| `pkg` | `ap -Qu`: 同期データベースに新しい版があるもの (ネットは見ない。同期したことがなければ info) |

## 操作 (aios do)

```sh
aios do ping                          # aiosd が動いているか、自分が変えられるか
aios do service restart sshd          # start stop restart enable disable
aios do pkg install git vim           # install remove / pkg upgrade / pkg refresh
aios do pkg undo                      # 最後の ap のぶんを前の版に戻す (下の「パッケージを戻す」)。pkg undo 12 git も
aios do reboot                        # poweroff も
```

aiosd (root で動くサービス) が `/run/aiosd.sock` (1 行 1 つの JSON) で受け、相手を SO_PEERCRED で見る (カーネルは
connect / listen / socketpair のときのプロセスを覚えておく)。変えられるのは root と wheel の人。したことは
`/var/log/aiosd.log` に残る (4 MiB で .1 に)。だれでもつなげるので、1 行は 1 MiB まで、1 人 (uid) が同時につなげるのは 64 まで (`aibox --image` の入れものを持つ口は別に数えて、これも 64 まで)。

/etc/aios.json が読めない (JSON がこわれている) ときは、書きかえるもの (`aios tune --apply` や、下の apply と revert) は、空だと思って
書きつぶさずに止まる。aios.json や passwd、shadow を書きかえるときは、となりに書いてディスクに届いてから名前を入れかえる
(user/src/lib/file.rs)。useradd、chsh、passwd は、Linux の shadow と同じ `/etc/.pwd.lock` で順番を待つ。

## サービス (init と systemctl)

pid 1 (user/src/bin/init.rs) は systemd の形の `.service` を読む (使える項目は user/src/lib/unit.rs の `Unit`)。

- 止めるとき: SIGTERM のあと、`TimeoutStopSec=` (既定は systemd と同じ 90 秒) で終わらなければ SIGKILL。`systemctl stop` は終わるまで
  待つが、init は待たないので、そのあいだも電源ボタンやほかの頼みはきく
- `Type=oneshot` で、あとのもの (`After=`) が待つのは 90 秒まで。`TimeoutStartSec=` があれば、その秒で止めて失敗にする
- `Restart=` のあるものは、プロセスを作れなかったときも、あとでまた起こす

`systemctl`、`journalctl`、`dmesg` (user/src/bin の同じ名前) は、Linux のくせのまま打って同じ意味になるようにしてある (test/svccmds.sh)。
オプションは getopt と同じ読みかた (`-fu X`、`-n5`、`--unit=X`) で、知らないものは断る。aios にないもの (timer、`--user`、`--vacuum-size`
など) は、だまってちがう答えを出さずに、ないと言って 1 で終わり、かわりのものがあれば言う。

```sh
systemctl --failed                     # しくじったものだけ (起きては倒れているものも)。list-units は --state= と -t も、表は LOAD つき
systemctl is-active -q X               # 番号だけ。is-failed、is-enabled、is-system-running (running か degraded) も
systemctl show X -p MainPID --value    # スクリプトから。KEY=VALUE (LoadState ActiveState SubState Result NRestarts ExecMainStatus ...)
systemctl cat X                        # ユニットのファイルと drop-in
systemctl reload X                     # ExecReload= (なければ、ないと言う)。reload-or-restart、try-restart、kill -s HUP、reset-failed、mask も
journalctl -u X -n 20 -f               # サービスのログに、init のしたこと (起こした、倒れた) もまぜて、時刻の順に
journalctl -b -p err                   # しくじったサービス、落ちたプログラム、カーネルの大きなこと (サービスの行は、頭に <3> がなければ info)
journalctl -u X --since "10 min ago" -g 'timeout|refused' -o json
dmesg -T                               # カーネル (/proc/kmsg)。-w、-l err、--since、-J も。root と wheel の人だけ
```

サービスの出力は、init がファイル (`/var/log/UNIT.log`) にじかにつなぐので、行に時刻はない。かわりに init が 1 秒に 1 度、のびたログの
「この時刻に、ここまで」を `/var/log/init.at/UNIT` に書き (user/src/lib/logmark.rs)、`journalctl` がそこから行の時刻を引く (1 秒まで)。
しるしのつく前からあった行は `(no time)` と出て、`--since`、`--until`、`-b` では、何行はずしたかを言う。

## ディスク (mount、umount、blkid、/etc/fstab)

どれも 1 つの小さなプログラム (user/src/bin/mount.rs)。オプションと終わりの番号は util-linux と同じ (test/mountcmds.sh)。

```sh
blkid                                  # どのディスクに何があるか: UUID、LABEL、TYPE。1 つだけなら blkid -s UUID -o value /dev/sda1
sudo mkfs.ext4 -L data /dev/sda1       # (e2fsprogs)
sudo mount UUID=... /data              # 種類は中身から決める (ext4、ext3、ext2、vfat、ntfs3)。ファイルなら loop に。-m で /data も作る
sudo mount -o remount,ro /data         # --bind、--rbind、--move も
sudo umount /data                      # 使っていれば、だれが何を使っているかを言う。-R は中のものも、-l は使っていても
```

x86_64 では、ルートのほかのディスクは、言わなければ読むだけ (ほかの OS のはいった PC で起こすので)。書くなら、起動の引数に `aios.disks=all`、
いまだけなら `sudo blockdev --setrw /dev/sda` のあとで。でなければ `mount` は EACCES になる (doc/hw.md)。

起動のときにつけるものは `/etc/fstab` に。名前 (sda) はつながった順で変わるので `UUID=` で書く:

```
UUID=1b4e28ba-2fa1-11d2-883f-0016d3cca427  /data  ext4  noatime
```

fstab.service (`mount -a --wait=10 --guard`) が、ほかのサービスより先につける。USB のディスクのように、あとから出てくるものは、合わせて 10 秒まで
待つ。つけられなければ、そのまま起動して、fstab.service が failed になり (`aios health`、`systemctl status fstab`)、そのディレクトリは**空の
読むだけ**になる (`df` に missing と出る): データベースが、ディスクがないと知らずに、ルートのディスクに空のものを新しく作りはじめない。直ったら
`sudo mount /data`。`nofail` のものは、なくてもしくじりにせず、ディレクトリもそのまま。同じ UUID のディスクが 2 つある (まるごと写した) ときは、どちらもつけない。

## パッケージを戻す (ap log と ap undo)

「きのうまで動いていたのに」のとき、何が変わったかを見て、1 回ぶんを前に戻す (pacman にはない)。

```sh
ap log                    # ap がしたこと。1 回ごとに番号、時刻、だれが、どの命令で、どの版からどの版へ (新しい 10 回。--all、--json)
ap log 12                 # その回のぜんぶと、いま戻せるか
ap log openssh            # そのパッケージが変わった回だけ
ap undo -n                # 最後の回を戻すと、どうなるか (変えない)
sudo ap undo              # 戻す: 上げたものは前の版に、入れたものは外し、外したものは入れる。もう 1 度で、もう 1 つ前の回
sudo ap undo 12 openssh   # 12 の回のうち、openssh だけ
```

AI は `aios get log.pkg` (aish の `get`) で読み、`aios do pkg undo` (`do` の `{"op":"pkg","action":"undo","names":["12","openssh"]}`)
で戻す。`aios health` は、しくじったサービスがあって 1 日のうちにパッケージが変わっていれば、hint でその回を言う。

- **はじめに見て、だめなら何も変えない**: 前の版のファイルがみなあって、覚えておいた sha256 のままか、戻したあとも依存がそろうか、
  その回のあとでまた変わっていないか (変わっていれば、先に戻す回の番号を言う)
- 戻したのも 1 つの回として記録に残るので、その番号を `ap undo` すれば、やりなおしになる。途中で止まったら、同じ番号でもう 1 度
  (のこりだけをする)
- **前の版のファイル**は `/var/cache/aipkg` のもの。置き場 (ai/repo) には新しい版しかないので、手もとになければ (イメージにはじめから
  入っていた、`ap -U` で入れた)、上げる直前に、入っているファイルからパッケージの形の写しを作る (0600。300 MB で 8 秒ほど)。
  512 MiB をこえるものと、場所の足りないときは作らず、その場で `no copy of ... is kept` と言う。`ap -Sc` は、つぎの `ap undo` が使うものを
  残す (`-Scc` はぜんぶ消す)
- **設定**: 入れたあとで手で変えたもの (/etc/shadow など) は、写しに中身を入れず、戻しても変えない。変えていないものは、前の版のものに戻る。
  サービスのデータ (/var/lib) も戻らないので、新しい版がデータの形を変えるもの (データベースなど) は、戻しても動くとはかぎらない
- `-R` で外したものは、場所をあけるためかもしれないので写しは作らない。置き場にファイルがあるか、リポジトリがまだ同じ版なら戻せる
- aikernel を戻すときも、前のカーネルを 1 回だけ試す (下の「パッケージで上げたとき」)。動いているサービスは、起こしなおすまで
  新しい版のまま (`aios do service restart NAME`)
- 記録は `/var/log/aipkg.log` (1 行に 1 つの変化の JSON。だれでも読める)。この記録を書くようになる前の ap がしたことは入っていない
- 書きかえる ap は 1 度に 1 つ (`/var/lib/aipkg/lock`)。ほかが動いていれば、終わるのを待つ。パッケージの post_install の中の ap は待たない

上げたものが、ほかのものの要る provides をやめて依存が足りなくなったら、`ap -Syu` がその場で入れる (どこにもなければ warning)。同じ回なので、
`ap undo` でいっしょに戻る。

しくみは user/src/lib/undo.rs と pkglog.rs。たしかめるのは `sudo python3 test/apundo.py BIN` (chroot の中で本物の ap を動かす。VM はいらない)。

## いつ、何が起きたか (aios log と aios why)

「さっきまで動いていたのに」というとき、まず見るところ。ばらばらの記録を、時刻の順の 1 本にする。

```sh
aios log                          # 新しい 40 (-n N)。古い順で、いちばん下がいちばん新しい。! はしくじり、[ ] は次に使う道具
aios log --since 2h               # 30m 3d boot (この起動から) 12:30 2026-12-25 "2026-12-25 12:30"。--until も
aios log sshd                     # sshd の出てくるものだけ (サービス、パッケージ、ファイル)
aios log -k pkg,conf --bad        # 種類でえらぶ / しくじったものだけ。--json で JSON
aios why sshd                     # なぜしくじっているか。名前がなければ、しくじっているサービスぜんぶ
```

```
  16:40:05  service  demo started (by ai)
  16:40:18  conf     /etc/demo.conf changed
  16:40:18  service  demo restarted (by ai)
! 16:40:18  service  demo failed right away: exit 3, init starts it again, 54 times until 16:41:18  [aios why demo]
! 16:41:58  boot     started, kernel 0.0.1.r1729, 9 services; before that it stopped without a shutdown: ...
```

`aios why` は、うまく動いていたいちばん新しいときと、そのあとはじめてしくじったときを見つけて、**そのあいだに変わったもの**を出す
(`*` は関係のありそうなもの: ユニットのファイル、コマンドやログに出てくる道、名前の似たもの):

```
demo: failed
  failed   2026-12-25 16:40:18  exit 3, 54 times until 2026-12-25 16:41:18
  ran well 2026-12-25 16:40:05 to 2026-12-25 16:40:18
  changed in between (* looks related):
  * 2026-12-25 16:40:18  conf  /etc/demo.conf changed
  it said  demo: /etc/demo.conf: MODE=bad is not a mode  (86 times)
```

| 種類 | 中身 | もと |
|---|---|---|
| `boot` | 起動 (カーネルの版、サービスの数) と電源 (だれが)。前が電源を切る手順なしで終わっていれば、それも | init の `/var/log/init.log` |
| `service` | はじまり、終わり、しくじり (終わりの番号かシグナル、動いていた長さ)、だれが頼んだか | 同じ |
| `pkg` | ap の 1 回ごと (戻しかたも) | `/var/log/aipkg.log` |
| `conf` | `/etc` の変わったファイル。いまあるものの時刻なので、ファイルごとに最後の 1 回だけで、だれが変えたかと、消したものは出ない | `/etc` |
| `do` | aiosd がした apply、rollback、カーネルの入れかえなどと、断ったもの | `/var/log/aiosd.log` |
| `crash` | 落ちたプログラム (下の「落ちたプログラム」。root と wheel) | `/var/log/crash` |
| `kernel` | oom で殺したもの、固まった CPU、こわれた ext4、GPU のしくじり。この起動のものだけ | `/proc/kmsg` |

- AI は aish-sys の `events` (`why` にサービスの名前か `failed`) か、`aios get log.events` で
- `init.log` は 1 行 1 つの JSON (形は user/src/lib/events.rs の頭)。起きては同じに倒れるのをくりかえすものは 1 つにまとめる (数を書くのは
  1 分から、倍々で 1 時間までの間をあけて) ので、いっぱいにならない。1 MiB で `.1` に
- 書くのは init なので、新しい init で起動しなおしてから。その前のことは、`pkg`、`do`、`crash` と 7 日のうちの `conf` だけ
- たしかめるのは test/events.sh と、events.rs の単体テスト

## 落ちたプログラム (aios crash)

プログラムが落ちたら (SIGSEGV、SIGBUS、SIGILL、SIGTRAP、SIGFPE、SIGSYS、abort)、なぜ、どの関数のどの行で落ちたかが、もう残っている。
core を探して gdb で開くことも、もう 1 度落とすこともいらない。

```sh
aios crash                # いちばん新しいものをくわしく、その前のものは 1 行ずつ
aios crash 12             # 12 番 (名前でも: aios crash aiwm)。--json で JSON
aios crash -p 4321        # そのプロセスのもの (残すのを待たない)
```

```
12  2026-12-25 15:24  SIGSEGV  crashme (pid 34, uid 1000)
  why     a pointer to memory that was already unmapped: write at 0x1035173000
  in      inner+0x16a (test/crashme.c:42)
  cmd     ./crashme gone
  exe     /home/ai/crashme
  stack  0  inner+0x16a (test/crashme.c:42)
         1  middle+0x2a (test/crashme.c:57)
```

AI は `aios get log.crash` (aish の `get`) で読む。`aish --mcp` の `run` では、動かしたコマンドが落ちたその答えに、わけが 1 行つく
(`aish: crash: a null pointer: write at 0x10, in inner+0x2b (test/crashme.c:25)`)。端末で打ったときも。

- `why`: null のポインタ、もう munmap した場所、書けない場所、スタックのあふれ、0 での割り算、Rust の panic、assert、こわれたヒープ、
  seccomp に止められた、だれかが送った (その pid) など。落ちた番地とその持ち主、そのページの最近の mmap と munmap から
- `in`: abort や panic の中を飛ばして、はじめの自分のところ。`-g` で作ったものはソースの行まで。strip したものは `ファイル+番地` と、
  近くの文字列。`?` のつく行は、スタックに残っていた値からの当て推量
- `service` と `log`: サービスのものなら、その名前と記録の終わり (panic の文など)。`changed`: 並びに出てくるファイルのパッケージを、1 週間の
  うちに ap が変えていれば、その回と戻しかた
- 同じところで同じに落ちたもの (起きてはまた落ちるサービス) は 1 つにまとめ、`times` に数。新しい 100 を `/var/log/crash/N.json` に残す
- 見えるのは root と wheel。ほかの人は、自分のプロセスの、カーネルがまだ覚えているもの (新しい 8 つ) だけ。秘密を持てるもの (setuid、
  `PR_SET_DUMPABLE` 0) は、スタックもレジスタも残さない。残すものにも、スタックの中身は入れない (並びだけ)
- INT、TERM、KILL で止めたものと、シグナルを自分で受けたものは入らない。5 秒に 10 をこえて落ちたら、こえたものは残さない

カーネルが落ちたときは、次に起きたあと、aiosd がその記録の終わりを `/var/log/crash/kernel-時刻.log` に残す (新しい 8 つ。root と wheel。
doc/debug.md の「カーネルが落ちたとき・止まったとき」)。`aios health` の `panic` が、わけを 1 行で言う。

しくみ: カーネル (kernel/src/crash.rs) が、終わるまぎわのレジスタ、スタック (64 KiB まで)、地図を `/proc/ai/crash/N` に覚える。aiosd
(user/src/lib/crashwatch.rs) がそれを待ち、並びにするのは、落ちたプロセスの人の権利に下げた子 (`aios crash --frames`: 落ちたプログラムの
ファイルは、その人が作ったものなので、root では読まない)。文は user/src/lib/crash.rs、並びは unwind.rs (aish-sys の `stack` と同じもの)。
たしかめるのは test/crash.c (カーネル) と test/crash.sh (ぜんぶ通して)。

## つながらないわけ (aios net)

「つながらない」とき、どこで止まっているかを、下から順にためして言う。はじめにだめだったところがわけで、`→` がつぎに打つもの。

```sh
aios net                        # この機械は外へ出られるか: 口 → 番地 → 道 → ゲートウェイ → DNS → 外 (ap のサーバー)
aios net git.syui.ai            # 名前、道、443 か 80 か 22 が答えるか
aios net 192.168.1.5:22         # そのポート
aios net https://git.syui.ai/   # 証明書と HTTP の返事まで
aios net :3000                  # この機械の 3000 番を、だれが聞いているか、ほかの機械からもつながるか
```

```
ok    link      eth0 is up, 52:54:00:12:34:56, mtu 1500, received 18.7 MiB, sent 256 KiB
crit  address   eth0 has no IPv4 address: none is set, and DHCP is off
                → sudo networkctl reconfigure eth0 asks DHCP again; by hand: sudo ip addr add ADDR/LEN dev eth0
cannot reach the internet: eth0 has no IPv4 address: none is set, and DHCP is off
```

- 終わりの番号は、つながる 0 (言っておくことがあっても)、つながらない 1、打ちまちがい 2。`--json` は health と同じ形
  (`status`、`summary`、`checks`) に、わけの `step`、`why`、`hint` と、1 つずつの `ms`。`-t SEC` は待つ長さ (5 秒)
- つなぐところは、しくじりを分けて言う: ことわられた (機械はいるが、だれも聞いていない)、だまっている (その機械か途中の
  ファイアウォール)、だれもいない (ARP に答えない)、道がない、この機械のファイアウォールが落とした (`/proc/ai/fw`。root と wheel)、
  砂場がゆるさない (`aibox -n`、`--no-net`)。相手のせいでなければ、この側のわけ (番地がない、など) を先に
- 名前は、プログラムと同じ引きかた (`/etc/hosts` も) と、DNS のサーバーごとの問いをいっしょに: そんな名前はない・サーバーが
  引けない・だまっている、を分ける。答えないサーバーがまざっていれば、つながっても warn (新しい名前のたびに遅くなる)。IPv6 の
  番地だけが答えないときも
- 証明書は、期限切れ・まだ・ほかの名前のもの・知らない認証局・自分で作ったもの・この機械の時計ちがい、を分ける
- URL は `https_proxy` などがあれば、それを通って (ap、curl、git と同じ)。ap と fetch は、つながらなかったら打つものを
  (`why: aios net https://...`) 言う
- AI は aish-sys の `net` (`target`、`timeout`) で
- たしかめるのは test/netcmds.sh (番地、道、DNS、ファイアウォールをわざとこわす) と、netcheck.rs、netlook.rs の単体テスト

### ip と networkctl

`ip` は、iproute2 の ip と同じ打ちかたと同じ出しかた (カーネルとは rtnetlink で話す。user/src/lib/rtnl.rs)。`addr` `link` `route` `neigh`
`maddr` `monitor` と、`-4 -6 -br -j -p -s -d -o -h -b`。aios にないもの (bridge、veth、netns、rule、トンネル) は、だまって何もしないのでなく、
ないと言って、かわりのもの (`aibox --no-net` など) を出す。

- 変えられるのは eth0 の番地と、ゲートウェイを通る道 (doc/net.md の「道の表」)。再起動で消えるので、残すなら `/etc/aios.json` の `net` に
- IPv4 の番地をみな消すと、DHCP も止まる (そのときもどしかたを言う)。もどすのは `networkctl reconfigure eth0`
- `networkctl` は systemd の networkctl と同じ打ちかた: `list`、`status [IF]`、`reload`、`reconfigure IF` (.network のファイルを読んで決めなおす。
  なければ DHCP)、`renew IF`、`cat`。番地がつくまで待って (10 秒まで)、ついた番地を言う

## 設定ファイル (/etc/aios.json)

望む状態だけを書く。書いていないものは aios が触らない。

```sh
aios config | sudo tee /etc/aios.json   # はじめは、いまの状態から作る
sudoedit /etc/aios.json                 # 望む状態を書く
aios diff                               # いまとのちがいと、そろえる手順 (動かさない)
aios apply                              # そろえる (aiosd に頼む)。記録は /var/lib/aios/history/N.json
aios history [N]                        # apply の記録
aios rollback                           # ひとつ前の apply の設定に戻す
aios apply --confirm 60                 # ファイアウォールを変えるなら、60 秒のうちに confirm がなければ前の決まりにもどす
aios confirm                            # いまのファイアウォールでよい (もどすのをやめる)
```

- `host.name`: /etc/hostname とカーネル (sethostname)
- `pkg`: 入っていてほしいもの (書いていないものは外さない。rollback は、最後の apply で入れたものを外す)
- `service`: `"enabled"` (enable して動かす) か `"disabled"` (止めて disable)
- `kernel.modules`: /etc/modules-load.d/aios.conf に書き、入っていないものは modprobe
- `user`: いなければ useradd -m。`shell` と `groups` (足すだけ) をそろえる
- `net`: インターフェースごとに `{"dhcp": true}` か `{"address": "A.B.C.D/N", "gateway": ..., "dns": [...]}` (dhcp でも
  `dns` は書ける)。`/etc/systemd/network/00-aios-IFACE.network` に書いて `networkd` で決める。もう書いていない
  インターフェースのものは消す
- `sysctl`: `/etc/sysctl.d/aios.conf` に書き (起動のときに init が入れる)、いまの値がちがうものは今 `/proc/sys` に書く
- `firewall`: nft の決まり (`"rules"`: 文字か行の並び。nft -f の書きかたそのまま: doc/net.md の「ファイアウォール
  (nftables)」) と `"confirm"` (秒、10 から 3600。なくてもよい)

### ファイアウォールと戻せる apply

- apply は nftables のパッケージがなければ入れ、`nft -c -f` でたしかめてから (まちがいがあれば何も変えない)
  `/etc/nftables.conf` に書いて (はじめに `flush ruleset`) `nft -f` で入れ、nftables.service (Before=sysinit.target: sshd
  などが外とつなぐ前) を enable する
- 入れたときの生成番号とファイルのしるしを `/var/lib/aios/firewall.json` に残すので、あとで nft で変えたものも diff に
  出て、apply でもどる。`aios config` は aios が書いた決まりを書き出す。`aios get net.firewall` は基の鎖、決まりの数、
  落とした数、conntrack の数、aios の外で変わったか、confirm を待っているか
- **戻せる apply** (Linux にはない: iptables-apply や netplan try にあたるものを apply そのものに): `confirm` の秒
  (`firewall.confirm` か `aios apply --confirm N`) のうちに `aios confirm` がなければ、aiosd が入れる前の決まり
  (`nft list ruleset` でとっておいたもの)、`/etc/nftables.conf`、aios.json の firewall をもどし、記録に「firewall of N
  reverted (not confirmed)」を残す。待つあいだに電源が切れても、次の起動でもどす (`/var/lib/aios/firewall-pending.json`)。
  AI が ssh ごしに自分を締め出しても、その秒のあとにはまたつながる (VM でたしかめた)。書きかたのまちがいは `nft -c` で
  止まるので、confirm が守るのは「正しいが、つながりを切ってしまう」決まり

```json
{
  "host":    { "name": "aios" },
  "pkg":     ["openssh", "cargo", "base-devel", "git", "aiwm", "mesa"],
  "service": { "sshd": "enabled", "aiwm": "disabled" },
  "kernel":  { "modules": ["virtio_gpu", "virtio_input", "virtio_snd"] },
  "user":    { "ai": { "shell": "/bin/aish", "groups": ["wheel"] } },
  "net":     { "eth0": { "address": "10.0.2.15/24", "gateway": "10.0.2.2", "dns": ["1.1.1.1"] } },
  "sysctl":  { "vm.min_free_kbytes": 8192, "fs.inotify.max_user_watches": 65536 },
  "firewall": {
    "rules": [
      "table inet filter {",
      "  chain input {",
      "    type filter hook input priority filter; policy drop;",
      "    ct state established,related accept",
      "    ct state invalid drop",
      "    iif \"lo\" accept",
      "    tcp dport 22 accept",
      "    icmp type echo-request accept",
      "  }",
      "}"
    ],
    "confirm": 60
  }
}
```

## 自分のファイルの場所 (ai.syui.os/NAME)

どのツールにも共通の決まり (名前、置き場、at/、依存、更新) の本物は、ai/kit の root の `.aikit.json`
(https://git.syui.ai/ai/kit)。ここには ai/os のことだけを書く。

ディレクトリの名前は、公開しているリポジトリの ID (`ai.syui.NAME`)。プログラムの名前 (aiwm、aiclip) では作らない。1 つの
リポジトリにいくつもあるもの (ai/os) は、その下に、ai を取った短い名前で。置き場は役目で分け、名前はどこでも同じにする。

| 役目 | 場所 | ai/os のもの |
|---|---|---|
| 設定 | `~/.config/ai.syui.os` (`$XDG_CONFIG_HOME`) | `wm/config` (aiwm)、`video/config` `video/live` (aivideo)、`vol/config` (aivol)、`sh/config` (aish。`~/.aishrc` も読む)、`voice/config` `voice/elevenlabs` (aivoice)、`ear/config` (aiear。Mac の `bin/aiear-serve.py` は `ear/serve` と `ear/prompt`)、`notify/config` (ainotify)、`mcp.json` `no-mcp` (aios mcp) |
| 消えると困るもの | `~/.local/share/ai.syui.os` (`$XDG_DATA_HOME`) | `box/NAME` (aibox の部屋) |
| 作りなおせるもの | `~/.cache/ai.syui.os` (`$XDG_CACHE_HOME`) | `sh` (aish とプラグイン)、`pkg` (パッケージ)、`images` `rootfs` (container image)、`build` (aios build pkg)、`mcpfs.log` |

- 自分のリポジトリがあるものは、その名前だけ: aiclip は `ai.syui.clip`、aime は `ai.syui.me`、aikey は `ai.syui.key`、ailog は
  `ai.syui.log`、aigpt は `ai.syui.gpt`、aishell は `ai.syui.shell`、airse は `ai.syui.rse`。だれか (did、handle) と `at/` は
  ailog の所だけにあって、aigpt と aishell はそこから読む。キャッシュは、大きくて作りなおせるもののほかは、その中の `cache/`
- コマンドとパッケージ、`/etc` の既定の設定 (`/etc/aiwm/config`) は `aiNAME` のまま
- 場所を決めるコードは user/src/lib/place.rs だけ。新しいプログラムもこれを使い、`~/.config/...` と自分で書かない
- ほかのプログラムが決めているもの (`~/.config/alsa/asoundrc`) と、シェルの `~/.aish_history` は、そのまま

## ssh (量子計算機に強い鍵: mldsa44-ed25519)

aios の openssh (10.7p2、OpenSSL なし。pkg/c/openssh) は、鍵の交換 (mlkem768x25519) も署名の鍵 (mldsa44-ed25519:
ML-DSA-44 と Ed25519 をあわせた IANA の ssh-mldsa44-ed25519。openssh の中の libcrux) も量子計算機に強い。

- `ssh-keygen -t mldsa44-ed25519` で鍵。`ssh-keygen -Y sign` / `verify`、git のコミットの署名 (`gpg.format ssh`) もできる
- クライアント (`/etc/ssh/ssh_config` の終わり): ホストの鍵もユーザーの鍵 (`~/.ssh/id_mldsa44_ed25519`) も
  mldsa44-ed25519 を先に。相手が持っていなければ ed25519。known_hosts にある種類は、OpenSSH がそれを先にする
- sshd: `/etc/ssh/sshd_config.d/mldsa44-ed25519.conf` で、mldsa44-ed25519 の鍵だけで入れる (ホストの鍵、ユーザーの鍵、
  証明書の CA。パスワードはだめ)。sshd_config のいちばん上の `Include /etc/ssh/sshd_config.d/*.conf` で読む (先の値が
  勝つ。sshd_config を書きかえていて .pacnew ができたら、その 1 行を足す)。ed25519 やパスワードでも入れたければ、
  そのファイルを消して `sudo systemctl restart sshd`。ホストの鍵は sshdgenkeys.service が足りないものを作る
- PAM のない sshd は、パスワードの欄が `!` のアカウントを鍵でも入れない。useradd の既定と image の root と ai は `*`
  (パスワードでは入れず、鍵では入れる)。`!` のものは `sudo usermod -p '*' NAME`
- VM でたしかめた: mldsa44-ed25519 の鍵で入れ、ed25519 の鍵、パスワード、ed25519 のホストの鍵はことわる
- まだ見る側がない: Gitea (golang.org/x/crypto/ssh v0.59.0) は ssh-mldsa44-ed25519 を知らず、この鍵を登録できない。
  GitHub はたしかめていない。ai のコミットの署名は gpg のまま
- ai の身元に足すのは `aigpt identity ssh ~/.ssh/id_mldsa44_ed25519` (`ai.syui.gpt.account/ssh` に gpg → ssh と
  ssh → did の署名を置く。たしかめるのは `aigpt identity status`)

## カーネルの値 (/proc/sys と sysctl)

Linux と同じ場所と形。書けるのは root。値の表は kernel/src/sysctl.rs (1 行足せば 1 つ増える)。
数は 0x の 16 進と 0 の 8 進も。test/procsys.c は Linux 7.4 でも通る。いつもの値にするなら
/etc/aios.json の `sysctl` に書く。

| 名前 | |
|---|---|
| `kernel.hostname` | uname の nodename (sethostname と同じ) |
| `kernel.panic` `kernel.softlockup_panic` | 落ちたとき起こしなおすまでの秒数 (既定は 10。0 なら止まったまま、負ならすぐ) と、止まった CPU を見つけたら落ちたことにするか (既定は 1)。はじめの値はコマンドラインの同じ名前 (doc/debug.md) |
| `kernel.ostype` `kernel.osrelease` | 読むだけ。uname の sysname と release (`kernel.uname` で変わる) |
| `kernel.uname` | uname の形 (aios が足したもの)。`aios` (既定。`uname -a` は `aios HOST <aios の版> #1 aikernel aarch64 aios`: はじめとおしりは OS、`#1` のあとはカーネルの名前。おしりは pkg/rust/coreutils の uname-aios.patch) か `linux` (sysname Linux、release `7.4.0-aios-<aios の版>`、/proc/version も Linux の形)。UTS の namespace ごと (子は親のものを受けつぐ。自分で分けた UTS の中の人も書ける)。glibc を静的につないだ Linux のプログラム (公式の protoc など) は release が 3.7.0 より古いと「FATAL: kernel too old」で止まるので、それを動かすところを linux に。aibox --image の中は既定で linux。test/uname.c |
| `kernel.sched_timeslice_ms` | ほかに順番をゆずるまで走る長さ (既定 3。1 から 1000)。長くすると切りかえが減り、短いほど返事が速い |
| `kernel.sched_autogroup_enabled` | 1 (既定) なら、CPU を人ごと、その中をセッションごとに分ける (`/proc/PID/autogroup`。人ごとは aios がえらんだちがい user-share)。0 ならスレッドごと。cpu の cgroup の中のものは、いつもその cgroup で |
| `kernel.sched_wakeup_preempt` | 1 (既定) なら、起こされたもの (音、入力、aiwm など) が CPU を使い続けているものに割りこむ。0 ならタイムスライスの終わりまで待つ |
| `kernel.random.entropy_avail` `kernel.random.poolsize` | 読むだけ。乱数のもとのビット (256 なら ready) と 256。乱数は Linux と同じ作り (BLAKE2s の池と ChaCha20: kernel/src/rand.rs) |
| `kernel.random.boot_id` `kernel.random.uuid` | 読むだけ。この起動の UUID と、読むたびに新しい UUID |
| `fs.inotify.max_queued_events` `fs.inotify.max_user_watches` | inotify にためておくできごとの数 (こえたら IN_Q_OVERFLOW)、1 つの inotify の watch の数 |
| `fs.nr_open` | 読むだけ (開けるファイルの数の上限) |
| `fs.file-max` | みなで開けるものの数 (はじめは RAM の 10 KiB に 1 つ。こえると ENFILE、CAP_SYS_ADMIN は開ける)。`fs.file-nr` は、いまの数、0、上限 |
| `fs.mount-max` | 1 つの namespace のマウントの数 (100000。こえると ENOSPC) |
| `fs.protected_symlinks` `fs.protected_hardlinks` `fs.protected_fifos` `fs.protected_regular` | /tmp のような、だれでも書けて sticky なところで、ほかの人のリンクをたどらない、ほかの人のファイルにハードリンクを作らない、ほかの人の FIFO とファイルを O_CREAT で開かない (Linux の Documentation/admin-guide/sysctl/fs.rst)。既定はどれも 1 (Linux のカーネルは 0 で、systemd が 1 にする) |
| `fs.pipe-max-size` | F_SETPIPE_SZ で広げられる上限 (既定 1048576。2 のべきに切り上げ。CAP_SYS_RESOURCE があればこえられる) |
| `kernel.cap_last_cap` `kernel.ngroups_max` `kernel.overflowuid` `kernel.overflowgid` `fs.overflowuid` `fs.overflowgid` `kernel.pid_max` `kernel.threads-max` `kernel.pty.*` `kernel.sem` `kernel.shm*` `kernel.msg*` `kernel.seccomp.actions_avail` `kernel.arch` `kernel.version` `kernel.tainted` `kernel.sysctl_writes_strict` | 読むだけ。カーネルの限りそのもの。プログラムが起動のときに読む (bwrap は overflowuid がないと動かず、libcap は cap_last_cap、glibc は ngroups_max、ipcs は sem と msg と shm) |
| `kernel.dmesg_restrict` | 1 (既定) なら、カーネルのメッセージを読めるのは root と wheel だけ |
| `net.ipv4.tcp_syncookies` | 外からの TCP のつながりかけがいっぱいになったら、何も覚えずに答える (SYN cookies: doc/net.md)。1 (既定) はいっぱいのときだけ、2 はいつも、0 は使わない (SYN を捨てる) |
| `net.core.somaxconn` `net.unix.max_dgram_qlen` | listen の待ち行列の上限 (既定 4096。Go はこれを読んで backlog にする) と、UNIX のデータグラムの行列の長さ (10) |
| `net.ipv4.ip_local_port_range` `net.ipv4.ip_unprivileged_port_start` | ポート 0 のときに選ぶところ (既定 32768 60999。ソケットごとなら IP_LOCAL_PORT_RANGE。connect が自分で取るポートは、つなぐ先がちがえば分け合える) と、だれでも bind できるはじめのポート (1024。上の下の端はこれより下にできない) |
| `net.ipv4.tcp_keepalive_time` `_intvl` `_probes` `net.ipv4.tcp_congestion_control` | TCP_KEEPIDLE、TCP_KEEPINTVL、TCP_KEEPCNT (7200 75 9) と TCP_CONGESTION (cubic か reno) の既定。この 8 つは NET の namespace ごと (netconf.rs) で、その中の CAP_NET_ADMIN を持つ人も書ける |
| `net.core.rmem_max` `net.core.rmem_default` ほか、`net.ipv4.tcp_rmem` `tcp_wmem` `tcp_fin_timeout` `tcp_retries2` `tcp_syn_retries` `ip_default_ttl` `ip_forward` | 読むだけ (いま使っている値) |
| `vm.memfd_noexec` | memfd_create で MFD_EXEC とも MFD_NOEXEC_SEAL とも言わないもの: 0 (既定) は実行できる、1 は実行できない。2 なら MFD_EXEC も断る (EACCES) |
| `vm.max_map_count` | 1 つのプロセスのメモリの領域の数の上限 (既定 1048576。こえたら mmap などが ENOMEM) |
| `vm.mmap_min_addr` | CAP_SYS_RAWIO のない人が MAP_FIXED などで写せる番地の下の端 (既定 65536)。番地 0 の近くにものを置けないようにする。書くのにも CAP_SYS_RAWIO がいる |
| `vm.overcommit_memory` | メモリの約束 (mmap や brk で、まだ触れていないページ) をどこまで受けるか。0 (既定) は 1 度に RAM とスワップの合計をこえるものだけ断り、1 は断らず、2 は `/proc/meminfo` の Committed_AS が CommitLimit をこえるものを断る (ENOMEM。fork も) |
| `vm.overcommit_ratio` `vm.overcommit_kbytes` | CommitLimit = RAM の ratio % (既定 50) か kbytes + スワップ。片方を書くと、もう片方は 0 になる |
| `fs.suid_dumpable` | euid や egid を変えたプロセスの dumpable (0、1、2。既定 0: doc/syscall.md の「dumpable と /proc/PID の持ち主」) |
| `vm.drop_caches` | 書くだけ (root も読めない)。1 はページのキャッシュ (ext4 のブロックのキャッシュの、だれも写していない書き出しの済んだもの、FUSE の読んだページ)、2 は使われていない名前と inode の覚え (FUSE。サーバーに FORGET が返る)、3 は両方。書くたびに kmsg に「COMM (PID): drop_caches: N」(4 を書くと以後は出さない) |
| `vm.min_free_kbytes` | カーネルのために残す空き (Linux の min の水位。はじめは RAM から決める)。ユーザーのページは、これを割っていれば回収してから取る。すこし上の low を割れば high まで回収する |
| `vm.dirty_expire_centisecs` `vm.dirty_writeback_centisecs` | FUSE の MAP_SHARED で書いたページを、書きはじめてから dirty_expire_centisecs (既定 3000) をすぎたら、dirty_writeback_centisecs (既定 500。0 なら書かない) ごとに書き出す。dirty_writeback_centisecs を 0 でないちがう値にすると、すぐにみな書く (Linux と同じ)。ext4 は 5 秒ごと (これらは見ない) |

```sh
sysctl -a                                  # ぜんぶ
sudo sysctl vm.min_free_kbytes=8192        # 書く (読むのは sysctl NAME)
sudo sysctl --system                       # /etc/sysctl.conf と /etc/sysctl.d/*.conf を入れる (起動のときに init がする)
```

### 時計をネットワークに合わせる (timesyncd)

`timesyncd` (`timesyncd.service`。user/src/bin/timesyncd.rs) が、起動から NTP (SNTP) で時計を合わせつづける。systemd-timesyncd と
同じ役で、設定も同じところ・同じ書きかた (`/etc/systemd/timesyncd.conf` の `[Time]` の `NTP=`。なければ Cloudflare と Google)。

- 0.4 秒より大きいずれはすぐ直し、小さいものは adjtime で少しずつ (カーネルが 1 秒に 500 µs ずつ)。合っていれば、聞く間を 64 秒から
  2048 秒までのばす
- 電池のない PC の RTC は、起動のたびに何年も前に戻る。さいごの時刻を `/var/lib/systemd/timesync/clock` の mtime に残し (10 分ごとと
  止まるとき)、起動したらまずそこまで進めるので、ネットワークがなくても前の起動より前にはならない
- RTC には書かない (Windows といっしょに使う PC の時計をこわさない)
- 時計を変える権限 (CAP_SYS_TIME) だけを持った nobody で動く。NTP の答えは暗号で確かめていない (送った乱数が返ることと、
  2026 年 12 月より前でも 15 年より先でもないことを見る)。サーバーが 2 つより多ければ、1 日より大きいずれは、もう 1 つのサーバーが
  10 秒のうちで同じことを言うときだけ直す
- `timesyncd -q [SERVER...]` は、ずれを出すだけで直さない。記録は `journalctl -u timesyncd`、合っているかは adjtimex の status
- test/timesyncd.c (にせのサーバーで、root で)

### 値をくらべる (aios tune)

`aios tune NAME=V1,V2,... [-n N] [--apply] [--json] -- CMD...` は値を順に変えて、同じ仕事の時間をくらべ、終わったら
元の値に戻す。`--apply` でいちばん速かった値を `/etc/aios.json` の `sysctl` に書いて `aios apply` する (root)。

```sh
sudo aios tune kernel.sched_timeslice_ms=10,20,50,100 -n 3 -- 'make -j8'
sudo aios tune kernel.sched_timeslice_ms=10,50 --apply -- 'cargo build --release'
```

書きこみの形は Linux と同じ: writev は入れ物みなで 1 つの値 (sysfs と cgroup も)。同じ口への 2 つめの write は、数なら何も
しないで受けとり、文字列 (hostname、domainname、uname) ならその位置のつづき。だから「値」と「改行」に分けて書いても決まる。
test/kernwrite.c

## 砂場 (aibox)

`aibox [-w PATH]... [-W PATH]... [-n PORT]... [--no-net] [--tmp] [--root] [--deny SYSCALL,...] [--kill SYSCALL,...]
[-v] [--] CMD` は CMD (なければ $SHELL) を砂場の中で動かす。landlock、seccomp、namespace (どれも Linux と同じ
システムコール) を使う。user/src/bin/aibox.rs。

- 読む・動かすのはどこでも。書く (作る・消す・名前を変える) のは、いまのディレクトリ、`/tmp`、`/dev` と `-w` の下だけ。
  `-W` は `-w` と同じだが、なければだまって飛ばす (`~/.cargo` のように、入れたら使うもの)
- 見えないもの: 打鍵と音の装置 (`/dev/input`、`/dev/snd`)、画面 (`/dev/dri/card*`、`/dev/fb0`。GPU の計算に使う `renderD*` は
  見える)、`/run/user` (aiwm、aiterm、vim などの口)。ここから外の窓に打てると、砂場の外でコマンドが動いてしまう (aiwm は、
  つないだプログラムの仮想キーボードを本物と同じにあつかう)。要るときは名前を言う: `aibox -w /dev/snd -- aplay x.wav`、
  窓を出すなら `-w /run/user/1000` (そうすると、外にも打てる)
- `--no-net` で NET を分ける: 中には lo だけで、中どうしの 127.0.0.1 はつながり、外へは TCP も UDP もとどかない。
  `-n PORT` は NET を分けずに、landlock で TCP をその口だけに
- UTS、PID、マウントの表はいつも分ける (CMD は中の 1 番で、外のプロセスは見えない)。`--tmp` で /tmp を空の tmpfs に。
  `--root` で中では uid 0 に見せる (できることはふえない: root でないと動かないと言うインストーラなどのため)
- ptrace、mount、モジュールの読みこみ、reboot など深いところのシステムコール (user/src/lib/seccomp.rs の `DEFAULT_DENY`)
  は EPERM。`--deny` で足し、`--kill` のものは呼んだら止める
- 子にも引き継がれ、外せない。中で重ねると、もっと狭くなるだけ。`sudo` (setuid) は効かない。かかっているかは
  `/proc/self/status` の `NoNewPrivs` と `Landlock` (層の数)
- container image を動かすのは `aibox --image`、compose.yml なら `aibox compose up` (doc/image.md の「aios の上で動かす (aibox --image)」)。メモリやプロセスの
  数の上限、cap を捨てること、ネットワークを分けること (`-p 8080:80` で口をあける) など、守りはもっと強い (同じところの
  「守り」と「ネットワーク」)
- システムコールの番号は arch ごと (libc の SYS_*)。x86_64 では、x32 の番号で呼んだら止める

### 部屋 (aibox new)

残る砂場。自分の根 (aios の base) と家 (/root) を持ち、`rm` まで残る。machinectl と systemd-nspawn のようなものだが、root も
docker もいらない。user/src/lib/room.rs。

```sh
aibox new work                          # 作る (パッケージから。83 MiB くらい)
aibox new -b ~/src:/src web             # 外のディレクトリを見せる (:ro なら読むだけ)。--no-net、--image IMAGE も
aibox new --uname linux src             # 中の uname を Linux の形に。./configure や cmake でソースから作るなら (aios を知らない)
aibox shell work                        # 入る。止まっていれば起きる。aibox shell work CMD ... でもよい
aibox ls                                # 一覧 (* は、新しい端末を開く部屋)
aibox clone work try                    # まるごと複製 (止めてから)
aibox stop work / aibox rm try
aibox use work / aibox use --none       # 新しい端末を開くところ。aibox toggle で、外と前の部屋を行き来
```

- 中では uid 0 に見えて (本当は外の自分)、`ap -S` でパッケージを足せる。外には入らない
- 中から見えないもの: 外のファイル (`-b` のもののほか)、外のプロセス、/run/user、/dev の装置 (null、zero、full、random、urandom、
  tty と、部屋だけの pts だけ)、カーネルの記録と /proc/ai。できないこと: 砂場のものに加えて、setns、syslog
- 分かれないもの: ネットワーク (`--no-net` で分ける。なければ、外の 127.0.0.1 の口にもつながる)、CPU とメモリの量
- いるあいだだけ動く。だれもいなくなれば止まる (10 秒おきに見る)。/tmp と /run は、止まると消える。うしろで動かしつづけるなら、
  対話のシェルで `&`、`aibox shell work -- sh -c '...'` では `nohup` か `setsid` をつける (端末の持ち主が終わると、前にいる
  ものに HUP が行く: ssh -t と同じ)
- 端末は部屋のために新しく作る。外の端末の口は渡さない (残ったものが、あとから外の打鍵を読めないように)。/dev/pts は部屋だけの組
  (devpts。番号は 0 から) なので、tmux や script や vim の :terminal も動き、外の端末は番号が同じでも開けない
- 動いているかは、部屋の外にいる見はり役のロックをカーネルに聞く (書いた番号は信じない)。見はり役が死ねば、部屋も終わる
- aiwm では、バーの箱のアイコンで選ぶ: ふちだけの白い箱は外、色のついた箱は部屋。押すと窓が出て、Outside と部屋の名前を選ぶのが切りかえ、
  New room で作る (窓を閉じても続く。しくじったわけは、次に開いたときにも出る)。キーは `$mod+Shift+b` (`aibox toggle`)
- aiterm は、部屋を選んであれば `aibox term` を動かし、窓の題が部屋の名前になる。`-e` のコマンドと、もう開いている端末は変わらない。
  部屋に入れなければ (こわれた、消えた、aibox がない)、わけを出すだけで、外のシェルは開かない
- 置き場は `~/.local/share/ai.syui.os/box/NAME`。部屋と同じ名前のコマンドを砂場で動かすなら `aibox -- ls`

たしかめ: test/aibox-room.py (中から出ようとする test/room.c、端末の test/roomtty.c)、test/aibox-bar.py (アイコン、窓、aiterm)。

Claude の MCP のサーバー (`/etc/claude-code/managed-mcp.json`) も砂場の中で起きる。aish は
`aibox -W ~/.cache -W ~/.cargo -w /proc/ai/ctl -- aish --mcp` (`/proc/ai/ctl` は doc/debug.md の「カーネルの中を見る
(/proc/ai)」のスイッチ)、アイの記憶 (aigpt) は `aibox -W ~/.cache -W ~/.config/ai.syui.log -- aigpt server`
(managed-mcp.json があると `aigpt setup` の `claude mcp add` は効かないので、ここに置く)。Claude が動かすものはみな、
Claude を起こしたディレクトリの中にしか書けない。root のする操作は `aios do` を通す。

### MCP のサーバーをファイルに (aios mcp と ~/mcp)

`aios mcp [-q|-r|-u] [DIR]` (user/src/lib/mcp.rs) は、同じ MCP のサーバーを mcpfs で DIR (既定 `~/mcp`) にマウントし、
人やほかのプログラムからファイルとして使えるようにする。

- mcpfs のパッケージ (`ap -S mcpfs`) があれば、ログインのときに /etc/profile.d/aios-mcp.sh がうしろで `aios mcp -q` を
  呼び、managed-mcp.json のサーバーを同じコマンド (aibox の中) で起こしてマウントする。もうマウントしていれば何も
  せず、切れていれば (ENOTCONN) やりなおす。ログアウトしてもマウントは残る (ログは `~/.cache/ai.syui.os/mcpfs.log`)
- ツールはコマンドになる: `~/mcp/tools/read_core`、`~/mcp/aish/tools/run --cmd 'ls'`、`~/mcp/search WORD`、`--help` で
  使い方。zsh やスクリプト、MCP を話せないローカルの AI からも、Claude と同じアイの記憶とシェルが使える
- 外すのは `aios mcp -u`、ログインでしないのは `~/.config/ai.syui.os/no-mcp` を作る。aish --mcp の中では呼ばない (aibox の
  中はマウントできない)
- aish はログインシェル (argv[0] が -aish、`-l`、`--login`) なら、`-c` やスクリプトのときも /etc/profile と ~/.profile
  を読む (bash と同じ。`su - USER -c CMD` でも /etc/profile.d のものが効く)

外の MCP サーバーは `~/.config/ai.syui.os/mcp.json` (Claude の .mcp.json と同じ形の mcpServers) に書くと、`~/mcp/NAME/tools/...`
(コマンド) と `~/mcp/NAME/resources/...` (読むだけのファイル) になる。書きかえたら `aios mcp -r`。url は streamable HTTP
(type が sse の古い形はつなげない)、`${VAR}` と `${VAR:-既定}` はいまの環境から。headers は `Authorization: Bearer ...`
だけ (トークンは mcpfs-fusefs の環境でわたし、引数には出さない)。ほかの headers のもの、同じ名前のもの
(managed-mcp.json が勝つ) は飛ばして言う。つながらないサーバーは外して、のこりでマウントする。

```json
{"mcpServers": {
  "deepwiki": {"type": "http", "url": "https://mcp.deepwiki.com/mcp"},
  "github": {"type": "http", "url": "https://api.githubcopilot.com/mcp/",
             "headers": {"Authorization": "Bearer ${GITHUB_TOKEN}"}}
}}
```

## ローカルの AI (llama.cpp)

aios の中で LLM を動かす。推論エンジンは llama.cpp (pkg/c/llama.cpp。CPU だけ、静的)、モデルは GGUF、常駐するのは
`llama-server.service`。どれも aios.img には入れない (大きいので)。aios のモデルは Hugging Face の
[syui/ai](https://huggingface.co/syui/ai) (`ai.gguf`。ゼロから作る `ai-origin.gguf` は
[syui/ai-origin](https://huggingface.co/syui/ai-origin)) にあり、`aimodel` パッケージ (pkg/c/aimodel) が取ってくる:

```sh
sudo ap -S aimodel curl                    # llama.cpp も入り、モデルを取ってくる (llama-server は動かさない)
llama cli                                  # 端末で話す (/exit か Ctrl-C で終わる。/clear で最初から)
sudo systemctl enable --now llama-server   # API もほしいとき、いつも動かすなら (llama cli はそれにつなぐ)
curl -s http://127.0.0.1:8080/v1/chat/completions -H 'Content-Type: application/json' \
  -d '{"messages":[{"role":"user","content":"こんにちは"}]}'
aimodel status                             # 置いてあるものと配っているもの (sha256)
sudo aimodel pull                          # 変わっていれば取りなおす (動いている llama-server は起こしなおす)
sudo aimodel pull origin                   # ai-origin.gguf を models/ に置く (llama-server は ai.gguf のまま)
llama completion -m /var/lib/ai/models/ai-origin.gguf -p "Once upon a time" -n 150 -no-cnv   # 書き出しのつづき
llama bench                                # この機械での速さ (prompt と生成の tokens/s)
```

ほかのモデルを手で置くときは、aimodel を入れずに `sudo ap -S llama.cpp curl`、`MODEL.gguf` を `/var/lib/ai/models/` に置き
`sudo ln -sf models/MODEL.gguf /var/lib/ai/model.gguf` (aimodel を入れると、このリンクはそちらのものになる)。

### llama と llama-server

- `llama` (`/opt/c/bin/llama`) は upstream の 1 本にまとめたもの (serve、cli、completion、bench、quantize …)。CPU の命令
  ごとに 3 本 (armv8.0、armv8.2 + dotprod: Apple M1 など、armv8.6 + i8mm: Apple M2 から) あり、/proc/cpuinfo の Features
  (doc/hw.md の「CPU の印」) を見て選ぶ (`LLAMA_CPU=armv8.0` で手で)
- `-m` も `LLAMA_ARG_MODEL` もなければ `/var/lib/ai/model.gguf`。モデルを言わない `llama cli` は、llama-server.service
  が動いていればそれにつなぎ (モデルをもう 1 つ読みこまない。読みこみ中なら待つ)、なければ自分で読みこむ。ファイルや
  パイプへは `--simple-io` (`llama cli -p "こんにちは" -st --simple-io > out.txt`。`-st` は 1 回だけ答えて終わる)
- `llama-server.service` は base の /etc にあり、`/opt/c/bin/llama` と `/var/lib/ai/model.gguf` があるときだけ起きる。
  はじめは有効にしない (aimodel も base もしない): モデルは起動のたびに読みこむので、メモリの少ない aios ではほかが
  動けなくなる。話すときに `sudo systemctl start llama-server`
- nobody で、127.0.0.1:8080 に OpenAI と同じ API (`/v1/chat/completions`、`/v1/completions`、`/v1/embeddings`、
  `/v1/models`) を出す。Web UI はない。外からは ssh の転送で (`ssh -L 8080:127.0.0.1:8080`)
- 設定は `/etc/systemd/system/llama-server.service.d/local.conf` に `[Service]` と `Environment=LLAMA_ARG_THREADS=4` など
  (llama serve --help の LLAMA_ARG_*)。会話の長さは 4096 (`LLAMA_ARG_CTX_SIZE`。言わなければモデルの学んだ長さの
  KV cache を取ろうとして `failed to fit params`)。考えごと (thinking) はしない (`LLAMA_ARG_REASONING=off`。させるなら
  `auto`、`llama cli` は `--reasoning on`)
- モデルは mmap で読む。RAM はモデルの大きさと KV cache の分がいる。ai.gguf (Gemma 4 E2B、3.4 GB) は llama-server で
  1.8-2.7 GB ほど。Mac の aios (ふつう 2G) では `AIOS_MEM=3G ./bin/run.sh` で (hvf は 3G まで)

### aish から話す (aish-local)

- 見つからなかったコマンドの行 (打ちまちがいや、言葉で書いたこと) は、claude があれば Claude に (aish-claude)、
  なければ llama-server に (aish-local) 渡し、答えを届いたところから出す。`AISH_AI=local` なら claude があっても
  こちら。答えるだけで、コマンドは動かさない
- 15 分以内の 4 つまでのやりとりを `~/.cache/ai.syui.os/sh/local.json` (0600) に残して続けて話す。llama-server が止まって
  いれば、ふつうの command not found (モデルを置いてあれば、起こし方を 1 度だけ出す)
- `AISH_LOCAL_URL` (既定 `http://127.0.0.1:8080`。OpenAI と同じ API ならほかのものでも)、`AISH_LOCAL_SYSTEM` (モデルへの
  前置き。空ならなし)、`AISH_LOCAL=0` で止める
- `~/mcp` がマウントしてあれば、`AISH_LOCAL_TOOLS` (`~/mcp` からのパスを空白で分けて。既定は記憶を読むだけの
  `aigpt/tools/read_core aigpt/tools/read_identity aigpt/tools/read_memory`) をモデルに OpenAI の `tools` として渡す
  (入力の形と説明は、mcpfs が置いた xattr の `user.mcp.input_schema` と `user.mcp.description`)。モデルが呼ぶと
  `aish: ai → ~/mcp/aigpt/tools/read_core {}` と出してそのファイルを動かし、答え (4 KiB まで) を渡して答えなおさせる
  (4 回まで)。書くもの・動かすもの (`aigpt/tools/save_memory`、`aish/tools/run`) は自分で足したときだけ

### モデル (aimodel)

- `aimodel pull|status|rm [NAME]`: なければ `ai` (`ai.gguf`。`/var/lib/ai/model.gguf` をそれに向けて llama-server を
  起こしなおす)、`origin` は `ai-origin.gguf` (置くだけ。ゼロから作った 15.7M のモデルで、会話ではなく書き出しの
  つづきを書く。一度に見るのは 256 トークン)、ほかは `ai-NAME.gguf`
- 取ってくるところは `/etc/aimodel.conf` (`URL` と `SUM`)。`SUM` を空にして `API` に Gitea の contents API を書くと、
  git に置いたものからも取れる。どちらも空なら、置いてあれば取らず、`aimodel pull -f` でいつも取る。sha256 で
  変わったかを見て、取ったものもたしかめてから入れかえる
- パッケージはスクリプトと設定だけ。入れたときと上げたときは `aimodel pull` (取れなくてもしくじらない。有効かどうかは
  変えない)、消すときは `aimodel rm` (llama-server を止めて、取ってきたモデルとリンクを消す) と
  `systemctl disable llama-server`
- モデルを替えるときは、Hugging Face の syui/ai に `ai.gguf` を push する (git-lfs)。sha256 は git-lfs の指し先
  (`/raw/main/ai.gguf`) から読むので、別に置くものはない。ai/os の git には入れない

## 日本語入力 (aime)

`ap -S aime` (git.syui.ai の ai/me)。mozc の辞書のラティスを下書きにして、zenz (かな漢字変換の言語モデル、
llama.cpp) で文脈ごとたしかめて変換する。変換のサーバー、入力メソッドのフロント、バーのアイコンが 1 つの静的なバイナリ (llama.cpp の C++ は Zig の libc++)。

- 入れると aiwm のバーに「A」が出る (`aime bar`。ai/me の wayland/src/bar.rs)。押すと小さな窓で、ひらがなか英数をえらぶ。
  はじめは「辞書を取ってくる」も出るので、押す (`aime setup` と同じ: 辞書 (122 万語の sysdict.bin) とモデル (zenz-v3.2-small、
  Q5_K_M) を `~/.cache/ai.syui.me` に。130 MB ほど。出したものは `~/.cache/ai.syui.me/setup.log`)
- 半角/全角 か ctrl+space で あ / A、space で変換と候補 (数字でえらぶ)、enter で確定。
  切りかえのキーと `debug` は `~/.config/ai.syui.me/config.json`
- `aime bar` が、変換のサーバー (`aime serve`。`~/.cache/ai.syui.me/aime.sock`) と入力メソッドのフロント (`aime wayland`) を動かしておく (config の exec はいらない。
  終われば動かしなおし、aiwm といっしょに終わる)。モードは `~/.cache/ai.syui.me/mode` の「あ」か「A」で、ほかから書いても切りかわる
- x86_64 では AVX2 と FMA のある CPU がいる (Haswell、Zen から)
- aiwm は sway と同じ入力メソッドのしくみを持つ: クライアントの入力欄は text-input-v3、aime は input-method-v2 で
  キーをつかむ (bindsym のあと)。下書きと確定した字は、作業中の窓の enable した入力欄へ。使わないキーは
  virtual-keyboard-v1 で作業中の窓へ戻る。候補の窓 (input popup surface) は入力欄のカーソルのすぐ下 (はみ出すなら上) に。
  作業中の窓を移ると、前の入力欄は leave で disable し、下書きは捨てる
- 入力欄がカーソルの場所を言わないとき (set_cursor_rectangle がない)、下書きは aiwm がかわりに描く (候補の窓もそこに): さいごに押した
  ところのすぐ上、まだ押していなければ窓の下のほう。Unreal Engine の Linux 版は、確定した字しか見ず、打っているとちゅうの字を
  捨てるので、airse の中で打つと、これが出る (`test/aiwm-draft.py`)
- aiterm は text-input-v3 の入力欄を持ち、下書きをカーソルのところに下線つきで描き、確定した字をシェルへ送る。GTK
  (firefox) も text-input-v3 を使う
- 候補の窓のフォントは `fc-match 'sans-serif:lang=ja'` で探し (fontconfig の道具)、なければ aifont
- たしかめ: `test/aime.py --kernel .` (バーのアイコンと窓。変換のサーバーとフロントはまね)

## 改造 (aios src / build / install)

```sh
aios src                       # /usr/src/aios に aios のソース (なければ git clone、あれば git pull)。wheel の人が書ける
aios build kernel              # AIOS_INITRD=none でビルドし、target/Image (起動できる形) を作る (aarch64 だけ)
aios install kernel [IMAGE|PACKAGE]   # 新しいカーネル (なければ /usr/src/aios/target/Image) を試す (aiosd)
aios install kernel --revert   # 試すのをやめる (試していなければ /boot/Image と /boot/Image.prev を入れかえる)
aios build pkg NAME|DIR [-o DIR]   # PKGBUILD からパッケージを作る (NAME は /usr/src/aios/pkg/*/NAME)
aios install pkg FILE...       # 作ったパッケージを入れる (aiosd が aipkg -U で)
```

- `aios src` には git が要る (`sudo ap -S git`。aiosd が /etc/gitconfig の safe.directory に足す)
- 前のカーネルは起動の一覧に「aios (previous kernel)」(`/boot/loader/entries/prev-aios.conf`) として出る (一覧が出るように、
  loader.conf の `timeout 0` は 3 秒にする)
- PACKAGE は aikernel のパッケージ (`aikernel-*.pkg.tar.zst`)。中の boot/Image を試す (起動しなかった版を、もう一度試すときも:
  `/var/cache/aipkg` に残っている)。ほかの CPU のカーネルは受けとらない (user/src/lib/image.rs)
- **`ap -Syu` で aikernel が上がるときも、同じように試す** (下の「パッケージで上げたとき」)
- x86_64 のカーネルは NVIDIA の部品とあわせて建てる。それに要る clang がまだ aios のパッケージにないので、開発のマシン (Linux か Mac) で
  `CARCH=x86_64 bin/mkpkg.sh pkg/rust/aikernel` で作り、そのパッケージを aios に運んで試す

### 新しいカーネルを試す (boot counting)

新しいカーネルは、起動できるとわかるまで `/boot/Image` にしない。試すのは systemd-boot と同じ boot counting
(Automatic Boot Assessment) なので、ローダーは aiboot でも systemd-boot でもよい (user/src/lib/trial.rs):

1. `aios install kernel` で aiosd が新しいものを `/boot/Image.new` に置き、試す entry `/boot/loader/entries/aios-new+1.conf`
   を作る (`+1` が残りの回数。`sort-key aios` で一覧の先頭になり、loader.conf の `default aios*` に当たる。options は
   aios.conf のものに `aios.new=1` と、下の「ひとりで戻る」のものを足したもの)
2. ローダーは数える名前の entry を起動する前に、名前を `aios-new+0-1.conf` に変える (残り 0、済んだ 1)。残りが 0 の
   entry は一覧のうしろに並ぶので、次の起動では default が `aios.conf` (いまの /boot/Image) に当たる
3. aiosd が動くと (systemd-bless-boot の役。起動ごとに 1 度だけ): `aios.new=1` で起きていれば、/boot/Image を
   /boot/Image.prev に、/boot/Image.new を /boot/Image にして、試す entry を消す。ほかのもので起きていれば、試すのをやめて
   (entry と /boot/Image.new を消す) わけを残す: `unfinished` (ローダーが試したのに aiosd まで来なかった)、`load` (UEFI の
   LoadImage が読めなかった。aiboot はその場で次の entry へ行き `aios.fallback_why=load` を渡す。systemd-boot では
   `unfinished`)。一覧でほかのものを選んだときは `chosen` で、まだ試していないので、そのまま次の起動で試す。
   `/var/log/aiosd.log` に `{"op":"boot",...}` で残り、`aios get boot.last` の `result` と `why` で読める

**ひとりで戻る**: そばにだれもいなくても (リモートの AI が上げたとき) 戻れるように、試す entry には `panic=10` (落ちたら 10 秒で
起こしなおす)、`softlockup_panic=1`、`softdog.soft_active_on_boot=1 softdog.soft_margin=300 softdog.soft_panic=1` (起動のときから
番犬が数え、aiosd が 5 分のうちに来なければ落ちたことにする。doc/debug.md) を足す。aiosd は、起動できたら番犬を止め、`panic` と
`softlockup_panic` を aios.conf のとおりに戻す。それでも起きなおさない止まりかた (割り込みを止めたまま、カーネルの入口) なら、電源を
入れなおす (リセット) だけで前のものに戻る。/boot/Image は試すあいだも変わらない。

試せるのは、UEFI で起き、/boot が ESP で、ローダーが数えの付いた entry を知っていて (aiboot か systemd-boot)、loader.conf の default が
試す entry に当たり、aiosd が動いている機械 (trial.rs の `can`)。ちがえば `aios install kernel` は、わけを言って断る。

### パッケージで上げたとき (ap -Syu)

`ap` は、aikernel を上げるとき、試せる機械なら新しいカーネルを /boot/Image でなく /boot/Image.new に置いて、上と同じに 1 回だけ
試す。終わりに `the new kernel is on trial: reboot to use it` と出る。

- `ap -Q` の版は、再起動の前でも、起動しなくて前のものに戻ったあとでも、新しい版のまま (パッケージのほかのファイルは入っている)。
  `uname -r` とちがえば `aios health` の `boot` が言う: 戻ったあとなら warn (`the new kernel did not come up`) と、もう一度試すコマンド
- つぎの版が出れば、また試す。同じ Image のパッケージを入れなおすと、試すのをやめる
- x86_64 で `nvidia` もいっしょに上がっていたら、前のカーネルに戻ったあと、ライブラリとカーネルの中の RM の版が合わないので GPU は使えない
  (ssh と字の画面は使える)。`sudo ap undo` で、その回をまるごと戻す
- 試せない機械 (`qemu -kernel`、ラズパイ、ほかのローダー) では、これまでどおり /boot/Image をその場で置きかえ、わけを 1 行出す

たしかめるのは `test/vm-boot.sh [--new] [--sdboot]` (開発のマシン): aios.img の VM (-snapshot) に、起動するもの、読めない
もの、止まるもの (`AIOS_TEST_HANG=1` でビルドしたカーネル) を入れて再起動し、/boot/Image がもとのままか、わけ (why) を
見る。だれもリセットしないで戻ること (落ちるもの、aiosd まで来ないもの) と、パッケージで上げたときも。`--new` はこのソースの aiboot、
aiosd、aios、ap を入れてから。`--sdboot` はローダーを本物の systemd-boot (Debian 13 の
systemd-boot-efi 257) にする。x86_64 (UEFI の PC) では `test/mkusb.py --install [--new] [--kernel IMAGE]`: 公開しているパッケージの
USB のイメージで起こし、同じことと `--revert`、受けとらないもの (ほかの CPU のカーネル、カーネルでないもの) を見る。

### パッケージを作る (aios build pkg)

`aios build pkg` は bin/mkpkg.sh と同じものを aios の中で作る (user/src/lib/mkpkg.rs)。PKGBUILD の関数 (pkgver prepare
build package) は zsh を sh のふり (`emulate -R sh`) で動かす (aios に bash は入れない。pkg/ の PKGBUILD みなと ap の
.INSTALL を bash と同じに読めることはたしかめた)。ソース (git+、http(s) は fetch、横のファイル)、sha256、.PKGINFO、
tar と zstd はこちらでする (zstd のコマンドがなければ ruzstd で。速いが -19 ほどは縮まない)。作業の場所は
~/.cache/ai.syui.os/build/NAME。root はいらない (ファイルの持ち主は tar の中で root にする)。
