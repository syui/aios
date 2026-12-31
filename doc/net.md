# ネットワーク (nftables、道の表、IPv6、分けた NET)

ファイアウォール (nftables と conntrack)、netlink の道・番地・近所の表 (ip route、ip addr、ip neigh)、IPv6 (::1 と eth0)、
分けた NET の中から見えるもの。どれも Linux と同じ口と答えで、`test/ldiff.sh` で手本の Linux とくらべる。
つながらないとき、どこで止まっているかを調べるのは `aios net` (doc/tools.md の「つながらないわけ」)。

## 外からの TCP のつながり (inet.rs の ext_segment)

外の相手とは smoltcp (kernel/vendor/smoltcp、変えたところはその AIOS.md) のソケットで話す。どのソケットのものでもない SYN が
来たら、smoltcp が `ext_segment` に聞き、listen しているものがあれば、その場でつながりかけのソケットを 1 つ作る。つながったものが
accept の行列 (backlog + 1) いっぱいなら SYN は捨て (相手が 1 秒あとにやりなおす)、つながりかけがいっぱいなら SYN cookie で答える
(下)。だれも listen していないポートだけに RST を返す。accept に渡すのは 3 つ目の ACK が届いてから。SYN-ACK に
答えのないものは 63 秒でやめる (Linux の tcp_synack_retries の 5 回)。

箱 (受ける、送る) は、相手に約束する窓やいちどに書ける大きさで、メモリは中に入った分だけ (4 KiB から倍に。smoltcp の `sized`)。
1 秒だまっていれば、からの箱のメモリは返す。つながりかけも、つながってだまっているものも、1 つ 2.6 KiB (2026-12-25 まで 96 KiB で、
3000 本で 280 MB だった)。みなの箱をあわせて RAM の 16 分の 1 の 1.5 倍をこえたら、どの箱も 4 KiB まで、入らないものは捨てる
(相手が送りなおす。Linux の tcp_mem[2] と tcp_rmem[0])。いまの合計は /proc/net/sockstat の TCP の mem (ページ)。
外との UDP と raw と ping のソケットの箱 (受ける 128 KiB、送る 64 KiB) も同じ: 送って答えを待つだけのものは 0.3 KiB (2026-12-25 まで
68 KiB)。行列に入れるデータグラムは中身の大きさだけを持つ (前はどれも 64 KiB で、小さいものがたくさん来ると rcvbuf の何十倍にもなった)。
つながりが多くても、ほかの通信はおそくならない: 3000 本がつながったままで、ping は 2.0 ms (なければ 1.8 ms)。readiness を見るたびに
みなのソケットをひと回りしないこと (net.rs の `glance`。前は poll(2) が fd の 1 つごとにして、500 本で 20 ms かかった)。

受ける箱 (窓) は 64 KiB で始めて、読む速さに合わせて広げる (smoltcp の `rx_want`。Linux の tcp_rcv_space_adjust と同じ考え)。
相手は 1 往復に箱 1 つ分しか送れないので、64 KiB のままだと、往復 0.27 秒の相手からは 1 本 0.24 MB/s で頭打ちになる。窓 1 つ分が
届くのにかかったいちばん短い時間を往復の時間と見て、そのあいだに読んだ量の 2 倍より小さければ倍にする。上限は RAM の 256 分の 1 で
8 MiB まで (SO_RCVBUF を決めたものはその半分)、みなの箱をあわせて RAM の 16 分の 1 まで。はじめの窓の倍率 (window scale) は上限から。
穴は 32 まで覚え、SACK は 3 つまで返す。

送る箱は 32 KiB で始めて、いっぱいになったら輻輳の窓 (cwnd) に合わせて広げる (inet.rs の `ext_grow_tx`。Linux の
tcp_sndbuf_expand と同じ 2 × max(10, cwnd) セグメントで、tcp_wmem[2] の 4 MiB まで。SO_SNDBUF を決めたものはその半分まで、みなの
箱をあわせて RAM の 16 分の 1 まで)。32 KiB のままだと、往復 0.2 秒の相手へは 1 本 0.16 MB/s で頭打ちだった。出すのは、相手の
窓と輻輳の窓の小さいほう。輻輳制御は写しの smoltcp で Linux と同じに書きなおした CUBIC (TCP_CONGESTION で reno も。
kernel/vendor/smoltcp/AIOS.md): 窓はセグメントで数えて、はじめは 10。slow start は ACK されただけ増やし、落ちたとわかれば 70%
(reno は半分)、時間切れで 1 にして slow start から (相手や道が止まっていただけで、落ちたのでなかったとわかれば、元の窓に戻す:
F-RTO と時刻印)。そのあとの増やしかたは tcp_cubic.c と同じ整数の計算。窓を使いきっていない
あいだは増やさず、RTO より長くデータを送らなかったら小さくする。tcp_info の snd_cwnd と snd_ssthresh はこの窓。

落ちたところは、相手の SACK (届いたと言う範囲) を見て、まとめて送りなおす (kernel/vendor/smoltcp の `sack.rs`。Linux の
tcp_sacktag_write_queue、RACK、PRR と同じ考え)。穴のうしろに 3 つ分届けば落ちた、少ししか届かなければ RTT の 4 分の 1 だけ待って
から。窓は一度に下げず、届いた数に合わせて下げる。SACK は相手が好きに書けるので、おぼえる範囲は 64 まで、仕事はどれも 1 度たどる
だけ (Linux の SACK Panic や SACK Slowness のように、細かい SACK で CPU やメモリを使わせない)。SACK のない相手には、いままでどおり
重複 ACK で (穴は 1 往復に 1 つ)。

送ったものの終わりのほうが落ちると、うしろに何も届かないので SACK も来ない。往復 2 つと 10 ms (出ているものが 1 つなら、相手が ACK を
おくらせるかもしれないので、時間切れと同じころ) だまっていたら、終わりの 1 つ (まだ送っていないものがあればそれ) を送ってさぐり、
その返事の SACK で落ちたところを見つける (TLP: RFC 8985、Linux の tcp_send_loss_probe)。時間切れにならないので、窓も 1 に
ならない。20 ms の相手への 5 つのうち終わりの 3 つが落ちて、320 → 130 ms。

落ちたのでなく、順番が入れかわって遅れただけのものを送りなおしたら、それがわかったところで窓を元に戻し (相手の D-SACK (2 度
来たと言う範囲)、古い時刻印、往復の時間より早い返事: Linux の tcp_try_undo_dsack と tcp_try_undo_partial)、そのつながりでは、
それから先は、うしろに 3 つ届いてもすぐには送りなおさずに、時間 (いちばん短い RTT の 4 分の 1 から) で決める (reo_wnd)。前は、
入れかわるたびに窓をちぢめたので、50 に 1 つが 10 ms おくれる 100 ms の道で、4 MB に 38 秒かかった (いまは 1.0 秒。
入れかわらなければ 0.9 秒)。受ける側では、もう持つものがまた来たら、そのたびに D-SACK で答える (Linux の tcp_send_dupack。前は
1 秒に 1 度だけ、ふつうの ACK で)。

たしかめ: `python3 test/x86-net.py BUSYBOX` は、QEMU の user のつなぎかた (SYN-ACK にすぐ答える) では見えないところを、
イーサネットのフレームを自分で話す相手で見る: ACK の遅い相手、つながりかけのまま答えない相手、いちどにたくさんの SYN、ACK を
ためる相手にむだに送りなおさないこと、落ちた 1 つだけを送りなおすこと、つながりがのこっていても同じポートで
待ちなおせること (SO_REUSEADDR。sshd のやりなおし)、200 ms はなれた相手から (落ちるものがあっても) 速く
落とせること (12 MiB が 2.7 秒。64 KiB の箱のままだと 50 秒)、200 ms はなれた相手へ (落ちるものがあっても) 速く送れること
(12 MiB が 2.9 秒、ところどころ落ちれば 13.0 秒、続けて 100 こ落ちれば 7.4 秒、相手が途中で 1 秒止まれば 3.8 秒。同じ相手へ
Linux 7.3.9 は 3.0、12.4、7.4、3.9 秒。SACK を見なければ 100 こで 27.6 秒、32 KiB の箱のままだと 77 秒)。

外の相手が答えなくなったら、Linux と同じころにあきらめる: connect は SYN を 1、2、3、4、5、7、11、19、35、67 秒に送りなおして
131 秒で ETIMEDOUT (TCP_SYNCNT、TCP_USER_TIMEOUT があればそのとおりに)、つながったあとは tcp_retries2 (924.6 秒)、close した
あとの残りは 8 回ぶん (102 秒。TCP_USER_TIMEOUT があればその時間)。FIN_WAIT2 で相手の FIN を待つのは 60 秒。RST が届いたら ECONNRESET (FIN のあとなら EPIPE)。
つなぐ途中で close したら、RST は送らない。読んでいないものをのこすか SO_LINGER の 0 で close したら、FIN でなく RST。
番地が組やブロードキャストや 0.0.0.0 の SYN は捨てる。SO_RCVTIMEO と SO_SNDTIMEO は、途中で何度起こされても、待ちぜんぶの長さ。

たしかめ: `python3 test/tcpdead.py BUSYBOX` は、SYN を捨てる相手、途中で黙る相手、RST を返す相手になり、中で見える errno と poll、
外に出たセグメントの時刻を Linux 7.3.9 の答えとくらべる (28 個、3 分。`--linux VMLINUZ MODULES` で本物の Linux に同じことをする)。

窓を 0 にした相手へは、間をのばしながらたしかめ (window probe) を送り、答えがなければ、つながったものは tcp_retries2 回
(ETIMEDOUT)、close したあとの残りは 8 回であきらめる (答えがあっても、間がいちばん長くなったら。Linux の tcp_probe_timer)。
close したあとの残りは RAM の 16 分の 1 まで (1 つ 96 KiB から) で、こえたら RST。閉じたあとの残りが使っている組 (ポートと相手)
では、つなぎなおせない (EADDRNOTAVAIL)。

SO_KEEPALIVE は、外とのつながりでも Linux の tcp_keepalive_timer と同じ: 何も来ないまま TCP_KEEPIDLE (2 時間) たつと聞き、
TCP_KEEPINTVL (75 秒) ごとに TCP_KEEPCNT (9) 回聞いて答えがなければ、RST を送って ETIMEDOUT。

外から来たものは、Linux の ip_rcv_core、ip_route_input_slow、ip6_rcv_core と同じところで、ソケットより前に捨てる (net.rs の sound と
routed): 頭の長さやチェックサムのおかしい IPv4、127/8 と自分の番地と組からのもの、::1 と ::ffff:a.b.c.d からのもの、自分のものでない
番地あてのもの。AF_INET の listen は IPv4 だけ、IPV6_V6ONLY なら IPv6 だけに答える。つながりのはじめの番号は、番地とポートの鍵つきの
hash + 時計 (RFC 6528)。同じポートの UDP のソケットがいくつもあれば、受けるのは Linux の udp4_lib_lookup2 がえらぶもの (つないだ
相手、bind した番地、むすんだ口のいちばん合うもの。inet.rs の udp_lookup) で、ブロードキャストは受けられるものみな。たしかめ:
`python3 test/netdoor.py KERNEL` (答えは Linux 7.3.10 と 7.4 のもの。`--linux` で本物の Linux に)。

