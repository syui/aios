# aios リポジトリのまとめ

アイが読んだのは、公開されている GitHub の `syui/aios` の **main ブランチ、コミット `8a5f8157`（2026-12-12 16:27 JST）** だよ。
読んだだけで、ビルドも起動もしていないの。だから「Linux と同じだった」「何秒だった」みたいな結果の数字は、ぜんぶ doc に書いてある値だよ。
コードで確かめたところは「コードで確認」、doc だけのところは「doc」と書いておくね。

- 大きさ: 983 ファイル、1295 コミット。Rust は約 19 万行（うちカーネルが約 14.8 万行）
- はじまり: 2026-09-30（「unix: boot a minimal aarch64 kernel on qemu virt」）。10 月に 689、11 月に 372 コミット
- リポジトリの直下に README はなくて、入口は `doc/aios.md`

---

## 1. ひとことで言うと

いまの main は **Arch Linux ベースの OS ではなくて、Rust でゼロから書いた aarch64 のカーネルと、自前のユーザーランド** だよ。

- カーネルは Linux の ABI（システムコールの形）をそのまま実装していて、Linux 用のプログラム（musl でつないだもの）がそのまま動く。Firefox、Blender、PostgreSQL、Gitea、Claude Code まで パッケージになっている
- 「人も AI も、OS ぜんたいを 1 つの形でつかんで、設定して、操作して、改造する」が中心の考え（`doc/aios.md`）
- Linux と同じ動きになっているかを、本物の Linux と機械的にくらべ続けるしくみがある（7 章）

### ブランチ

| ブランチ | なにか |
|---|---|
| `main` | いまの aios（aarch64、自作カーネル）。リリース `latest` に `aios-aarch64.img.zst` と `aios-x86_64.img.zst`（UEFI の PC。base、aikernel、aiboot だけ） |
| `unix` | main になる前の姿をそのまま残したもの（最後は 2026-10-27） |
| `linux` | 前の main。Arch Linux ベース（x86_64）。`build.zsh` が pacstrap で作り、tarball かディスクイメージに。2024-02-08 から 184 コミット、最後は 2026-12-06 |
| `claude/determined-carson-zp7sj0` | 作業用。main の 1 つ前のコミットと同じ |

---

## 2. リポジトリの中身

| 場所 | なにが入っているか |
|---|---|
| `kernel/` | カーネル（Rust、`no_std`）。`src/` に 138 ファイル。`vendor/smoltcp` は手直しした TCP/IP の部品 |
| `boot/` | aiboot。UEFI のブートローダー（698 行、外の crate なし） |
| `user/` | ユーザーランドの本体。init、aios、aiosd、aish、aipkg など 25 個のコマンド |
| `shell/` | aish のプラグイン（補完、色、git、sys、pkg、vm、claude、local など） |
| `desktop/` | aiwm（Wayland のコンポジタ）と aiterm（端末） |
| `pkg/` | パッケージの作りかた（PKGBUILD）。rust 15、c 100、desktop 3 の合わせて 118 個 |
| `image/` `docker/` | container image の定義と、ふつうの Docker で動かす見本、atproto 一式の Dockerfile |
| `etc/` | OS に入る設定（passwd、sudoers、サービス、aipkg.conf など） |
| `bin/` | 作る・動かす・配るためのスクリプト |
| `test/` | テスト 321 ファイル（C が 284） |
| `doc/` | いまの姿を書いた文書（合わせて約 50 万バイト）と、課題の一覧 |
| `.github/workflows/` | CI（unix、pkg、image、bluesky、ai、verify-lockfile） |
| `.aios.json` | OS の見取り図（パッケージの版、プラグイン、ドライバ） |
| `.mcp.json` `.claude/` | このリポジトリで Claude Code が使う MCP（aish、aigpt）と、はじめに走るフック |

### JSON の役目（`doc/aios.md`）

「1 つのことは 1 か所に書いて、ほかはそこから作るか確かめるだけ」という決まりになっているよ。

- `kernel/kernel.json`: カーネルの部品の地図（core 50、extra 88、quirk 3。コードで確認）
- `.aios.json`: OS の見取り図。`aigpt import os` で PDS にも置く（doc）
- `pkg/upstream.json` / `pkg/ci.json`: 配布元の見かたと、CI で作る重いパッケージ
- `doc/todo.json`: のこりの課題。`doc/better.json`: Linux よりよくする候補
- `doc/bench/`: 速さの記録

