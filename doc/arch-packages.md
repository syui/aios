# Arch Linux から取るもの (x86_64)

x86_64 の aios が、`ap` で Arch Linux の置き場から取るパッケージの一覧 (2026-12-31 に、置き場の db の依存をたどって数えたもの)。aarch64 は Arch からは
何も取らない (C のものも pkg/c で作る)。わけと決めかたは doc/pkg.md の「x86_64」。

- 置き場: `https://archive.archlinux.org/repos/2026/12/31/{core,extra}/os/x86_64` (日付で止めた Arch Linux Archive)。
  db の sha256 を `/etc/aipkg.conf` で決めているので、日付を書きかえるまで、数も版も中身も変わらない。直っていない CVE も
  そのままなので、glibc などの知らせ (oss-security、LWN) が出たら進める (pkg_check は、ここの CVE をまだ見ない)
- 大きさは、落とす大きさ / パッケージの中身の大きさ (MB = 100 万バイト)。NoExtract (man、ヘッダー、翻訳など) は広げないので、
  ディスクではこれより小さい

| 入れるもの | 足される数 | 落とす | 中身 |
| --- | ---: | ---: | ---: |
| 土台 (base aikernel aiboot aiwm) と openssh less | 0 | 0 | 0 |
| nvidia を入れると足されるもの | 32 | 387.8 | 1211.4 |
| airse を入れると足されるもの | 5 | 1.9 | 14.9 |
| **あわせて** (core 13、extra 24) | **37** | **389.7** | **1226.3** |

Arch からでないもの: base、aikernel、aiboot、coreutils、sudo-rs、ca-certificates、aiwm、aiterm、aifont、nvidia (版を合わせる
のと、小さな libgbm)、cef-shim と airse。Arch の filesystem、sh、bash は base が持つ (provides) ので取らない。

## arm とくらべる

同じもの (base aikernel aiboot aiwm) を入れたとき:

| | aarch64 | x86_64 の前 | x86_64 のいま |
| --- | ---: | ---: | ---: |
| パッケージ | 20 | 62 | 20 |
| そのうち Arch から | 0 | 53 | 0 |
| 落とす大きさ | 25 MB | 66 MB | 34 MB |

x86_64 が多かったわけは 2 つ。どちらも土台には要らなかった:

- aarch64 の C の道具 (pkg/c) は、要るライブラリを中に入れた静的な 1 つのファイル (curl が使うのは ca-certificates だけ)。Arch は
  共有ライブラリに分けるので、tar 1 つに icu まで、sudo でない pam や、使わない krb5 と その 8 つもつく
- glibc が要るのは、NVIDIA のライブラリとゲームだけ。x86_64 の土台を作りはじめるときに、どうせ glibc が入るからと、C の道具も
  Arch のものにした

いま aarch64 より大きいのは、カーネルに NVIDIA のドライバが入っているから。

## 移す計画

Arch から取るものを、NVIDIA とゲームに本当に要るものだけにする。数は、そのだんが終わったときに Arch から取るもの (落とす大きさ):

| だん | すること | 土台 | + nvidia | + airse |
| --- | --- | ---: | ---: | ---: |
| はじめ | | 53 (60 MB) | 96 (488 MB) | 133 (507 MB) |
| **A (済み)** | C の道具を x86_64 でも自分で作る | **0** | 72 (472 MB) | 115 (496 MB) |
| **B (済み)** | mesa を入れない | 0 | **32** (388 MB) | **94** (428 MB) |
| **C (済み)** | airse の web の画面 (CEF) がリンクするだけで使わないものを入れない | 0 | 32 | **37** (390 MB) |

- **A. 土台を Arch から離す** (2026-12-17 に済んだ): C の道具 11 と Rust の 3 を x86_64 でも作り、glibc と iana-etc は nvidia の
  depends に移した。Arch のものが同じ名前の共有ライブラリを使うもの (curl、ncurses、zlib など) は、x86_64 では `NAME-static` と
  いう名前にして両方入れられる (doc/pkg.md)。たしかめは test/x86-base.py
- **B. NVIDIA のまわりを減らす** (2026-12-17 に済んだ): mesa がなくても動く (GPU は NVIDIA のものだけ)。要るのは mesa の中の
  libgbm.so.1 だけで、これは /usr/lib/gbm/ の nvidia-drm_gbm.so (nvidia-utils) を開くだけのもの。nvidia のパッケージが、Mesa の
  ソースからこれだけを作って持ち (12 KB)、provides と conflicts を mesa にする。mesa の使う llvm-libs (43 MB) や、libelf が
  連れてくる Arch の curl など 40 が来なくなった。もう mesa が入っていれば、ap が nvidia に置きかえる (doc/pkg.md)
  - curl は x86_64 では `curl-static` のまま。いま Arch の curl を使うものはないが、Arch のほかのもの (git など) は libcurl.so を
    使うので、同じ名前にすると、あとで入れたときに動かない
  - nvidia-utils (354 MB) は小さくできない (NVIDIA が作って配っているもので、分けて配れるかは使用許諾を見てから)