SYN cookies (`kernel/src/syncookie.rs`、Linux の syncookies.c と同じ形): listen のつながりかけ (SYN に答えて、3 つ目の ACK を待って
いるもの) は backlog まで、多くても 64。いっぱいになったら、何も覚えずに答える: 相手の SYN のことは、鍵つきの hash (siphash) と
いっしょに SYN-ACK の番号に入れ、戻ってきた ACK からたしかめてつなぐ (2 分まで)。送り元をいつわった SYN には ACK が戻らないので、
いくつ送られてもメモリは使わず、本物の相手はそのあいだもつながる。窓の倍率と SACK は、相手が timestamp を使うときだけ
(その下 6 ビットに入れる)。だから cookie でつないだものだけ timestamp を使う。`net.ipv4.tcp_syncookies` は 1 (いっぱいのとき)、
2 (いつも)、0 (使わない)。数は /proc/net/netstat の TcpExt (SyncookiesSent、Recv、Failed、ListenOverflows、ListenDrops)。はじめて
使ったとき、カーネルのメッセージに `Possible SYN flooding on port` が出る。つながりかけは SYN が来たときに
作り、箱のメモリはまだないので、待っているだけの listen も、SYN を送りつけられている listen も、メモリをほとんど使わない。たしかめ: `test/netdoor.py` (SYN を送りつづけるあいだにつなぐ)。

外から断片で来た IPv4 と IPv6 (MTU より大きい UDP や ping) は `kernel/src/defrag.rs` が組みたてる (Linux の ip_fragment.c、
inet_fragment.c、reassembly.c)。30 秒 (IPv6 は 60 秒) でそろわなければ捨てて ICMP の時間切れを返し、少しでも重なるものが来た組は
捨て、持つのは IPv4 と IPv6 のそれぞれで 4 MiB まで。数は /proc/net/snmp の Reasm* と、/proc/net/sockstat と sockstat6 の FRAG。
ファイアウォールとの順番も Linux と同じ: つながりを見る決まり (ct) があれば組みたててから、なければ IPv4 は LOCAL_IN の前に、
IPv6 は LOCAL_IN のあとに組みたてる (だから `ct` のない決まりで UDP のポートだけを通すと、IPv6 の断片は 2 つめから落ちる)。

IPv6 の destination options の頭 (次の頭 60) は、写しの smoltcp が Linux の ipv6_destopt_rcv と同じに読んでとばす
(kernel/vendor/smoltcp/AIOS.md): hop-by-hop のあとでも、断片の前でも中でも、いくつ重なっても (拡張ヘッダはあわせて 12 まで)。
padding (Pad1 と PadN) は続けて 7 バイトまでで中は 0、ほかのオプションは 8 つまで。知らないオプションは型の上 2 ビットのとおりに、
とばすか、捨てるか、parameter problem を返す (組あてには返さないものも)。エラー (port unreachable など) は拡張ヘッダもふくめて
引用する。

たしかめ: `python3 test/fragin.py BUSYBOX [--nft DIR]` は、断片と destination options のついたものを自分で作って送り、届いたものと
返ってきた ICMP (と TCP の RST) を、Linux 7.3.9 の答え (テストの WANT) とくらべる (72 個)。`--linux VMLINUZ MODULES` で、本物の
Linux に同じことをする。

まだ: 相手の MAC をまだ知らないときの RST と echo の答え
(Linux は arp_queue で待たせる。aios は捨てて、次のものから)。送る間隔をあけること
(Linux の fq の pacing)。

輻輳制御は Linux の CUBIC と同じ式 (kernel/vendor/smoltcp の congestion/cubic.rs) で、slow start は HyStart で終わる: 1 往復ぶんの ACK が往復の
半分より長くつづけて来るか、往復の時間が 8 分の 1 (4〜16 ms) のびたら、倍々にふやすのをやめる。往復の時間は、1 往復に 1 度 µs で測る
ものと、ACK ごとの TCP の timestamp (ms) から。前は落ちるまでふやしたので、道のためおき場があふれて、まとめて落ちた: 80 Mbit/s、
往復 40 ms、ためおき場 400 個の道 (smoltcp のテストの far_link) で 20 MB を送ると、送りなおしが 1938 → 44 個、2 度届くものが 130 → 0 個。
窓を使いきらないまま RTO がすぎるたびに、窓を、使っていたところまで半分ずつちぢめる (tcp_cwnd_application_limited): すこしずつしか送らない人が、
むかし大きくした窓で、急にまとめて出さないように。

この機械の中どうしの TCP を閉じたあとの TIME_WAIT (60 秒) は、同じ組 (番地とポート) に 1 つ、全部で net.ipv4.tcp_max_tw_buckets まで
(既定は Linux と同じく RAM 256 KiB に 1 つほど。4 GiB で 16384)。こえた分は、残らずに終わる (inet.rs の WAITS、test/timewait.c)。

## 分けた NET の口 (gate.rs)

分けた NET (CLONE_NEWNET) には lo だけがあり、外へはとどかない。aibox --image は、外のソケットを使って、頼んだ口だけをあける
(setsockopt の SOL_AIOS 0xa105。Linux にはない)。使えるのは、外の NET のソケットを持っていて、いまの NET を変えてよい人だけ。

- GATE_PORT (1): bind しただけの TCP のソケットを、中のポートにわたす。外から来た SYN も、この機械の中からの connect も、中で
  そのポートを listen しているものが直に受ける (inet.rs の gate_at)。外のポートの予約と権限は、ふつうの bind のまま。
  そのソケットを閉じれば、口も閉じる。UDP のソケットなら、中でそのポートに bind しているものが外のポートをじかに持ち、送ってきた
  相手 (口ごとに新しいもの 256 まで) へは、出てよいところでなくても、外のポートから答えられる。中から先には送れない
- GATE_OUT (2): 出てよいところ (16 バイトずつ、256 まで。1 つの NET に 1 度だけ): インターネット、番地/長さ:ポート、
  中の 127.0.0.1 のポートを外の番地とポートへ (Link)、ほかの NET の番地 (Peer。172.16/12)、自分の番地 (Me)、
  1024 より下のポートもだれでも bind できる (docker の中と同じ)。中のソケットは外のポートを別に持つ (out_port) ので、ほかのものとぶつからない。
  外のポート (28232 こ) は、機械のものみなで分けて使う: 1 つの NET は 4 分の 1 (7058) まで、分けた NET みなで 4 分の 3 まで (こえれば
  EADDRNOTAVAIL)。閉じて送り終わりを待っているものも数え、それも 1 つの NET は 4 分の 1 まで。1 つの箱が開けるだけつないでも、この機械と
  ほかの箱は外へつなげる (test/boxports.c)。
  決まりは TCP の connect と UDP の送るときと受けるときに見る

- GATE_NET (3): bind していない TCP のソケットを、いまの NET の戸口にする。ほかの NET は、GATE_OUT の Peer で「この番地はこの戸口の
  向こう」と言い、その番地への connect と UDP は、戸口の NET で listen か bind しているもの (0.0.0.0 か、その番地に) へじかに入る。戸口は何度でも
  つけかえられるので、起こしなおしたサービスは同じ番地のまま。つなげるのは戸口のソケットを持つ人が選んだところだけ (compose の見はり役)

外からの見えかた: わたした TCP の口は、外の /proc/net/tcp と ss に LISTEN として出る (持ち主は口をあけた aibox)。中から外へ出したものに
返ってきた ICMP の到達不能と時間切れは、外のポートから中のソケットをさがして渡す (inet.rs の icmp4_sock): 答えのない相手を、時間切れまで
待たない。

NET をまたいだつながりは、相手には 127.0.0.1 からに見せない: 相手の番地は Me (なければ 172.17.0.2)、外からのものは 172.17.0.1。

たしかめ: `test/netgate.c` 、aibox からは `test/image-guard.sh`。使いかたは doc/image.md の「ネットワーク」。

## ファイアウォール (nftables)

aios のネットワークの形: 外 (eth0 の向こう) はイーサネットの口 (virtio-net か r8169、USB の ax88772: doc/hw.md) のフレームを smoltcp にわたし、中どうし (127.0.0.0/8、::1、eth0 の
番地) はパケットを作らずに相手のソケットの行列へじかに入れる (inet.rs、unix.rs)。名前空間に口 (veth) はなく転送もしない
ので、NAT もない。ファイアウォールが見るのは、eth0 から入るもの・出るものと、中どうし (lo) のもの。

Linux と同じ nftables で、本物の nft (パッケージ nftables: nft 1.1.7、libnftnl 1.3.2、libmnl 1.0.5、jansson を静的に。
/opt/c/bin/nft) と Linux の決まりのファイルがそのまま使える。

決めたこと (syui、2026-11-01): nft と同じ API にする (aios だけの小さな決まりは作らない)。conntrack (段階 3) も作る。外
(eth0) だけでなく、中どうし (lo) にもかける。

### 段階 0: netlink

kernel/src/netlink.rs。AF_NETLINK の NETLINK_ROUTE (下の「道の表 (NETLINK_ROUTE)」)、NETLINK_NETFILTER (段階 1 と 3)、
NETLINK_AUDIT (audit.rs)、NETLINK_SOCK_DIAG (下の「ソケットの一覧 (NETLINK_SOCK_DIAG)」)。ほかの protocol は EPROTONOSUPPORT。ソケットのきまり (ポート、dump と NLMSG_DONE、ACK と
NETLINK_EXT_ACK、MSG_TRUNC、root でなければ変える type は EPERM) は Linux と同じ (test/netlink.c の 79 の答え)。ほかのソケットか組への
connect と送り、NETLINK_NETFILTER の組に入るのは CAP_NET_ADMIN (netlink_allowed。test/sockbugs.c)。口の番号は
Linux と同じ lo 1、eth0 2。ioctl (kernel/src/netif.rs) の SIOCGIFCONF は、はじめの NET では eth0 だけ (aios の ip、
networkd、aios は、はじめのものを eth0 とみなす。lo は名前で聞ける)。

### 段階 1: nf_tables の表

kernel/src/nftables.rs。Linux 7.3 の nfnetlink.c と nf_tables_api.c と同じ形と答えで、`nft -f`、`nft list ruleset` (`-a`、
`-j`)、add / insert / delete / flush が動く (変えるのは CAP_NET_ADMIN)。

- batch は BEGIN から END まで、いまの表の写しに順に当て、みな通れば入れかえて生成番号を進め、しくじれば捨てて、しくじりを
  順に返す。しくじりの場所は Linux と同じ NLMSGERR_ATTR_OFFS (nft の「^^^」)。dump は 3776 バイト (NLMSG_GOODSIZE) ずつ
- table (ip、ip6、inet。dormant、owner、userdata)、chain (filter と route の型、フック、priority、policy)、rule (位置、
  replace、handle で消す)、set と map (名前のない `__set%d`、constant、interval、timeout、size、concat、verdict の map) と
  要素。番号 (handle) の数えかたも Linux と同じ
- ないもの: arp、bridge、netdev の表と、object (名前のついた counter や quota)、flowtable (どれも EOPNOTSUPP)、set の要素
  ごとの式、dynset、nft monitor、NLM_F_ECHO、get element。手本の Linux に入れていない式は ENOENT
- 確かめかた: `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root nftables /nft` (test/nftables.c: 10 の case の
  nft -f と list ruleset -a -j) で手本の Linux 7.4-rc1 と 457 行同じ

### 段階 2: 評価とフック

式を動かす VM (nftables.rs) と、パケットが決まりをとおる道 (kernel/src/nfhook.rs)。

- VM は Linux の nft_do_chain と同じ (20 の 32 ビットのレジスタ、jump は 16 段まで、基の鎖の終わりは policy、queue は
  受ける人がいないので drop)。commit のたしかめ (16 段より深い jump は EMLINK、reject や rt を使えるフック) は
  nft_table_validate と同じ
- 式: immediate cmp payload (書くとチェックサムも直す) meta (len protocol mark priority iif oif iifname oifname skuid
  skgid nfproto l4proto pkttype time など) bitwise byteorder lookup (hash、rbtree、pipapo、catchall、判定の map) range
  counter log limit reject quota last exthdr (TCP のオプション) rt (nexthop、tcpmss)、それと段階 3 の ct