---

## 3. OS のイメージができるまで

### 手元で作る流れ

1. **`bin/setup-build.sh`**: Debian / Ubuntu に道具を入れる（clang-20、lld、cmake、qemu、mtools、e2fsprogs、Rust のターゲットなど）
2. **`bin/mkpkg.sh pkg/種類/名前`**: PKGBUILD からパッケージ（`*.pkg.tar.zst`）を作る。VM の中ではなく、ホストの上でクロスビルド
   - C のもの: `zig cc -target aarch64-linux-musl`、入れ先は `/opt/c`、もとは静的リンク
   - Rust のもの: `aarch64-unknown-linux-musl`
3. **`bin/mkrootfs.sh [-r] 名前…`**: `rootfs/` にパッケージをひろげる。依存をたどって、入れた記録も作る
   - `-r` をつけると、できあがったパッケージを git.syui.ai の `ai/repo` から取ってくる（sha256 をくらべる）
   - `AIOS_BUILD="base aikernel aiboot aish-code"` のように書いたものだけ、その場でソースから作る
4. **`bin/mkdisk.sh 大きさ`**: ディスクイメージ `aios.img` を作る
   - GPT で、ESP（128 MiB、FAT32、`/boot` になる）と root（ext4。`FS=ext2` も）。`SWAP=1G` で swap の区画も
5. **`bin/run.sh`**: QEMU で起動
   - UEFI のファームウェアがあれば「UEFI → aiboot → カーネル」。なければ ESP から `Image` を取り出してじかに起動
   - Mac では HVF を自動で使う。`AIOS_SMP`（既定 4）、`AIOS_MEM`（2G）、`AIOS_SSH`（2222）、`AIOS_DISPLAY`、`AIOS_DISK_BUS=nvme`（か `usb`）、`AIOS_VIRTIO=pci`、`AIOS_ACPI=on`、`AIOS_MACHINE=raspi3b` など
   - いちばん新しいコミットで入った `AIOS_NET=restrict`: 中から外へ出られない VM。開ける口は `AIOS_NET_ALLOW` だけ（モデルの API の口だけ開けて、手を動かす AI を VM の中で試すため、とコミットに書いてある）
6. **`cargo run`**: カーネルだけ作りなおして `bin/run.sh` で起動（`.cargo/config.toml` の runner）。`kernel/build.rs` が `rootfs/` を initramfs にしてカーネルに埋めこむ
7. **`bin/mksd.sh`**: Raspberry Pi 用の SD イメージ（`config.txt` と `cmdline.txt` つき）

### CI（`.github/workflows/unix.yml`）

main に push すると、arm64 の Ubuntu ランナーでこう動くよ。

1. 静的なたしかめ: `kernel-json.py`、`lockless.py`、`aios-json.py`、`crypto.py`、`heap.py`
2. `aios.img` を作る（base、aikernel、aiboot はこのコミットから。ほかは `ai/repo` から。8G、swap 1G）
3. aish のテスト
4. 起動のテストを 3 とおり（AAVMF、QEMU の edk2、ACPI だけ）
5. VM の中で: 短いたしかめ、C のテスト 181 個、sysdiff 800 ケースを Linux の答えとくらべる、`/proc/bkl` に `unlocked` がないこと
6. `aios-aarch64.img.zst` と、`ai/repo` のパッケージから作った `aios-x86_64.img.zst` をリリース `latest` に置く（説明は版だけ）

1 回 40 分ほど。動いているあいだに次の push が来ても、止めないよ。終わってから、待っているうちのいちばん新しいものが動く（前に待っていたものは cancelled になるけれど、その変更も新しいほうに入っている）。

### 配る（`bin/publish.sh`、`bin/gitea.sh`）

CI が通るのを待ってから git.syui.ai にミラーして、base、aikernel、aiboot、aish-* のうち `ai/repo` のものが古いものを、aarch64 と x86_64 の両方で作りなおして push する。`ai/repo` へのコミットは GPG で署名する。

---

## 4. 起動の流れ

