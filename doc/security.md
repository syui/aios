# 守り (AppArmor、監査、capability、seccomp、Landlock、マウント、ASLR)

Linux と同じ書きかたの決まりで守るしくみ: AppArmor のプロファイル、監査 (NETLINK_AUDIT と auditctl のルール)、
capability の 5 つの組、seccomp の user notification、Landlock。LSM のつなぎかたとフックの順 (landlock が先) は
doc/kernel.md の「core と extra のつなぎかた」。

## AppArmor (Linux と同じプロファイル)

AppArmor のプロファイル (文字で書いた決まり) は、Linux と同じく apparmor_parser がバイナリにして
/sys/kernel/security/apparmor/.load (足す) か .replace (足すか入れかえる) に書き、.remove に名前を書くと外す
(kernel/src/apparmor.rs、securityfs.rs)。

### プロファイルを読む

- バイナリのほどき方は Linux 7.3 の policy_unpack.c と同じ。ファイルの決まりは DFA (match.c。表は big endian) で、パスを
  通してたどりついた状態の許しを見る。表は読むときにみな確かめる (Linux の paranoid_load と同じ)
- apparmor_parser はカーネルが名のること (apparmor/features) を読んで形を選ぶ。aios が名のるのは v5〜v7 の版と許しの表
  (permstable32)、ファイル、capability (caps/mask)、ネットワーク (network_v8 と、network_v9 の af_unix と af_inet)、signal、
  ptrace、mount、change_hat、change_profile と change_onexec。古い apparmor_parser の形 (許しを DFA の accept にうめこむ) は、
  policy_compat.c と同じく読むときに許しの表へ移す
- .access で「このプロファイルでこの文字列は」を聞ける (libapparmor の aa_query_label)。/sys/kernel/security/lsm は
  capability,landlock,apparmor。apparmor/policy/ は Linux と同じ形 (profiles/NAME.N/ の N は読みこんだ順で、入れかえても
  変わらない: aa-status が見る。raw_data/ は空で、バイナリはとっておかない)
- LSM のシステムコール (Linux 6.8) lsm_get_self_attr、lsm_set_self_attr、lsm_list_modules (libapparmor は /proc/self/attr
  より先にこれを使う。答えるのは AppArmor だけ。番号は capability 100、apparmor 104、landlock 110)

### ラベルと exec

- プロセスのラベル (cred の apparmor) は fork で受けつぎ、使うたびにプロファイルを名前で引く (入れかえれば新しいものに、
  外されれば unconfined に: Linux の proxy と同じ)
- exec: 決まりのないプロセスならパスでつくもの (attach。いちばん長く文字どおりに合ったもの)、決まりのあるものなら exec の
  許しの行き先 (ix、px、cx、ux。大文字は AT_SECURE で、ld.so が LD_* を見ない)。#! のスクリプトはスクリプトのパスで 1 度だけ
- 行き先のプロファイルで、プログラム (と ld.so) に r と m があるかを見なおし (exec_map_ok: Linux の binfmt_elf の mmap)、
  なければ file_mmap の DENIED を記録して exec のあとで SIGSEGV。ふつうのプロファイルが abstractions/base で ld.so の mr を
  持つのはこのため
- /proc/PID/attr (と attr/apparmor) の current は「名前 (モード)」。exec に "exec NAME" を書くと次の exec で (onexec)、
  current に "changeprofile NAME" を書くといま移る (change_profile の許しが要る。no_new_privs ならほかへは移れない)
- change_hat: プロファイルの中の `^NAME { ... }` (子のプロファイル "親//NAME") には、current に "changehat TOKEN^NAME"
  (TOKEN は 16 進。\0 で区切っていくつも書け、はじめにあるものに入る) で許しなしで入れる。hat の中からは兄弟の hat へ移れ、
  "changehat TOKEN^" で前のプロファイルに帰る (attr/prev)。TOKEN がちがえば `info="failed token match"` と記録して SIGKILL
  (当てずっぽうをふせぐ。Linux と同じ)。"permhat" は入れるかを見るだけ。exec で TOKEN は消え、fork では受けつぐ

### ファイルと capability の決まり