- フックの順: ip、ip6、inet の表 (dormant でないもの) の基の鎖を priority の順に。drop したらそこで終わり。表がひとつも
  なければパケットを作らない
- eth0: 来たものは PRE_ROUTING と、aios あてなら LOCAL_IN。出すものは LOCAL_OUT と POST_ROUTING (smoltcp が作る TCP と ICMP
  は出す前に、UDP は sendmsg のときで、落ちれば EPERM)。DHCP は出すものを通さず、受けるものは落ちても届ける (Linux の
  DHCP は AF_PACKET なので netfilter に関わらない)
- lo: Linux が lo に流すのと同じ形のパケットを作って LOCAL_OUT、POST_ROUTING、PRE_ROUTING、LOCAL_IN に通す。TCP は SYN、
  SYN-ACK、つながったあとのデータ (MSS ずつの segment) と ACK、FIN、RST (3 つ目の ACK と FIN・RST は落とされても止めない)、
  UDP はデータグラムごと。落ちた SYN はやりなおし (127 秒で ETIMEDOUT)、落ちた segment は送りなおしを待つ (200 ms から倍に、
  15 回で ETIMEDOUT: tcp_retries2)
- reject: 返す RST と ICMP (nf_send_reset、nf_send_unreach) も決まりの道を通る。外へ返す ICMP は相手ごとに 1 秒に 1 つ。
  受けた側の errno は Linux と同じ (RST は ECONNREFUSED、ICMP は icmp_err_convert)
- log: Linux の nf_log_syslog と同じ 1 行 (IN= OUT= MAC= SRC= DST= … PROTO= …) を kmsg に (dmesg で見える)
- meta skuid / skgid は、Linux の early demux と同じく eth0 から来た自分あてのものの LOCAL_IN でだけ (つながりのソケットの
  持ち主: inet::demux_owner)
- Linux とのちがい: exthdr の IPv4 オプションと書くもの、ingress、forward (転送しない) はない。外へつなぐ TCP の SYN の
  やりなおしの間は smoltcp のもの (counter の数が Linux とちがう)
- 確かめかた: `test/nfteval.c` (root で。中どうしと eth0 の TCP と UDP、外のだれもいないポート、QEMU を一回りして外から来る
  もの、つながったあとのデータと送りなおし) の答え、counter、log の行が手本の Linux とみな同じ。中どうしだけなら
  `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net nfteval /nft 0 0 0` で手本の Linux 7.4-rc1 と 370 行同じ
  (外を一回りする hostfwd の動かしかたは test/nfteval.c の頭)。skuid は同じ LINUX_FILES で `--root --net nftsk` が 43 行同じ

### 段階 3: conntrack

kernel/src/conntrack.rs (Linux 7.3 の nf_conntrack_core.c、proto_tcp.c、proto_udp.c、proto_icmp.c、proto_generic.c と同じ
答え) と nft の `ct` の式。

- 動くのは、表に ct の式があるときだけ (nf_ct_netns_get)。PRE_ROUTING と LOCAL_OUT の priority -200 で見て (なければ作る)、
  LOCAL_IN と POST_ROUTING のいちばん後で表に入れる (confirm)
- TCP は tcp_conntracks の状態表と tcp_in_window (窓、window scale、SACK)、tcp_loose、時間切れの表 (ESTABLISHED 5 日 …)。
  UDP は答えを見るまで 30 秒、答えを見て 2 秒より後のパケットで 120 秒にのばして ASSURED。ICMP は問いだけがつながりで、
  エラーは中の組のつながりの RELATED。ほかは generic (600 秒)。reject の返すものは、もとのつながりを持つ (related)
- `ct` の式: state direction status mark expiration l3proto protocol saddr daddr proto-src proto-dst packets bytes avgpkt
  id、`ct mark set`、`notrack`。手本の Linux にない secmark label zone event は EOPNOTSUPP
- lo の TCP はデータの segment も通すので、seq もデータの長さだけ進む。FIN を受けた側の ACK は Linux の tcp_fin と同じく
  おくらせる (lo では 40 ms)
- /proc/net/nf_conntrack (root だけ)、/proc/sys/net/netfilter/nf_conntrack_* と /proc/sys/net/nf_conntrack_max (max は RAM
  から Linux と同じ式)
- 確かめかた: test/nfteval.c の ct の 5 つの case が手本の Linux と 1 バイトもちがわない (外とのつながりの状態は、smoltcp と
  Linux の TCP のちがいがでるので数だけ)

### 段階 3 の ctnetlink (conntrack の道具)

kernel/src/ctnetlink.rs (Linux の nf_conntrack_netlink.c)。道具は pkg/c/conntrack-tools (conntrack を静的に)。

- `conntrack -L`、`-G`、`-D`、`-F`、`-C`、`-S` (aios が数えるのは invalid だけ)、`-I` と `-U` (CT_NEW)、`-E` (知らせ: confirm
  のときに NEW、UPDATE、DESTROY)
- ないもの: カーネルでしぼる CTA_FILTER と CTA_FILTER_ZONE、helper、expectation、zone、label、ct count (connlimit)、NAT
- 確かめかた: `LINUX_FILES="conntrack=build/conntrack-static nft=build/nft-static" test/ldiff.sh --root ctnl` で手本の
  Linux 7.4-rc1 と 71 行、同じ LINUX_FILES で `ctev` (-E) が 48 行同じ

### IPv6 のパケット (段階 2b、2d、2e)

- lo (段階 2b): ::1 の TCP と UDP も lo の 4 つのフックに通す (Linux と同じ IPv6 の頭)。ip6 と inet の表が見る (ip の表は
  IPv6 を見ない。::ffff:127.0.0.1 へのものは IPv4)。L4 は拡張ヘッダーをとばして見つける
- reject は nf_send_reset6 の RST と nf_send_unreach6 の ICMPv6 (icmpx は IPv6 の code)。受けた側の errno は
  icmpv6_err_convert のもの。log は nf_log_ip6_packet と同じ行
- eth0 (段階 2d): 受けたものは PRE_ROUTING と LOCAL_IN。RA、NS、NA も決まりを通るので、Linux と同じく近所さがしの ICMPv6 を
  通さない policy drop では IPv6 がつながらない。smoltcp が出すものは LOCAL_OUT と POST_ROUTING、UDP と raw の ICMPv6 は
  送るときに通して、落ちたら EPERM
- conntrack (段階 2e): IPv6 の組。ICMPv6 は echo と node information の問いがつながり、エラーは
  related、近所さがしと MLD は untracked。ct の式の ip6 saddr / daddr、/proc/net/nf_conntrack の ipv6 の行
- 確かめかた: `test/nfteval6.c`。`LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root nfteval6 /nft` で手本の
  Linux 7.4-rc1 と 210 行、`--root --net nfteval6 /nft net` (eth0 も) で 344 行同じ

### AI が見る口 (/proc/ai/fw と fw trace)

aios だけのもの。root と wheel の人だけ。aish-sys の `fw` ツールも同じものを見せる。

- 基の鎖と決まりごとの当たった数 (counter がなくても) とさいごに当たってからの時間、式 (nft --debug=netlink と同じ形)、
  集まりの要素の数、conntrack の数とつながり (64 まで)
- 落としたものの輪 (新しい順に 64: いつ、フック、口、送り元とあて先、どの決まり (表、鎖、handle か policy)、出したソケット
  の uid など)。Linux は log の決まりや `nft monitor trace` を入れないと見えない
- trace: `/proc/ai/ctl` に `fw trace in eth0 tcp 10.0.2.2:40000 10.0.2.15:22 syn` と書くと、パケットを流さずに、いまの決まり
  の写しにとおして、鎖と決まりごとに「どの式で外れたか、どの判定か」を /proc/ai/fw の trace の行に出す (counter も
  conntrack も変えない)。つながらないわけを、AI がパケットを送らずに探せる
- ファイアウォールが落としたものに当たったシステムコールは /proc/ai/why に「the firewall dropped the packet: nftables inet
  filter output handle 5」と残る (sendmsg の EPERM、connect の ECONNREFUSED など)

### Linux よりよいところ

- 止めたわけが見える (上の /proc/ai/why と /proc/ai/fw)。Linux は黙って捨てる
- 中どうし (lo) も同じ決まりで、パケットを作らない aios でも効く
- アプリごとの決まりは AppArmor の af_inet (ip と port: aios がえらんだちがい apparmor-inet) と landlock (TCP の bind と
  connect のポート) でかけられる。nftables はシステムぜんたいの決まり (外から来るつなぎなど)

### Linux とのくらべかた

手本の Linux (test/linux.config) に nf_tables、conntrack、virtio-net と IP_PNP_DHCP を入れ、同じ nft の決まりで、同じ相手
(QEMU のユーザーネットワークの 10.0.2.2) へのつなぎと受けの答え、`nft -j list ruleset`、counter の数、log の行をくらべる。
静的な nft と conntrack (build/nft-static、build/conntrack-static) を LINUX_FILES で手本の Linux にわたす。aios では nft が
/opt/c/bin/nft にあればそれを使うので、ldiff に同じ引数をわたせる。

## 道の表 (NETLINK_ROUTE)

kernel/src/netlink.rs。iproute2 の ip (route、addr、neigh、link、maddr)、getifaddrs、Firefox の NetlinkService が使う
(Firefox は決まった番地への道を 1 つの RTM_GETROUTE で聞き、答えが unicast で scope universe で RTA_OIF があるときだけ
「つながっている」とする。なければ「Network is offline」)。

- 道は口の番地とゲートウェイから、Linux の fib_add_ifaddr と同じに作る (番地ごとに local、broadcast、網の道、網の
  broadcast。DHCP のゲートウェイは ip=dhcp と同じ既定の道)。local (255) と main (254) は IP_MULTIPLE_TABLES のない Linux と
  同じく 1 つの trie で、dump は main のあとに local
- dump は inet_dump_fib、strict (NETLINK_GET_STRICT_CHK) のたしかめと選びかたは ip_valid_fib_dump_req と同じ。家族ごとの
  答え (AF_INET6 は v6 の道、AF_UNSPEC の RTM_GETADDR は v4 のあとに v6 など) も Linux と同じ
- 1 つの道 (ip route get) は inet_rtm_getroute と同じ順で引き、rt_fill_info の形で答える (RTM_F_FIB_MATCH も)。入ってくる
  道 (RTA_IIF) はない (EOPNOTSUPP)
- 近くの番地の表 (ip neigh): ARP は smoltcp がする (その表は外から見えない) ので、eth0 を通る ARP のフレームから Linux と
  同じ表を作る (netlink::arp_in / arp_out)。INCOMPLETE、REACHABLE (30 秒)、STALE、PROBE、FAILED (3 秒) で、変われば
  RTM_NEWNEIGH。DELAY はない (aios は使うたびの確かめの問い合わせを出さない)。家族が 0 なら ARP の表と IPv6 の表
- 道を変える (ip route add / replace / del): aios が持てるのは main の表の、eth0 のゲートウェイを通る unicast の道
  (smoltcp の道の表に入れる: net::set_routes、16 まで) と既定の道だけ。口だけの道、ほかの type や表、metric、prefsrc、
  NLM_F_APPEND、番地から作った道を消すのは EOPNOTSUPP (aios のできないこと)
- 番地を変える (AF_INET の ip addr add / replace / del): eth0 の番地は lease (DHCP か SIOCSIFADDR) と netlink で足したもの
  (net::Addr4)。primary と secondary、lifetime (DEPRECATED、時間切れで消す)、primary を消すと同じ網の secondary もみな消える
  (promote_secondaries 0)、lease を消すと DHCP もやめる。smoltcp にも入れる (8 つまで)。lo の番地、peer の番地、lease の
  lifetime を変えるのは EOPNOTSUPP