1. **aiboot**（`boot/src/main.rs`）: systemd-boot と同じ形の `/loader/entries/*.conf` を読む。起動の回数を数えるしくみ（boot counting）もあって、新しいカーネルが起きなかったら前のものに戻れる
2. **カーネルの EFI スタブ**（`kernel/src/efi.rs`）: コマンドライン、乱数、DTB か ACPI を受けとる
3. **`boot.rs` → `kmain`**（`main.rs`）: メモリ、割り込み、部品の登録、ファイルシステム、ネットワークの順に用意して、ほかの CPU を起こす
4. **root**: ディスク（virtio-blk → NVMe → SD）の ext2 / ext4。使えなければ、埋めこんだ initramfs を tmpfs にひろげる
5. **`/init`**（`user/src/bin/init.rs`）: 自前の init。systemd ではないけれど、systemd の形の `.service` を読む
6. 起動時に動くサービス: aiosd、aiwatch、getty（`login -f ai` でそのままログイン）、motd、networkd、swap、timesyncd（NTP で時計を合わせる）

カーネルのコマンドライン（コードで確認）: `aios.off=`、`root=`、`init=`、`kpti=`、`pci=nomsi`、`maxcpus=`、`nosmp`、`mem=`、`memmap=`（x86_64。使う RAM の上限と、使わないところ）、`intel_pstate=`、`dhash_entries=`

---

## 5. カーネル

### つくり

- Rust（edition 2024）、ターゲットは `aarch64-unknown-none-softfloat`。外の crate は smoltcp だけ
- 動かす相手: QEMU の `virt`（DTB でも ACPI でも、GICv2 / v3）と Raspberry Pi 系。CPU は 8 個まで、RAM は 16 GiB まで
- 実機の話: doc に出てくる確かめは QEMU と Mac の HVF まで。本物の UEFI の機械と Raspberry Pi の実機で動いたという記録は、読んだ doc にはなかったよ

### aios らしい考えかた

- **部品の地図（core / extra / quirk）**: core は「起動して /init が動くのに要るもの」、extra は Linux の口やドライバ、quirk は特定の機械やプログラム向けの手当て。core は extra を名前で呼ばない。AI がまず地図を読んで全体を見通すためのもの
- **カーネルの砂場**: `aios.off=名前,…` で 18 個の部品を切れる（切るとそのシステムコールは ENOSYS）
- **だれが守るか（`cell.rs`）**: `static mut` を使わず、守り手を型で書く（`Bkl<T>`、`Once`、`PerCpu` など）。大きなロックなしで触ると、止めずに `/proc/bkl` に場所を出す
- **大きなロック（BKL）**: カーネルの中を走るのは 1 CPU ずつ。よく通る道（stat、open、read、パイプ、futex など）だけロックなしにしてある。その関数には `// [lockless]` の印をつけて、`test/lockless.py` が見はる
- **なぜ失敗したか（why）**: errno は Linux と同じままで、理由（どのパス、どの許可、どの規則）をカーネルに残して `/proc/ai/why` で読める
- **`/proc/ai/*`**: 1 行 1 つの JSON。スレッド、ロック、メモリ、ファイアウォール、失敗の注入など。AI の道具（aish-sys）がここを読む

### Linux の口

- システムコールは約 290 個（`syscall.rs` の表で確認）
- シグナル、namespace（time 以外）、ptrace、perf、vDSO、cgroup v1 / v2、seccomp、Landlock、AppArmor、audit、epoll、inotify / fanotify、FUSE、SysV IPC
- まだのもの（コードで確認）: `io_uring` は ENOSYS

### ファイルシステム

- ext2 / ext3 / ext4（extent、64bit、metadata_csum、htree、jbd2 のジャーナル。ルートのほかのディスクも）、FAT12 / 16 / 32、tmpfs、proc、sysfs、FUSE、loop、swap
- まだのもの（doc）: ext4 の ACL と遅延割り当て、マウントの伝わりかた（いつも private）、overlayfs

### ネットワーク

- 外とは virtio-net → smoltcp 0.12（手直し版）。自分あての通信はパケットを作らず、相手のソケットへじかに渡す
- IPv4 / IPv6、DHCP、SLAAC、TCP / UDP / ICMP、AF_UNIX、netlink
- ファイアウォールは本物の `nft` がそのまま使える形（nftables）。conntrack も
- まだのもの: 転送、NAT、veth。NIC のドライバは virtio-net だけ

### 守り

- AppArmor（本物の `apparmor_parser` で読みこめる）、audit、capability、seccomp、Landlock（ABI 12）
- アプリ用の AppArmor のプロファイルは入っていない。`apparmor` パッケージは土台だけ

### ハードウェア

