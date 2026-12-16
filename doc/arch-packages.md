# Arch Linux から取るもの (x86_64)

x86_64 の aios が、`ap` で Arch Linux の置き場から取るパッケージの一覧 (2026-12-17 に、置き場の db の依存をたどって数えたもの)。aarch64 は Arch からは
何も取らない (C のものも pkg/c で作る)。わけと決めかたは doc/pkg.md の「x86_64」。

- 置き場: `https://archive.archlinux.org/repos/2026/12/16/{core,extra}/os/x86_64` (日付で止めた Arch Linux Archive)。
  db の sha256 を `/etc/aipkg.conf` で決めているので、日付を書きかえるまで、数も版も中身も変わらない
- 大きさは、落とす大きさ / パッケージの中身の大きさ (MB = 100 万バイト)。NoExtract (man、ヘッダー、翻訳など) は広げないので、
  ディスクではこれより小さい

| 入れるもの | 足される数 | 落とす | 中身 |
| --- | ---: | ---: | ---: |
| 土台 (base aikernel aiboot aiwm) と openssh less | 0 | 0 | 0 |
| nvidia を入れると足されるもの | 72 | 472.1 | 1536.6 |
| airse を入れると足されるもの | 43 | 24.2 | 119.6 |
| **あわせて** (core 58、extra 57) | **115** | **496.3** | **1656.2** |

Arch からでないもの: base、aikernel、aiboot、coreutils、sudo-rs、ca-certificates、aiwm、aiterm、aifont、nvidia (版を合わせる
だけの小さいもの) と airse。Arch の filesystem、sh、bash は base が持つ (provides) ので取らない。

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
| B | mesa を入れない | 0 | 32 (388 MB) | 94 (428 MB) |
| C | airse の、ログインの窓 (CEF) をなくす | 0 | 32 | 40 くらい |

- **A. 土台を Arch から離す** (2026-12-17 に済んだ): C の道具 11 と Rust の 3 を x86_64 でも作り、glibc と iana-etc は nvidia の
  depends に移した。Arch のものが同じ名前の共有ライブラリを使うもの (curl、ncurses、zlib など) は、x86_64 では `NAME-static` と
  いう名前にして両方入れられる (doc/pkg.md)。たしかめは test/x86-base.py
- **B. NVIDIA のまわりを減らす**: mesa がなくても動く (GPU は NVIDIA のものだけ)。要るのは mesa の中の libgbm.so.1 だけなので、
  nvidia のパッケージが libgbm を持って `provides=mesa` にする。40 減る: mesa の使う llvm-libs (43 MB)、libelf が連れてくる Arch の
  curl と、その krb5 など。そうなれば curl は x86_64 でも元の名前にもどせる。nvidia-utils (354 MB) は小さくできない (NVIDIA が作って
  配っているもので、分けて配れるかは使用許諾を見てから)
- **C. airse**: ログインの窓は CEF (Chromium) で、glib、pango、cairo、at-spi2 などを使う。ログインを aish かブラウザでできるように
  して、CEF を外す
- しないこと: glibc を自分で作ること (NVIDIA のライブラリと版を合わせる手間だけが増える)

進みは doc/todo.json の `arch-free`。

## 目につくところ

- nvidia-utils が、落とす大きさの 71% (354 MB)
- mesa は NVIDIA の EGL のもの (egl-gbm、egl-wayland2、egl-x11) と libglvnd の依存で入る。mesa のためだけのものが、あわせて 40 で 84 MB
  (いちばん大きいのは llvm-libs。Arch の curl と krb5 も、mesa の使う libelf のため)
- icu (12.3 MB) は libxml2 だけのため
- airse で足されるもののほとんどは、ログインの窓 (CEF) のため

## nvidia を入れると足されるもの: 72