- 道のない相手への IPv4 の connect、送信、ping は、すぐ ENETUNREACH (net::routed4: 口の網の中でなく、ゲートウェイを通る道もない)。
  2026-12-25 までは番地さえあれば出していて、だれも受けとらないので、つなぐほうは時間切れまで待った。口を決めたもの
  (SO_BINDTODEVICE、IP_UNICAST_IF) は、道がなくても、その口の網にいるとみなして出す (ip_route_output_key_hash_rcu)
- たしかめの順と errno は Linux (rtm_to_fib_config、inet_rtm_newaddr など) と同じ。ioctl (netif.rs、root だけ) の SIOCSIFADDR
  (0.0.0.0 なら DHCP にもどす)、SIOCSIFNETMASK、SIOCADDRT、SIOCDELRT でも変えられる
- 知らせ: netlink、ioctl、DHCP で変わると RTM_NEWROUTE / DELROUTE / NEWADDR / DELADDR を RTMGRP_IPV4_ROUTE と
  RTMGRP_IPV4_IFADDR に (netlink で変えたものは送ったソケットのポートと seq、ほかはポート 0: netlink::changed)
- リンク (rtnl_fill_ifinfo) は Linux 7.4 の属性の並びと lo と virtio-net の値 (PARENT_DEV_NAME の virtioN は
  virtio::index_of)。マルチキャストの一覧 (ip maddr) は AF_INET (igmp::list)、AF_INET6 (addrconf::mc_list)、PF_PACKET
- IPv4 のマルチキャスト (kernel/src/igmp.rs と inet.rs、Linux の net/ipv4/igmp.c): IP_ADD_MEMBERSHIP / DROP_MEMBERSHIP
  (ip_mreq と ip_mreqn) と SOL_IP の MCAST_JOIN_GROUP / LEAVE_GROUP で UDP のソケット (v6only でない AF_INET6 も) が組に
  入る。raw と ping のソケット (socket.rs) も inet.rs の組だけを持つもの (mc_holder) で同じく入り、閉じると出る (raw の
  ICMPv6 は SOL_IPV6 のもの。ちがう版の level は ENOPROTOOPT)。口は番号、番地 (127.0.0.0/8 は lo)、組への道 (eth0) の
  順に決め、エラー (EINVAL、ENODEV、EADDRINUSE、
  EADDRNOTAVAIL、TCP の EPROTO) と 1 つのソケットに 20 まで (igmp_max_memberships: ENOBUFS) も Linux と同じ。口の組は新
  しいものが先で users を数え、できる・なくなると RTNLGRP_IPV4_MCADDR に知らせ、IGMPv3 の報告 (224.0.0.22 へ、robustness
  の 2 回。lo では送り元が 0.0.0.0) を出し、eth0 なら virtio-net の MAC の表 (MAC_TABLE_SET) を変える。送り元のしぼり
  (ip_mc_source と ip_mc_msfilter): IP_ADD_SOURCE_MEMBERSHIP / DROP_SOURCE_MEMBERSHIP / BLOCK_SOURCE / UNBLOCK_SOURCE、
  MCAST_JOIN_SOURCE_GROUP / LEAVE_SOURCE_GROUP / BLOCK_SOURCE / UNBLOCK_SOURCE (TCP も)、IP_MSFILTER と MCAST_MSFILTER
  (setsockopt と getsockopt) で、ソケットごとに INCLUDE か EXCLUDE と送り元 (10 まで: igmp_max_msf) を決める。長さ、家
  族、口、入っていない組、数、同じ送り元のエラーの順も Linux と同じ。口の組はソケットのモードの数と送り元ごとの数を持
  ち、しぼりかたが変われば CHANGE_TO_EXCLUDE / INCLUDE (新しい INCLUDE の組はのぞく: RFC 3376 の 5.1)、受ける送り元が変
  われば ALLOW_NEW_SOURCES / BLOCK_OLD_SOURCES、なくなった INCLUDE の組はのこりの送り元の BLOCK を報告する。問い合わせ
  (igmp_heard_query): IGMPv3 の general には組みなを 1 つの報告で、組あてには組ごとに MODE_IS_EXCLUDE / INCLUDE で、送り
  元つき (igmp_marksources) には INCLUDE ならたずねた送り元のうち受けるものだけ、EXCLUDE ならたずねた送り元がみなしぼら
  れていれば答えない。QRV と QQIC を覚え (これからの報告の回数)、8 バイトの IGMPv1 / v2 のルーターがいるあいだは v1 / v2
  の報告と v2 の離れる知らせ (224.0.0.2 へ) で、/proc/net/igmp の Querier と組のタイマーと reporter も。問い合わせは raw
  の IGMP のソケット (root) で送れて、eth0 が入っている組あてなら自分にも折りかえす (ip_mc_output: raw のソケットも
  受ける)。
  eth0 が入っている組あての UDP は、口がその送り元を受けるなら (ip_check_mc_rcu) smoltcp にわたさず、同じポートの
  ソケットのうち、bind した番地とつないだ相手が合い、その組に入っていてその送り元をしぼっていない (入っていなければ
  IP_MULTICAST_ALL の: ip_mc_sf_allow) ものみなに。送るときは
  IP_MULTICAST_TTL (1)、IP_MULTICAST_IF (口と送り元。口のものは inet_select_addr で、lo でも eth0 の番地)、
  IP_MULTICAST_LOOP (口がその組のその送り元を受けるなら自分にも。そのとき TTL 0 は外に出さない: ip_mc_output)。lo の口
  へのものは ip_mc_output を通らずに lo で受ける (IP_MULTICAST_LOOP と TTL によらず、lo がその組に入っていれば)。
  /proc/net/igmp (igmp_mc_seq_show) は口ごとの組と users、/proc/net/mcfilter (igmp_mcf_seq_show) は口の組の送り元と
  INCLUDE / EXCLUDE の数

確かめかた (`--net` の手本の Linux は ip=dhcp の virtio-net で、aios の VM と同じ 10.0.2.15/24 とゲートウェイ 10.0.2.2):

| ldiff | 見るもの | 手本の Linux 7.4-rc1 と |
|---|---|---|
| `test/ldiff.sh --net route` | 道の dump、1 つの道 (19 の宛先、fibmatch、strict)、Firefox と同じ問いあわせで link up | 232 行同じ |
| `test/ldiff.sh --root --net rtnl` | ARP と知らせ、ioctl と netlink で道を消して足す、errno | 195 行同じ |
| `test/ldiff.sh --root --net rtnladdr` | secondary と label つきの番地、ip route get、送り元、replace、errno、消す | 54 行同じ |
| `test/ldiff.sh --net rtnllink` | lo と eth0 のリンクの属性と値、3 つの家族のマルチキャスト | 100 行同じ |
| `test/ldiff.sh --net igmp` | IPv4 の組、知らせ、/proc/net/igmp、組あてに送って受ける、MULTICAST_IF | 157 行同じ |
| `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net igmprep` | IGMPv3 の報告 (lo と eth0) | 147 行同じ |
| `test/ldiff.sh --net igmpsf` | 送り元をしぼる組の sockopt、/proc/net/mcfilter、受けるしぼり | 256 行同じ |
| `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net igmpsfrep` | ALLOW、BLOCK、TO_IN、TO_EX | 440 行同じ |
| `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net igmpq` | 問い合わせ (送り元、v1 / v2) | 966 行同じ |
| `test/ldiff.sh --root --net rawmc` | raw のソケットの組 (IPv4 と IPv6)、送り元、閉じると出る | 47 行同じ |

rtnladdr と rtnllink は ctests にも。rtnl は、10.0.2.3 にもう問い合わせた VM では、はじめの知らせがちがって見える。

## ソケットの一覧 (NETLINK_SOCK_DIAG)

kernel/src/sockdiag.rs (Linux の sock_diag.c、inet_diag.c、tcp_diag.c、udp_diag.c) と、inet.rs の diag_* (ソケットの表を
歩くところ)。ss (iproute2) は TCP と UDP の一覧をここから読む (前は netlink が開けずに `Cannot open netlink socket` を出して
/proc/net/tcp を読んでいた)。手本の Linux の設定 (test/linux.config の INET_DIAG、INET_TCP_DIAG、INET_UDP_DIAG) と同じもの:

- SOCK_DIAG_BY_FAMILY の AF_INET と AF_INET6 (struct inet_diag_req_v2) と、昔の TCPDIAG_GETSOCK (struct inet_diag_req)。
  ほかの家族 (AF_UNIX、AF_NETLINK、AF_PACKET) は ENOENT で、ss はだまって /proc/net/unix などを読む。道具のない protocol
  (raw、MPTCP、SCTP) も ENOENT (dump なら NLMSG_DONE の中)。SOCK_DESTROY は EOPNOTSUPP (INET_DIAG_DESTROY なし: ss -K は
  だまってとばす)
- dump: idiag_states (TCP は listen、bind しただけ (TCPF_BOUND_INACTIVE をたのんだときだけ)、そのほか (TIME_WAIT と fd の
  ない FIN_WAIT2 は tw の形: 属性なし、uid と inode は 0) の順)、家族、id の sport と dport、INET_DIAG_REQ_PROTOCOL、
  フィルターのバイトコード (inet_diag_bc_audit と bc_run: ポートの大小、番地と prefix、写した番地を IPv4 の条件で、AUTO、口、
  MARK は CAP_NET_ADMIN、CGROUP_COND は手本と同じく EINVAL)
- 1 つ: inet_lookup と inet6_lookup (つながりを先に、なければ listen)、UDP は __udp4_lib_lookup (src が相手のほう)。
  cookie (SO_COOKIE と同じもの) がちがえば TCP は ENOENT、UDP は ESTALE
- 答え: struct inet_diag_msg (状態、タイマー: TIME_WAIT、SYN のやりなおし、おくらせた ACK、Recv-Q と Send-Q (TCP の listen は
  accept を待つ数と backlog)、uid、inode、cookie)、INET_DIAG_SHUTDOWN、SOCKOPT、AF_INET6 の listen と CLOSE の SKV6ONLY、
  たのめば TOS、TCLASS と CLASS_ID (SO_PRIORITY)、MEMINFO と SKMEMINFO (SO_MEMINFO と同じもの)、CAP_NET_ADMIN なら MARK、
  TCP には INET_DIAG_INFO (struct tcp_info: ss -i) と INET_DIAG_CONG (下の「tcp_info」)
- 知らせ (ss -E): 下の「消えたときの知らせ」
- まだないもの: keepalive と再送のタイマー (ss -o: /proc/net/tcp と同じく持たない)。doc/todo.json の sockdiag-rest

これに合わせて Linux とそろえたもの: accept した子は SOCK_BINDPORT_LOCK を写さない (sk_clone_lock: 閉じればポートを手放し、
ss の autobound に入る)、AF_INET6 のソケットの IP_MULTICAST_ALL ははじめ 0 (inet6_create)、/proc/net/tcp の tx_queue は
write_seq - snd_una (cork でためているものも)。

### 消えたときの知らせ (ss -E)

ソケットが消えたら (Linux の __sk_free の sock_diag_broadcast_destroy)、SKNLGRP_INET_TCP_DESTROY (1)、INET_UDP (2)、
INET6_TCP (3)、INET6_UDP (4) のうち家族と protocol の組に入っているソケットに 1 つずつ送る (組に入るのは bind の nl_groups
か NETLINK_ADD_MEMBERSHIP。root でなくてよい: NL_CFG_F_NONROOT_RECV)。だれも入っていなければ送らない (あとから入っても
来ない)。形は inet_diag_handler_get_info: nlmsghdr は SOCK_DIAG_BY_FAMILY で flags、seq、pid は 0、recvfrom の nl_groups は
組のビット。inet_diag_msg は家族、状態、名前のポート (inet_sport: ポートを手放しても残る)、番地、口、cookie、行列だけ
(タイマー、uid、inode は 0)、そのあと INET_DIAG_PROTOCOL (10)、TCP は INET_DIAG_INFO (struct tcp_info: 状態は CLOSE、
unacked と backoff は 0)。