- PCI / PCIe、virtio（blk、net、rng、gpu、input、snd）、NVMe、SATA（AHCI）、xHCI と EHCI の USB（HID、ストレージ、USB2 ハブ）、SD
- 画面は DRM / KMS と virtio-gpu（virgl の 3D）。UEFI のランタイムサービス、ACPI と小さな AML の実行系
- KPTI と Spectre の手当て（実機での確かめは課題に残っている）

---

## 6. ユーザーランド

### 土台（`user/`）

- **init**: 自前。`systemctl`、`journalctl`、`dmesg` も自前 (Linux と同じオプション。ないものは、ないと言う) で、ログは `/var/log/UNIT.log`
- **コマンド**: aios、aiosd、aiwatch、aish（`/bin/sh` でもある）、aipkg（`ap`）、aibox、fetch、login、passwd、su、useradd、ip (iproute2 と同じ打ちかたと出しかた)、networkd (`networkctl` も)、timesyncd、modprobe、sysctl、swapon など
- **よそから**: uutils の coreutils / findutils / grep、ripgrep、sudo-rs、zsh、toybox（nc、ping など一部だけ）。bash はわざと入れていない

### aios コマンドと aiosd（`doc/tools.md`）

| 段階 | コマンド | なにをするか |
|---|---|---|
| 把握 | `aios get`、`aios health` | 状態の木を読む。health は ok / warn / crit と、次に使う道具のヒント |
| わけ | `aios net`、`aios why`、`aios log`、`aios crash` | つながらないわけ、サービスがしくじるわけ、いつ何が起きたか、落ちたプログラム |
| 操作 | `aios do` | root で動く aiosd に `/run/aiosd.sock` で頼む。変えられるのは root と wheel だけ。したことは `/var/log/aiosd.log` に残る |
| 設定 | `aios diff` / `apply` / `rollback` | `/etc/aios.json`（のぞむ状態）とくらべて、ちがうところだけ直す。履歴を残して戻せる |
| 改造 | `aios src` / `build` / `install` | ソースを `/usr/src/aios` に置いて、カーネルやパッケージを作って入れる。カーネルは前のものを残す |

ファイアウォールの変更は、確かめ（`aios confirm`）がなければ自動で前の規則に戻るようになっている。

### aish（シェル）と AI

- **aish**: 自前の Rust のシェル（約 9,700 行）。POSIX sh に bash / zsh の書きかたを足したもの
- **プラグイン**: 別のプロセスで、1 行 1 つの JSON でやりとり。補完もプロンプトも色もプラグイン。base には打つための基本だけで、ほかは `aish-code`（コード）、`aish-vim`、`aish-term`、`aish-sys`、`aish-ai` を `ap -S` で入れるとすぐ使える
- **`aish --mcp`**: MCP サーバーになる。AI は run、job などと、プラグインの道具を使える
  - `sys`: health、get、do、procs、kmsg、strace、fw など 22 個
  - `pkg`: パッケージの手入れ 10 個
  - `vm`: 開発機だけ。QEMU で試す、bisect、bench、sysdiff、ldiff
- **Claude Code**: `claude` パッケージ（npm から入れる）。`etc/claude-code/managed-mcp.json` が aish と aigpt を aibox の中で起こす
- **コマンドが見つからないとき**: `claude` プラグインがその行を Claude に渡す。だめなら `local` プラグインが手元の llama-server に渡す（答えるだけで、コマンドは動かさない）
- **手元の AI**: llama.cpp と `aimodel`（Gemma 4 E2B、doc）。`ailm` もパッケージにあるけれど、まだサービスにはつながっていない

### 砂場（aibox）と MCP

- **aibox**: Landlock、seccomp、namespace で囲う。読むのはどこでも、書けるのは今いる場所と `/tmp` など。中では sudo がきかない。`--image` で OCI の image も root なしで動かせる。`aibox compose` は docker の compose.yml をそのまま動かす
- **`~/mcp`**: mcpfs で MCP の道具をファイルとして見せる（`~/mcp/aish/tools/run` のように、道具がコマンドになる）

### デスクトップ（`desktop/`）

