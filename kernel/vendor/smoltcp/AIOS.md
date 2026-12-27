# smoltcp 0.12.0 (aios の写し)

crates.io の smoltcp 0.12.0 (0BSD) の `src/`、`build.rs`、`LICENSE-0BSD.txt` と、examples・benches・dev-dependencies・
profile と、使わない defmt (組みこみ機器のログ。Cargo.lock に 4 つの crate が入っていた) を外した `Cargo.toml`。ルートの `Cargo.toml` の `[patch.crates-io]` がこれを使う (workspace の exclude にも)。

heapless は 0.8 でなく 0.9.4 から (0.8 には RUSTSEC-2026-0574〜0582)。`src/` はそのままで通る。

変えたところ (`grep -rn aios src/` で見られる):

- 近所さがし (ARP と IPv6 の NS) のだまる時間をあて先ごとに (`src/iface/neighbor.rs` の `silent_until` と
  `limit_rate`、`src/iface/interface/mod.rs` の呼ぶところ)。もとは表全体で 1 つで、1 つ問い合わせると、どのあて先にも
  1 秒は問い合わせなかった。答えのないあて先へ送りつづけるソケットがあると、そのソケットが 1 秒ごとに問い合わせなおす
  たびに、ほかのあて先はずっと問い合わせてもらえなかった (Linux は neighbour ごとの retrans_time)。0.14 も同じ。
  test/ndsilence.c (todo の smoltcp-nd-silence)

- 近所さがしの失敗 (Linux の NUD_FAILED): あて先ごとに続けて問い合わせた数をおぼえ (`Probe`。だまる時間が
  終わってからさらに 1 秒あけば数えなおす)、`MAX_PROBES` (3) 度答えがなければ `Answer::Failed` と
  `DispatchError::NeighborFailed`。そのパケットは `InterfaceInner::neighbor_failed` にとっておき (16 まで、1232 バイトまで)、
  ソケットの送り出しでは送ったことにして列から外す (もとは列の先にいつまでも残った)。aios は
  `Interface::take_neighbor_failures` で受けとって ICMP の到達不能を作る。答えが来たら数は消える (`fill`)。
  しくじったあて先は `InterfaceInner::failed_neighbors` に入れ、aios が `Interface::forget_failed_neighbors` を呼ぶ
  まで、それを待つパケットはみな失敗にする (Linux の neigh_invalidate が arp_queue をみな捨てるのと同じ。
  `has_neighbor` も失敗したあて先で真にして、待っているソケットを起こす)。test/neighq.c
- `tcp::Socket::forget`: なにも送らずにつながりを捨てる (`reset`)。`abort` と `close` は相手が決まったまま CLOSED に
  するので、SYN-SENT でも RST を送る (Linux は ICMP のエラーで SYN-SENT をやめるとき何も送らない)。test/ndsilence.c

- 口だけの道 (`src/iface/route.rs` の `Routes::lookup`): `via_router` が未指定 (`::` か `0.0.0.0`) の道は、ルーターでは
  なくあて先そのものへ (Linux のゲートウェイのない道: ip -6 route add PREFIX dev eth0)。test/onlink6.c

- MTU より大きい IPv4 のパケット (`src/iface/interface/mod.rs` の `dispatch_ip`): `proto-ipv4-fragmentation` がなければ
  捨てていたのを、IPv6 と同じくまるごとデバイスにわたす。aios の net.rs が断片にする (Linux の ip_fragment)。
  test/frag6.c

- raw のソケットの IPv6 の送り出し (`src/socket/raw.rs` の `dispatch`): 次の頭が hop-by-hop で、そのうしろが
  ソケットのプロトコルのものも出す (もとは次の頭がソケットのプロトコルでなければ捨てた)。aios の raw の ICMPv6 の
  IPV6_HOPOPTS (Linux の ipv6_push_nfrag_opts)。test/hbh6.c