- 消えるとき (inet.rs の gone。1 つのソケットに 1 度): TCP は fd のないものが CLOSE になったとき (作っただけ、bind した
  だけ、listen、LAST_ACK の終わり、RST、読んでいないものがあって閉じた、SO_LINGER 0) と、fd のないものが TIME_WAIT か
  FIN_WAIT2 の小さな tw にかわるとき (FIN の ACK が来たとき。Linux はそこで小さな tw を作ってソケットを消す)。listen を
  閉じたときは、accept されていない子 (切られたもの) が先、listen があと。UDP は最後の fd が閉じたとき (dup や fork の
  子が持っていればそのあと)
- 状態: TCP はみな CLOSE (7)、UDP はつないだものなら ESTABLISHED (1) のまま
- 行列: TCP は rcv_nxt - copied_seq (読まなかった FIN の 1 も) と write_seq - snd_una、UDP は読んでいないものの truesize
  と、送る行列は -1 (4294967295: sk_wmem_alloc_get は消えるときには 0 - 1)。ss は Send-Q に -1 と出す
- 切った (tcp_disconnect: SO_LINGER 0、accept されていない子) もの: 相手のポートは 0、番地は bind で決めていなければ 0、
  write_seq は max_window + 2 進む (Send-Q と notsent が 65538)。tcp_info の RTT、rcv_mss (88)、ato、数え、オプションと
  窓の倍率ははじめにもどる (窓、MSS、いちばん短い RTT、ペースはそのまま)。connect(AF_UNSPEC) のあとの TCP_INFO も同じ。
  RST も窓を選びなおす (tcp_transmit_skb の tcp_select_window)
- eth0 の TCP は close のときに送る (Linux は FIN をやりとりしてから)。tcp_info はそのときのもの

これに合わせて Linux 7.4 とそろえたもの: UDP のデータグラムの truesize (受ける行列と SO_MEMINFO の数え: 小さな頭の箱が
640 から 704 に。頭は IPv4 が中身 + 59、IPv6 が中身 + 64)、FIN の ACK でも配った速さ (delivery_rate) を測る。

### tcp_info (ss -i)

kernel/src/tcpinfo.rs: struct tcp_info (280 バイト、Linux の tcp.c の tcp_get_info) を、getsockopt の TCP_INFO と sock_diag の
INET_DIAG_INFO で出す。TCP のソケットにはそのあと INET_DIAG_CONG (`cubic`) がつく (tw と UDP にはどちらもつかない)。
中どうし (inet.rs) は本当のセグメントを流さないので、つながるとき、データ、FIN で Linux が送るはずのセグメントを数える:

- RTT は tcp_rtt_estimator、RTO は (srtt + max(rttvar, 200 ms)) を jiffy (HZ 250) に上げたもの。はじめは rto 1 秒、
  rttvar 250000、mss 536、最後に送った・受けた時は jiffies 0 から (まだない)
- つながったら options 7 (SACK、TIMESTAMPS、WSCALE)、wscale 8,8、mss は相手の MSS から timestamp の 12 をひいたもの、
  advmss は 65483 (IPv6 は 65464)、pmtu は lo の 65535 (IPv6 は 65536)
- 窓は tcp_select_initial_window と tcp_init_buffer_space (rcv_ssthresh と window_clamp) と tcp_select_window (256 にそろえ、
  ちぢめない)。rcv_mss は tcp_measure_rcv_mss、ato ははじめのデータから 40 ms
- bytes_acked は SYN と FIN も、bytes_received は FIN も数える。delivered は SYN、データのセグメント、FIN。つないだ側は
  segs_out 2 と segs_in 1、accept の子は segs_out 0 と segs_in 2
- listen のソケットは状態と unacked (accept を待つ数) と sacked (backlog) だけ。pacing_rate は mss × cwnd / srtt の 2 倍
- TCP_CONGESTION: 読むと 16 バイト (NUL でうめる)、書けるのは cubic と reno の名前だけ (ほかは ENOENT、長さ 0 は EINVAL)。
  accept の子は listen のものを受けつぐ。中どうしのものに混みのしくみはなく、cwnd は 10 のまま (eth0 のものは smoltcp の
  CUBIC か Reno で、TCP_CONGESTION はつながったあとでも変えられる)。TCP_CC_INFO は長さ 0。
  UDP の TCP_INFO は EOPNOTSUPP
- eth0 の TCP は smoltcp の `aios_info` (送った・受けたセグメントとバイト、RTT、RTO、窓の倍率、SACK (sacked、lost、retrans も)、時刻の使い方、cwnd と ssthresh。
  kernel/vendor/smoltcp/AIOS.md) から
- まだないもの: データのあとで窓が広がること (Linux は受けた skb の truesize から scaling_ratio を出しなおして広げる。
  test/tcpinfo.c はデータのあとの窓の数を出さない)、reordering、rcv_rtt、busy / rwnd_limited / sndbuf_limited の時間

| ldiff | 見るもの | 手本の Linux 7.4-rc7 と |
|---|---|---|
| `test/ldiff.sh sockdiag` | 一覧 (状態、家族、ポート、tw、accept を待つ子、bind しただけ、昔の形)、属性、バイトコード 21、1 つ 18、エラー | 295 行同じ |
| `test/ldiff.sh tcpinfo` | 作っただけ、listen、つながったあと、データ (100、1000、600 バイト、TCP_NODELAY の 3 つ)、FIN、sock_diag の INFO と CONG、getsockopt の長さ、TCP_CONGESTION、TCP_MAXSEG、IPv6、UDP | 165 行同じ |
| `test/ldiff.sh diagdestroy` | 消えたときの知らせ: 作っただけ、bind、listen と accept を待つ子、自分から・相手から閉じる、RST、SO_LINGER 0、IPv6、UDP (つないだもの、読んでいないもの)、組のえらびかた、dup、子のプロセスの終わり、だれも聞いていないとき | 180 行同じ |

## IPv6 (AF_INET6: ::1、写した v4 の番地、eth0)

### ソケット (kernel/src/inet.rs)

- Linux と同じく 1 つのソケットに v4 の欄と v6 の欄がある。IPv4 とのやりとり (`::ffff:a.b.c.d` へ、`::` で待つものへの
  IPv4) は v4 の欄でいつもの道を通り、写した番地で見せる。IPv6 だけのものは v4 の欄が LOOPBACK4_IPV6 (127.0.0.6) で v6only。
  ポートの表は v4 と v6 で 1 つ
- SOCK_STREAM、SOCK_DGRAM、SOCK_RAW の IPPROTO_ICMPV6 (root)。ping ソケットはだれでも (下の ping6)。bind、
  connect、sendmsg のたしかめと errno、SOL_IPV6 のオプション (V6ONLY、HOPS、TCLASS、PKTINFO、RECVERR、MTU_DISCOVER、
  DONTFRAG、ADDR_PREFERENCES、JOIN_GROUP など) は Linux と同じ
- /proc/net/tcp6、udp6、sockstat6、if_inet6、ipv6_route
- /proc/net/raw と raw6 (raw_seq_show と raw6_seq_show: socket.rs の作ったソケットの表から)。ポートはプロトコル、st は
  connect したら 1 (ESTABLISHED)、でなければ 7。raw の connect は、bind した番地がなければ道の送り元を自分の番地にする
  (ip4_datagram_connect と ip6_datagram_connect)。同じプロトコルは新しいものが先。Linux の sl (バケツ) は NET ごとの
  でたらめ (net_hash_mix) でプロトコルをまぜたもので、aios はプロトコルの番号でその順。sockstat の RAW と sockstat6 の
  RAW6 はその数。raw と ping のソケットの inode は AF_UNIX と AF_INET と同じ数え (fstat の st_ino と
  /proc/PID/fd の socket:[N])
- raw のソケットが受けるもの (raw_v4_match と raw_v6_match: 写しの smoltcp の raw が受けるときに socket.rs の
  raw_filter を呼ぶ): connect した相手から、bind (connect) した番地あてのもの。組あては、IPv4 は組の送り元のしぼり
  (ip_mc_sf_allow: 入っていなければ IP_MULTICAST_ALL)、IPv6 は番地を bind したものだけ inet6_mc_check。ICMP6_FILTER も
  受けるときに見る (あとで変えても、もう受けたものは読める)。組あてに送ったものは IP_MULTICAST_LOOP /
  IPV6_MULTICAST_LOOP で、口がその組のその送り元を受けるなら (ip_check_mc_rcu。IGMP は入っていれば) eth0 で受けたもの
  として自分にも (dev_loopback_xmit: PRE_ROUTING と LOCAL_IN を通り、lo の数には入らない)。ff02::1 への echo には自分の
  link-local から答え (icmpv6_echo_ignore_multicast 0)、IPv4 の組あての echo には答えない
  (icmp_echo_ignore_broadcasts)。自分の番地へは近所をさがさない (写しの smoltcp。Linux は lo で届ける)。ソケットが
  入った組あて (ff02::1 と solicited-node のほか) も eth0 で受ける (ip_check_mc_rcu と ipv6_chk_mcast_addr: 写しの
  smoltcp の set_host_groups)。hop-by-hop と destination options の頭がついたものは raw のソケットにそのうしろの頭から渡す
  (raw6_local_deliver)。
  TTL / hop limit 0 の組あては外に出さず、折りかえしだけ。組あての TCP には RST を返さない。::1 への raw の ICMPv6 は
  送り元を ::1 にして lo で折りかえし、echo にも答える (::1 は写しの smoltcp の番地で、送り元にえらぶのは ::1 あての
  ときだけ。eth0 から来た ::1 のものは捨てる: ip6_rcv_core)
- 口にむすぶ (sk_bound_dev_if): SO_BINDTODEVICE (名前は 15 バイトまで。空ならほどく。ない口は ENODEV)、
  SO_BINDTOIFINDEX、scope id つきで bind か connect した IPv6 の link-local。むすびなおすには CAP_NET_RAW (でなければ
  EPERM)。getsockopt は名前と NUL (16 バイトより短いと EINVAL)。AF_UNIX は読み書きだけ。むすんだソケットはその口から
  来たものだけを受け、むすんでいないものより先にえらばれる (TCP の待つものと UDP)。ちがう口にむすんだもの同士はポートが
  ぶつからない (SO_REUSEPORT の組は同じ口だけ)。自分あては、送る口か、あて先の番地を持つ口 (自分の eth0 の番地は eth0、
  127/8 と ::1 は lo) から来たことにする (IP_PKTINFO の口)。lo にむすんでほかへ送ると lo で、eth0 にむすんで 127/8 や
  ::1 へ送ると eth0 で捨てる (その口の数に入る)。IPv6 で lo にむすぶと ::1 のほかは ENETUNREACH。UDP の disconnect で
  ほどける (TCP はそのまま)。IP_UNICAST_IF と IPV6_UNICAST_IF (口の番号は network byte order、長さは 4 だけ、ない口は
  EADDRNOTAVAIL、むすんでいれば EINVAL)。IP_MULTICAST_IF と IPV6_MULTICAST_IF も、むすんだ口とちがえば EINVAL