- 見るのは open (読む、書く、O_APPEND は a、O_CREAT は c)、作る (O_CREAT、mknod、mkdir、symlink、AF_UNIX の bind)、消す、
  rename、link (l)、truncate、chmod、chown、stat (getattr)、実行して写す mmap (m)、ロック (k)。ディレクトリは名前の終わりに
  / をつけて見る
- enforce なら EACCES と DENIED、complain なら許して ALLOWED、audit は AUDIT、deny は complain でも止めて記録しない、kill
  なら SIGKILL。記録は Linux の dmesg と同じ形 (`audit: type=1400 audit(...): apparmor="DENIED" operation="open"
  class="file" profile=... name=... requested_mask="r" denied_mask="r" ...`) で、下の「監査 (NETLINK_AUDIT)」の口へ
- capability は、そのプロファイルの `capability` の許しにあるものだけ (capget の effective と permitted もせばめる。
  complain ならみな)。止めれば `operation="capable" class="cap" capname="dac_override"` と記録 (同じものは 1 秒に 1 度)
- プロファイルのついたプロセスは、大きなロックなしの道 (syscall::fast) を通らない

### ネットワーク (network_v8 と AF_UNIX)

- ソケットの作る、bind、connect、listen、accept、送る、受ける (read と write も)、getsockname と getpeername、sockopt、
  shutdown を (family、type、protocol) の DFA で見る。ネットワークの決まりのないプロファイルはソケットをみな止める (Linux と同じ)
- stream をつなぐときは自分が connect send receive、相手のソケットのラベルの決まりで accept send receive。dgram は自分が
  send、相手のラベルで receive (ソケットは作ったプロセスのラベルを持つ)
- ほかのラベルで開いたソケットを読み書きするときは、いまのプロファイルで見なおす (Linux の aa_sock_file_perm。決まりの
  ないプロセスが開いたものは、わたされたものとして見ない)。入口は sysfile.rs の verify_area
- AF_UNIX (af_unix.c の network_v9): apparmor_parser 5.0 は unix の決まり (`unix (bind, listen) type=stream addr=@NAME,` や
  `unix (send) type=dgram peer=(addr=@NAME, label=NAME),`) を v9 の形で作り、aios は自分の番地とラベル、cmd、相手の番地と
  ラベルまで DFA をたどる。パスの名前のソケットはファイルの決まりで見る (unix_fs_perm)。`network unix stream,` は unix の
  すべてを許すので、細かく止めたいときは unix の決まりで書く

### AF_INET

af_inet.c の network_v9。aios がえらんだちがい (apparmor-inet) で、表は doc/linux.md の「aios がえらんだちがい」。

Linux 7.3 (と次の apparmor-next) の af_inet.c は番地を記録に書くだけで、許すかは (inet, type, protocol) で決め、features
でも af_inet を名のらない。すると apparmor_parser は `network inet stream ip=127.0.0.1 port=8080,` や
`peer=(ip=... port=...)` の ip= と port= を落として (inet, type) の決まりにする: allow は書いたよりも広く許し、deny は広く
止める (`deny network (connect) inet stream peer=(port=25),` が stream の connect をみな止める)。

aios は af_inet を名のり、apparmor_parser 5.0 が作る番地の決まり (network.cc の gen_net_rule) を、それを読む Ubuntu の
カーネルの af_inet.c と同じ順でたどる: (inet, type)、protocol、自分の番地 (種類、port、長さ、ip)、ラベル。listen と sockopt
はそのあとの cmd、connect と送る受けるは相手の番地 (`peer=(ip=none)` もある)、CMD_ADDR、自分の番地。ICMP と raw も同じ。
番地は決まりのあるときだけ確かめて、記録に出す (laddr lport faddr fport ...)。Ubuntu の読みかたの 3 つのまちがいはなおした:

1. 特権の port: parser は bind を許す決まりの特権の port を種類 1 で書くが、Ubuntu は bind のほかは種類 0 で読むので、
   `network inet stream port=80,` で bind できても listen や accept ができない。aios は種類 0 と 1 の両方で読んで合わせる
2. deny の決まり: parser は条件のある deny で (inet, type) の「先を見る」印 (AA_CONT_MATCH) まで消すので、Ubuntu ではその型の
   op がみな止まる。aios は許しが足りなければ印がなくても先を読む (v8 の形のプロファイルは (inet, type) で止まり、Linux と同じ)
