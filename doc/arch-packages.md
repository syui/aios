# Arch Linux から取るもの (x86_64)

x86_64 の aios が、`ap` で Arch Linux の置き場から取るパッケージの一覧 (2026-12-17 に実機で数えたもの)。aarch64 は Arch からは
何も取らない (C のものも pkg/c で作る)。わけと決めかたは doc/pkg.md の「x86_64」。

- 置き場: `https://archive.archlinux.org/repos/2026/12/16/{core,extra}/os/x86_64` (日付で止めた Arch Linux Archive)。
  db の sha256 を `/etc/aipkg.conf` で決めているので、日付を書きかえるまで、数も版も中身も変わらない
- 大きさは、落とす大きさ / パッケージの中身の大きさ (MB = 100 万バイト)。NoExtract (man、ヘッダー、翻訳など) は広げないので、
  ディスクではこれより小さい

| 入れるもの | 足される数 | 落とす | 中身 |
| --- | ---: | ---: | ---: |
| 土台 (base aikernel aiboot aiwm) | 53 | 60.3 | 227.6 |
| nvidia を入れると足されるもの | 43 | 427.7 | 1359.2 |
| airse を入れると足されるもの | 5 | 3.5 | 19.8 |
| 手で足した道具 (openssh curl less strace。curl は nvidia でも入る) | 4 | 2.4 | 9.5 |
| **あわせて** (core 73、extra 32) | **105** | **493.9** | **1616.1** |

Arch からでないもの: base、aikernel、aiboot、coreutils、sudo-rs、ca-certificates、aiwm、aiterm、aifont、nvidia (版を合わせる
だけの小さいもの) と airse。Arch の filesystem、sh、bash は base が持つ (provides) ので取らない。

## arm とくらべる

同じもの (base aikernel aiboot aiwm) を入れたとき:

| | aarch64 | x86_64 |
| --- | ---: | ---: |
| パッケージ | 20 | 62 |
| そのうち Arch から | 0 | 53 |
| 落とす大きさ | 25 MB | 66 MB |

x86_64 が多いわけは 2 つ。どちらも土台には要らない:

- aarch64 の C の道具 (pkg/c) は、要るライブラリを中に入れた静的な 1 つのファイル (curl が使うのは ca-certificates だけ)。Arch は
  共有ライブラリに分けるので、tar 1 つに icu まで、sudo でない pam や、使わない krb5 と その 8 つもつく
- glibc が要るのは、NVIDIA のライブラリとゲームだけ。x86_64 の土台を作りはじめるときに、どうせ glibc が入るからと、C の道具も
  Arch のものにした

## 移す計画

Arch から取るものを、NVIDIA とゲームに本当に要るものだけにする。数は、そのだんが終わったときに Arch から取るもの (落とす大きさ):

| だん | すること | 土台 | + nvidia | + airse |
| --- | --- | ---: | ---: | ---: |
| いま | | 53 (60 MB) | 96 (488 MB) | 101 (491 MB) |
| A | C の道具を x86_64 でも自分で作る | **0** | 44 (449 MB) | |
| B | mesa を入れない | 0 | 31 (387 MB) | |
| C | airse の、ログインの窓 (CEF) のものを決める | 0 | 31 | 下の C |

- **A. 土台を Arch から離す** (はじめにする。ほかのどれも待たない)
  1. pkg/c/zig.sh と pkg/rust/cross.sh の musl_zig の、aarch64-linux-musl と書いてあるところを CARCH で決める
  2. sed diffutils gzip less gawk ncurses procps-ng zsh libarchive curl openssh と、Rust の grep findutils ripgrep を x86_64 でも
     作る。PKGBUILD で変えるのは、どれも 2〜4 行 (arch、--host、できたものの場所)
  3. base の x86_64 だけの depends (glibc、iana-etc) を外して nvidia に移す。/etc/services などは base が持つ
  4. 名前がぶつかるもの: 自分の ncurses には libncursesw.so がないので、Arch の libedit (llvm-libs → mesa) が動かない。B と
     いっしょに片づくまで、自分の ncurses は共有ライブラリも持つか、名前を変える
  5. たしかめ: なにも入っていない USB に base aikernel aiboot aiwm だけを入れて起こし、glibc がなくても ssh、ap、aiwm が動く
- **B. NVIDIA のまわりを減らす**: mesa がなくても動く (GPU は NVIDIA のものだけ)。要るのは mesa の中の libgbm.so.1 だけなので、
  nvidia のパッケージが libgbm を持って `provides=mesa` にする。13 減り、いちばん大きい llvm-libs (43 MB) がなくなる。nvidia-utils (354 MB) は
  小さくできない (NVIDIA が作って配っているもので、分けて配れるかは使用許諾を見てから)