- **C. airse** (2026-12-17 に済んだ): タイトル、カード、ログインなど、airse の画面の部品はみんな web で、CEF (Chromium をほかの
  プログラムの中に入れる部品) が描く。だから CEF は外さない。CEF の libcef.so は、画面を持たない形 (`--ozone-platform=headless`。
  airse はこれ) では使わないライブラリも名ざしでリンクしていて、そのために glib2、nss、dbus、cairo、pango、at-spi2-core と、
  その連れの 57 が来ていた
  - 本物を呼んだところを実機で全部書き出すと、18 のライブラリの 527 の関数のうち 46 だけで、答えはどれも「つながらない」
    「見つからない」だった。その 18 のかわりを、1 つの小さなライブラリ `cef-shim` (pkg/desktop/cef-shim、85 KB) がする。airse の
    パッケージが、libcef.so のとなりにリンクを置く (RUNPATH=$ORIGIN なので CEF だけが使う)
  - https の証明書は Chromium の中の根で確かめる (nss の倉は、人が足した証明書のためだけ)。期限切れ、自分で書いたもの、知らない
    発行元、名前ちがいの 4 つを断るのを見た
  - のこりの 5 は、キーボード (libxkbcommon、xkeyboard-config) と音 (alsa-lib と設定 2 つ)
- しないこと: glibc を自分で作ること (NVIDIA のライブラリと版を合わせる手間だけが増える)

## 目につくところ

- nvidia-utils が、落とす大きさの 91% (354 MB)
- mesa は入らない。NVIDIA の EGL のもの (egl-gbm、egl-wayland2、egl-x11) と libglvnd が mesa に依存するが、nvidia が provides で
  かわりをする (要る libgbm.so.1 だけを持つ)
- icu (12.3 MB) は libxml2 だけのため
- airse の web の画面 (CEF) がリンクする glib2、nss、dbus、cairo、pango、at-spi2-core などは、cef-shim がかわりをする

## nvidia を入れると足されるもの: 32

| 名前 | 版 | 置き場 | 落とす | 中身 | 使うもの |
| --- | --- | --- | ---: | ---: | --- |
| nvidia-utils | 620.85.02-1 | extra | 353.66 | 1062.0 | nvidia |
| icu | 78.3-1 | core | 12.27 | 45.3 | libxml2 |
| glibc | 2.44+r118+gac9a357efef1-1 | core | 10.88 | 53.1 | airse alsa-lib cef-shim egl-gbm egl-wayland egl-wayland2 ほか 21 |
| libx11 | 1.8.14-1 | extra | 2.12 | 10.3 | airse egl-x11 libxext |
| linux-api-headers | 7.4-1 | core | 1.61 | 7.5 | glibc |
| ncurses | 6.6-2 | core | 1.23 | 4.3 | readline |
| libxcb | 1.17.0-1 | extra | 1.02 | 4.1 | airse egl-x11 libx11 |
| libstdc++ | 16.2.1+r23+gd564253eb6c8-1 | core | 0.88 | 2.9 | icu ncurses |
| libxml2 | 2.15.4-1 | core | 0.82 | 3.2 | libxkbcommon wayland |
| readline | 8.3.6-1 | core | 0.42 | 1.6 | libxml2 |
| iana-etc | 20260617-1 | core | 0.41 | 4.2 | nvidia |
| libdrm | 2.4.134-1 | extra | 0.37 | 1.3 | egl-gbm egl-wayland egl-wayland2 egl-x11 nvidia |
| libglvnd | 1.7.1-1 | extra | 0.34 | 3.5 | eglexternalplatform nvidia-utils |
| tzdata | 2026f-1 | core | 0.31 | 1.7 | glibc |
| xorgproto | 2026.1-1 | extra | 0.25 | 1.5 | libx11 libxau libxdmcp libxext |
| vulkan-icd-loader | 1.4.370.0-1 | extra | 0.18 | 0.6 | airse nvidia |
| wayland | 1.26.0-1 | extra | 0.15 | 0.9 | egl-wayland egl-wayland2 |
| expat | 2.11.0-1 | core | 0.15 | 0.6 | airse wayland |
| xcb-proto | 1.17.0-4 | extra | 0.13 | 1.1 | libxcb |
| libxext | 1.3.7-1 | extra | 0.11 | 0.3 | airse libglvnd |
| zlib | 1:1.4-1 | core | 0.09 | 0.2 | libpciaccess libxml2 |
| libgcc | 16.2.1+r23+gd564253eb6c8-1 | core | 0.08 | 0.2 | icu libstdc++ ncurses |
| libffi | 3.8.3-1 | core | 0.06 | 0.1 | wayland |
| egl-x11 | 1.0.7-1 | extra | 0.04 | 0.2 | nvidia-utils |
| egl-wayland2 | 1.0.3-1 | extra | 0.04 | 0.1 | nvidia-utils |
| egl-wayland | 4:1.1.24-1 | extra | 0.04 | 0.1 | nvidia-utils |
| libxdmcp | 1.1.5-2 | extra | 0.03 | 0.1 | libxcb |
| libpciaccess | 0.19.1-1 | extra | 0.02 | 0.1 | libdrm |
| egl-gbm | 1.1.4-1 | extra | 0.01 | 0.0 | nvidia-utils |
| libxau | 1.0.12-1 | extra | 0.01 | 0.0 | libxcb |
| eglexternalplatform | 1.2.1-1 | extra | 0.01 | 0.0 | egl-gbm egl-wayland egl-wayland2 egl-x11 |
| default-cursors | 3-1 | extra | 0.00 | 0.0 | wayland |