3. 自分の番地の条件のない peer の決まり: parser が自分のところを「なんでも」で書くので、Ubuntu はどの相手にも許す。aios は
   CMD_ADDR と自分の番地まで見て決める

AF_UNSPEC の connect (つなぐのをやめる) は、Linux 7.4 では番地を見ずに (inet, type) の connect の許し (aa_sk_perm)。aios の
af_inet の決まりでは `peer=(ip=none)` の connect として番地までたどる (`network inet stream,` は通り、番地の条件のある connect の
決まりだけでは止まる。番地の決まりのないプロファイルは Linux と同じ。test/apparmor.c の unspec-connect)。
DENIED の info= には、どこでたどれなくなったか (failed local addr match など) が出る。ラベルの条件 (label= と
peer=(label=)) はまだ区切りだけたどる (Ubuntu も。doc/better.json の apparmor-inet-label)。

### signal、ptrace、mount

- signal (ipc.c): kill と tgkill で、送る側の決まりで send、受ける側の決まりで receive (だめなら EACCES)
- ptrace (task.c): PTRACE_ATTACH など (ptrace.rs の may_attach) と、/proc/PID の「追える人だけ」のもの (environ、maps、
  exe cwd root fd ns のリンク、stack: Linux の ptrace_may_access)。追う側で read / trace、追われる側で readby / tracedby
- mount (mount.c): mount(2) で、マウント先をたどったあと、may_mount (EPERM) より先に (Linux の path_mount と同じ順)。
  マウント先、元、fs の種類、フラグ、データ (options=) の順に DFA をたどる

記録の形は、Linux 7.3.1 で同じことをして dmesg に出たものと同じ。

### Linux とちがうところ (まだないもの)

- complain で exec の許しがないときや、ない hat に change_hat したとき、Linux は学ぶためのプロファイルや hat を作るが、aios は
  いまのプロファイルのまま (hat は記録して ENOENT)
- xattr の条件でつけるプロファイルはつかない。名前空間、重ねる (stack)、rlimit、dbus、io_uring、userns、mqueue の決まりと
  caps/extended はまだで、features でも名のらない。pivot_root、mprotect、exec のときに開いたままのファイルもまだ見ない

### たしかめと道具

test/apparmor.c は、test/apparmor/test.profile を gen.sh が apparmor_parser 5.0 で作ったもの (blob.h の aa_blob。Linux では
af_inet をのぞいた features で作った aa_blob_linux) を読み、ファイル (40)、capability (18)、change_hat (22)、LSM のシステム
コール (11)、ネットワーク (aanet 24 と相手の側の決まり 3)、AF_UNIX (aaunix 24)、AF_INET (aainet 27。うち 13 は
apparmor-inet で答えがちがう)、signal と ptrace (aasig 13)、mount (aamnt 11) の答えをくらべる。Linux は test/linux.config に AppArmor を入れ、
test/linux-vm.sh の rootexec で同じプログラムを root で動かす (Linux 7.3.1 と同じ)。

道具は apparmor のパッケージ (pkg/c/apparmor。AppArmor 5.0.2 の apparmor_parser、aa-status、aa-exec など、/etc/apparmor.d の
abi、tunables、abstractions):

```sh
sudo ap -S apparmor
sudo apparmor_parser -r /etc/apparmor.d/NAME     # 書いたプロファイルを読ませる (-R で外す)
sudo aa-status                                   # どのプロファイルが、どのプロセスにかかっているか
aa-exec -p NAME -- CMD                           # プロファイルをつけて動かす
```

/etc/apparmor.d のプロファイルは、起動のたびに apparmor.service が `apparmor_parser --replace --write-cache -- /etc/apparmor.d`
で読む (disable/ にあるものはとばす。キャッシュは /var/cache/apparmor)。Before=sysinit.target なので、aios の init は
ほかのサービスより先に起こして終わるのを待ち、サービスのプロセスにもパスでつくプロファイルがかかる。

## 監査 (NETLINK_AUDIT)