| 名前 | 版 | 置き場 | 落とす | 中身 | 使うもの |
| --- | --- | --- | ---: | ---: | --- |
| nvidia-utils | 620.85.02-1 | extra | 353.66 | 1062.0 | nvidia |
| llvm-libs | 23.1.7-1 | extra | 43.46 | 172.9 | mesa |
| mesa | 1:26.3.2-1 | extra | 14.41 | 57.3 | airse egl-gbm egl-wayland2 egl-x11 libglvnd |
| icu | 78.3-1 | core | 12.27 | 45.3 | libxml2 |
| glibc | 2.44+r95+ga19add984c22-1 | core | 10.89 | 53.1 | airse alsa-lib at-spi2-core audit brotli bzip2 ほか 89 |
| openssl | 4.1.1-1 | core | 5.93 | 13.2 | curl krb5 libevent libldap libngtcp2 libsasl ほか 1 |
| sqlite | 3.55.0-1 | core | 2.46 | 16.5 | nss util-linux-libs |
| spirv-tools | 1:1.4.363.0-1 | extra | 2.22 | 8.6 | mesa |
| libx11 | 1.8.14-1 | extra | 2.12 | 10.3 | at-spi2-core cairo egl-x11 libxcomposite libxdamage libxext ほか 10 |
| gnutls | 3.8.14-1 | core | 1.94 | 8.7 | libngtcp2 |
| leancrypto | 1.9.1-1 | core | 1.61 | 7.3 | gnutls |
| linux-api-headers | 7.3-1 | core | 1.60 | 7.4 | glibc |
| krb5 | 1.22.4-1 | core | 1.41 | 5.0 | audit curl |
| curl | 8.24.0-1 | core | 1.39 | 2.4 | libelf |
| e2fsprogs | 1.47.4-1 | core | 1.30 | 5.5 | krb5 |
| ncurses | 6.6-2 | core | 1.23 | 4.3 | libedit readline |
| libxcb | 1.17.0-1 | extra | 1.02 | 4.1 | cairo egl-x11 libx11 mesa |
| xz | 5.8.5-1 | core | 0.97 | 3.2 | libelf systemd-libs zstd |
| libstdc++ | 16.2.1+r23+gd564253eb6c8-1 | core | 0.88 | 2.9 | gmp gnutls graphite icu llvm-libs mesa ほか 4 |
| libxml2 | 2.15.4-1 | core | 0.82 | 3.2 | libxkbcommon llvm-libs wayland |
| libunistring | 1.5-1 | core | 0.76 | 2.9 | gnutls libidn2 libpsl |
| libelf | 0.197-1 | core | 0.73 | 3.5 | mesa |
| util-linux-libs | 2.42.4-1 | core | 0.54 | 1.5 | e2fsprogs glib2 |
| libp11-kit | 0.26.6-1 | core | 0.54 | 3.5 | gnutls p11-kit |
| zstd | 1.6.0-1 | core | 0.47 | 1.5 | curl gnutls libelf llvm-libs mesa openssl ほか 1 |
| nettle | 4.0-1 | core | 0.47 | 1.1 | gnutls |
| gmp | 6.3.0-3 | core | 0.45 | 1.1 | gnutls nettle |
| readline | 8.3.6-1 | core | 0.42 | 1.6 | gdbm libxml2 pcre2 sqlite |
| brotli | 1.2.1-1 | core | 0.41 | 1.1 | curl freetype2 gnutls openssl |
| iana-etc | 20260617-1 | core | 0.41 | 4.2 | nvidia |
| libdrm | 2.4.134-1 | extra | 0.37 | 1.3 | egl-gbm egl-wayland egl-wayland2 egl-x11 mesa |
| libglvnd | 1.7.1-1 | extra | 0.34 | 3.5 | eglexternalplatform mesa nvidia-utils |
| tzdata | 2026f-1 | core | 0.31 | 1.7 | glibc |
| libevent | 2.1.13-3 | core | 0.30 | 1.3 | libverto |
| libldap | 2.7.2-3 | core | 0.29 | 0.7 | krb5 |
| libssh2 | 1.11.1-8 | core | 0.27 | 0.5 | curl |
| gdbm | 1.26-2 | core | 0.26 | 0.8 | libsasl |
| xorgproto | 2026.1-1 | extra | 0.25 | 1.5 | libx11 libxau libxcomposite libxdamage libxdmcp libxext ほか 6 |
| libngtcp2 | 1.26.0-2 | core | 0.23 | 0.8 | curl |
| lz4 | 1:1.11.1-1 | core | 0.20 | 0.6 | systemd-libs zstd |
| vulkan-icd-loader | 1.4.363.0-1 | extra | 0.19 | 0.7 | airse nvidia |
| libsasl | 2.1.28-6 | core | 0.16 | 0.6 | libldap |
| wayland | 1.26.0-1 | extra | 0.15 | 0.9 | egl-wayland egl-wayland2 mesa |
| expat | 2.11.0-1 | core | 0.15 | 0.6 | airse dbus fontconfig mesa wayland |
| lm_sensors | 1:3.6.2-1 | extra | 0.14 | 0.5 | mesa |
| libtasn1 | 4.21.0-1 | core | 0.14 | 0.3 | gnutls libp11-kit p11-kit |
| libidn2 | 2.3.8-1 | core | 0.14 | 0.4 | curl gnutls libpsl |
| xcb-proto | 1.17.0-4 | extra | 0.13 | 1.1 | libxcb |
| libedit | 20260512_3.1-1 | core | 0.12 | 0.3 | llvm-libs |
| lmdb | 0.9.35-1 | extra | 0.12 | 0.4 | krb5 |
| libxext | 1.3.7-1 | extra | 0.11 | 0.3 | cairo libglvnd libxi libxrandr libxtst libxxf86vm ほか 1 |
| keyutils | 1.6.3-4 | core | 0.10 | 0.2 | krb5 |
| libnghttp2 | 1.71.0-1 | core | 0.10 | 0.4 | curl |
| libpsl | 0.21.5-2 | core | 0.09 | 0.2 | curl |
| zlib | 1:1.4-1 | core | 0.09 | 0.2 | cairo curl freetype2 glib2 gnutls harfbuzz ほか 11 |
| libnghttp3 | 1.19.0-1 | core | 0.09 | 0.3 | curl |
| libgcc | 16.2.1+r23+gd564253eb6c8-1 | core | 0.08 | 0.2 | at-spi2-core dconf gmp gnutls graphite icu ほか 7 |
| json-c | 0.19-1 | core | 0.06 | 0.2 | libelf |
| libffi | 3.8.3-1 | core | 0.06 | 0.1 | glib2 libp11-kit llvm-libs wayland |
| bzip2 | 1.0.8-6 | core | 0.06 | 0.1 | freetype2 libelf pcre2 |
| egl-x11 | 1.0.7-1 | extra | 0.04 | 0.2 | nvidia-utils |
| egl-wayland2 | 1.0.3-1 | extra | 0.04 | 0.1 | nvidia-utils |
| egl-wayland | 4:1.1.24-1 | extra | 0.04 | 0.1 | nvidia-utils |
| libxdmcp | 1.1.5-2 | extra | 0.03 | 0.1 | libxcb |
| libpciaccess | 0.19-1 | extra | 0.02 | 0.1 | libdrm |
| libverto | 0.3.2-6 | core | 0.02 | 0.1 | krb5 |
| libxxf86vm | 1.1.7-1 | extra | 0.02 | 0.0 | mesa |
| egl-gbm | 1.1.4-1 | extra | 0.01 | 0.0 | nvidia-utils |
| libxau | 1.0.12-1 | extra | 0.01 | 0.0 | libxcb |
| eglexternalplatform | 1.2.1-1 | extra | 0.01 | 0.0 | egl-gbm egl-wayland egl-wayland2 egl-x11 |
| libxshmfence | 1.3.3-1 | extra | 0.01 | 0.0 | mesa |
| default-cursors | 3-1 | extra | 0.00 | 0.0 | wayland |