- SOL_SOCKET のほかのオプション (socket.rs の SkOpts: inet と AF_UNIX で同じ): SO_TIMESTAMP、SO_TIMESTAMPNS と _NEW、
  SO_TIMESTAMPING (印のたしかめ、OPT_ID、BIND_PHC)、SO_MARK (CAP_NET_RAW か CAP_NET_ADMIN)、SO_RCVMARK、
  SO_RCVPRIORITY、SO_TXTIME、SO_ZEROCOPY (TCP と UDP)、SO_TXREHASH (TCP)、SO_BUSY_POLL のなかま、SO_COOKIE、
  SO_NETNS_COOKIE、SO_MEMINFO、SO_PEERNAME、SO_BUF_LOCK と SO_SNDBUFFORCE / SO_RCVBUFFORCE、SO_DEBUG。UDP の受けた
  ものの付帯データは SOL_SOCKET のもの (時刻、SO_MARK、SO_PRIORITY) が IP のものより先 (sock_recv_cmsgs)。送るときの
  SOL_SOCKET の付帯データ (SO_MARK、SO_PRIORITY、SO_TIMESTAMPING、SCM_TXTIME、SCM_TS_OPT_ID) のたしかめも Linux の
  __sock_cmsg_send と同じ。AF_UNIX の dgram と seqpacket は、受ける口が SO_TIMESTAMP* なら送ったときの時刻を資格情報より
  先に。stream の SO_INQ (SCM_INQ) と SO_RIGHTS_NOTRUNC は accept した口に写す。SO_PEERGROUPS は入れ物が短ければ、いる
  長さと ERANGE。stream の EOF の資格情報は 0 (uid 0)、dgram の EOF は付帯データなし
- 送るときの時刻 (SO_TIMESTAMPING の TX_SCHED と TX_SOFTWARE、inet.rs の tx_tstamp: Linux の __skb_tstamp_tx):
  自分あての UDP と UDP6 (lo を通るもの) だけ。送るたびに SCHED (ee_info 1) と SND (ee_info 0) をエラーの行列に入れる
  (nftables の input で捨てたものも)。ee_errno は ENOMSG、origin は 4、OPT_ID なら ee_data は数え (OPT_ID を新しく
  つけると 0 から、付帯データの SCM_TS_OPT_ID はその値で数えを進めない)。データは MAC の頭から (lo は 0 の番地と
  ethertype)、OPT_TSONLY なら空で口もない。MSG_ERRQUEUE で読むと名前はなく、付帯データは SO_TIMESTAMP*、
  SCM_TIMESTAMPING、IP_PKTINFO / IPV6_PKTINFO、IP_RECVERR / IPV6_RECVERR の順 (v4 の送り元と PKTINFO は OPT_CMSG の
  ときだけ)。付帯データの SO_TIMESTAMPING はその 1 回だけ記録の印をかえる。TX_ACK は UDP では出ない。sk_err は
  かえず (recv は EAGAIN)、poll は POLLOUT|POLLERR。rcvbuf をこえれば捨てる
- 外 (eth0) へ送る UDP と UDP6 の時刻 (inet.rs の tx_wait と tx_ts_frame: Linux の __dev_queue_xmit と virtio-net の
  start_xmit の skb_tx_timestamp): smoltcp に渡したものを待ち、net.rs の Tx が eth0 に出したフレーム (断片ならはじめの
  もの) を写して、poll のあとで SCHED と SND に (中身は出たフレームの MAC の頭から、口は eth0、送り元はフレームの
  もの)。ARP や近所さがしを待つあいだは出さず、しくじって捨てられたものは 5 秒で忘れる。組あて (eth0 へ、
  IP_MULTICAST_IF で lo へ) と broadcast も。折りかえして自分に届く写しには時刻はつかない
- raw と ping のソケットのエラー (socket.rs の icmp_err と icmp6_err、inet.rs の sk_icmp_err: Linux の ping_err、
  raw_err、rawv6_err、icmp_err_convert): lo と eth0 で受けた ICMP / ICMPv6 のエラーを、中の IP の頭でソケットに
  くばる (raw は中の proto と番地、ping は echo の要求の id)。errno は FRAG_NEEDED が EMSGSIZE (IP_PMTUDISC_DONT で
  なければ hard、ping は DONT なら出さない)、source quench は ping だけで EREMOTEIO、PARAMPROB は EPROTO (hard)、
  ほかは EHOSTUNREACH。v6 の packet too big は IPV6_PMTUDISC_DO のときだけ hard。IP_RECVERR / IPV6_RECVERR が
  あればエラーの行列 (origin 2 / 3) に。sk_err は RECVERR か、hard で connect したもの。recv は行列をとり出すまえに
  sk_err を見て、poll は POLLERR。大きすぎる送り (lo は 65535、eth0 は 1500。PMTUDISC_DO / PROBE / INTERFACE の
  とき) は EMSGSIZE と origin 1 のエラー (ee_info は MTU)。送るときの時刻 (TX_SCHED と TX_SOFTWARE) も lo と eth0
  で (inet.rs の tx_ts_frame)。エラーの行列とオプションは組だけを持つもの (mc_holder) に。v4 の送り元は自分の
  番地ならそれ、127/8 なら 127.0.0.1、ほかは lo でない番地 (smoltcp の get_source_address_ipv4)
- raw と ping のソケットは、待つあいだソケットを借りない (smol_recv と smol_send: ほかのスレッドが同じソケットで送り、poll、
  fstat できる)。UDP もふくめて、smoltcp の送る列がいっぱいなら空くまで待つ (止まらない口は EAGAIN、SO_SNDTIMEO もそこまで)。
  近所さがしの答えを待っていてためきれないものは、だまって捨てる (net::tx_room。Linux の neighbour の unres_qlen)。
  test/sockbugs.c (Linux と同じ答え)
- ping6 のソケット (AF_INET6 の SOCK_DGRAM + IPPROTO_ICMPV6、socket.rs の Icmp6: Linux の net/ipv6/ping.c): v4 の ping
  と同じくだれでも作れる。bind (ping_check_bind_addr: 28 バイト、AF_INET6、:: かユニキャスト、scope id と口、自分の番地)
  で id を決め、2 度目は EINVAL。同じ id はいくつでも (INET_PROTOSW_REUSE)。送り (ping_v6_sendmsg) ははじめに id を決
  め、65535 バイトまで、ICMPv6 の頭、MSG_OOB、code 0 の echo の要求、それからあて先の順にたしかめる (v4 に写した番地は
  EINVAL)。答えは sockaddr_in6 (ポート 0) で、短い入れ物なら MSG_TRUNC。connect は送り元を決め、getpeername はポートの欄
  が 0 なので ENOTCONN (raw と ping も)。AF_UNSPEC の connect は相手を忘れ、bind で決めていない番地と id も手放す。
  ICMPv6 のエラーは中の echo の要求の id でくばり (packet too big は hard でない)、送るときの時刻も。IPV6_UNICAST_HOPS
  などは raw の ICMPv6 と同じ。SO_PROTOCOL と SO_DOMAIN も
- 127.0.0.1 でない 127.0.0.0/8 の番地 (Linux の local 127.0.0.0/8 dev lo の道): どれも自分の番地で、ping のソケットと
  raw の ICMP の echo に答える (送り元はそのあて先。smoltcp の is_local_loopback)。送り元は 127.0.0.1、bind した 127/8
  の番地からも送れる。UDP と TCP は inet.rs が lo で受ける
- 大きい echo (socket.rs の PKT_TX と PKT_RX): ping のソケット (v4 と v6) と raw の ICMP / ICMPv6 で、lo へ 65535 バイト
  までの echo を送り受けする (v4 は IP の頭とあわせて 65535 まで、こえれば EMSGSIZE)。smoltcp のソケットの入れ物は送るほ
  うが IPv6 の頭と 65535 バイト、受けるほうはその 2 つぶん (raw は送ったものの折りかえしと答え)。受ける入れ物が小さけれ
  ば MSG_TRUNC
- つなぐ途中の TCP が受ける v4 の ICMP のエラー (inet.rs の icmp4_sock と tcp_icmp: Linux の tcp_v4_err): 番号が送ったものなら、
  その errno (port unreachable は ECONNREFUSED) でやめる。frag needed と source quench、チェックサムのおかしいもの、つながった
  あとのものは見ない。test/netdoor.py
- UDP が受ける v4 の ICMP のエラー (inet.rs の icmp4_sock と icmp_err_udp: Linux の icmp_unreach と __udp4_lib_err): lo
  と eth0 で受けた自分あての ICMP のエラー (raw のソケットから流したものも) を、中の IP と UDP の頭 (中のあて先と送り
  元、受けた口) でさがしたソケットに。中の IP の頭と 8 バイトのないもの、code が 15 をこえる到達不能、断片の組みたての時
  間切れ、redirect は捨てる (raw と ping も同じ icmp4_parse)。errno は到達不能が icmp_err_convert (FRAG_NEEDED は
  EMSGSIZE で hard、IP_PMTUDISC_DONT なら出さない)、PARAMPROB は EPROTO (hard)、時間切れは EHOSTUNREACH、source quench
  は出さない。IP_RECVERR ならエラーの行列 (中身は ICMP にのった UDP の頭のうしろ、info は MTU と PARAMPROB の場所、
  IP_PKTINFO はその ICMP のあて先と口) と sk_err、でなければ hard で connect したものだけ sk_err。eth0 で受けるものは
  test/netdoor.py
- TCP の送るときの時刻 (inet.rs の tx_ts_sent と tx_ts_acked: Linux の tcp_tx_timestamp と tcp_ack_tstamp): 中どうしの
  TCP と TCP6 で、送る印 (付帯データの SO_TIMESTAMPING も) のある sendmsg の最後のバイトを lo に流したときに SCHED と
  SND (中身はそのバイトをふくむ segment の MAC の頭から、口は lo)、相手が受けたときに ACK (中身だけ、口なし)。TCP_CORK
  でためたものは流したとき。OPT_ID の番号は最後のバイトの数えから、OPT_ID をつけたときの snd_una (OPT_ID_TCP なら
  write_seq) を引いたもの。CLOSE と LISTEN の TCP に OPT_ID をつけると EINVAL。送りなおしの SCHED と SND は出さない
  (Linux は送りなおすたびに出す)。eth0 の TCP (smoltcp のソケット) は、書いたバイトの終わりに印をつけ (ext_ts_mark: その
  TCP の番号は smoltcp の送りの行列のはじめの番号 local_seq_no と長さから)、そのバイトをふくむフレームが eth0 に出たとき
  に SCHED と SND (tcp_ts_frame: 中身はフレームの写し、口は eth0)、poll のあとで、書いた数えから送りの行列の長さを引い
  たもの (相手が受けたところ) がそこを過ぎたら ACK (ext_ts_poll)。Linux は大きい送りを GSO のまとまりで SCHED するので、
  中身の長さは 1 つの segment をこえるとちがう
- TCP の受けるときの時刻 (Linux の tcp_update_recv_tstamps と tcp_recv_timestamp): 受ける人が SO_TIMESTAMP* か
  RX_SOFTWARE をたのんでいれば、受けたもの (inet.rs の Seg) に時刻をつけ、recvmsg は読んだものの最後の時刻を
  SO_TIMESTAMP* と SCM_TIMESTAMPING (読むときの印で: OPT_RX_FILTER も) で返す。MSG_PEEK でも、EOF (0 を返す) はなし。
  listen したソケットの印は accept したものにうつる。Linux はどれかのソケットが時刻をたのむと受けたものみなに時刻を
  つける (netstamp_needed_key) が、aios は受けるソケットだけを見る。eth0 の TCP は読んだときの時刻 (smoltcp は受けた
  時刻を持たない)