Linux の kernel/audit.c と同じ口 (kernel/src/audit.rs)。auditctl や auditd が NETLINK_AUDIT (9) のソケットで設定を読み書き
し、login や sudo (PAM) がユーザーの記録を送る。記録はみな `audit(秒.ミリ秒:番号): ...` の形で、auditd がいればそのソケット
へ、いなければ kmsg へ `audit: type=N ...` (5 秒に 10 こまで: printk_ratelimit)。AppArmor の記録 (type=1400) もここを通る。

- 設定 (AUDIT_GET、AUDIT_SET、FEATURE、ルール、SIGNAL_INFO、TTY_GET / TTY_SET) は CAP_AUDIT_CONTROL、ユーザーの記録は
  CAP_AUDIT_WRITE。user namespace の中からは ECONNREFUSED (PAM がログインを止めないように。Linux と同じ)
- AUDIT_SET (enabled、failure、pid、rate_limit、backlog_limit、backlog_wait_time) で変えたものは、audit が on なら
  AUDIT_CONFIG_CHANGE (1305) に残る。auditd になるのは AUDIT_SET の pid に自分の pid を入れたもの。組 AUDIT_NLGRP_READLOG
  (journald が読む) にも写し、組に入る・出るのも記録 (AUDIT_EVENT_LISTENER)
- /proc/PID/loginuid と sessionid (pam_loginuid が書く。記録の auid= ses=): 決まっていなければだれでも、決まっていれば
  CAP_AUDIT_CONTROL (loginuid_immutable ならだれも)。fork で受けつぎ、exec でも setuid でも変わらない。AUDIT_LOGIN (1006)
- システムコールの記録 (Linux の audit_context): audit を on にしたあとに作ったスレッドにつく。そのシステムコールのあいだに
  記録が出れば、出口に SYSCALL (1300)、PROCTITLE (1327)、EOE (1320) を出す。exit の中でもルールを見る
- ルール (kernel/src/auditfilter.rs: auditctl -a / -d / -l): 組は USER、TASK、EXIT、EXCLUDE。EXIT は番号のマスク、pid uid
  loginuid arch exit success a0〜a3 perm exe key などで合わせる。値の決まり (LOGINUID_SET は 0 か 1、PERM は 15 まで、
  FILETYPE、FIELD_COMPARE、SADDR_FAM) も見て EINVAL (Linux は見ない: aios がえらんだちがい (audit-field-value))。ルールが
  あれば大きなロックなしの道も入口と出口を通る