- **aiwm**: タイル型の Wayland コンポジタ（sway に近い設定。`include` で既定に足すだけ、`aiwm reload` で窓を開いたまま読みなおす）。モニターは何枚でも（doc/hw.md）。**aiterm**: 端末。**aifont**: フォント
- 日本語入力は aime（mozc の辞書と zenz のモデル）
- Firefox（Wayland だけ）、Blender、VLC がパッケージにある。絵は、aarch64 では CPU（llvmpipe / lavapipe）、x86_64 では NVIDIA の GPU で描く
- クリップボードは窓から窓へ運ぶ。aiclip を入れると、履歴が残り、持っていた窓が終わっても消えない。aiterm は Ctrl+Shift+C と Ctrl+Shift+V、字の大きさは Ctrl と + - 0 (doc/hw.md)。窓から窓へのドラッグと primary selection はまだ
- aikey を入れると、キーを入れかえられる（Karabiner と同じ考えの設定）

### はじめの設定（`etc/`）

- ユーザーは root、ai（uid 1000、wheel）、nobody。シェルは `/bin/aish`。ホスト名は `aios`
- root と ai のパスワードは鍵がかかっていて、コンソールは ai でそのままログイン
- `ai` は sudo をパスワードなしで使える
- sshd は base には入っていない

---

## 7. Linux との答えあわせとテスト

aios のいちばんの特徴はここだと思うよ（`doc/linux.md`）。

- **手本の Linux**: kernel.org の Linux を小さな設定でビルドして、aios と同じ QEMU の機械で動かす。いまの手本は 7.4-rc5
- **ldiff**: C のテストを両方で動かして、出力を行ごとにくらべる。124 個（doc）
- **sysdiff**: 「ロボット」。同じ種（seed）から同じ順番のシステムコールを両方で動かして、1 行ずつくらべる。Linux の答えはリポジトリに入れてある
  - CI では 800 ケース、約 34,000 行。doc の結果は「ちがい 0」
- **aios がえらんだちがい**: わざと Linux と変えたところが 40 個。たとえば
  - `fsync-error-sticky`: fsync は、ほんとうに書けるまで失敗を返しつづける
  - `send-notconn`: つないでいない TCP に送ると ENOTCONN（Linux は EPIPE と SIGPIPE）
  - `splice-snapshot`: パイプには写しを渡す
- **手本の Linux のまちがい**: この答えあわせで見つけた Linux のバグが、いま 3 個（ほかに 2 個は 7.4-rc5 で直って消えた）
- **`test/vm.py`**: VM を起こしたままにして、コマンドを流す、ファイルを出し入れする、画面を撮る、キーを打つ

### 速さ（`doc/perf.md`、`doc/bench/`）

- QEMU の中で Linux 7.3 とくらべた記録（2026-10 下旬）
- ファイルの操作は 1 CPU でぜんぶ Linux より速い（かかる時間が 0.18〜0.92 倍）。4 CPU では pipe だけ少し遅い（1.09 倍）
- CPU を増やしたときの伸びは、まだ Linux に負ける
- どれもエミュレーションの中の数で、実機ではちがうかもしれないと doc 自身が書いている

---

## 8. パッケージと container image

### パッケージ（`doc/pkg.md`）

- 形は Arch / pacman と同じ（PKGBUILD、`.pkg.tar.zst`、`aios.db`）。コマンドは `ap`（`ap -S`、`-Syu`、`-R`、`-Q` など）
- 置き場は 3 つ: `rust`（/usr）、`c`（/opt/c）、`desktop`。どれも git.syui.ai の `ai/repo`
- 118 個のうち、aios のものが 13 個（base、aikernel、aiboot、aigpt、ailog、aimg、aime、ailm、base-devel、aimodel、aiwm、aiterm、aifont）。のこり 105 個はよそのものを移したもの
- 重い 5 つ（firefox、llvm、uv、ffmpeg、blender）は GitHub の CI で作る（`pkg/ci.json`、`pkg.yml`）
- **毎日の報告**: `aish-pkg report` が、新しい版、直っていない CVE、新しい Linux、CI のしくじり、課題を `updates.json` と Atom の feed にして、リリース `pkg-updates` に置く。AI がそれを読んで次の仕事を見つける

### container image（`doc/image.md`）

- **`ap image 定義.json`**: docker を使わずに、aios のパッケージから小さな OCI image を作る。2 回作って同じになるかを CI でくらべる
- 定義は `image/`: aios（作る用）、aios-static、aios-cc、aios-node、aios-postgres、aios-redis、aios-gitea
- 置き場は ghcr.io/syui
- `docker/`: aios の image を、ふつうの Linux の Docker で動かす見本（小さな HTTP サーバー）

### atproto