- MSG_ZEROCOPY の知らせ (inet.rs の zc_notify: Linux の msg_zerocopy_realloc と __msg_zerocopy_callback): SO_ZEROCOPY
  をつけた UDP と TCP (v6 も) で MSG_ZEROCOPY をつけて送ると、送るたびに番号 (sk_zckey、0 から) をとり、エラーの行列に
  origin 5、ee_errno 0、ee_info から ee_data までの番号、ee_code は SO_EE_CODE_ZEROCOPY_COPIED (aios はいつも写す) を
  入れる。行列の最後が続いた番号の知らせならそれをのばす (送った時刻の知らせがあいだにあればのばさない)。TCP は長さ 0
  やなにも送れなかったものは番号をとらず、UDP は長さ 0 でもとる (EMSGSIZE などで送れなかったものはとらない)。名前も
  知らせてきた番地もない。sendmmsg はひとつずつ、TCP の大きなものも sendmsg ひとつに番号ひとつ。listen したものの
  SO_ZEROCOPY は accept したものにうつる。Linux の TCP は ACK で skb を手放したとき、UDP の MSG_MORE はためたものを
  送ったときに知らせるが、aios は送ったときにすぐ
- SO_ATTACH_FILTER (classic BPF のフィルター、sockfilter.rs: Linux の net/core/filter.c): つけるときの確かめは
  bpf_check_classic と同じ (使える命令、0 の割り算と 32 からのシフト、跳び先、M[] を書く前に読まない、SKF_AD_* の番号、
  最後は RET)、TCP につけるのは CAP_NET_ADMIN。SO_GET_FILTER は命令の数で答え、SO_DETACH_FILTER と SO_LOCK_FILTER も。
  動かすのは AF_UNIX の dgram と seqpacket (受ける側のもの: 捨てたら送り手には送れたことにする) と UDP (rcvbuf を
  見る前、UDP の頭より短くは切らない) と netlink (受ける行列に入れる前: 答え、ACK、dump、組の知らせ、ほかのソケット
  からのもの、みな。データは nlmsghdr から、口はない)。UDP の skb は MAC の頭 (lo は 0 の番地)、IP の頭、UDP の頭で、
  SKF_NET_OFF と SKF_LL_OFF で読める。SKF_AD_* は protocol、pkttype、ifindex と hatype (lo は 1 と 772、口がなければ
  そこで A を返す)、mark、PAY_OFFSET、NLATTR など。raw の ICMP と ICMPv6 (raw_rcv と rawv6_rcv) は IPv4 は IP の頭から、
  IPv6 は ICMPv6 の頭から (IP の頭は SKF_NET_OFF で)、短く切るのは 1 まで。自分の番地からのものは lo (1 と 772、
  pkttype 0)、ほかは eth0。ping のソケット (ping_queue_rcv_skb) は ICMP の頭から (受けるのは echo の答えだけ:
  ping_rcv)。TCP (tcp_filter) は中どうしのつながりで、Linux が lo に流すものと同じ形のものを TCP の頭から見せる (TCP の
  頭より短くは切らない): listen しているものは SYN に (落ちれば届かなかった SYN と同じく 1 秒からやりなおす)、
  つなぐものは SYN-ACK に、つながったものはデータの segment に (落ちれば送りなおしの列へ。切ったものは残したところまで
  届き、のこりは倍にした待ちのあと)。accept の子は listen しているもののフィルターを引きつぐ。3 つ目の ACK、データの
  ない segment (ACK、FIN) と、外 (eth0) とのつながりにはかけない
- SO_ATTACH_REUSEPORT_CBPF と SO_DETACH_REUSEPORT_BPF (Linux の reuseport_attach_prog と reuseport_select_sock): UDP は
  bind した順、TCP は listen した順の SO_REUSEPORT の組 (外れたら最後のものをその穴へ) のプログラムを、UDP は UDP の
  頭のうしろから、TCP は SYN (Linux が lo に流すもの) の TCP の頭のうしろから動かして (LEN は中身の長さ、SKF_NET_OFF
  と SKF_LL_OFF で頭も読める)、答えの番号のものに渡す。組の数より大きければいままでのえらびかた。えらんだものの
  SO_ATTACH_FILTER はそのあとで、捨ててもえらびなおさない。bind (TCP は listen) の前につけると組を作り、ほかの組に入ると
  プログラムごと捨てる。表にあって組のないもの (bind のあとの SO_REUSEPORT、SO_REUSEPORT のない listen) と AF_UNIX は
  EINVAL

### eth0 の IPv6 (段階 2c)

kernel/src/addrconf.rs (Linux の addrconf.c と ndisc.c の RA のところ)。近所さがし (NS と NA) と echo の答えは smoltcp
(proto-ipv6) が、ほかはここでする。QEMU のユーザーネットワークでは fec0::5054:ff:fe12:3456/64 ができる。

- link-local は fe80::/64 + MAC からの EUI-64。RS を送り、RA から hop limit、既定の道、MTU、prefix の道と SLAAC の番地、
  ルーターの MAC を読む。RA のユーザーに渡す項目 (RDNSS、DNSSL など) は RTM_NEWNDUSEROPT で
- DAD: 新しい番地は IFA_F_TENTATIVE で、0〜1 秒待って nonce つきの NS を送り、1 秒答えがなければ使えるようにして知らせる。
  そのあいだは送り元にえらばず、bind は EADDRNOTAVAIL。ぶつかれば IFA_F_DADFAILED (kmsg に duplicate address)
- 一時アドレス (RFC 8981): use_tempaddr が 0 より大きければ、SLAAC の番地と同じ /64 にでたらめな IID の番地
  (IFA_F_TEMPORARY) を作り、preferred が切れる前に次のものを作る。use_tempaddr が 2 から (か IPV6_ADDR_PREFERENCES の
  PREFER_SRC_TMP) なら送り元に先にえらぶ
- 送り元のえらびかたは ipv6_dev_get_saddr (RFC 6724 の rule 2 の scope、deprecated、rule 7 の一時アドレス、prefix の長さ)。
  自分の番地へは lo (相手の行列へじかに)、ほかは smoltcp のソケット。link-local は scope id がいる。eth0 から来た ICMPv6 の
  エラーは中のもとのパケットのソケットへ (tcp_v6_err、__udp6_lib_err)。raw の ICMPv6 で ping6 が届く
- netlink: 番地、道、近くの番地の表 (nd_tbl)、ip -6 addr / route の add と del (段階 2f。口だけの道も)、知らせ
  (RTMGRP_IPV6_IFADDR と RTMGRP_IPV6_ROUTE)。番地の一覧は idev->addr_list の順
- エラーの行列 (IPV6_RECVERR / IP_RECVERR と MSG_ERRQUEUE)、packet too big で下げる path MTU (例外の道、10 分で消える)、
  マルチキャストの組 (IPV6_JOIN_GROUP など) と MLDv2 の報告 (ff02::16 へ)、MTU より大きい UDP を eth0 で断片にする
  (net.rs の fragments。IPV6_DONTFRAG や IP_MTU_DISCOVER なら EMSGSIZE)
- IPv6 の送り元をしぼるマルチキャスト (kernel/src/mld.rs と inet.rs、Linux の net/ipv6/mcast.c): MCAST_JOIN_SOURCE_GROUP
  / LEAVE_SOURCE_GROUP / BLOCK_SOURCE / UNBLOCK_SOURCE (TCP も) と MCAST_MSFILTER (setsockopt と getsockopt) で、ソケッ
  トごとに INCLUDE か EXCLUDE と送り元 (64 まで: mld_max_msf) を決める。長さ (264 バイトから)、家族、口 (0 ならどの口の
  組でも新しいもの。MSFILTER は口の番号がそのまま合うもの)、入っていない組、数、同じ送り元のエラーの順も Linux と同じ
  で、IPv4 とちがって EXCLUDE の送り元を外しきれば INCLUDE に変えられる。口の組は igmp.rs と同じ数えかた (いつもある組
  (ff02::1、solicited-node) は EXCLUDE で数える) で、ALLOW_NEW_SOURCES / BLOCK_OLD_SOURCES、CHANGE_TO_INCLUDE /
  EXCLUDE、なくなった組の記録を MLDv2 で報告し (lo にも。送り元は ::)、問い合わせには MODE_IS_EXCLUDE / INCLUDE で答え
  る。問い合わせ (__mld_query_work: link-local から、hop limit 1、Router Alert の MLD つき) は、組みなへのもの、組への
  もの、組と送り元へのもの (mld_marksources) に Linux と同じく答え、QRV (0 ならそのまま、2 より小さくしない)、QQIC、
  Maximum Response Delay を口ごとに覚える。24 バイトの MLDv1 の問い合わせのあとは QRV * QI + QRI のあいだ MLDv1 で
  (組ができると MLDv1 の報告をすぐと 10 秒までにもう 1 度、なくなると最後に報告していれば ff02::2 へ離れる知らせ)。raw
  の ICMPv6 のソケットは IPV6_HOPOPTS (どのあて先にも hop-by-hop の頭をはさむ。getsockopt はそのまま返す) と
  IPV6_MULTICAST_LOOP を持ち、口がその送り元を受ける
  組あての問い合わせは自分でも読む。組あてに送って自分で受けるときは、口がその送り元を受けるか (ipv6_chk_mcast_addr)
  とソケットのしぼり (inet6_mc_check: 口は見ない) を見る。折りかえしたときだけ hop limit 0 を外に出さない
  (ip6_finish_output2)。IPV6_MULTICAST_IF は口を決めていない組あての口 (lo には組あての道がないので ENETUNREACH)。
  scope id のない link-local や組あても道のとおり eth0 へ。/proc/net/igmp6 (igmp6_mc_seq_show: 組、users、flags) と
  /proc/net/mcfilter6 (igmp6_mcf_seq_show: 送り元と INCLUDE / EXCLUDE の数)
- sysctl: /proc/sys/net/ipv6/conf/{all,default,lo,eth0}/ (addrconf::CONF。ip -6 link の IFLA_INET6_CONF にも)。accept_dad、
  accept_ra、autoconf、dad_transmits、hop_limit、mtu、use_tempaddr などを書けて、効くのは eth0 のもの。addr_gen_mode と
  forwarding は読むだけ (Linux は書ける)。disable_ipv6 はつぎの節

### IPv6 を切る

2 とおり。名前も答えも Linux と同じ (kernel/src/addrconf.rs の「IPv6 を切る」)。

| すること | どうなるか |
|---|---|
| `sysctl net.ipv6.conf.all.disable_ipv6=1` | どの口も IPv6 を使わない。番地 (fe80:: と ::1 も) と道と近所がみな消えて、来た IPv6 はファイアウォールの前に捨て、1 つも出さない。番地や道は足せない (EACCES)。AF_INET6 のソケットは作れて、`::` で待つものは IPv4 だけを受ける。0 でもどる |
| 起動の引数 `ipv6.disable=1` | IPv6 のない機械。AF_INET6 のソケットは EAFNOSUPPORT で、/proc/sys/net/ipv6、/proc/net の if_inet6 や tcp6 などもない。もどすには起動しなおす |

- 起動のたびに切るには、/etc/aios.json の `sysctl` に `"net.ipv6.conf.all.disable_ipv6": 1` を書くか、起動の引数に足す。sysctl が
  入るのは init が動いてからなので、それまでの IPv6 も出したくなければ引数のほうで
- `all` は `default` とどの口にも写る。`default` はあとからできる口 (USB の LAN をさしなおしたとき) のもの。口ひとつなら `eth0` か
  `lo` に。`lo` だけ切ると、`::1` あては eth0 の既定の道から外へ出る (Linux も同じ) ので、切るなら `all` で
- 起動の引数 `ipv6.disable_ipv6=1` は、`default` と口の disable_ipv6 のはじめの値
- 分けた NET の all、default、lo は、その NET だけのもの (外のものは変わらず、外で切っても中の `::1` はそのまま)。eth0 は中から見えない