- raw のソケットの受けるもののしぼり (`src/socket/raw.rs` の `set_filter`): 受けるときに aios の関数を呼び、false なら
  そのソケットには入れない (Linux の raw_v4_match と raw_v6_match、ip_mc_sf_allow、icmpv6_filter)。入れなくても raw の
  ソケットが受けたことにはなる (プロトコル到達不能を返さない)。test/rawloop.c。関数は Option<usize> を返し、None なら
  入れず、Some(n) なら頭とあわせて n バイトまでに切って入れる (SO_ATTACH_FILTER: Linux の sk_filter_trim_cap)。
  test/sockfilter.c
- ICMP のソケットの受けるもののしぼり (`src/socket/icmp.rs` の `set_filter`): 受けたもの (accepts のあと) の ICMP の
  メッセージを aios の関数にわたし、None なら入れず、Some(n) なら n バイトまでに切って入れる。aios の ping のソケットは
  echo の答えだけを受け (Linux の ping_rcv。もとは id のあう echo の要求も受けた)、SO_ATTACH_FILTER を動かす。
  test/sockfilter.c
- ICMP のソケットの `peek` (MSG_PEEK) と、hop limit の 0 (`src/socket/icmp.rs`: もとは `set_hop_limit(Some(0))` で panic。
  UDP と同じ)。test/sockbugs.c
- TCP は 1 対 1 の番地どうしだけ (`src/iface/interface/tcp.rs` の `process_tcp` の頭): 0.0.0.0 や組、ブロードキャストからの、
  そこあてのセグメントは捨てる。もとは、ブロードキャストあての SYN にも SYN-ACK を返した。test/x86-net.py
- 終わり (FIN) を受けたあとのデータは受けとらない (`src/socket/tcp.rs` の `process`: CLOSE-WAIT、CLOSING、LAST-ACK、
  TIME-WAIT。確認の番号だけは見る。Linux の tcp_rcv_state_process、またぐものは 7.5 の 0b6f54c904)。もとは受ける箱に入り、
  終わりまで読んだあとにまた読めて、閉じると RST を送った。test/x86-net.py と、このファイルの
  `test_close_wait_data_after_fin`
- 知らせた窓の先まで受けたとき (`src/socket/tcp.rs` の `last_scaled_window`): 窓は wscale のぶん切りすてて知らせるので、
  箱に入る分は先まで来うる。`SeqNumber` の引き算は負になると panic するので、そのときは、のこりの窓を 0 と数える。
  test/x86-net.py
- 送る列が近所さがしを待っているか (`SocketSet::neighbor_pending`): aios の `net::tx_room` が見る
- ::1 を送り元にえらぶ (`src/iface/interface/ipv6.rs` の `is_candidate_source_address`): ループバックの番地はあて先も
  ループバックのときだけ。aios は ::1 を口の番地に入れ (raw の ICMPv6 を lo で折りかえすため)、ほかのあて先の送り元に
  ならないように。test/sockfilter.c
- IPv4 の送り元をえらぶ (`src/iface/interface/ipv4.rs` の `get_source_address_ipv4`): あて先が口の番地ならその番地、
  127.0.0.0/8 へは 127.0.0.1、ほかへはループバックでない番地 (Linux の local の道の src。もとはいつもはじめの番地で、
  aios の ping のソケットは 127.0.0.1 へも eth0 の番地から送った)。test/pingerr.c
- 127.0.0.0/8 の番地 (`src/iface/interface/mod.rs` の `is_local_loopback`): 口に 127/8 の番地があれば、127.0.0.1 でない
  127/8 の番地 (broadcast をのぞく) あてのものも受け (`process_ipv4`)、近所をさがさずに口の MAC へ出す
  (`lookup_hardware_addr`。Linux の local 127.0.0.0/8 dev lo の道)。もとは 127.0.0.1 だけで、127.0.0.2 への ping に答え
  なかった。test/lo8.c