## airse を入れると足されるもの: 43

| 名前 | 版 | 置き場 | 落とす | 中身 | 使うもの |
| --- | --- | --- | ---: | ---: | --- |
| glib2 | 2.90.2-1 | core | 5.37 | 40.3 | airse at-spi2-core cairo dconf harfbuzz pango |
| adwaita-fonts | 51.0-2 | extra | 2.28 | 7.6 | gsettings-desktop-schemas |
| pcre2 | 10.50-1 | core | 1.88 | 8.7 | glib2 |
| nss | 3.135-1 | core | 1.82 | 5.7 | airse |
| harfbuzz | 15.2.0-1 | extra | 1.63 | 6.0 | pango |
| systemd-libs | 262.2-1 | core | 1.51 | 4.0 | at-spi2-core dbus |
| xkeyboard-config | 2.49-1 | extra | 0.92 | 10.9 | libxkbcommon |
| gsettings-desktop-schemas | 51.0-1 | extra | 0.91 | 7.0 | at-spi2-core |
| libgcrypt | 1.12.5-1 | core | 0.78 | 2.1 | systemd-libs |
| cairo | 1.18.6-1 | extra | 0.71 | 1.9 | airse pango |
| at-spi2-core | 2.62.2-1 | extra | 0.61 | 4.2 | airse |
| freetype2 | 2.15.0-1 | extra | 0.59 | 1.8 | cairo fontconfig harfbuzz libxft pango |
| alsa-lib | 1.2.16.1-1 | extra | 0.54 | 1.8 | airse |
| pango | 1:1.59.0-1 | extra | 0.46 | 2.5 | airse |
| audit | 4.2.2-1 | core | 0.43 | 1.1 | dbus |
| fontconfig | 2:2.18.4-1 | extra | 0.42 | 1.4 | cairo libxft pango |
| dbus | 1.16.6-1 | core | 0.37 | 1.1 | airse at-spi2-core |
| pixman | 0.46.4-1 | extra | 0.29 | 0.8 | cairo |
| libxkbcommon | 1.13.3-1 | extra | 0.29 | 1.1 | airse |
| libgpg-error | 1.62-1 | core | 0.28 | 1.2 | libgcrypt |
| libthai | 0.1.30-1 | extra | 0.28 | 1.3 | pango |
| p11-kit | 0.26.6-1 | core | 0.27 | 1.3 | nss |
| libpng | 1.6.59-1 | extra | 0.27 | 0.6 | cairo freetype2 harfbuzz |
| nspr | 4.41-1 | core | 0.21 | 0.8 | nss |
| alsa-ucm-conf | 1.2.16.1-1 | extra | 0.13 | 0.7 | alsa-lib |
| dconf | 51.0-1 | extra | 0.11 | 0.5 | gsettings-desktop-schemas gsettings-system-schemas |
| libdatrie | 0.2.14-1 | extra | 0.11 | 0.5 | libthai |
| lzo | 2.10-5 | core | 0.09 | 0.4 | cairo |
| graphite | 1:1.3.15-1 | extra | 0.09 | 0.2 | harfbuzz |
| libcap-ng | 1.0-1 | core | 0.08 | 0.2 | audit dbus |
| fribidi | 1.0.18-1 | extra | 0.08 | 0.3 | pango |
| libxi | 1.8.4-1 | extra | 0.08 | 0.4 | at-spi2-core libxtst |
| libxft | 2.3.9-1 | extra | 0.06 | 0.1 | pango |
| libsysprof-capture | 51.0-1 | extra | 0.05 | 0.3 | glib2 pango |
| libxrender | 0.9.13-1 | extra | 0.03 | 0.1 | cairo libxft libxrandr pango |
| libxrandr | 1.5.5-1 | extra | 0.03 | 0.1 | airse |
| libxtst | 1.2.6-1 | extra | 0.03 | 0.1 | at-spi2-core |
| xorg-xprop | 1.2.8-1 | extra | 0.03 | 0.1 | at-spi2-core |
| libxfixes | 6.0.2-1 | extra | 0.01 | 0.0 | airse libxcomposite libxdamage libxi |
| alsa-topology-conf | 1.2.5.1-4 | extra | 0.01 | 0.3 | alsa-lib |
| libxcomposite | 0.4.7-1 | extra | 0.01 | 0.0 | airse |
| libxdamage | 1.1.7-1 | extra | 0.01 | 0.0 | airse |
| gsettings-system-schemas | 51.0-1 | extra | 0.01 | 0.0 | gsettings-desktop-schemas |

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