- **C. airse**: ログインの窓は CEF (Chromium) で、glib、pango、cairo、at-spi2 など 26 のライブラリを使う。いまの airse のパッケージは
  それを depends に書いていない (手で置いたものが USB に残っていて、気づかなかった)。公開の前に書く。書くと Arch から 32 増える
  (16 MB)。そのあとで、ログインを aish か ブラウザでできるようにして、CEF を外す
- しないこと: glibc を自分で作ること (NVIDIA のライブラリと版を合わせる手間だけが増える)

順番は A → B → C。A だけで、GPU を使わない PC や VM は Arch なしになり、arm と同じ 20 になる。進みは doc/todo.json の `arch-free`。

## 目につくところ

- nvidia-utils が、落とす大きさの 72% (354 MB)
- mesa は NVIDIA の EGL のもの (egl-gbm、egl-wayland2、egl-x11) と libglvnd の依存で入る。mesa のためだけのものが、mesa も入れて 8 つで 61.0 MB
  (いちばん大きいのは llvm-libs)
- icu (12.3 MB) は libxml2 だけのため、libxml2 は libarchive (tar) などのため
- krb5 と、そのためだけの 8 つ (e2fsprogs keyutils libevent libldap libsasl libverto lmdb util-linux-libs) で 4.2 MB
- aarch64 では pkg/c で作っているものが 27 ある (表の「自作」)。ただし musl なので、glibc のものの代わりにはそのまま使えない

## 土台 (base aikernel aiboot aiwm): 53

| 名前 | 版 | 置き場 | 落とす | 中身 | 自作 | 使うもの |
| --- | --- | --- | ---: | ---: | --- | --- |
| icu | 78.3-1 | core | 12.27 | 45.3 |  | libxml2 |
| glibc | 2.44+r95+ga19add984c22-1 | core | 10.89 | 53.1 |  | acl airse audit base brotli bzip2 ほか 84 |
| openssl | 4.1.1-1 | core | 5.93 | 13.2 | pkg/c | curl krb5 libarchive libevent libldap libngtcp2 ほか 3 |
| sqlite | 3.55.0-1 | core | 2.46 | 16.5 |  | nss util-linux-libs |
| zsh | 5.9.2-1 | extra | 2.42 | 7.3 | pkg/c | base |
| pcre2 | 10.50-1 | core | 1.88 | 8.7 | pkg/c | grep less ripgrep zsh |
| linux-api-headers | 7.3-1 | core | 1.60 | 7.4 |  | glibc |
| gawk | 5.4.1-1 | core | 1.55 | 4.3 | pkg/c | base |
| systemd-libs | 262.2-1 | core | 1.51 | 4.0 |  | pam procps-ng |
| ripgrep | 16.0.0-1 | extra | 1.47 | 4.4 |  | base |
| krb5 | 1.22.4-1 | core | 1.41 | 5.0 |  | audit curl libtirpc openssh |
| e2fsprogs | 1.47.4-1 | core | 1.30 | 5.5 |  | krb5 |
| ncurses | 6.6-2 | core | 1.23 | 4.3 | pkg/c | less libedit procps-ng readline |
| procps-ng | 4.0.8-1 | core | 1.05 | 2.9 | pkg/c | base |
| xz | 5.8.5-1 | core | 0.97 | 3.2 | pkg/c | libarchive libelf libunwind systemd-libs zstd |
| libstdc++ | 16.2.1+r23+gd564253eb6c8-1 | core | 0.88 | 2.9 |  | gmp gnutls icu llvm-libs mesa ncurses ほか 3 |
| libcap | 2.78-1 | core | 0.85 | 2.2 |  | zsh |
| libxml2 | 2.15.4-1 | core | 0.82 | 3.2 |  | libarchive libxkbcommon llvm-libs wayland |
| libgcrypt | 1.12.5-1 | core | 0.78 | 2.1 |  | systemd-libs |
| pam | 1.7.3-1 | core | 0.62 | 3.1 |  | libcap openssh |
| libarchive | 3.8.11-2 | core | 0.60 | 1.3 | pkg/c | base |
| util-linux-libs | 2.42.4-1 | core | 0.54 | 1.5 |  | e2fsprogs |
| findutils | 4.11.0-1 | core | 0.54 | 2.0 |  | base |
| zstd | 1.6.0-1 | core | 0.47 | 1.5 | pkg/c | curl gnutls libarchive libelf llvm-libs mesa ほか 2 |
| gmp | 6.3.0-3 | core | 0.45 | 1.1 |  | gnutls mpfr nettle |
| mpfr | 4.2.2-1 | core | 0.45 | 1.1 |  | gawk |
| audit | 4.2.2-1 | core | 0.43 | 1.1 |  | pam |
| readline | 8.3.6-1 | core | 0.42 | 1.6 |  | gdbm libxml2 pcre2 sqlite |
| brotli | 1.2.1-1 | core | 0.41 | 1.1 | pkg/c | curl gnutls openssl |
| iana-etc | 20260617-1 | core | 0.41 | 4.2 |  | base |
| diffutils | 3.12-2 | core | 0.35 | 1.6 | pkg/c | base |
| tzdata | 2026f-1 | core | 0.31 | 1.7 |  | glibc |
| libevent | 2.1.13-3 | core | 0.30 | 1.3 | pkg/c | libverto |
| libldap | 2.7.2-3 | core | 0.29 | 0.7 |  | krb5 |
| libgpg-error | 1.62-1 | core | 0.28 | 1.2 |  | libgcrypt |
| gdbm | 1.26-2 | core | 0.26 | 0.8 |  | libsasl zsh |
| grep | 3.12-2 | core | 0.24 | 0.9 |  | base |
| sed | 4.10-2 | core | 0.22 | 0.7 | pkg/c | base gzip |
| lz4 | 1:1.11.1-1 | core | 0.20 | 0.6 |  | libarchive systemd-libs zstd |
| libtirpc | 1.3.8-1 | core | 0.18 | 0.4 |  | libnsl pam |
| libsasl | 2.1.28-6 | core | 0.16 | 0.6 |  | libldap |
| acl | 2.4.0-1 | core | 0.15 | 0.4 |  | libarchive sed |
| lmdb | 0.9.35-1 | extra | 0.12 | 0.4 |  | krb5 |
| keyutils | 1.6.3-4 | core | 0.10 | 0.2 |  | krb5 |
| gzip | 1.15-1 | core | 0.10 | 0.2 | pkg/c | base |
| libxcrypt | 4.5.2-1 | core | 0.09 | 0.2 |  | openssh pam |
| zlib | 1:1.4-1 | core | 0.09 | 0.2 | pkg/c | curl gnutls libarchive libelf libpciaccess libssh2 ほか 9 |
| libgcc | 16.2.1+r23+gd564253eb6c8-1 | core | 0.08 | 0.2 |  | gmp gnutls icu libstdc++ llvm-libs mesa ほか 5 |
| libcap-ng | 1.0-1 | core | 0.08 | 0.2 |  | audit |
| bzip2 | 1.0.8-6 | core | 0.06 | 0.1 | pkg/c | libarchive libelf pcre2 |
| libnsl | 2.0.1-2 | core | 0.02 | 0.1 |  | pam |
| libverto | 0.3.2-6 | core | 0.02 | 0.1 |  | krb5 |
| pambase | 20260616-1 | core | 0.00 | 0.0 |  | pam |