- 自分の番地あて (`src/iface/interface/mod.rs` の `lookup_hardware_addr`): 近所をさがさず、口の MAC へ (aios の
  net.rs が受け取りの列に折りかえす。Linux は lo で届けるので、近所をさがさない)。もとは自分の番地にも NS と ARP を
  出し、答えが来るまで ICMP の答えなどを捨てた。test/rawloop.c
- 口が受ける組 (`src/iface/interface/mod.rs` の `set_host_groups` と `has_multicast_group`): aios の関数が true を返す
  組あても受ける (Linux の ip_check_mc_rcu と ipv6_chk_mcast_addr: ソケットが入った組)。もとは 224.0.0.1、ff02::1、
  solicited-node と smoltcp の join したものだけで、ほかの組あては捨てた。test/rawgrp.c
- hop-by-hop の頭のついた IPv6 を raw のソケットに (`src/iface/interface/ipv6.rs` の `process_ipv6`): 次の頭と長さを
  hop-by-hop のあとのものにして raw_socket_filter に渡す (Linux の raw6_local_deliver は ipv6_parse_hopopts のあと)。
  もとは次の頭が hop-by-hop のままで、ICMPv6 の raw のソケットが受けなかった。test/rawgrp.c
- IPv6 の destination options の頭 (次の頭 60。`src/iface/interface/ipv6.rs` の `dst_opts` と `process_ipv6`): もとは知らない
  頭として parameter problem を返し、UDP も TCP も届かなかった。Linux の ipv6_destopt_rcv と ip6_parse_tlv と同じに読んで
  とばす: 自分あてと決まってから、hop-by-hop のあとにいくつでも (拡張ヘッダはあわせて 12 まで: IP6_MAX_EXT_HDRS_CNT)。
  Pad1 と PadN は続けて 7 バイトまでで、PadN の中は 0 だけ。ほかのオプションは 8 つまで (max_dst_opts_number)。知らない
  オプションは型の上 2 ビットで、とばす、捨てる、捨てて parameter problem (code 2、場所はそのオプション)、組あてでなければ
  返す。Mobile IPv6 の家の番地 (201) は捨てる (CONFIG_IPV6_MIP6 の Linux は IPsec の状態がないと捨てる)。raw の
  ソケットにはそのうしろの頭から。エラー (port unreachable と知らない次の頭) は拡張ヘッダもふくめて引用し、知らない次の頭の
  場所はそれを名ざした欄 (IPv6 の頭なら 6、前の拡張ヘッダならそのはじめ: Linux の nhoff。もとはいつも 40)。test/fragin.py
- 組あての TCP (`src/iface/interface/tcp.rs`): RST を返さない (Linux の tcp_v4_rcv と tcp_v6_rcv は PACKET_HOST でない
  ものを捨てる)。set_host_groups で組あてを受けるようになったので
- 外からの TCP のつながり (`src/iface/interface/tcp.rs`): 届いたセグメントは、そのつながりを持つソケットを先に、待っている
  (LISTEN の) ソケットはそのあとでさがす (待つソケットがいくつもあるとき、やりなおしの SYN を別の空いたソケットが受けないように)。
  どのソケットのものでもないものは、aios の関数 (`set_tcp_door`: inet.rs の `ext_segment`) に聞く: RST を返す、捨てる、関数が
  いま足したソケットにわたす、SYN cookie で答える (`TcpDoor`)
- SYN cookies (`src/socket/tcp.rs` の `cookie_reply` と `resume`、`src/iface/interface/mod.rs` の `TcpCookie`): 足したもの。
  `cookie_reply` は、ソケットなしで作る SYN-ACK。`resume` は、その答えの ACK が来たときに、SYN と SYN-ACK をすませた
  (SYN-RECEIVED の) ソケットにする。番号の計算は aios の syncookie.rs。test/netdoor.py