- パスの名前 (Linux の getname と audit_inode): 名前を集めているとき、syscall::dispatch がシステムコールの前とあとに
  security::audit_names_pre / audit_names_post を呼び、出口で CWD と名前ごとの PATH (nametype=PARENT、CREATE、DELETE、
  NORMAL、UNKNOWN)、execve なら EXECVE (と #! のインタプリタや ld.so の PATH) を出す。WATCH (auditctl -w FILE) は名前の
  inode で、DIR (auditctl -w DIR: Linux の audit_tree) は木の根かその下の名前で合わせる

たしかめ: みな root で、手本の Linux と同じ。test/audit.c (152 行。7.4-rc1)、test/loginuid.c (115)、test/auditrules.c (172。
値の決まりは Linux では aios をまねる)、test/auditpath.c (174)、test/auditdir.c (149)、test/auditexec.c (24)、
test/auditexecat.c (111)。手本の Linux は AppArmor を入れると AUDIT も入る。

まだないもの: xattr、mount、name_to_handle_at などの名前、AUDIT_MAKE_EQUIV (EOPNOTSUPP)、AppArmor のラベルのルール
(SUBJ_ROLE)、/proc/PID/task/TID/loginuid、TTY の入力の記録 (TTY_SET は覚えるだけ)、backlog (記録はすぐ出すので行列がない)。

## capability の 5 つの組

Linux の cred と同じ 5 つの組 (cap_inh、cap_prm、cap_eff、cap_bset、cap_amb) と securebits を Cred に持ち、使えるのは
effective のもの (kernel/src/cred.rs の has_cap)。docker や systemd (CapabilityBoundingSet、AmbientCapabilities)、ping の
cap_net_raw+ep、libcap の cap_set_proc が Linux と同じに動く。

- capget (版 1〜3) と capset (自分だけ。permitted は広げられない、inheritable は bounding の中、CAP_SETPCAP のきまりは
  cap_inh_is_capped)。effective と permitted は AppArmor がせばめる。capset のあとに Landlock の hook_capset
- set*uid: uid・euid・suid がみな 0 でなくなれば permitted と effective を空に (SECBIT_KEEP_CAPS なら残す)、ambient はいつも
  空に。euid の出入りで effective を出し入れ (cap_emulate_setxuid)。setfsuid はファイルの capability (CAP_FS_MASK) を出し入れ
- exec (cred::exec_caps: Linux の cap_bprm_creds_from_file): pP' = (bounding & fP) | (pI & fI) | pA'、pE' = fE ? pP' : pA'。
  root は permitted が bounding と inheritable のみな (SECBIT_NOROOT ならしない)。no_new_privs か、CAP_SYS_PTRACE のない
  tracer なら権利は上がらない。権利の上がる exec は AT_SECURE
- prctl: KEEPCAPS、SECUREBITS、CAPBSET_READ / DROP、CAP_AMBIENT。/proc/PID/status の CapInh〜CapAmb は組そのまま (Linux の
  status は LSM を通らない)
- ファイルの capability (security.capability): ext4 の security.* の拡張属性 (手本に EXT4_FS_SECURITY)。setxattr は版 2 と
  版 3 だけで CAP_SETFCAP がいる。書くのは、はじめの namespace の版 2 はそのまま、ほかは版 3 で rootid を外の番号に
  (cap_convert_nscap: ユーザーの namespace の中の版 2 はその namespace の root、写っていない rootid は EINVAL)。読むのは
  rootid が中に写っていて 0 でなければ中の番号の版 3、中か上の namespace の root なら版 2、ほかは EOVERFLOW
  (cap_inode_getsecurity)。exec では rootid が中か上の namespace の root のものだけ見る (rootid_owns_currentns)、nosuid でも
  見ない。書く・切りつめる・chown で
  消える (cap_inode_killpriv)。拡張属性のあるファイルはロックなしの書きたし (fast_append) を使わない (Linux の S_NOSEC のかわり)

root かどうかで決めるところはみな、Linux と同じ capability を問う `Cred::capable(CAP_*)`。ファイルの許しは generic_permission
と同じ順 (mode のビットで足りなければ CAP_DAC_READ_SEARCH、それから CAP_DAC_OVERRIDE)。ほかに CAP_FOWNER、CAP_CHOWN、
CAP_FSETID、CAP_MKNOD、CAP_SETUID / CAP_SETGID、CAP_KILL、CAP_SYS_ADMIN (mount、swapon、sethostname、namespace)、
CAP_SYS_CHROOT、CAP_SYS_BOOT、CAP_SYS_MODULE、CAP_NET_ADMIN、CAP_NET_RAW、CAP_NET_BIND_SERVICE、CAP_MAC_ADMIN (AppArmor の
プロファイル)。/proc/sys や /proc/ai の root のたしかめは、Linux でも capability ではない (ファイルの持ち主と許し)。

ユーザーの namespace の中:

- 作ると中ではみな持つ (Linux の set_cred_user_ns)。`Cred::capable` (Linux の capable) は、はじめの namespace にいるとき
  だけ。中の capability は時計、装置の mknod、はじめの UTS の名前、ほかの人のプロセスなどには効かない
- 中のもの (`ns_cap`: Linux の ns_capable): set*uid、capset と prctl の CAP_SETPCAP、chroot、中で作った namespace は、その
  namespace の組を見る。DAC を越えるもの、chown の CAP_CHOWN (写した別の番号へ。写していない番号は EINVAL)、CAP_FSETID、
  CAP_FOWNER、security.capability の CAP_SETFCAP は、持ち主と組がその namespace に写っている inode だけ
  (capable_wrt_inode_uidgid)。setgroups は中の CAP_SETGID と、gid_map を書いて setgroups が deny でないとき
  (userns_may_setgroups)。番号は中の番号で、並べなおして持つ
- exec の setuid / setgid のビットは、持ち主と組がどちらもその namespace に写っているときだけ (bprm_fill_uid)。exec と
  set*uid の「root」は、その namespace の 0 を写した外の uid (写していなければ root はいない)
- 入れ子にできる (コンテナの中のコンテナ、bwrap の中の Chromium のサンドボックス。33 段まで。ns.rs)。uid_map の外の番号はひとつ外の
  namespace のもので、そこに写っていなければ EPERM。見せるときは、見る人の namespace の番号で。340 行まで。setgroups の deny は内にも
- 内の namespace のものに力を持つのは、ひとつ外でそれを作った人と、外の namespace でその capability を持つ人 (cap_capable)。内からは、
  外のものにはない。aios は、no_new_privs の人が力なしに namespace を作れて、その中の no_new_privs の人も力を持つ (ns::Own)
- /proc/sys/user/max_{user,pid,uts,ipc,net,mnt,cgroup}_namespaces: ユーザーの namespace ごとの、作れる数の限り (Linux の
  kernel/ucount.c)。作った人ごとに、はじめの namespace まで数え、こえれば ENOSPC。書けるのは、そこに CAP_SYS_RESOURCE を持つ人
  (bwrap --disable-userns は 1 にして、もう 1 度入る)。test/nestns.c は Linux 7.4 と同じ

たしかめ: `test/ldiff.sh --root caps @home` (root で ext4。status、capget、capset、DAC、setuid と KEEPCAPS、bounding、ambient、
securebits、ファイルの capability) は Linux 7.4-rc4 と 142 行同じ。`test/ldiff.sh capsns @home` (root でない人で) は
15 行同じ。`test/ldiff.sh --root capsmap @home` (root が "0 100000 1000" と "1000 1000 1" を写したユーザーの namespace の
setuid / setgid、ファイルの capability の版と rootid、chown) は Linux 7.4-rc5 と 69 行同じ。

## seccomp の user notification

seccomp のフィルタが SECCOMP_RET_USER_NOTIF と答えたシステムコールを、別のプロセスに決めてもらう口 (コンテナの道具
(podman、LXD、crun) が mount や mknod をかわりにするのに使う。AI がシステムコールを 1 つずつ見て「いいよ・だめだよ」を決める
口にもなる)。Linux 7.4-rc1 の kernel/seccomp.c と同じ (kernel/src/seccomp.rs の「user notification」):

- `seccomp(SET_MODE_FILTER, NEW_LISTENER)` はフィルタをかけて listener の fd (`anon_inode:seccomp notify`) を返す
- USER_NOTIF になったシステムコールは、知らせを並べて眠る。listener の持ち主が `SECCOMP_IOCTL_NOTIF_RECV` で受け、
  `NOTIF_SEND` で答える (値、エラー、CONTINUE ならそのシステムコールをする)。`NOTIF_ID_VALID`、`NOTIF_ADDFD` (相手の fd の表に
  fd を入れる)、`NOTIF_SET_FLAGS` (SYNC_WAKE_UP) もある。使う人がいなければ RECV は待たずに ENOENT (Linux 7.4 も同じで、
  seccomp_unotify(2) の BUGS の「ずっと待つ」は古い)
- poll: 受けていない知らせで POLLIN、答えていないもので POLLOUT、使うスレッドがいなくなれば POLLHUP。listener を閉じると
  待っているものもこれからのものも ENOSYS
- 待つ眠りはシグナルで起き、知らせは消える。RESTART_BEFORE_RECV (7.4) なら受けられる前のものはいつもやりなおし、
  WAIT_KILLABLE_RECV なら受けられたあとは SIGKILL でだけ起きる (proc::sleep_killable: Linux の TASK_KILLABLE)

`test/seccompnotify.c` (73 行) は Linux 7.4-rc1 と 1 バイトもちがわない (手本の test/linux.config に CONFIG_SECCOMP と
CONFIG_SECCOMP_FILTER)。

## Landlock の ABI 12

Linux 7.4 の security/landlock/ と同じ ABI 12 (kernel/src/landlock.rs)。`LANDLOCK_CREATE_RULESET_VERSION` は 12、`_ERRATA`
は 15。stat や chdir、chmod は止めない (Linux の landlock も)。

- `landlock_create_ruleset`: struct landlock_ruleset_attr は 7 つの欄 (56 バイト。handled_access_fs / net、scoped、quiet の
  3 つ、handled_permissions)。古い大きさも受ける
- `landlock_add_rule`: PATH_BENEATH、NET_PORT、`LANDLOCK_RULE_NAMESPACE` (作ってよい CLONE_NEW*)、`LANDLOCK_RULE_CAPABILITY`
  (使ってよい CAP_*)、印 `LANDLOCK_ADD_RULE_QUIET`
- `landlock_restrict_self` の印: LOG_*、TSYNC (同じプロセスのほかのスレッドにも同じ層)、NO_NEW_PRIVS。aios の landlock は記録
  (audit) を出さないので、LOG_* と quiet は形だけたしかめて覚える

止めかた:

- ファイル: PATH_BENEATH の権利。IOCTL_DEV と TRUNCATE は open のときに開いたファイルに覚え (OpenFile の ll_deny)、渡された
  fd でもそれで決める (FIOCLEX など、デバイスに回らない ioctl はいつもよい)。link と rename の REFER と EXDEV は doc/kernel.md
  の「core と extra のつなぎかた」
- TCP は BIND_TCP と CONNECT_TCP (MSG_FASTOPEN も)。UDP は BIND_UDP と CONNECT_SEND_UDP (名前のないソケットは送るときに
  autobind するので、ポート 0 の BIND_UDP も要る)
- RESOLVE_UNIX: 名前のある unix ソケットにつなぐ・送るのは、パスの決まり。相手のソケットを作ったプロセスがその層の中なら見ない
- scope: ABSTRACT_UNIX_SOCKET と SIGNAL (相手が層の外なら EPERM。同じスレッドグループはよい)。「層の中」は Linux の
  hierarchy と同じく、その段の層が同じものか
- permission: NAMESPACE_USE は unshare と clone の CLONE_NEW*、CAPABILITY_USE は Cred::capable (commoncap が許したあとで止める
  だけ) と、aios がユーザーの namespace の中で cap を見ないところ。どちらも EPERM
- ptrace: ptrace でつなぐのと、/proc/PID の environ や maps などを見るのは、相手が自分の層の中のときだけ

aibox (doc/tools.md) が使うのは、ファイルの権利の TRUNCATE までと、TCP の connect と bind。`test/landlockabi.c` (127 行:
入口のたしかめ 78 と、止めかたを子のプロセスで 49。nobody で) は Linux 7.4-rc1 と 1 バイトもちがわない (手本の
test/linux.config に landlock (CONFIG_LSM は landlock,apparmor) と、ユーザーと UTS の namespace)。

## 特権のない人のマウント

ユーザーの namespace の中の root と、no_new_privs で自分のマウントの namespace だけを持った人は、ブロック装置の上のもの (ext4、
vfat、fuseblk) と fusectl、securityfs、efivarfs をマウントできない (EPERM。Linux の mount_capable: vfs.rs の mount_fs)。ほかのもので
作ったファイルシステムでは、マウントの印によらず:

- 装置のノードは開けない (EACCES。Linux の SB_I_NODEV)。FUSE のサーバーが言う番号の装置も
- setuid、setgid、ファイルの capability は、作った人のユーザーの namespace の中でだけ効く (mnt_may_suid)
- 外から受けついだマウントの読むだけ、nodev、nosuid、noexec、atime は、中では外せない (EPERM。lock_mnt_tree)

たしかめ: `test/usermount.c` (Linux でも 0 failed)。

## みなの置き場 (/tmp)

fs.protected_symlinks、protected_hardlinks、protected_fifos、protected_regular (doc/tools.md の sysctl の表) は、設定がなくても
はじめから 1。たしかめ: `test/stickylink.c` (Linux でも、1 にすれば 0 failed)。

## カーネルのメッセージと番地

カーネルのメッセージ (dmesg、/proc/kmsg) は root と wheel だけ (kernel.dmesg_restrict = 1)。カーネルの番地とシステムコールの引数が
見える /proc/threads と /proc/ai も同じ。ほかの /proc と /sys は、番地を 0 で見せる。

## カーネルの写し (書けるか、走らせられるかのどちらかだけ)

カーネルのメモリを 1 つ書けるまちがいがあっても、コードを書きかえたり、データに置いた命令を走らせたりはできない (W^X。Linux の
STRICT_KERNEL_RWX)。入れるものを選ぶ設定ではなく、いつも。

| ところ | 読む | 書く | 走らせる |
|---|---|---|---|
| カーネルのコード | ○ | | ○ |
| 定数 (.rodata) | ○ | | |
| データ、スタック、ほかの RAM、装置 | ○ | ○ | |

- 物理メモリの写し (x86_64 の KBASE) のほうからも、コードと定数は書けない
- x86_64: 起動のときは 2 MiB ずつ書けて走らせられる形で写し、CPU の手当てがコードを書きかえたあとに、memlayout.rs の protect が
  分ける。属性の変わる境目の 2 MiB だけ 4 KiB ずつに割る。起動のときの 1:1 の写しも外すので、カーネルが 0 番地のあたりを触れば
  フォルトになる。ほかの CPU を起こすあいだだけ、踏み台の 1 ページを 1:1 で写す (書けない)
- aarch64: コードを書きかえる手当てがないので、boot.rs が MMU を入れる前の表から分けておく。MMU を入れるあいだの 1:1 の写しも書けない
- 起動の終わりに、カーネルの表をぜんぶたどり、書けて走らせられるページがないかを見る (memlayout.rs の check_wx。Linux の
  CONFIG_DEBUG_WX と同じ `Checked W+X mappings: passed, no W+X pages found`)。test/x86-boot.py と test/vm-check.sh がこの行を見る
- UEFI のランタイムサービスは、呼ぶあいだだけの別の表 (efirt.rs) で、メモリマップの印のとおりに写す
- 前は、x86_64 でも aarch64 でも、カーネルのコードが書けて、データも走らせられた

## 番地をずらす (ASLR)

exec ごとに、プログラムの番地を乱数でずらす (kernel/src/aslr.rs)。メモリのこわれをつく攻撃は、どこに何があるかを知って
いることが要るので。fork した子は親と同じ (Linux と同じ)。

| 下から | 基準 | ずらす幅 |
|---|---|---|
| プログラム (PIE) | 1.3 GiB | 22 ビット (4 KiB きざみで 16 GiB) |
| brk | プログラムの終わり | 18 ビット (1 GiB) |
| mmap | 64 GiB から上へ | 22 ビット |
| ld.so | 224 GiB | 22 ビット |
| vDSO | スタックの 32 MiB 下 | 16 ビット |
| スタック | 256 GiB から下へ | 22 ビット。引数の下でも 16 バイトきざみに 8 KiB まで |

- Linux の既定は、mmap が arm64 で 18、x86_64 で 28 ビット。どれも別の乱数なので、スタックの番地がもれても mmap は分からない
- 止める: /proc/sys/kernel/randomize_va_space (0 なし、1 brk のほか、2 みな。既定 2)、起動の引数 norandmaps、personality の
  ADDR_NO_RANDOMIZE (setarch -R、gdb)。権利の上がる exec では ADDR_NO_RANDOMIZE が消えるので、ふつうの人が root の
  プログラムの番地を決めることはできない
- ずらす量は、セグメントのそろえ (いちばん大きい p_align。aarch64 の musl の libc.so は 64 KiB) に下げる。ld.so に渡す AT_BASE は、
  その下げたあとの、ファイルの番地 0 が来るところ (Linux の interp_load_addr)。ld.so はこれで自分を再配置するので、下げる前の
  番地を渡すと、動的リンクのプログラム (aarch64 の amixer など) が始まってすぐ落ちる (2026-12-21 に直した。`test/interpbase.c`)
- 位置の決まったプログラム (ET_EXEC) そのものは動かない (Linux と同じ)。x86_64 のプログラムは static-PIE、aarch64 のものは
  まだ ET_EXEC (doc/todo.json の arm-pie)

`test/aslr.c` (Linux でも 0 failed): 64 回起こしてどの番地もみなちがうこと、fork、ADDR_NO_RANDOMIZE、randomize_va_space の
0 と 1 と 2、setuid とファイルの capability。

## container image

`aibox --image` は、Docker の既定の seccomp が止めるものを止め、cap をみな捨て、メモリとプロセスの数に上限をつける。
ディスクは、volume ごとに上限をつけられ (`size=`)、つけなくても、本体のさいごの分は使えない (doc/image.md の「volume のディスクの上限」)。
ネットワークも分け、この機械のほかのサービスと LAN にはとどかない。
doc/image.md の「守り」。