## airse を入れると足されるもの: 5

| 名前 | 版 | 置き場 | 落とす | 中身 | 使うもの |
| --- | --- | --- | ---: | ---: | --- |
| xkeyboard-config | 2.49-1 | extra | 0.92 | 10.9 | libxkbcommon |
| alsa-lib | 1.2.16.1-1 | extra | 0.54 | 1.8 | airse |
| libxkbcommon | 1.13.3-1 | extra | 0.29 | 1.1 | airse |
| alsa-ucm-conf | 1.2.16.1-1 | extra | 0.13 | 0.7 | alsa-lib |
| alsa-topology-conf | 1.2.5.1-4 | extra | 0.01 | 0.3 | alsa-lib |

## 取るのにかかる時間

2026-12-17 に PC で、`ap` が Arch から取る速さは 1 本 0.2 MB/s だった (nvidia-utils だけで 25 分以上)。わけは 2 つ (どちらも aikernel の
もので、回線や USB ではない)。

1. **TCP の受ける箱が 64 KB** (kernel/src/inet.rs の EXT_RX)。送る側は、箱の分を送ったら、受け取ったという返事を待つ。返事が
   1 往復に 1 度なので、速さは 64 KB ÷ 往復の時間で頭打ちになる。同じときに本数だけ増やすと、その分だけ速い:

   | 相手 | つなぐのにかかる時間 | 1 本 | 4 本 | 8 本 | 64 KB ÷ 往復 |
   | --- | ---: | ---: | ---: | ---: | ---: |
   | archive.archlinux.org | 0.27 秒 | 0.21 MB/s | 0.83 MB/s | 1.69 MB/s | 0.24 MB/s |
   | geo.mirror.pkgbuild.com | 0.14 秒 | 0.41 MB/s | 1.62 MB/s | 3.12 MB/s | 0.46 MB/s |

   近い相手 (LAN) では往復が短いので 10 MB/s 出て、目立たなかった。直した: 箱を読む速さに合わせて広げる (doc/net.md)
2. **fsync が、ほかのファイルの書き残しもみな待つ** (doc/fs.md の「fsync、sync_file_range と vmsplice」)。ap はパッケージごとに
   fsync するので、nvidia-utils を広げたあとの 0.2 MB の vulkan-icd-loader が、USB に 1 GB 書きおわるまで 4 分止まった。ap の
   ファイルが tmpfs にあっても同じだった。直した: 待つのは、そのファイルのファイルシステムだけ (doc/fs.md)。同じディスクの
   ext4 の書き残しも、2026-12-20 から待たない (doc/fs.md の「中身を待たないコミット」)

2026-12-19: 日付の置き場は、小さいものを 1 つずつ取ると、とてもおそいことがある (80 KB/s)。同じものが Arch のミラー (CDN) なら
4.8 MB/s だった。なので `/etc/aipkg.conf` に `PkgServer` を足して、パッケージだけはミラーに先に聞く。ミラーにはいまの版しかない
ので、そのあと新しくなったものだけが、日付の置き場から来る