- timestamp のあるつながりの 1 つのセグメント (`src/socket/tcp.rs` の `payload_max`): オプションの 12 バイトを引く (Linux の
  tcp_current_mss。もとは引かずに、MTU より大きい IP のパケットを作った)
- TCP の再送 (`src/socket/tcp.rs`): Linux の値と RFC 6298 / 6582 の形に。待ち (RTO) は、はじめ 1 秒、測ってからは RTT に 200 ms か
  ゆれの 4 倍を足したもの、時間切れのたびに倍 (120 秒まで。もとは下限 10 ms で、3 度めまで同じ)。新しいところに ACK が来るたびに
  数えなおす (もとは送ったもの全部に ACK が来たときだけだったので、送りつづけるといつも時間切れになり、そのたびに全部を
  送りなおした) し、届いていないものがあるうちは、どの状態でも止めない。重複 ACK 3 つでは、落ちた 1 つだけを送る (もとは全部)。
  途中までの ACK なら次の穴も送り (`recovering`)、送りなおしのこだまの重複 ACK は新しい落ちとは見ない (`recover`)。相手の窓が 0 の
  ままなら、あいたかを聞く (`window_probe`: Linux の tcp_send_probe0。もとは窓があいた知らせが落ちると止まった)。この
  ファイルのテスト (cargo test には dev-dependencies を足す) と test/x86-net.py
- TCP の再送をあきらめる (`src/socket/tcp.rs` の `AiosGiveUp`、`set_give_up`、`gives_up`、`answer_wait`、`AiosEnd`、`ended`):
  足したもの。もとは相手が黙ると、いつまでも送りなおした (set_timeout は
  最後に何か届いてからの時間で、終わるときに RST を送る)。Linux の tcp_write_timeout と同じ数えかた: 時間切れの数 (`timeouts`) は
  新しいところに ACK が来ると 0 に。SYN は TCP_SYNCNT に 4 を足した回数か、それにかかるはずの時間で、はじめの 4 回は待ちを
  倍にしない (tcp_syn_linear_timeouts: 1、2、3、4、5、7、11 … 秒に送る)。つながったあとは tcp_retries2 の回数ぶんの時間。
  TCP_USER_TIMEOUT があればその時間で、待ちもそこで切る。あきらめたら何も送らずに CLOSED (tcp_write_err)。`ended` は、RST で
  終わったか、あきらめたか。aios の inet.rs の `ext_give_up` と `ext_sync`、net.rs の `orphan`。test/tcpdead.py
- SO_KEEPALIVE (`src/socket/tcp.rs` の `AiosGiveUp` の `keepalive`、`keep_due`、`keep_heard`): 足したもの。もとの `set_keep_alive` は
  間が 1 つで、あきらめない。Linux の tcp_keepalive_timer と同じく、送る途中のものがないとき、最後に何か届いてから TCP_KEEPIDLE
  で前の番号のセグメントを送り、TCP_KEEPINTVL ごとにくり返し、TCP_KEEPCNT 回答えがなければ (TCP_USER_TIMEOUT があればその時間で)
  RST を送って `AiosEnd::TimedOut`。test/netdoor.py
- ICMP のエラーの番号 (`src/socket/tcp.rs` の `unacked_seq`): 足したもの。エラーにのった番号が、送ってまだ確かめられていないものか
  (Linux の tcp_v4_err と tcp_v6_err の between(seq, snd_una, snd_nxt))。aios の inet.rs の `tcp_err_seq`。test/netdoor.py
- 相手の MSS (`src/socket/tcp.rs` の `MIN_SND_MSS`): 48 より小さくは切らない (Linux の tcp_min_snd_mss)。もとは 1 と言われれば
  1 バイトずつ送った
- UDP のソケットの hop limit 0 (`src/socket/udp.rs` の `set_hop_limit`): panic しない。Linux は口が自分に折りかえさない
  組あてを TTL / hop limit 0 のまま外に出す (ip_mc_output と ip6_finish_output2)。aios の inet.rs は組あてにだけ使う。
  test/lomc.c