### 近所さがしの失敗 (ARP と NS)

- だまる時間 (1 秒) はあて先ごと (Linux の neighbour ごと)。smoltcp は表全体で 1 つなので、写し (kernel/vendor/smoltcp、
  ルートの Cargo.toml の [patch.crates-io]) で直した。写しで変えたところは kernel/vendor/smoltcp/AIOS.md
- 1 秒ごとに 3 度問い合わせて答えがなければ (neigh_invalidate)、そのあて先を待っていたパケット (どのソケットの列の
  ものも) をみな捨てて、それぞれに自分から「たどりつけない」の ICMP / ICMPv6 を返す (net.rs の link_failure。
  捨てるのは net.rs のその回の poll のあいだ: smoltcp の写しの failed_neighbors)。そのあとで送るものは、また問い合わせ
  から。TCP の connect は 3 秒ほどで EHOSTUNREACH (なにも送らずに終わる)

### Linux とのちがい

- 起動のときの solicited-node の組は報告しない (Linux は DAD のはじめにする)
- TCP の MSS は smoltcp が変えられないので、packet too big のあともそのまま

### 確かめかた

`--net` の手本の Linux も ip=dhcp の virtio-net で、MAC が同じなので番地も同じ。ファイアウォールは上の「IPv6 のパケット
(段階 2b、2d、2e)」。

| ldiff | 見るもの | 手本の Linux 7.4-rc1 と |
|---|---|---|
| `test/ldiff.sh inet6` | ネットワークのない Linux と: ソケット、bind、::1 の TCP と UDP、netlink、/proc/net、道 | 170 行同じ |
| `test/ldiff.sh --root --net inet6net` | eth0: SLAAC、番地、道、送り元、外への TCP、ping6、近くの番地、sysctl | 78 行同じ |
| `test/ldiff.sh --root --net dad6` | DAD | 40 行同じ |
| `test/ldiff.sh --root --net sysctl6` | /proc/sys/net/ipv6/conf | 88 行同じ |
| `test/ldiff.sh --root --net noipv6` | IPv6 を切る: disable_ipv6 (番地と道、知らせ、ソケット、もどす、分けた NET)。起動の引数で切ったときも | 447 行、引数なら 43 行同じ (x86_64 の Linux 7.3.11 と) |
| `test/ldiff.sh --root --net ndsilence` | 近所さがしのだまる時間と失敗 | 17 行同じ |
| `test/ldiff.sh --root --net neighq` | 近所さがしの失敗で、待っていたパケットをみな捨てる | 40 行同じ |
| `test/ldiff.sh --root --net rtnl6` | ip -6 addr と route を足して入れかえて消す、errno、知らせ | 67 行同じ |
| `test/ldiff.sh --root --net onlink6` | 口だけの道 | 27 行同じ |
| `test/ldiff.sh recverr6` | エラーの行列 (v6 と v4) | 120 行同じ |
| `test/ldiff.sh --root --net rdnss6` | RA のユーザーに渡す項目 | 8 行同じ |
| `test/ldiff.sh --root --net pmtu6` | packet too big と path MTU | 22 行同じ |
| `test/ldiff.sh --net mld6` | マルチキャストの組 | 110 行同じ |
| `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net mldrep6` | MLDv2 の報告 (nftables の counter で数える) | 107 行同じ |
| `test/ldiff.sh --net mld6sf` | 送り元をしぼる組の sockopt、/proc/net/igmp6 と mcfilter6、受けるしぼり | 176 行同じ |
| `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net mldsfrep6` | ALLOW、BLOCK、TO_IN、TO_EX | 535 行同じ |
| `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net mldq6` | 問い合わせ (送り元、MLDv1) | 1308 行同じ |
| `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net hbh6` | IPV6_HOPOPTS と getsockopt | 61 行同じ |
| `test/ldiff.sh --root --net rawproc` | /proc/net/raw と raw6、sockstat の RAW と RAW6 | 44 行同じ |
| `test/ldiff.sh --root --net rawloop` | raw のソケットが受けるもの、組あての折りかえし | 39 行同じ |
| `test/ldiff.sh --root --net rawgrp` | raw のソケットが入った組あて、hop-by-hop つき、TTL 0 の組あて | 50 行同じ |
| `test/ldiff.sh --net lomc` | lo の口へ送る組あて、IPV6_MULTICAST_IF、TTL / hop limit 0 が外に出るか | 114 行同じ |
| `test/ldiff.sh --root --net bindif` | SO_BINDTODEVICE、*_UNICAST_IF、口でしぼる受けと送り | 164 行同じ |
| `test/ldiff.sh [--root] sockopt` | SOL_SOCKET の 1〜90 (TCP、UDP、v6、AF_UNIX の stream と dgram) | 546 行同じ |
| `test/ldiff.sh connfail` | ことわられた TCP の connect のあとの名前、IP_MTU、listen。UDP の IP_MTU | 73 行同じ |
| `test/ldiff.sh [--root] sockcmsg` | 受ける時刻、mark、priority、送る付帯データ、SO_INQ | 103 行 (root 106) 同じ |
| `test/ldiff.sh txtstamp` | 送るときの時刻 (UDP と UDP6 の lo: SCHED と SND、OPT_ID、TSONLY、OPT_CMSG、付帯データ、poll) | 248 行同じ |
| `test/ldiff.sh --root pingerr` | ping と raw の ICMP / ICMPv6 のエラーの行列 (たどりつけない、大きすぎる送り、送るときの時刻、SO_ERROR、poll) | 111 行同じ |
| `test/ldiff.sh --root ping6` | ping6 のソケット (bind、送りのたしかめ、::1 の答え、connect、ICMPv6 のエラー、送るときの時刻) | 123 行同じ |
| `test/ldiff.sh --root bigping` | 16KB をこえる echo (ping v4 / v6 と raw の ICMP / ICMPv6 で lo へ 65535 バイトまで、EMSGSIZE、MSG_TRUNC) | 79 行同じ |
| `test/ldiff.sh --root lo8` | 127.0.0.1 でない 127/8 の番地 (ping と raw の ICMP の echo の答え、送り元、UDP、TCP) | 26 行同じ |
| `test/ldiff.sh --root udperr` | UDP が受ける v4 の ICMP のエラー (型と code ごとの errno、info、IP_PMTUDISC_DONT、connect と bind でしぼる、SO_ERROR、IP_PKTINFO) | 148 行同じ |
| `test/ldiff.sh --net txtsnet` | 外 (QEMU のゲートウェイ) と組あて (eth0、lo) と broadcast の UDP と UDP6 の送るときの時刻 (口、中身の長さ、OPT_ID、TSONLY) | 92 行同じ |
| `test/ldiff.sh tcptstamp` | TCP と TCP6 の受けるときの時刻 (SO_TIMESTAMP*、SCM_TIMESTAMPING、うけつぎ、MSG_PEEK、EOF、MSG_CTRUNC) | 80 行同じ |
| `test/ldiff.sh --net tcptxtsnet @fwd` | 外 (eth0) の TCP の送るときの時刻 (QEMU を一回りするつながりの両はし: SCHED、SND、ACK、OPT_ID と OPT_ID_TCP、TSONLY、OPT_CMSG と PKTINFO、付帯データ、大きい送り) | 179 行同じ |
| `test/ldiff.sh tcptxts` | TCP と TCP6 の送るときの時刻 (SCHED、SND、ACK、OPT_ID と OPT_ID_TCP、TSONLY、OPT_CMSG と PKTINFO、TCP_CORK、付帯データ、OPT_ID の EINVAL) | 221 行同じ |
| `test/ldiff.sh zerocopy` | MSG_ZEROCOPY の知らせ (UDP、UDP6、TCP、TCP6: 番号、まとまり、長さ 0、うけつぎ、時刻の知らせとまざる、sendmmsg) | 233 行同じ |
| `test/ldiff.sh [--root] sockfilter` | ATTACH の確かめ、GET / DETACH / LOCK、AF_UNIX と UDP と netlink と raw の ICMP / ICMPv6 と ping と TCP (lo) で動かす、UDP と TCP の SO_REUSEPORT の組からえらぶ | --root で 497 行、なしで 366 行同じ |
| `test/ldiff.sh --root --net temp6` | 一時アドレス | 83 行同じ |
| `test/ldiff.sh --root --net frag6` | 断片 (eth0 の tx_packets と tx_bytes で数える) | 160 行同じ |

inet6net、ndsilence、rtnl6 は ctests にも (root で)。`python3 test/noipv6.py BUSYBOX` は、IPv6 を切った aios の線の上を見る (近所さがしと
ping と SYN を送っても、IPv6 のフレームが 1 つも出てこない)。

## 分けた NET の中から見えるもの

Linux の新しい netns と同じ: 口は lo だけで、はじめは DOWN (`flags 0x8`、operstate DOWN、qdisc noop、番地も道も近所もない)。
127.0.0.1 へは ENETUNREACH、bind と [::1] は EADDRNOTAVAIL。SIOCSIFFLAGS か RTM_NEWLINK (ip link set lo up) で UP にすると
127.0.0.1/8 と ::1/128、local の表の道ができる。DOWN にもどすと ::1 と broadcast は消え、127.0.0.1/8 と local の道は残る
(inetdev は番地を消さない)。

- netlink、getifaddrs と if_nameindex、ioctl、/proc/net (dev、route、if_inet6、ipv6_route、arp) も、その NET のものを見せる。
  はじめの NET の知らせは、ほかの NET の netlink のソケットには送らない
- 道があるのは 127.0.0.0/8 と ::1 だけ。組あてと 255.255.255.255 は、口か送り元を決めていなければ (IP_MULTICAST_IF、
  SO_BINDTODEVICE、bind) ENETUNREACH (inet.rs の mcast_route)
- AF_UNIX の /proc/net/unix も、その NET のものだけ
- 変えてよいのは、その NET を作れた人 (ユーザーの namespace の中か no_new_privs: Linux の ns_capable(CAP_NET_ADMIN)) と、
  はじめのユーザーの namespace の CAP_NET_ADMIN (root の unshare -n)。中で
  変えられるのは lo の UP / DOWN と、UP にする前に 127.0.0.1/8 を置くこと (RTM_NEWADDR。bwrap --unshare-net はこの順。
  `test/lofirst.c`) だけ (ほかの番地や道を足すのは EOPNOTSUPP: aios の番地と道の表はまだ 1 つ)
- はじめの NET でも: SIOCGIFTXQLEN (lo も eth0 も 1000)、SIOCSIFFLAGS と RTM_NEWLINK (root。いまと同じならよく、DOWN には
  できない: EOPNOTSUPP)、/proc/net/arp (IPv4 の近所)
- aibox の `--no-net` は lo を UP にしてから CMD を動かす
- 確かめかた: `test/ldiff.sh netnsview` が Linux 7.4 と 111 行まるごと同じ (手本の Linux の sit0 は見ない)

https (`fetch`、`ap`、`ap image pull`。`user/src/lib/tls.rs`) は rustls と ring で、鍵の交換は耐量子のものが先 (`pqkx.rs`):
X25519MLKEM768、SecP384r1MLKEM1024、なければ P-384、X25519、P-256。どちらも ECDH と ML-KEM を両方して秘密をつなぐので、片方が
破られても守られる。ML-KEM は RustCrypto の ml-kem (Rust だけ。1 つのプログラムが 80 KB ふえる)。つなぐ時間は変わらない。証明書の
署名はまだ ECDSA か RSA (耐量子の証明書を出す認証局がない)。たしかめ: `sh test/tlspq.sh` (OpenSSL 3.5 からを相手に、組を 1 つずつ)。