## nvidia を入れると足されるもの: 43

| 名前 | 版 | 置き場 | 落とす | 中身 | 自作 | 使うもの |
| --- | --- | --- | ---: | ---: | --- | --- |
| nvidia-utils | 620.85.02-1 | extra | 353.66 | 1062.0 |  | nvidia |
| llvm-libs | 23.1.7-1 | extra | 43.46 | 172.9 |  | mesa |
| mesa | 1:26.3.2-1 | extra | 14.41 | 57.3 | pkg/c | egl-gbm egl-wayland2 egl-x11 libglvnd |
| spirv-tools | 1:1.4.363.0-1 | extra | 2.22 | 8.6 |  | mesa |
| libx11 | 1.8.14-1 | extra | 2.12 | 10.3 |  | egl-x11 libxext libxxf86vm mesa |
| gnutls | 3.8.14-1 | core | 1.94 | 8.7 |  | libngtcp2 |
| leancrypto | 1.9.1-1 | core | 1.61 | 7.3 |  | gnutls |
| curl | 8.24.0-1 | core | 1.39 | 2.4 | pkg/c | libelf |
| libxcb | 1.17.0-1 | extra | 1.02 | 4.1 |  | egl-x11 libx11 mesa |
| libunistring | 1.5-1 | core | 0.76 | 2.9 |  | gnutls libidn2 libpsl |
| libelf | 0.197-1 | core | 0.73 | 3.5 |  | mesa |
| libp11-kit | 0.26.6-1 | core | 0.54 | 3.5 |  | gnutls p11-kit |
| nettle | 4.0-1 | core | 0.47 | 1.1 |  | gnutls |
| libdrm | 2.4.134-1 | extra | 0.37 | 1.3 | pkg/c | egl-gbm egl-wayland egl-wayland2 egl-x11 mesa |
| libglvnd | 1.7.1-1 | extra | 0.34 | 3.5 |  | eglexternalplatform mesa nvidia-utils |
| libssh2 | 1.11.1-8 | core | 0.27 | 0.5 |  | curl |
| xorgproto | 2026.1-1 | extra | 0.25 | 1.5 |  | libx11 libxau libxdmcp libxext libxxf86vm |
| libngtcp2 | 1.26.0-2 | core | 0.23 | 0.8 |  | curl |
| vulkan-icd-loader | 1.4.363.0-1 | extra | 0.19 | 0.7 |  | airse nvidia |
| wayland | 1.26.0-1 | extra | 0.15 | 0.9 | pkg/c | egl-wayland egl-wayland2 mesa |
| expat | 2.11.0-1 | core | 0.15 | 0.6 | pkg/c | mesa wayland |
| lm_sensors | 1:3.6.2-1 | extra | 0.14 | 0.5 |  | mesa |
| libtasn1 | 4.21.0-1 | core | 0.14 | 0.3 |  | gnutls libp11-kit p11-kit |
| libidn2 | 2.3.8-1 | core | 0.14 | 0.4 |  | curl gnutls libpsl |
| xcb-proto | 1.17.0-4 | extra | 0.13 | 1.1 |  | libxcb |
| libedit | 20260512_3.1-1 | core | 0.12 | 0.3 |  | llvm-libs openssh |
| libxext | 1.3.7-1 | extra | 0.11 | 0.3 |  | libglvnd libxxf86vm mesa |
| libnghttp2 | 1.71.0-1 | core | 0.10 | 0.4 |  | curl |
| libpsl | 0.21.5-2 | core | 0.09 | 0.2 |  | curl |
| libnghttp3 | 1.19.0-1 | core | 0.09 | 0.3 |  | curl |
| json-c | 0.19-1 | core | 0.06 | 0.2 |  | libelf |
| libffi | 3.8.3-1 | core | 0.06 | 0.1 | pkg/c | libp11-kit llvm-libs wayland |
| egl-x11 | 1.0.7-1 | extra | 0.04 | 0.2 |  | nvidia-utils |
| egl-wayland2 | 1.0.3-1 | extra | 0.04 | 0.1 |  | nvidia-utils |
| egl-wayland | 4:1.1.24-1 | extra | 0.04 | 0.1 |  | nvidia-utils |
| libxdmcp | 1.1.5-2 | extra | 0.03 | 0.1 |  | libxcb |
| libpciaccess | 0.19-1 | extra | 0.02 | 0.1 |  | libdrm |
| libxxf86vm | 1.1.7-1 | extra | 0.02 | 0.0 |  | mesa |
| egl-gbm | 1.1.4-1 | extra | 0.01 | 0.0 |  | nvidia-utils |
| libxau | 1.0.12-1 | extra | 0.01 | 0.0 |  | libxcb |
| eglexternalplatform | 1.2.1-1 | extra | 0.01 | 0.0 |  | egl-gbm egl-wayland egl-wayland2 egl-x11 |
| libxshmfence | 1.3.3-1 | extra | 0.01 | 0.0 |  | mesa |
| default-cursors | 3-1 | extra | 0.00 | 0.0 |  | wayland |