- UDP のソケットの受ける IP の版 (`src/socket/udp.rs` の `set_version`): 足したもの。もとは同じポートのはじめのソケットが
  IPv4 も IPv6 も受けるので、AF_INET と IPV6_V6ONLY の AF_INET6 が同じポートにいると、片方の版は届かなかった。
  test/fragin.py
- TCP のソケットの送りの行列のはじめの番号 (`src/socket/tcp.rs` の `local_seq_no`): 足したもの。aios の inet.rs が
  eth0 の TCP の送るときの時刻 (SO_TIMESTAMPING) で、書いたバイトの終わりの TCP の番号を出したフレームとくらべる
  (local_seq_no + send_queue)。test/tcptxtsnet.c

- TCP の箱のメモリを、中に入った分だけに (`src/socket/tcp.rs` の `sized`、`rx_cap` と `tx_cap`、`make_room`、`aios_rest`、
  `aios_mem` と `aios_set_mem_max`): 足したもの。もとは窓の大きさのメモリをはじめから持つ。窓は `rx_cap` から数え、データが来たときと
  書いたときに 4 KiB から倍に広げる (穴のあとに来たものも移す)。メモリがないか、みなの合計が上限なら、来たものは捨てる。
  このファイルのテスト (`test_sized*`)
- UDP と raw と ICMP の箱も同じ (`src/storage/packet_buffer.rs` の `sized`、`room`、`rest`、`storage`、3 つのソケットの
  `aios_rest`): 足したもの。2 KiB から倍に広げ、入っているものは頭から順にならべなおす。上限はこえない。このファイルのテスト
  (`test_sized`)
- TCP の受ける箱を広げる (`src/socket/tcp.rs` の `set_rx_max`、`tune_rx`、`rx_want`、`grow_rx`、`src/storage/ring_buffer.rs` の
  `copy_to`): 足したもの。届くたびに往復の時間と 1 往復に読まれた量を測り、箱が足りなければ `rx_want` が大きさを言う。広げるのは
  aios の inet.rs (読んだあと。メモリの都合を見る)。窓の倍率は `set_rx_max` の大きさから決める。SYN の窓は倍率をかけずに送るので、
  `remote_last_win` には倍率で割ったものをおぼえ、`window_to_update` は SYN のあいだは言わない (SYN を送りなおしてしまう)。SACK は
  3 つまで (もとは 1 つ)。このファイルのテスト (`test_rx_tune_*`、`test_grow_rx_*`) と test/x86-net.py