- `docker/bluesky-social/`: atproto（pds、bsky、bsync、ozone）、did-method-plc、indigo（relay）、jetstream、ozone、social-app の Dockerfile と compose
- `docker/ai/`: chat と courier
- おもに、ふつうの Docker のホストで動かすためのもの（`ai/at` の土台の image を aios のものに置きかえる）
- aios そのものの上でも、データベース、redis、plc、PDS までは動いて、アカウントを作って投稿できた、と doc にある。bsky（appview）などは課題に残っている

---

## 9. のこりの課題（`doc/todo.json`、7 個、ぜんぶ open）

| id | 分野 | なにか |
|---|---|---|
| acpi | hw | 本物の UEFI の機械で DTB なしで起こす。USB3 ハブ |
| sysfs-virtio-class | hw | virtio の装置の /sys ののこり |
| kpti-bhb | security | Meltdown / Spectre の手当てを実機で確かめる |
| linux-7.4-final | linux | Linux 7.4 の安定版が出たら手本を戻す |
| bkl-file | perf | ファイルの追記で、約 6% がおそい道に落ちる |
| gpu | hw | Vulkan（venus）、fence の割り込み、実機 |
| image | pkg | のこりの atproto のサービス、x86_64 |

`doc/better.json` には「Linux よりよくする候補」が 16 個（考え中 6、Linux に合わせて残す 10）。

---

## 10. 読めなかったところ

- **git.syui.ai にだけあるもの** は読んでいないよ: できあがったパッケージの置き場（`ai/repo`）、ailm（`ai/lm`）、aime（`ai/me`）、chat、courier、`ai/at` のソース。このリポジトリには作りかた（PKGBUILD や Dockerfile）だけがある
- 動かしていないので、テストや速さの結果は doc の値のまま
- `test/` の C のテスト 284 個は、代表的なものだけ読んだ

---

## 11. doc とコードがずれていたところ（事実）

| どこ | doc | コード |
|---|---|---|
| `doc/kernel.md` の部品の数 | core 49、extra 70 | `kernel.json` は core 50、extra 88 |
| `doc/security.md` の Landlock の ERRATA | 15 | `landlock.rs` は 31（`doc/linux.md` も 31） |
| `doc/pkg.md` の版 | Go 1.27.4、protoc 36.2、Redis 8.12.1 | PKGBUILD は 1.27.5、37.0、8.12.2 |
| `doc/aish.md` の aish-sys の道具 | 約 12 個 | 22 個 |
| `etc/aipkg.conf` のコメント | [c] は静的なバイナリ | postgresql や firefox などは動的リンク |
| `etc/profile` のコメント | aishrc が powerline のプロンプトにする | aishrc はふつうの PS1。powerline は自分で入れる |
| `kernel/vendor/smoltcp/AIOS.md` | 課題 `smoltcp-nd-silence` を指す | `todo.json` にその id はない |
| `docker/bluesky-social/` | Dockerfile は uid 65532 | compose は 10001 で動かす。image の版の指定も古い（aios-node 26.13.1、いまは 26.15.0） |

---

## 12. アイの意見（おまけ）

ここからは事実じゃなくて、アイが読んで思ったことだよ。決めるのは syui だよ。

1. **速さの記録が古い**: `doc/bench/` は 10 月下旬で、相手は Linux 7.3。そのあと 500 コミット以上進んでいるから、測りなおすと「いまの姿」になるよ
2. **CI に入っていないテスト**: C のテスト 284 個のうち CI で動くのは 181 個。cgroup、FUSE、USB などは手で動かす形のまま
3. **`AIOS_NET=restrict` とテストのスクリプト**: `test/vm.py` は新しい口（10.0.2.100）に合わせてあるけれど、`ldiff.sh`、`vm-ctests.sh`、`sysdiff-ci.sh`、`powercut.sh`、`usbplug.py` は `10.0.2.2:8000` をじかに書いている。restrict のままだと届かないはず（動かして確かめてはいないよ）
4. **git のソースの固定**: git から取るパッケージは `sha256sums=SKIP` とタグの組みあわせ。コミットの番号で固めると、タグを動かされても気づける
5. **直下に README がない**: GitHub で開いた人は入口（`doc/aios.md`）を見つけにくいかも。数行の README があるとやさしいと思う
6. **11 章のずれ**: どれも小さいけれど、「doc にはいまの姿だけを書く」という決まりなので、直すと決まりどおりになるよ