## airse を入れると足されるもの: 5

| 名前 | 版 | 置き場 | 落とす | 中身 | 自作 | 使うもの |
| --- | --- | --- | ---: | ---: | --- | --- |
| nss | 3.135-1 | core | 1.82 | 5.7 |  | airse |
| xkeyboard-config | 2.49-1 | extra | 0.92 | 10.9 | pkg/c | libxkbcommon |
| libxkbcommon | 1.13.3-1 | extra | 0.29 | 1.1 | pkg/c | airse |
| p11-kit | 0.26.6-1 | core | 0.27 | 1.3 |  | nss |
| nspr | 4.41-1 | core | 0.21 | 0.8 |  | nss |

## 手で足した道具 (openssh curl less strace。curl は nvidia でも入る): 4

| 名前 | 版 | 置き場 | 落とす | 中身 | 自作 | 使うもの |
| --- | --- | --- | ---: | ---: | --- | --- |
| openssh | 10.6p2-1 | core | 1.50 | 7.1 | pkg/c | (手で) |
| strace | 7.3-1 | extra | 0.56 | 1.8 |  | (手で) |
| less | 1:710-1 | core | 0.17 | 0.3 | pkg/c | (手で) |
| libunwind | 1.8.3-1 | extra | 0.13 | 0.3 | pkg/c | strace |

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
   書き残しは、いまも待つ (doc/todo.json の `fsync-file`)