- TCP の輻輳制御 (`src/socket/tcp/congestion.rs`、`congestion/cubic.rs`、`congestion/reno.rs`、`src/socket/tcp.rs` の `cwnd`、
  `cwnd_quota`、`cwnd_validate`、`on_ack_cwnd`): Linux と同じに書きなおしたもの。もとはバイトで数え、はじめの窓が 2048 バイト、
  CUBIC は f64 で、窓を送ってよい残り (`max_send`) とくらべ、セグメントの大きさは窓を見なかった。いまは Linux の snd_cwnd のように
  セグメントで数え、出ているもの (送って ACK のないもの。重複 ACK の数は着いたものとして引く: SACK のない Reno の sacked_out) と
  くらべる。はじめは 10 (RFC 6928)、slow start は ACK された数だけ増やし (tcp_slow_start)、窓を使いきっていなければ増やさない
  (tcp_cwnd_validate と tcp_is_cwnd_limited)。SACK のない相手なら、重複 ACK 3 つでアルゴリズムの ssthresh まで一度に下げ、
  fast recovery のあいだは増やさない (SACK があれば、つぎの項)。時間切れでは ssthresh を 1 度だけ下げ (同じ落ちの送りなおしでは下げない: tcp_enter_loss)、窓を 1 にして
  slow start から。その時間切れがまちがいだったとわかったら (`process_loss`、`Undo`、`Frto`)、窓と ssthresh を元に戻して、残りは
  送りなおさない (tcp_process_loss と tcp_try_undo_loss): 送りなおしたものより古い時刻印の ACK が来たとき (RFC 3522) と、
  はじめの ACK のあとに新しいものを出してみて、1 度しか送っていないものの ACK が来たとき (F-RTO、RFC 5682 の 2.1)。送りなおした
  ところの終わりは `AiosStats` の `resent`。RTO より長くデータを送らなかったら、RTO ごとに半分にし (tcp_cwnd_restart)、使いきらないまま RTO がすぎたら、
  使っていたところまで半分ちぢめる (tcp_cwnd_application_limited。`Window::starved`)。CUBIC は tcp_cubic.c と同じ
  整数の計算 (cubic_root の表、beta 717/1024、fast convergence、TCP friendliness。HyStart も: 往復の時間は、1 往復に 1 度
  µs で測るもの (`RttEstimator` の `fine`) と、ACK ごとの timestamp の返事 (ms) から。`Sample`)、Reno は tcp_reno_cong_avoid と tcp_reno_ssthresh。アルゴリズムを変えても窓はそのまま。`aios_info` の
  `cwnd` と `ssthresh`。送る箱を広げる `grow_tx` も足した (広げるのは aios の inet.rs)。このファイルのテスト (`test_cwnd_*`、
  `test_frto_*`、`test_undo_by_timestamp`、`congestion` の中のもの。`--features socket-tcp-cubic,socket-tcp-reno` で) と test/x86-net.py。もとのテストのうち 2 つは
  輻輳制御なしで (時間切れのあと、窓 1 では 1 つしか送らない)
- 送る側の SACK (`src/socket/tcp/sack.rs`、`src/socket/tcp.rs` の `board`、`find_loss`、`on_sack_cwnd`、`hole`、`piece`、
  `reorder_at`、`congestion.rs` の `cut` と `reduce`): 足したもの (もとは相手の SACK を読まない)。RFC 6675 と Linux の
  tcp_sacktag_write_queue、RACK、tcp_cwnd_reduction の考えで、segment の列がないので、バイトの範囲で持つ。相手が持つ範囲は 64 まで、
  送りなおした範囲は 128 まで: 仕事はどれも表を 1 度たどるだけ (細かい SACK をたくさん送る相手に CPU を使わせない。あふれたものは
  おぼえず、むだに送りなおすだけ)。穴のうしろに 3 つ分 (か 3 つの範囲) が届けば落ちた。それより少なければ、いちばん短い RTT の 4 分の
  1 だけ待って、まだ穴なら落ちた。送りなおしたものは、それよりあとに送ったものが 3 つ届いてもまだなら、また落ちた。落ちた
  ものは窓のゆるすだけまとめて送り、窓は届いた数に合わせて ssthresh へ下げる (PRR、RFC 6937)。smoltcp は届いた ACK をみな読んで
  から送るので、読んだ ACK がゆるした分は次に送るまでためておく。時間切れのあとは、相手が持つところをとばす。SACK で持つと
  言ったところの途中までの ACK が来たら (reneging)、言ったことをみな忘れる。`aios_info` の `sacked`、`lost`、`again`。
  テストは `sack` と `congestion` の中のもの、`test_far_receiver` (200 ms はなれて、
  いろいろに落とす相手)、test/x86-net.py
- 終わりのほうが落ちたかをさぐる (TLP: `src/socket/tcp.rs` の `Probe`、`probe_at`、`may_probe`、`schedule_probe`、`probe_segment`、
  `probe_answered`): 足したもの。Linux の tcp_schedule_loss_probe、tcp_send_loss_probe、tcp_process_tlp_ack と同じ。相手が SACK を
  知り、落ちたとみているものがないときだけ、一度に 1 つ。時間切れと同じときなら、さぐるほうが先で、時間切れはそこから数えなおす。
  さぐった 1 つだけが落ちていたとわかったら (2 度来たと言わずに、その先まで ACK が来た)、窓は落ちたときのように下げる。
  `test_loss_probe*`
- 落ちたのでなく遅れただけなら、窓を元に (`src/socket/tcp.rs` の `Cut`、`undo_cut`、`overtaken`): 足したもの。送りなおしたものを
  みな相手がもう持っていた (D-SACK)、送りなおしたときより古い時刻印の ACK、いちばん短い往復の 4 分の 3 より早い ACK (Linux は見ない:
  時刻印のない相手のため) のどれか。そのつながりは、それからは届いた数でなく時間で落ちを決め (`reorder_at`。戻すたびに 4 分の 1 ずつ
  長く、往復 1 つまで。落ちて直すのが 16 回つづいたら、はじめの長さに: `overtaken_for`)、穴のうしろに届いたものでも窓を増やす (tcp_may_raise_cwnd)。
  `test_undo_when_nothing_was_lost`、`test_far_receiver`
- 受ける側の D-SACK (`src/socket/tcp.rs` の `twice`、`ack_reply`): 足したもの。もう持つデータがまた来たら、その範囲を SACK のはじめに
  入れて答える (RFC 2883、Linux の tcp_dsack_set)。データのあるものには、いつも (もとは 1 秒に 1 度まで。データのないものは
  いまも)。持つものと新しいものにまたがるときは言わない。`test_says_what_came_twice`

- TCP のソケットの数 (`src/socket/tcp.rs` の `AiosStats`、`AiosInfo`、`aios_info`、`RttEstimator` の `min`): 足したもの。送った・
  受けたセグメントとデータのセグメント、送った・送りなおした・受けた・確かめられたバイト、送りなおしの数、受けたいちばん大きい
  セグメント (rcv_mss)、送った MSS、最後にデータを送った・受けた時と最後に ACK を受けた時、いちばん短い RTT。aios の
  tcpinfo.rs と inet.rs が struct tcp_info (getsockopt の TCP_INFO と ss -i) にする。数えるのは `process` (受けた
  セグメント) と `dispatch_one` (送れたセグメント。送りなおしは送ったいちばん先の番号 `snd_max` とくらべる)。
  test/tcpinfo.c (中どうし) と `ss -tin` (eth0)

smoltcp を上げるときは、新しい版の写しにこれらをあてなおす。
- ソケットを表で引く (`src/iface/socket_set.rs` の `Key`、`Index`、`settle`、`find`、`each`、`due`、`next_due`、`src/iface/interface/`
  の tcp.rs、udp.rs、ipv4.rs、ipv6.rs、mod.rs): 足したもの。もとは、パケットが 1 つ来るたびと、送るものを見るたびに、みなの
  ソケットを見て回った (1 万本のつながりがあると 1 回 100 µs より上)。いまは、受けるものは番地とポートの表から
  (同じものが 2 つあれば、もとと同じく番号の小さいほう)、送るものは次にすることの時刻 (`poll_at`) の順の列から。ソケットに
  さわった人 (`get_mut`、`iter_mut`、`change`) は印 (`stale`) をつけるだけで、表を使う前に `settle` がそれだけを見なおす。
  近所さがしを待つものは、近所の表が変わったとき (答えが来た、しくじった、番地や道が変わった: `neighbor.rs` の `changed`) だけ、
  みな見なおす (`ask_neighbors`)。それぞれが自分で聞きなおす時刻は、列にある。
  `AIOS_CHECK` を立てると (aios の試し用のカーネル)、みなに送らせてみて、列になかったのに送ったものを `AIOS_MISSED` に数える。
- 変わったソケット (`SocketSet::take_touched`): 足したもの。パケットを受けたもの、送るデータグラムが出ていったもの、
  時計で状態の変わったものだけを返す。aios の net.rs は、その持ち主だけを起こす。`SocketHandle::index` と
  `SocketSet::tcp_state` も、そのため
