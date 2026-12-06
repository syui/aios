# aios を把握・設定・操作・改造する仕組み (aiosd と aios コマンド)

人も Claude も、aios ぜんたいを **1 つの形** で扱う。読むところ (/proc や /etc)、変える道具 (systemctl、ap、useradd …)、
ソースとビルドがばらばらにならないように、ひとつの木 (状態) と、ひとつの設定ファイル (望む状態) にまとめる。

```
 人 ── aios コマンド ─┐
                     ├── 状態の木 (読む) ─── /proc /sys /etc /var/lib/aipkg …
 Claude ── aish-sys ─┤
   (MCP のツール)     └── aiosd (root) ── 変える: サービス、パッケージ、ユーザー、設定の apply、改造
                              /run/aiosd.sock (1 行 1 つの JSON)
```

## 段階

1. **把握 (get)** ✅: `aios get [PATH]` で状態の木を読む。読むだけなので aiosd なしで、呼んだプロセスの中で集める。
   `aios health` (と aish-sys の `health`) は、そこから「どこがおかしいか」の見たて: AI がまず見るところ
2. **操作 (do)** ✅: aiosd (root で動くサービス) が `/run/aiosd.sock` で受ける。だれが呼んだかは SO_PEERCRED で見る
   (読むのはだれでも、変えるのは root と wheel)。したことは `/var/log/aiosd.log` に残す
3. **設定 (apply)** ✅: `/etc/aios.json` (望む状態) と状態の木をくらべて (`aios diff`)、ちがうところだけ直す (`aios apply`)。
   apply のたびに前の設定とパッケージの版を `/var/lib/aios/history/` に残し、`aios rollback` で戻せる
4. **改造 (src / build)** ✅: aios のソースを `/usr/src/aios` に置き、カーネルやパッケージをビルドして入れる。
   カーネルは前のものを ESP に残し、起動しなかったら前のもので起動しなおせるようにする

## AI が把握して、直しつづけるしくみ

AI (Claude の aish、アイ) が aios をつかみ、自分で次の仕事を見つけて直しつづけるための 3 つ。どれも「まずここを見る」口:

- **いま (aios health)**: 動いている aios の見たて。サービスのしくじり、ディスクとメモリ、BKL の取りわすれ、カーネルのヒープと
  oom、固まったスレッド、試している新しいカーネル、ファイアウォールの確かめ待ち、apply のしくじり、新しい版のあるパッケージを
  1 つずつ ok / info / warn / crit と、次に使う道具 (hint) で。aish-sys の `health`、`aios health` (終わりの番号 0 / 1 / 2)、
  `aios get health` (下の状態の木)
- **毎日 (改善の種の報告)**: CI (.github/workflows/pkg.yml の report、毎日と手で) の `aish-pkg report` が、パッケージ (新しい版、
  タグだけで tarball のまだないもの、直っていない CVE、見られなかった配布元)、Linux (kernel.org の安定版と mainline が手本の
  test/sysdiff/linux.sum より新しければ: 答えあわせのしなおし)、CI (main の unix がしくじっていれば)、課題 (doc/todo.json の open と
  doing) を、GitHub のリリース pkg-updates の updates.json と Atom の feed (updates.atom) に置く。entry の id は中身で決まるので、
  aigpt の feed (`aios-pkg`) の `fetch_feed` は新しく出たものだけを見せる。`pkg_check` の `daily: true` は報告をすぐ読む (いつから
  遅れているか (since) も)。パッケージは `pkg_update` (daily で) でまとめて上げる
- **課題の一覧 (doc/todo.json)**: 機械が読める課題の一覧 (1 行 1 つ: id、area、status (open / doing)、
  since、what、why、verify)。doc や記憶にばらばらに書いていた「のこり」をここへ。どの AI のセッションも同じものを見て続ける。
  とりかかったら doing、終わったら (verify のとおりに確かめてから) 行を消してコミットする (コミットのメッセージに id。終わった
  ものの記録は git の歴史と doc に)。新しく見つけたものは足す (test/aios-json.py などのたしかめが CI で見る)
- **リポジトリの JSON の役目**: 1 つのことは 1 か所 (本物) に書き、ほかはそこから作るか、たしかめるだけにする
  | ファイル | なにか | だれが書く | たしかめ |
  |---|---|---|---|
  | `kernel/kernel.json` | カーネルの部品の地図 (core / extra / quirk) | 人 | test/kernel-json.py |
  | `.aios.json` | OS の見取り図 (パッケージの版と組、プラグイン、カーネルの名前など)。`aigpt import os` で PDS の ai.syui.gpt.os に。OS の中の `/etc/aios.json` (のぞむ設定) とは別のもの | 人と aish-pkg (pkg を PKGBUILD にそろえる) | test/aios-json.py |
  | `pkg/upstream.json` | 配布元のどこを見るか | pkg_check (PKGBUILD と Arch の .nvchecker.toml から) | |
  | `pkg/ci.json` | CI で作る重いパッケージ | 人 | pkg.yml |
  | `doc/todo.json` | のこりの課題 (open と doing だけ) | 人 | aish-pkg report |
  | `doc/better.json` | Linux よりよくする候補 (移行リスト: idea / seen / doing / wait / keep。移したものは「aios がえらんだちがい」へ) | 人 | test/kernel-json.py |
  パッケージの一覧 (name type src now latest) は `build/aish-pkg/pkg.json` に作り、リポジトリには入れない (PKGBUILD から
  作れて、配布元の最新は CI の毎日の報告にある)

回り方: feed (や pkg_check daily) で新しい種を受けとる → `aios health` といまの様子で確かめる → なおす (doc/todo.json の verify で
確かめ、Linux とくらべるものは test/linux-vm.sh の手本と) → doc/todo.json の行を消し doc を書きかえてコミット → 次の日の報告が消える。

## パッケージの手入れ (aish-pkg)

aish-pkg (shell/pkg、aish-pkg のプラグインと `aish-pkg` のコマンド) は、pkg/ のパッケージを最新に保つ道具。ふつうは
pkg_check → pkg_edit → pkg_build → pkg_test (vm) → pkg_push、重いもの (pkg/ci.json) は CI が作って pkg_fetch、まとめては
pkg_update。

### ツール

- `pkg_check`: 配布元の最新といまの pkgver。どこを見るか `pkg/upstream.json` は PKGBUILD の git と Arch の `.nvchecker.toml`
  から作る。`#commit=` のものはリポジトリの HEAD と、PKGBUILD の `_latest_url` と `_latest_regex` があればそのページと、
  download.gnome.org のものはその cache.json とくらべる。配布元はどれも 30 秒で切り、しくじれば source の tarball
  のディレクトリの一覧 (ftp.gnu.org/gnu/NAME/ など。ファイルの名前に $pkgver があるもの) から見る (`via_listing`。savannah の
  git は 500 を返したり何も返さなかったりする)。新しい版のタグはあっても配る tarball がまだないもの (404、410) は `not out yet`
  (`not_out`。new には入れない)。PKGBUILD のない npm で入れるもの (`.aios.json` の pkg.linux.npm に人が書く。いまはない) は、
  npm の registry の dist-tags の latest と (`pkg_edit` は `.aios.json` の版を書きかえる。`@SCOPE/NAME` の名前でよい)。PKGBUILD
  に `_npm=NAME` と書いたもの (claude と pnpm) は、パッケージの版が npm の NAME の版で、`_latest_url` の dist-tags とくらべる
  (post_install がその版を入れるので、ap -Syu で新しい claude-code が来る)。`_uname=linux` と書いたもの (glibc を静的に
  つないだ公式のバイナリ: protobuf の protoc) は、`pkg_test` の VM で uname を linux の形にして動かす (下の「uname の形」)
- `pkg_edit`: PKGBUILD の pkgver・pkgrel・sha256sums と `.aios.json` を書きかえる。source が 404 か 410
  ならやりなおさずにすぐしくじる。`rebuild: true` なら pkgrel を 1 つ上げるだけ
- `pkg_build`: bin/mkpkg.sh で `repo/aarch64/KIND/` に作り、aios.db を作りなおす。前の版にあったライブラリ (SONAME と *.so*
  の名前) が新しいものになければ、それを NEEDED に書いたパッケージを `soname` に出す (作りなおすまで動かない)。
  いくつもいっしょに作っても aios.db と .aios.json がこわれないように錠をかける
- `pkg_fetch`: 重いもの `pkg/ci.json` (firefox、llvm、uv) は GitHub の CI `.github/workflows/pkg.yml` が作ってリリース pkg-NAME
  (新しい版で置きかえる) に置くので、それを取ってきて SHA256SUMS を確かめ、build と同じく置く。PKGBUILD もリリースのものに
- `pkg_test`: 版、ELF が aarch64 か、PIC でないプログラムが COPY で写したライブラリのデータを、別のものなのに 1
  つの場所にまとめていないか (copies。ライブラリのほんとうの番地とくらべる。Zig の libc.so の見本を zig.sh
  で直す前にリンクしたものは stdin・stdout・stderr が 1 つで、pcre2grep の答えが標準エラーに出た)、NEEDED
  のライブラリがパッケージと depends と musl の中にあるか (needs)、bin/ を qemu-aarch64 か aarch64 で --version (なければ
  -version、-V、version、--help。0 でなくても、パッケージの版を出したもの (musl の ldd は版と使い方を出して 1) と、
  使い方を出して 1 か 2 で終わるもの (vulkaninfo のように版の引数がない) は動いたとみる。シグナルで落ちたものと、
  ライブラリが読めない 127 はしくじり)。PATH と XDG_DATA_DIRS は広げたところだけにして、このマシンの man や GSettings の schema
  を使わない。`vm: true` なら aios の VM (`-snapshot` で repo/ を出したもの。動いていなければ起こし、終わっても止めない。
  ちがうものが動いていれば使わない) にも `ap -S` で入れて、bin/ のものを aiwm と同じ XDG_DATA_DIRS で aios
  のカーネルの上で動かし、このマシンで動いたのに aios で動かないものがあればしくじり
- `pkg_scan`: repo/aarch64 のパッケージみなを、動かさずに copies と needs で。Zig を上げたときなどに
- `pkg_rebuild`: いくつものパッケージを順に pkgrel+1 → build → test、`push: true` ならみな通ったら push。names がなければ
  pkg_check の `rebuild` のもの、`unrecorded: true` なら Zig を書きとめる前に作ったものも。c_deps で使うものを先に作る。pkgrel
  を上げるのは、いまの版がもう ai/repo にあるときだけで、もう作りなおしたもの (確かめてあって、古いライブラリもちがう Zig
  もない) は飛ばすので、もういちど動かしても 2 つ上がらない。CI が作るもの (pkg/ci.json) も飛ばす。しくじったものは飛ばして続け
  (`fail_fast` で止める)、さいごにまとめる。`vm: true` で pkg_test を aios の VM の中でも。`dry: true` で順だけ。進みぐあいは
  rebuild.log、くわしくは build-NAME.log / test-NAME.log
- `pkg_update`: 新しい版の出たものをまとめて上げる: names がなければ pkg_check の new のもの、`daily: true` なら CI
  の毎日の報告の new を、いま見なおして。タグだけで tarball がまだないものと見られなかったものは飛ばす。npm で入れるもの
  (pkg.linux.npm) は `.aios.json` の版を書きかえるだけ、CI が作るもの (pkg/ci.json) は PKGBUILD を上げるだけ (main に push
  すると pkg.yml が作るので、そのあと pkg_fetch)、ほかは pkg_edit で上げ (調べたときの版に)、それを中に入れているもの
  (静的なライブラリ) といっしょに pkg_rebuild と同じく作って確かめる。`push: true` ならみな通ったら pkg_push、`dry: true`
  で何をどう上げるかだけ。さいごに、コミットして main に push するファイル (`files`) と次にすること (`next`)
- `pkg_push`: ai/repo とくらべて bin/gitea.sh repo で送る。ai/repo の写し `build/airepo` から、
  変わったものだけ取って変わったものだけ送る。pkg_test を通っていないものや、ai/repo のほうが新しいものがあれば止まる。
  同じ名前で作りなおしたものは、もう一度 pkg_test を通すまで送らない。bin/publish.sh の push とも錠で 1 つずつ

### うしろで動くもの

- check (配布元をみな見ると 1 分ほどかかり、ツールの 60 秒をこえるので) と build と push はうしろで動き、
  もういちど呼ぶと様子か結果 (`stop: true` で孫の make や zig まで止める)。
- pid は `build/aish-pkg/KEY.pid` にも書くので、aish やプラグインが入れかわっても (ビルドしなおすたび)、
  次に呼べば引きついで続きを待つ (終わっていればその答え)。

### 中に入れたライブラリと Zig (作りなおしの見はり)

- 中にまるごと入っているライブラリ (静的リンク。`c_deps` のもの) の見はり: 作るときに入れた版を `.PKGINFO` の
  `makedepend = NAME=VER-REL` に残し (zig.sh の `c_deps` と mkpkg.sh)、`pkg_check` はそれより新しいライブラリがあるものを
  `rebuild` に出す (`pkg_edit` の `rebuild` → build → test → push)。
- `c_deps` は名前をあげたものの依存 (`.PKGINFO` の `depend`) もたどって sysroot に広げる (Alpine の -dev が依存の -dev を
  連れてくるのと同じ)。`.pc` の `Requires.private` にある依存の依存がないと、pkg-config は `--cflags` でもことわる
  (2026-11-21: freetype2 を brotli つきにしたら、freetype2 を使う fontconfig、cairo、firefox などがみな作れなくなって
  いた)。`makedepend` に残すのは名前をあげたものだけ
- 新しい版のあるライブラリには、それを入れているもの (`embedded in: ...`)、`pkg_build` の答えにも作りなおすもの (`rebuild`)。
- 作った Zig も `makedepend = zig=ZIG_VERSION-ZIG_REL` に残し (zig.sh の `zig_env`。`ZIG_REL` は zig_fix_libc の直しの回)、
  いまの zig.sh とちがうもので作ったものも `rebuild` に出す (古い libc.so の見本でリンクしたもののように、
  作りなおすまで直らないので)。
- 書きとめる前に作ったものは、作った日の zig.sh の版 (git の履歴から) ごとの数を 1 行に (名前は JSON の `unrecorded`)。

### 直っていない CVE (vulns、shell/pkg/src/vuln.rs)

- 直っていない CVE の見はり (`vulns`。vuln.rs): Alpine の secdb (edge の main と community の「この版 `VER-rN` で直した CVE」。
  1 日に 1 回 `build/aish-pkg/secdb/` に取ってきて、取れなければ前のものを使ってそう書く。取りなおすのは 1 時間に 1 回まで) と
  pkg/c のもの (と sudo-rs) の pkgver をくらべ、直した版のほうが新しければ `fixed in VER` (pkg_edit で上げる)、Alpine
  が同じ版にパッチをあてて直したもの (`VER-r1` から) は `patched by Alpine` (aports のパッチを足す)。
- PKGBUILD かとなりのファイル (パッチなど) に CVE の番号を書いたものは出さない (直したもの、aios にはあてはまらないもの)。
- 名前のちがうものは ALIAS (glib2 は glib など)、pkg/rust の coreutils (uutils) は名前が同じでも別のものなので見ない。
- firefox は Mozilla の advisories で (github.com/mozilla/foundation-security-advisories の `announce/YEAR/mfsaYEAR-N.yml` の
  fixed_in の `Firefox VER` とその CVE。Android だけのもの (title が `Firefox for Android VER`) も fixed_in は `Firefox VER`
  と書くが、デスクトップにはその版が出ないので見ない。git で浅く、ことしと去年のところだけ `build/aish-pkg/secdb/mfsa` に取り、
  これも 1 日に 1 回。Alpine は firefox の secfixes を書かず、Arch の security tracker は 2023 年からほとんど動いていない
  (firefox は 2019 年の 67.0.4 まで))。
- CVE が多いもの (Mozilla は 1 つのバグに 1 つ) は 4 つと残りの数。
- どこも書いていないもの (mesa など) は見られない。
- Rust の crate も (`crate`): aios の Cargo.lock (いちばん上のカーネルのものと、user・shell・desktop・boot のもの) と、
  pkg/rust のものの配布元の Cargo.lock (PKGBUILD の source の git のタグかコミットのところを、git で浅く Cargo.lock だけ取って
  `build/aish-pkg/secdb/locks/` に。HEAD から作るものは 1 日に 1 回) を、cargo audit と同じ RustSec の advisory-db (crates/
  のところだけ `build/aish-pkg/secdb/rustsec` に、1 日に 1 回) とくらべる。
- PKGBUILD の `cargo_update CRATE@VER` (pkg/rust/cross.sh: 配布元がまだ上げていない直った版に、同じ semver の中で
  `cargo update --precise` で上げる。配布元が上げていれば何もしない) で上げたものは、上げた版で見る。
- informational (unmaintained や unsound) と withdrawn のもの、Linux や aarch64 にあてはまらないものは出さない。
- 直った版がないものと、プログラムに入らないもの (dev-dependencies) は、RUSTSEC の番号とわけを PKGBUILD (aios の Cargo.lock は、
  となりの Cargo.toml など) に書く。
- npm も (`range`): PKGBUILD の `_npm` のもの (パッケージの版) と `.aios.json` の pkg.linux.npm に書いた版を、npm audit と同じ
  registry.npmjs.org の advisories と (1 日に 1 回。たずねるものが変われば、すぐ)。
- uv で入れる Python も (`.aios.json` の pkg.linux.uv の python。uv python install の CPython): Alpine の python3 の secfixes
  と (直ったものは `uv python install VER` で入れて、その版を書く)。

### 一覧と .aios.json

- 一覧は `build/aish-pkg/pkg.json` (リポジトリには入れない。1 つに 1 行で name type src now latest。latest は見たときの最新か、
  PKGBUILD の版のほうが新しければその版で、`pkg_edit` で上げたあとも足したばかりのものも now より古くならない)。
- `.aios.json` の pkg は、check・edit・build のたびに pkg/ の PKGBUILD にそろえる (新しいものを足し、版を直し、
  なくなったものを消す。npm と uv は見ない)。
- M-p で check を出す。

### 毎日の見はり

- 毎日の見はり: `aish-pkg report DIR [PREV]` が check をまるごと回して DIR に `updates.json` (改善の種として、Linux (kernel.org
  の安定版と mainline が手本の test/sysdiff/linux.sum より新しいもの)、CI (main の unix がしくじっていれば)、doc/todo.json の open
  と doing の課題も。まだ上げていない新しい版、タグだけで tarball がまだないもの、直っていない CVE、見られなかったもの。PREV
  (前の日のもの) から、はじめて見た日 `since` をうけつぐ) と `updates.atom` (そのやること (新しい版と CVE) の Atom の feed。id
  はパッケージと版か CVE の番号なので、同じものは次の日も同じ id) を書き、CI (`.github/workflows/pkg.yml` の report、毎日と手で)
  が GitHub のリリース `pkg-updates` に置く。
- AI は aigpt の feed (`aios-pkg`: https://github.com/syui/aios/releases/download/pkg-updates/updates.atom) の `fetch_feed`
  で新しく出たものだけを見て、`pkg_check` の `daily: true` で報告をすぐ読む (見に行かない)。
- CI は作るのも送るのもしない (送るのは手元の ai の鍵で)。

### コマンド

- `aish-pkg check` / `edit NAME [VER] [--rebuild]` / `build NAME` / `fetch NAME` / `test NAME [--vm]` / `push` /
  `scan [NAME...]` (repo/aarch64 のパッケージみなを、動かさずに pkg_test の copies と needs で。depends にない NEEDED は、
  それのあるパッケージも) / `rebuild [NAME...] [--unrecorded] [--force] [--fail-fast] [--push] [--vm] [--dry]` /
  `update [NAME...] [--daily] [--fail-fast] [--push] [--vm] [--dry]` / `report DIR [PREV]` とコマンドでも
  (`check --json NAME...` は CI が読む 1 行の JSON)

## 状態の木 (aios get)

| PATH | 中身 |
|---|---|
| `health` | いまの見たて (`aios health` が短い形で出し、終わりの番号は ok と info が 0、warn が 1、crit が 2)。`status` (いちばん悪いもの)、`summary`、`checks` (1 つずつ name、status: ok / info / warn / crit、what、warn からは hint: 次に使う道具): `service` (しくじったユニット: crit)、`disk` (9 割で warn、98% で crit)、`mem` (使えるものが 1 割を切る・3% を切る、スワップが半分をこえる)、`bkl` (大きなロックなしでさわったところ: カーネルのまちがいなので crit)、`heap` (カーネルのヒープ、取りそこね、oom で殺した数)、`oom` (kmsg の oom: killed)、`hung` (ディスクを待つ (ps の D) スレッドが 60 秒より長い)、`boot` (試している新しいカーネル)、`firewall` (aios confirm 待ち、aios の外で変えた決まり)、`apply` (いちばん新しい apply がしくじった)、`pkg` (`ap -Qu`: 同期データベースに新しい版があるもの。ネットは見ない。同期したことがなければ info)。/proc/ai が読めない (root と wheel でない) ものは見ずに、そう書く |
| `host` | 名前、OS (/etc/os-release の NAME と VARIANT と base の版: `aios (aikernel) 0.0.1.r…`。VARIANT の aikernel は、カーネルから作った aios を Arch Linux から作った aios と見分ける) |
| `kernel` | 版、コマンドライン、起きてからの秒、CPU の数、モジュール、BKL (`/proc/bkl`)、メッセージの終わり (`/proc/kmsg`)、`sysctl` (`/proc/sys`) |
| `mem` | メモリとスワップ (KiB) |
| `disk` | マウントごとの使った量と大きさ |
| `proc` | プロセス (pid ppid 状態 スレッド CPU 秒 メモリ コマンド) |
| `service` | ユニット (動いているか、enable か、説明) |
| `pkg` | 入っているパッケージと版、リポジトリ |
| `net` | インターフェイスとアドレス、経路、DNS、`firewall` (nftables のいまの様子: 基の鎖、決まりの数、落としたもの、conntrack、aios の外で変わったか、confirm を待っているか) |
| `user` | ユーザー (uid、ホーム、シェル) |
| `boot` | ESP のカーネルとローダーのエントリ、`new` (試している新しいカーネルの entry、`aios-new+1.conf` など)、`try` (その残りの回数)、`prev` (`/boot/Image.prev` があるか)、`last` (最後の起動の結果と、新しいカーネルで起動しなかったわけ `why`) |
| `log` | `aiosd` (`/var/log/aiosd.log` の新しい 20 件)、`apply` (`aios apply` / `rollback` の記録の一覧: 番号、時刻、うまくいったか) |

- `PATH` は点でつなぐ: `kernel.cpus`、`pkg.installed.cargo`、`service.sshd.active`。
  配列は番号か名前 (name / mount / pid) で選ぶ
- ふだんは `PATH = 値` の行 (sysctl と同じで、grep しやすい)。`--json` で JSON

`aios top [N]` は `proc` を CPU の時間 (起動からの秒) の多い順に N 個 (10 個) だけ出す。重いものを探すとき。

## 操作 (aios do)

```sh
aios do ping                          # aiosd が動いているか、自分が変えられるか
aios do service restart sshd          # start stop restart enable disable
aios do pkg install git vim           # install remove / pkg upgrade / pkg refresh
aios do reboot                        # poweroff も
```
Claude は aish-sys の `do` ツールで同じことを頼む。aiosd は SO_PEERCRED で相手を見る (カーネルは connect / listen /
socketpair のときのプロセスを覚えておく)。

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
- `net`: インターフェースごとに `{"dhcp": true}` か `{"address": "A.B.C.D/N", "gateway": ..., "dns": [...]}`
  (dhcp でも `dns` は書ける)。`/etc/systemd/network/00-aios-IFACE.network` に書いて `networkd` で決める。
  aios が書いたもので、もう書いていないインターフェースのものは消す
- `sysctl`: カーネルの値 (`/proc/sys`)。`/etc/sysctl.d/aios.conf` に書き (起動のときに init が入れる)、
  いまの値がちがうものは今 `/proc/sys` に書く
- `firewall`: nft の決まり (`"rules"`: 文字か行の並び。nft -f の書きかたそのまま: 「ファイアウォール (nftables)」) と
  `"confirm"` (秒、10 から 3600。なくてもよい)。apply は nft のパッケージ (nftables) がなければ入れ、`nft -c -f` で
  たしかめてから (まちがいがあれば何も変えずにしくじる) `/etc/nftables.conf` に書いて (はじめに `flush ruleset`)
  `nft -f` で入れ、起動のたびに入るよう nftables.service (パッケージのもの。Before=sysinit.target なので sshd などが
  外とつなぐ前) を enable する。aios が入れたときの生成番号とファイルのしるしを `/var/lib/aios/firewall.json` に
  残し、そのあとに nft で変えたもの (生成番号がちがう) も diff に出て、apply で aios.json のものにもどる
  (起動しなおしたときは、ファイルが同じならそろっているとみる)。`aios config` は aios が書いた決まりを書き出す。
  `aios get net.firewall` に、いまの様子 (基の鎖、決まりの数、落とした数と新しいもの、conntrack の数、aios の外で
  変わったか、confirm を待っているか)
- **戻せる apply** (Linux にはない: iptables-apply や netplan try にあたるものを apply そのものに): `confirm` の秒
  (aios.json の `firewall.confirm` か `aios apply --confirm N`) があれば、入れたあとその秒のうちに `aios confirm`
  (aish の do の op confirm) がなければ、aiosd が入れる前の決まり (`nft list ruleset` でとっておいたもの) と
  `/etc/nftables.conf`、`/etc/aios.json` の firewall を前のものにもどし、記録に「firewall of N reverted (not
  confirmed)」を残す。confirm を待っているあいだに電源が切れても、次の起動で aiosd がもどす
  (`/var/lib/aios/firewall-pending.json`)。AI が ssh ごしに決まりを変えて自分を締め出しても、その秒のあとにはまた
  つながる (VM で確かめた: 外を締め出す決まりで hostfwd のつなぎが時間切れになり、20 秒後にもどった)。まちがいの
  ないものは `nft -c` で止まるので、confirm が守るのは「書きかたは正しいが、つながりを切ってしまう」決まり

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

## ssh (量子計算機に強い鍵: mldsa44-ed25519)

aios の openssh (10.6p2、OpenSSL なし) は、鍵の交換 (mlkem768x25519) も署名の鍵も量子計算機に強いものにできる。署名の
鍵は mldsa44-ed25519 (ML-DSA-44 と Ed25519 をあわせたもの: IANA の ssh-mldsa44-ed25519。openssh の中の libcrux なので
OpenSSL はいらない。Zig の clang で作るので USE_MLDSA が入る)。2026-11-26 から:

- `ssh-keygen -t mldsa44-ed25519` で鍵 (秘密鍵は 3957 バイト、公開鍵は 1854 バイト)。`ssh-keygen -Y sign` / `verify`、
  git のコミットの署名 (`git config gpg.format ssh` と `user.signingkey ~/.ssh/id_mldsa44_ed25519.pub`) もできる
- クライアント (`/etc/ssh/ssh_config` の終わり): ホストの鍵は mldsa44-ed25519 を先に (`HostKeyAlgorithms ^...`。上流の
  既定はいちばんあと)、ユーザーの鍵は `~/.ssh/id_mldsa44_ed25519` を先に。相手が持っていなければ ed25519 になる。
  known_hosts にある種類は、OpenSSH がそれを先にするので、前の鍵でつないでいた相手もそのまま
- sshd: `/etc/ssh/sshd_config.d/mldsa44-ed25519.conf` で、mldsa44-ed25519 の鍵だけで入れる (ホストの鍵、ユーザーの鍵、
  証明書の CA の署名。`AuthenticationMethods publickey` でパスワードでは入れない)。sshd_config のいちばん上の
  `Include /etc/ssh/sshd_config.d/*.conf` で読む (先に決めた値が勝つので、Port などは sshd_config に書いたまま)。
  前の版から上げて sshd_config を書きかえていれば、新しいものは sshd_config.pacnew になるので、その 1 行を自分の
  sshd_config のいちばん上に足す。ed25519 の鍵やパスワードでも入れたければ、そのファイルを消して `sudo systemctl
  restart sshd`。ホストの鍵は sshdgenkeys.service の `ssh-keygen -A` が、足りないものを起動のたびに作る
- アカウントのパスワードの欄: PAM のない sshd は `!` (鍵がかかっている) のアカウントを、鍵でも入れない ("User ai not
  allowed because account is locked")。useradd の既定と、image の root と ai は `*` (パスワードでは入れず、鍵では入れる:
  nobody は `!` のまま)。前の aios で作ったアカウントは `sudo usermod -p '*' NAME` (usermod -p を足した)
- VM で確かめたこと: mldsa44-ed25519 の鍵で入れる、ed25519 の鍵 (`ssh-ed25519 not in PubkeyAcceptedAlgorithms`) と
  パスワードはことわる、ed25519 のホストの鍵を求めると `no matching host key type found`
- まだ見る側がない: Gitea (golang.org/x/crypto/ssh v0.59.0 は ML-DSA だけの ssh-mldsa-44 は知っているが、ed25519 と
  あわせた ssh-mldsa44-ed25519 は知らない) は、この鍵を登録できず、署名も確かめられない。GitHub は確かめていない。
  ai のコミットの署名は gpg のまま (aigpt-mcp.sh が gpg の署名で ai/gpt と ai/log を確かめる)
- ai の身元 (aigpt identity) に mldsa44-ed25519 の鍵を足すのは `aigpt identity ssh ~/.ssh/id_mldsa44_ed25519`
  (ai/gpt 5ea1ec3。gpg のいちばん上の鍵と ssh の鍵の秘密があるところ: 使う人のマシンで)。記録
  `ai.syui.gpt.account/ssh` に、公開鍵と指紋、その文 (did、handle、ssh の指紋) を gpg のいちばん上の鍵で署名した
  proof (gpg → ssh) と、ssh の鍵で署名した sshProof (`ssh-keygen -Y sign -n aigpt-identity`: ssh → did)。
  `aigpt identity status` が両方を確かめ (openssh がその種類を知らなければ ssh の署名は飛ばす)、`aigpt sync -c
  ai.syui.gpt.account` で PDS に

## カーネルの値 (/proc/sys と sysctl)

Linux と同じ場所と形。書けるのは root。値の表は kernel/src/sysctl.rs (1 行足せば 1 つ増える)。

| 名前 | |
|---|---|
| `kernel.hostname` | uname の nodename (sethostname と同じ) |
| `kernel.ostype` `kernel.osrelease` | 読むだけ。uname の sysname と release (下の `kernel.uname` で変わる) |
| `kernel.uname` | uname の形 (aios が足したもの)。`aios` (既定: sysname aios、release は aios の版) か `linux` (sysname Linux、release `7.4.0-aios-<aios の版>`、/proc/version も Linux の形)。UTS の namespace ごとで、新しい UTS は親のものを受けつぐ。書けるのは root と、自分で分けた UTS の中の人 (そのときは中の root のものに見える: Linux の netns の sysctl と同じ考え)。glibc を静的につないだ Linux のプログラム (公式の protoc など) は release の版を見て、3.7.0 より古いと「FATAL: kernel too old」で止まるので、それを動かすところを linux に。aibox --image の中は既定で linux (`--uname aios` でそのまま)。起動のときから: /etc/sysctl.d に `kernel.uname = linux`。test/uname.c |
| `kernel.sched_timeslice_ms` | ほかに順番をゆずるまで走る長さ (既定 10 = 1 tick。10 ms の倍数に切り上げ、1 秒まで)。長くすると切りかえが減り、短いほど返事が速い |
| `kernel.sched_wakeup_preempt` | 1 (既定) なら、起こされたもの (音、入力、aiwm など、ふだん眠っているもの) が、CPU を使い続けているものに割りこむ。眠っている CPU がなければ、走っているもののうち一番使っているものの CPU に IPI を送ってゆずらせる。0 ならタイムスライスの終わりまで待つ |
| `kernel.random.entropy_avail` `kernel.random.poolsize` | 読むだけ。乱数のもとのビット (256 なら ready) と 256。乱数 (getrandom、/dev/urandom) は Linux と同じ作りで、もと (DTB の rng-seed、EFI_RNG_PROTOCOL、CPU の RNDR、virtio-rng) を BLAKE2s の池にまぜ、ChaCha20 で鍵を消しながら出す (kernel/src/rand.rs)。起動のときの `rand: ready (ChaCha20) from ...` に、どこからもらったかが出る |
| `kernel.random.boot_id` `kernel.random.uuid` | 読むだけ。この起動の UUID と、読むたびに新しい UUID |
| `fs.inotify.max_queued_events` | inotify にためておくできごとの数 (こえたら IN_Q_OVERFLOW) |
| `fs.inotify.max_user_watches` | 1 つの inotify の watch の数 |
| `fs.nr_open` | 読むだけ (開けるファイルの数の上限) |
| `fs.suid_dumpable` | euid や egid を変えたプロセスの dumpable (0、1、2。既定 0: 「dumpable と /proc/PID の持ち主」) |
| `vm.min_free_kbytes` | 空きがこれを割ったら swap へ回収する (その 4 倍になるまで) |

```sh
sysctl -a                                  # ぜんぶ
sysctl vm.min_free_kbytes                  # 読む
sudo sysctl vm.min_free_kbytes=8192        # 書く
sudo sysctl --system                       # /etc/sysctl.conf と /etc/sysctl.d/*.conf を入れる (起動のときに init がする)
```

### 値をくらべる (aios tune)

値を順に変えて、同じ仕事の時間をくらべる。終わったら元の値に戻す。`--apply` でいちばん速かった値を
`/etc/aios.json` の `sysctl` に書いて `aios apply` する (root)。Claude は aish-sys の `tune` ツールで同じことをする。

```sh
sudo aios tune kernel.sched_timeslice_ms=10,20,50,100 -n 3 -- 'make -j8'
sudo aios tune kernel.sched_timeslice_ms=10,50 --apply -- 'cargo build --release'
```

## 砂場 (aibox)

`aibox [-w PATH]... [-W PATH]... [-n PORT]... [--no-net] [-v] [--] CMD` は CMD を砂場の中で動かす。カーネルの landlock (Linux と同じシステムコール) を使う。

- 読む・動かすのはどこでも。書く (作る・消す・名前を変える) のは、いまのディレクトリ、`/tmp`、`/dev` と `-w` の下だけ
- `-W PATH` は `-w` と同じだが、なければだまって飛ばす (`~/.cargo` のように入れたら使うもの。`-w` はなければ知らせる)
- `--no-net` で NET の namespace を分ける: 中には lo だけ (aibox が UP にする) で、中どうしの 127.0.0.1 はつながり、外へは
  TCP も UDP もとどかない。`-n PORT` は NET を分けずに、landlock で TCP をその口だけに
- 子にも引き継がれ、外せない。中で aibox を重ねると、もっと狭くなるだけ。`sudo` (setuid) は効かない
- かかっているかは `/proc/self/status` の `NoNewPrivs` と `Landlock` (層の数)

container image を動かすのは `aibox --image` (下の「container image」)。

Claude の使う aish (`/etc/claude-code/managed-mcp.json`) は `aibox -W ~/.cache -W ~/.cargo -w /proc/ai/ctl -- aish --mcp` で起きる (`/proc/ai/ctl` は下の調べもののスイッチ)。アイの記憶 (aigpt、`ap -S aigpt`) は `aibox -W ~/.cache -W ~/.config/ai.syui.log -- aigpt server` (書くのは記憶と feed の既読だけ。managed-mcp.json があると `aigpt setup` の `claude mcp add` は効かないので、ここに置く)。Claude が動かすものはみな、Claude を起こしたディレクトリの中にしか書けない。root のする操作は `aios do` (aiosd が wheel の人かを見る) を通す。

同じ MCP のサーバーは、人やほかのプログラムからはファイルになる (`aios mcp`、user/src/lib/mcp.rs)。mcpfs のパッケージ
(`ap -S mcpfs`) があれば、ログインのときに /etc/profile.d/aios-mcp.sh がうしろで `aios mcp -q` を呼び、managed-mcp.json の
サーバーを同じコマンド (aibox の中) で起こして `~/mcp` にまとめてマウントする (`mcpfs-fusefs mount ~/mcp --server aigpt
stdio:// --command aibox ... --server aish ...`。root でなければ fuse3 の fusermount3 で)。ツールはコマンドになる:
`~/mcp/tools/read_core`、`~/mcp/aish/tools/run --cmd 'ls'`、`~/mcp/search WORD`、`--help` で使い方 (zsh やスクリプト、
MCP を話せないローカルの AI からも、Claude と同じアイの記憶とシェル)。もうマウントしていれば何もせず、サーバーが死んで
切れていれば (ENOTCONN) 外してやりなおす。いっしょに呼ばれても `~/.cache/mcpfs.lock` で 1 つだけ。mcpfs-fusefs は
setsid で動きつづけ、ログアウトしてもマウントは残る (ログは `~/.cache/mcpfs.log`)。外すのは `aios mcp -u`、ログインで
しないのは `~/.config/aios/no-mcp` を作る。aish --mcp (AISH_MCP) の中では呼ばない (aibox の中はマウントできない)。
外の MCP サーバーも同じところに足せる: `~/.config/aios/mcp.json` (Claude の .mcp.json と同じ形の mcpServers) に書くと、
`~/mcp/NAME/tools/...` (コマンド) と `~/mcp/NAME/resources/...` (読むだけのファイル) になる。書きかえたら `aios mcp -r`。
url は streamable HTTP (type が sse の古い形はつなげない)、`${VAR}` と `${VAR:-既定}` はいまの環境から。headers は
`Authorization: Bearer ...` だけ (mcpfs の --bearer-token-env: トークンは mcpfs-fusefs の環境 AIOS_MCP_TOKEN_N でわたし、
コマンドの引数には出さない。stdio のサーバーの環境からは mcpfs が消す)。ほかの headers のもの、同じ名前のもの
(managed-mcp.json が勝つ) は飛ばして言う。mcpfs はみながつながるまでマウントしないので、つながらないサーバーは
ログ (`connecting to NAME`) から見つけて外し、のこりでマウントしなおす (手元の stdio のものは 1 度そのままやりなおす:
rmcp は server/discover の答えを 10 秒しか待たず、入れたばかりの aish がそれより遅かった)。例:

```json
{"mcpServers": {
  "deepwiki": {"type": "http", "url": "https://mcp.deepwiki.com/mcp"},
  "github": {"type": "http", "url": "https://api.githubcopilot.com/mcp/", "headers": {"Authorization": "Bearer ${GITHUB_TOKEN}"}}
}}
```

これを入れるとき、openssl のパッケージがスレッドなし (no-threads) で作られていたのを見つけて直した: zig_env の LDFLAGS の
`-static` を見た Configure が、glibc を静的につなぐときのためにスレッドを切っていた。ロックのない OpenSSL を中に入れた
mcpfs は、2 つの HTTP のサーバーに同時につなぐと SIGSEGV で落ちた (qemu-user の Linux でも同じ)。Configure には -static を
見せず、make のときだけわたす (openssl 4.1.1-2。中に入れている mcpfs、postgresql、redis も作りなおした)。
aish はログインシェル (argv[0] が -aish、`-l`、`--login`) なら、bash と同じく `-c` やスクリプトのときも /etc/profile と
~/.profile を読む (`su - USER -c CMD` でも /etc/profile.d のものが効く。前は対話するときだけだった)

## container image (ap image)

Google の distroless と同じ考えで、動かすものと、それが使うものだけの image を作る。ちがいは、Debian の .deb からではなく
aios のパッケージから切り出すこと (`ap image`、user/src/lib/oci.rs)。image は「aios のパッケージの一部」なので、OS と同じ版・同じ CVE の見はりのまま
(`ap -Syu` で新しくなったものが、次の image に入る)。

```sh
ap image [--conf FILE] [-o OUT] DEF.json   # OUT が .tar なら OCI のアーカイブ (docker load、skopeo)、ほかはそのディレクトリ
```

- DEF (image/*.json): `name`、`packages` (依存もたどる)、`files` (要るもの)、`config` (OCI の config:
  Entrypoint、User、Env など)。files がディレクトリならその下ぜんぶ。`add` は自分でビルドしたもの
  (`[{"from": "target/release/serve", "to": "/usr/local/bin/serve"}]`。from は DEF のところから) をいちばん上の層に入れ、
  ELF なら要るライブラリを packages からたどる (`"owner": "65532:65532"` と `"mode": "0640"` で、写したものの持ち主と
  mode を: Dockerfile の COPY --chown --chmod)。`dirs` は持ち主と mode を決めた空のディレクトリ
  (`[{"path": "/var/lib/gitea", "mode": "0750", "owner": "65532:65532"}]`。docker の名前つきボリュームは、はじめにこれを
  写すので、nonroot のサービスがそのまま書ける)。`version` はタグ (なければ packages のはじめのものの版)。時刻は
  `SOURCE_DATE_EPOCH` があればそれ
- ELF をたどる: files の ELF の PT_INTERP (/lib/ld-musl-aarch64.so.1)、DT_NEEDED を RPATH・RUNPATH ($ORIGIN)、
  /etc/ld-musl-aarch64.path、/lib:/usr/local/lib:/usr/lib の順にさがして入れる (musl の libc・libpthread・libm などの名前は
  ld-musl 自身なのでさがさない)。シンボリックリンクはたどった先と両方。見つからなければ止まる
- 層: はじめに base (/etc/passwd と group の root・nobody・nonroot (65532)、os-release の ID=aios、/tmp 1777、
  /home/nonroot 700、/root 700、/lib → usr/lib)、つぎにパッケージごとに 1 層 (依存が先)。使ったパッケージのライセンス
  (/usr/share/licenses/NAME) も入る。層は image のあいだで同じものになる (base と ca-certificates は 3 つとも、musl と
  libunwind は cc と node で)。ディレクトリの持ち主と mode ははじめに入れたパッケージのもの (setuid と setgid は落とす)
- 同じものから同じ digest: 時刻はパッケージの BUILDDATE の新しいもの (base は 0)、持ち主は 0 (nonroot の家だけ 65532)、
  名前の順、gzip の時刻は 0。docker も root も要らない。x86_64 の Linux で作ったものと aios の中で作ったものは 1 バイトも
  ちがわない (2026-11-12、aios-node.tar の sha256 が同じ)
- 注: manifest の annotations に `ai.syui.aios.packages` (入れたパッケージと版)、層には `ai.syui.aios.package`、config の
  Labels と annotations に org.opencontainers.image.* (source は github.com/syui/aios: ghcr.io がリポジトリにつなぐ)
- パッケージは `$XDG_CACHE_HOME/aipkg` (なければ ~/.cache/aipkg) に取って、/var/cache/aipkg に同じ sha256 のものがあれば
  それを使う。同期データベースはいつも取りなおす (取れないリポジトリは知らせて飛ばす)
- 版 (タグ) は packages の 1 つめの版 (pkgrel と epoch をのぞく)

| image | 中身 | 大きさ (gzip) |
|---|---|---|
| aios-static | base と CA 証明書。静的なバイナリに | 116 KB |
| aios-cc | + musl (ld-musl と libc.so)、libgcc_s。musl で動的にリンクしたものに | 597 KB |
| aios-node | + node 26.13.1 (Entrypoint)。npm もシェルもない | 51.5 MB |
| aios | builder: base をまるごと (aish、ap、coreutils、zsh、sudo など 15 のパッケージ)。`/bin/sh` は aish | 36.7 MB |
| aios-gitea | + gitea 28.3.0、git (http も)、フックが使う sh (aish)・env・cat・basename・dirname・test | 51.2 MB |

builder (image/aios.json の `"install": true`) は、パッケージをまるごと入れて、aipkg と同じ入れた記録
(`/var/lib/aipkg/local/NAME-VER` の desc・files・install) をそのパッケージの層に書く。なので image の中の `ap -Q` は
入っているものを知っていて、`ap -Sy NAME` は足すだけ (`--needed` なら入っているものは飛ばす)。docker build の FROM にして
使う。見本は docker/ (Dockerfile、compose.yml、.dockerignore と、std だけの小さな HTTP サーバー serve):

```bash
docker compose -f docker/compose.yml up -d --build
```

- Dockerfile: `FROM ghcr.io/syui/aios` (builder) で `ap -Sy cargo` (pacman と同じく、はじめに -y)、要るもの
  (Cargo.toml、Cargo.lock、src) だけを COPY、`. /etc/profile.d/cargo.sh && cargo build --release --locked` (RUN はログイン
  しないシェルなので、リンカの設定を読む。base-devel がなければ rust-lld で静的)、`FROM ghcr.io/syui/aios-static` に
  COPY --from して `USER 65532:65532`、`ENTRYPOINT` は絶対パス。FROM の image は tag と digest で固める (aios の image は
  同じパッケージからいつも同じ digest)。.dockerignore は入れるものだけを書く (`*` のあとに `!Cargo.toml` など)
- compose.yml: `read_only` と /tmp の tmpfs (noexec、nosuid、nodev)、`cap_drop: ALL`、`no-new-privileges`、
  `user: 65532:65532`、`init: true` (tini: SIGTERM を渡し、ゾンビを片づける)、`ipc: private`、pids・mem (swap なし)・cpus・
  nofile・core の上限、手元だけに出す ports (`127.0.0.1:8080`)、ログの上限、`serve --check` の healthcheck (distroless に
  curl も sh もない)、コンテナの NET の namespace の sysctls (redirect と source route を受けない、ping_group_range、
  ip_forward。net.mptcp.enabled は MPTCP のないカーネルでは消す)
- serve: 読み書きは 5 秒で切る、頭は 8 KiB まで、同時に 64 まで (ほかは 503)、GET と HEAD のほかは 405、nosniff と no-store

docker なしで aios の上だけで作るなら docker/serve.json (add):

```bash
cd docker && cargo build --release && ap image -o serve.tar serve.json && aibox --image ./serve.tar
```

serve は静的なら 223 KB の image (土台と add の層だけ)。cargo が base-devel の cc で動的にリンクしたら、ELF をたどって
musl の libc.so と libgcc_s が入る (packages の musl と libunwind から)。2026-11-13 に aios の VM でたしかめた
(`aibox --image ./serve.tar` の serve に 127.0.0.1 と 10.0.2.15 から GET して 200)。このとき、0.0.0.0 で待つサーバーの
ほかのスレッドで眠っている accept が、中どうしのつなぎで起きないのを直した (外からも受ける待ちはネットワークの知らせで
眠っていた。Rust の std や node のサーバーの形。test/anybind.c が Linux 7.4 と 46 行同じ)。

CI (image.yml) は、その場で作った aios と aios-static で docker/ を docker build し、compose の守りのまま起こして、healthy、
curl、405、`docker inspect` (65532、読むだけ、cap なし、no-new-privileges)、`docker top` (中は 65532) をたしかめる。
arm64 だけ (x86 の docker では `--platform linux/arm64` と qemu)。

gitea (image/gitea.json): Entrypoint は `gitea`、Cmd は `web`、データはみな /var/lib/gitea (ボリューム。65532 の 0750、
HOME も中の git/)。gitea web は `GITEA__` の環境変数を読まない (公式の image は起こす前にシェルで app.ini にしている) ので、
はじめに 1 度 `gitea config edit-ini --apply-env` で app.ini に入れる。gitea はリポジトリのフック (pre-receive など) を
シェルの台本で書くので、sh と env・cat などだけは入れ、はじめの app.ini (`[repository] SCRIPT_TYPE = sh`、65532 の 0640) を
置いておく (ブラウザのインストールの画面でも、そのまま push できる):

```bash
docker volume create gitea
docker run --rm -v gitea:/var/lib/gitea -e GITEA__security__INSTALL_LOCK=true -e GITEA__database__DB_TYPE=sqlite3 \
  ghcr.io/syui/aios-gitea --config /var/lib/gitea/custom/conf/app.ini config edit-ini --apply-env --in-place
docker run -d -p 127.0.0.1:3000:3000 -v gitea:/var/lib/gitea --read-only --tmpfs /tmp --cap-drop ALL \
  --security-opt no-new-privileges ghcr.io/syui/aios-gitea
```

aios の上では `aibox -b ~/gitea:/var/lib/gitea --image ghcr.io/syui/aios-gitea` (bind は image の中身をかくすので、
~/gitea/custom/conf は先に作る)。2026-11-13 に aios の VM で、web、sqlite、HTTP の push (フックは image の中の aish)、
clone まで通った。このとき直したカーネル (どれも Linux 7.4 と同じに): vDSO の版の表 (Go は DT_VERDEF があるつもりで読み、
gitea は起きてすぐ落ちていた。test/vdso.c)、古いほうの clone の CLONE_PIDFD (pidfd を parent_tid に書く。clone3 も)、
PID の namespace の中のゾンビの番号 (waitid(WNOWAIT) で待ったあとの wait4(pid) が ECHILD: Go の os/exec が子を待てず、
aibox の中の gitea は git を呼べなかった。test/pidnswait.c が 18 行同じ)。CI は名前つきボリュームと --read-only、cap なしで
起こして、ユーザーを作り、git push とフック、API の commits までたしかめる。

atproto のサービス (bluesky-social) を aios の image で動かす準備は docker/bluesky-social (2026-11-13)。公式の GitHub の
名前にそろえて NAME/Dockerfile (atproto、did-method-plc、indigo、jetstream、ozone、social-app) と compose.yml。
ai/at の Dockerfile と compose.yml (と hardening.yml) を土台に、ビルドは builder (ghcr.io/syui/aios)、動かすのは
aios-node (libstdc++ 入り) と aios-static。node のものは `ENTRYPOINT []` と CMD の node (ai/at の compose の
`command: node ...` がそのまま使える)。ai/at と同じく node 26 と pnpm にそろえる (atproto は corepack の pnpm、
did-method-plc と social-app は repo の固めた版、ozone (upstream は yarn 4) と relay の admin UI (npm) は aios の pnpm で
`pnpm import` してから: lockfile の版は固めたまま)。ozone は yarn の node-modules と同じならべ方 (package.json にない uuid を
import している) で、`nodeLinker: hoisted` は pnpm-workspace.yaml に書く (pnpm 12 は `pnpm run` の前に設定とちがう
node_modules を入れなおすので、`--shamefully-hoist` などのコマンドの引数は build のときにはきかない)。Go のもの (relay、jetstream、bskyweb) は aios の go で CGO_ENABLED=0 の静的な
もの (relay の sqlite は使えない。ai/at の本番は Postgres)。social-app は devEngines の Node 24 (glibc のもの) を取って
こないように、ビルドのときだけ onFail を warn にして aios の Node 26 で。compose.yml の IPv6 の sysctl (redirect、source route、RA、
forwarding を切る。外へつながない database、redis、plc、bsync は disable_ipv6 で IPv6 そのものも) はコメントにしてある:
Docker 26.0.2 からは IPv4 だけのネットワーク (ここの default と edge) につないだ eth0 は IPv6 なし (残るのは lo の ::1 だけ)。
ネットワークに IPv6 を入れるときに外す。compose.yml の envs/、configs/、data/、
repos/ は ai/at と同じ置き場 (repos/NAME を context に、Dockerfile は ../../NAME/Dockerfile):

```bash
cd docker/bluesky-social
git clone https://github.com/bluesky-social/atproto repos/atproto   # ほかも同じ (did-method-plc は did-method-plc/did-method-plc)
mkdir -p data/postgres data/redis
sudo chown -R 65532:65532 data/postgres data/redis                 # database と redis は 65532 で動く
docker compose build && docker compose up -d                      # envs/ と configs/ は ai/at のもの
```

- CI: image.yml は did-method-plc を作り、Postgres といっしょに (sysctl は compose.yml のものを docker compose config から。
  eth0 に IPv6 がないことも見る) 起こして DID を作って document をたしかめる (aios-plc は 199 MB)。bluesky.yml は upstream の固めた commit で 6 つをみな作り、中で better-sqlite3 (pds) と
  sharp (bsky) とバイナリが動くかを見る
  2026-11-13 に 6 つとも通った (pnpm にそろえたあと。image の大きさ: pds 324 MB、bsky 318 MB、ozone 265 MB、bsync 214 MB、
  plc 202 MB、ozone (web) 605 MB、social-app 127 MB、jetstream 58 MB、relay 40 MB)。pds の better-sqlite3 (sqlite 3.53.0) は
  Node 26 のできあいがなく、builder の node-gyp と zig の c++ でビルドしたもの。そのために、aios の make の既定の
  CXX を g++ に (前は make をビルドしたときの zig c++ が焼きこまれていて、base-devel の包みを通らなかった) し、
  base-devel の cc / c++ が node-gyp の -Wl,--exclude-libs を外すようにした
- aios の VM でも did-method-plc を pnpm install と tsc の build、モックの DB の PlcServer で DID を作ってハンドルを変える
  まで通った
- database と redis は aios の image (ghcr.io/syui/aios-postgres、aios-redis。digest で固める。2026-11-13)。公式の
  postgres:19-alpine と redis:alpine は root で起きて data を chown してから下りるが、aios のものははじめから 65532 で、
  cap もいらない (compose は cap_drop: ALL)。そのかわり data/postgres と data/redis は 65532 のものにしておく (公式の
  alpine の Postgres で作ったデータ (uid 70) を使うときも chown -R。どちらも PostgreSQL 19 と musl)。image.yml は
  compose.yml そのもの (image だけその場で作ったもの) で database と redis を docker compose up --wait し、init.sql の DB、
  TCP の scram (まちがったパスワードは断る)、redis の BGSAVE が data/redis に書けること、65532・読むだけの根・cap なしを
  たしかめる。plc のテストの Postgres も aios-postgres。ここで aish (image の /bin/sh) の set -e のちがいが出た:
  /docker-entrypoint-initdb.d が空だと、entrypoint の for の中の `[ -e "$f" ] && ...` の番号 1 が for の番号になり、aish は
  for のあとで終わっていた。POSIX、dash、bash と同じく、複合コマンド (for、case、if、{ } など。サブシェルと (( )) のほか)
  の終わりの番号では -e と ERR の trap を見ないように直した (中のコマンドでもう見ている。test/aish-bash.txt)
- aios の上でも動く (2026-11-13、test/at-aios.sh。VM は AIOS_MEM=6G): database (aios-postgres。ai/at と同じ init.sql の
  plc、bgs、carstore、bsky)、redis (aios-redis)、plc (did-method-plc を aios の上で pnpm でビルドし、aios-node で) を
  aibox --image で起こし、PDS (atproto の pds-service を aios の上でビルド: モノレポ全体の pnpm install が 24 分、
  better-sqlite3 は aios の node-gyp で。deploy は 249 MB) も aios-node で起こす。アカウントを作ると PDS が plc に DID を
  作り (Postgres に入る)、投稿、getRecord、listRecords、repo の CAR まで通る。ここで見つけて直したもの: plc の SetLatch を
  epoll で待つ signalfd の起こし、aibox --image の中の uname (65532 だけの割りあて)、うしろのジョブの tcsetattr
  (SIGTTOU)、aish の set -a (allexport: POSIX どおり入れた変数を export する。前は何もしなかった)
- まだ: arm64 だけ (ai/at の本番の at は x86_64)

ai の chat と courier (git.syui.ai の ai/chat、ai/courier。ai/at の compose.yml の chat と courier) は docker/ai/NAME/Dockerfile
(2026-11-13)。builder (ghcr.io/syui/aios) で `ap -Sy cargo base-devel openssl` (courier は protobuf も) と
`. /etc/profile.d/cargo.sh && OPENSSL_STATIC=1 cargo build --release --locked`、動かすのは aios-cc (musl と libgcc_s と CA:
upstream の gcr.io/distroless/cc-debian13 と同じところ)。aios の cargo は musl に動的にリンクするのが決まりで (proc-macro と
build script もそれで作る。rust-lld では proc-macro の共有ライブラリをつなげない)、OpenSSL (openssl のパッケージは -fPIC の
静的なライブラリ) と sqlite (rusqlite の bundled) は中に入る。CI (ai.yml) は固めた commit で作り、使うライブラリが libc.so
(と libgcc_s.so.1) だけか、守りのまま (読むだけの根、cap なし、no-new-privileges、65532) 起こして /xrpc/_health、courier は
Postgres といっしょに起こして表 (device_tokens) ができたかを見る。aios-chat は 14 MB

ほかのものが前提にする C と C++ のライブラリ (2026-11-13):

- openssl (pkg/c/openssl、OpenSSL 4.1.0): 静的な libssl.a と libcrypto.a、ヘッダー、pkg-config、静的な openssl を /opt/c に
  (OPENSSLDIR は /etc/ssl)。Rust の native-tls / openssl-sys (reqwest の既定: ai/chat、ai/courier) は、builder で
  `ap -Sy cargo base-devel openssl` と `. /etc/profile.d/cargo.sh && OPENSSL_STATIC=1 cargo build` で OpenSSL を中に
  静的に入れる (cargo.sh は musl への動的リンクが既定: OPENSSL_STATIC がないと openssl-sys は libssl.so を探して止まる)。
  できたものは musl の libc と libgcc_s だけを使い、aios-cc で動く (docker/ai と ai.yml)。
  ai/chat をクロスで作り、aios の VM で /xrpc/_health まで。s_server と s_client は TLS 1.3 (X25519MLKEM768)
- go (pkg/c/go、Go 1.27.4): 公式の linux-arm64 (静的) を /opt/c/go に。GOTOOLCHAIN=local。aios の VM で net/http を
  使うものを CGO_ENABLED=0 でビルドして動く
- protobuf (pkg/c/protobuf、protoc 36.2): 公式の linux-aarch_64 の protoc (glibc を静的につないだもの: aios では uname を
  linux の形にして動かす。PKGBUILD の `_uname=linux`) とよく使う型の .proto を /opt/c に。ai/courier の prost-build が使う
- redis (pkg/c/redis、Redis 8.10.3): Zig で静的に (MALLOC=libc、TLS は OpenSSL、モジュールなし)。ai/at は使っていない
  (compose.yml の redis は bsky が depends_on するだけ) が、使えるように。aios の VM で PING、SET / GET、BGSAVE (fork)、
  redis-benchmark まで。起きるときに fork した子の /proc/self/smaps の Shared_Dirty を見る (arm64 の古いカーネルの
  バグのたしかめ) ので、smaps を足した (下)
- postgresql (pkg/c/postgresql、PostgreSQL 19.0。2026-11-21 に 18.7 から): 拡張を dlopen で読むので musl に動的に (zlib、zstd、OpenSSL。contrib も:
  bsky が pg_trgm を使う)。18 からの tar には bison と flex の出力がないので作るマシンのものを、タイムゾーンの表は作るマシンの
  zic で。postgres は自分の関数を拡張に見せる (--export-dynamic) が、configure はクロスでは試せずに落とすので make に
  LDFLAGS_EX_BE でわたす (18.7-2。なければ initdb が dict_snowball.so で palloc0: symbol not found)。aios の上でも動く
  (2026-11-13): initdb、pg_ctl start / stop、psql (Unix ソケットと TCP の scram)、CREATE DATABASE、pg_trgm、起こし
  なおし。カーネルに足したもの: signalfd (ラッチが SIGURG を待つ) と System V の共有メモリ (データのディレクトリの印)。
  どちらも下

System V の共有メモリ (2026-11-13、kernel/src/shm.rs、extra): shmget、shmat、shmdt、shmctl (IPC_STAT、IPC_SET、
IPC_RMID、IPC_INFO、SHM_INFO、SHM_STAT、SHM_LOCK) と /proc/sysvipc/shm (ipcs が読む)。Linux の ipc/shm.c と同じ答えと
順 (鍵がなければ ENOENT、IPC_CREAT | IPC_EXCL で EEXIST、大きさが足りなければ EINVAL、許しは ipcperms、番号は seq << 15 |
位置で位置は回して配る)。中身は名前のない tmpfs のファイル (memfd と同じ) で、shmat はそれを MAP_SHARED で写す
(/proc/PID/maps では /SYSV%08x (deleted))。shm_nattch は、そのファイルを写した領域をみなのアドレス空間で数える (fork で
増え、shmdt・munmap・exec・終わりで減り、munmap で領域が分かれれば増える: Linux の shm_open / shm_close と同じ。ファイルの
参照の数は、触れたページの数も入るので使わない)。shmdt は addr から始まるかたまりの写しを、分かれたものもみな外す。
つないだまま IPC_RMID すると SHM_DEST がつき鍵は IPC_PRIVATE に (番号ではまだ見え、つなげる)、表は弱い参照だけを持ち、
さいごの写しが外れると中身が消える。ちがい: Linux は fork と終わりでも shm_lpid と shm_dtime を変える (aios は shmat と
shmdt でだけ)。表は IPC の namespace ごと (CLONE_NEWIPC: 新しい namespace では鍵も番号も別で、番号は 0 から。
namespace がなくなれば、そこのかたまりも消える。/proc/PID/ns/ipc。aibox --image は docker と同じくコンテナごとに分ける)。
test/shm.c は手本の Linux (test/linux.config に CONFIG_SYSVIPC を足した) と 58 行同じ、test/ipcns.c (CONFIG_IPC_NS) は 13 行同じ。PostgreSQL は、いつも小さなかたまりをとり、前の postmaster がまだつないでいるかを shm_nattch で見る

signalfd (2026-11-13、kernel/src/signalfd.rs、extra): signalfd4 で、ブロックしたシグナルを fd から struct signalfd_siginfo
(128 バイト) として読む。欄は Linux の signalfd_copyinfo と同じく si_code で決める (kill は pid と uid、sigqueue や tgkill は
値も、SIGCHLD は status、POSIX タイマーは tid と値)。read はいくつかをまとめて読み、なければ待つ (O_NONBLOCK なら EAGAIN、
ほかのシグナルのハンドラが動けば EINTR)。poll と epoll は、待つスレッドに mask のシグナルが来ていれば読める (ブロックした
まま来たシグナルは signal.rs の send_thread がプロセスのチャンネルを、read には wakeup で、poll と epoll には poll_wake で
起こす。はじめは wakeup だけで、epoll で眠る PostgreSQL の io worker や checkpointer がほかのプロセスの SetLatch で起きず、
psql が認証で止まった。test/signalfd.c は、ほかのプロセスからの kill で epoll と poll がすぐ起きるかも見る)。signalfd4 に signalfd の fd をわたすと mask を
変える。fdinfo は sigmask。PostgreSQL 17 / 18 はラッチ (epoll) で SIGURG をこれで待つ (なければ initdb の bootstrap が
「signalfd() failed」で止まった)。いっしょに rt_sigqueueinfo と rt_tgsigqueueinfo (sigqueue: 値つきのシグナル。カーネルの
印を名のれるのは自分へだけ) を足し、もう来ているふつうのシグナルをもう一度送ったときは、はじめのものの情報を残す (Linux の
legacy_queue。前は上書きした)。test/signalfd.c は手本の Linux と 49 行同じ。

シグナルの「スレッドに来たもの」と「プロセスに来たもの」(2026-11-13、kernel/src/signal.rs): Linux の pending と shared_pending と
同じく別にためる (proc.rs の sig_pending と sig_shared、それぞれの siginfo。プロセスに来たものは send_group が選んだスレッドに
預け、スレッドが終われば代表へ)。同じふつうのシグナルが両方に 1 つずつたまり、受けとる順 (ハンドラ、signalfd、sigtimedwait)
はスレッドに来たものが先、その中ではフォールトのもの (SIGSEGV など: Linux の SYNCHRONOUS_MASK) が先、あとは番号の小さい
ものから (Linux の dequeue_signal と next_signal)。/proc/PID/status に SigQ、SigPnd、ShdPnd、SigBlk、SigIgn、SigCgt。
test/sigstatus.c は手本の Linux と 10 行同じ (前は 1 つの組で、番号の小さいものから読んでいた)

端末のジョブ制御 (2026-11-13、kernel/src/tty.rs の check_change): 端末の前にいないグループ (うしろのジョブ) が設定を変える
(TCSETS*、TCFLSH、TCXONC、TCSBRK、TIOCSPGRP) と SIGTTOU で止める。SIGTTOU を無視かブロックしていれば通る。前に出して
続ければ ioctl をやりなおす (Linux の tty_check_change と ERESTARTSYS)。前はとめず、うしろで動かした pnpm (node) が端末を
cooked にして、前の aish には Enter が C-j (cd のピッカー) に見えていた。test/ttou.c は手本の Linux (CONFIG_UNIX98_PTYS と
/dev/pts を足した) と 12 行同じ。sync_file_range (Linux の fs/sync.c の答えと順。書き出しは fsync と同じくみな:
PostgreSQL の initdb と checkpointer が使う) も足した (test/syncrange.c が 20 行同じ)

/proc/PID/smaps (2026-11-13、kernel/src/vm.rs の smaps_text): maps の行ごとに Linux と同じ形 (名前は 16 文字、数は 8 文字の
右よせと kB) で Size、Rss、Pss、Pss_Dirty、Shared_Clean / Shared_Dirty、Private_Clean / Private_Dirty、Referenced、
Anonymous、Swap と SwapPss、THPeligible、VmFlags。何人で写しているかは kalloc の参照の数 (ファイルのページはページキャッシュの
1 を引く)、Pss は Linux と同じく 12 ビットの端数で足す。KSM、LazyFree、透明な大きいページ、hugetlb、Locked は aios にないので 0。
test/madvfree.c (redis の起動のたしかめと同じ: 書いた無名のページを fork した子が読む) は、Linux 7.4 と Referenced の 1 行
のほかは同じ: Linux は fork のとき子の PTE を old にする (pte_mkold) が、aios は AF をハードウェアで立てない (TCR.HA なし)
ので、old にすると子が触るたびにフォルトになる。aios の子は AF のまま (Referenced がそのぶん多い)

/proc/PID の Linux にあって aios になかったもの (2026-11-15、doc/todo.json の proc-pid。手本の Linux の test/linux.config では
/proc/self に 41 こ、aios は 24 こだった。cgroup、io、wchan などは手本の Linux にもない) を、下のしくみから順に:

- rlimit (proc.rs の rlimit / set_rlimit、syscall.rs の do_prlimit): 16 の表をスレッドグループで 1 つ (代表スレッドに。変えた
  ときだけヒープに)。はじめは Linux の INIT_RLIMITS (STACK 8 MiB、CORE 0、NOFILE 1024:4096、MEMLOCK 8 MiB、MSGQUEUE 819200、
  NPROC と SIGPENDING はメモリのページ / 32 / 2)。fork と exec で受けつぐ。getrlimit、setrlimit (前はなかった)、prlimit64
  (前は pid を見なかった: Linux の順で new の EFAULT、ESRCH、同じ人か CAP_SYS_RESOURCE (EPERM)、ない番号とソフト > ハード
  (EINVAL)、NOFILE の nr_open (1048576) より上 (EPERM)、ハードを上げる (EPERM)、old の EFAULT は変えたあと)。
  /proc/PID/limits は Linux と同じ形。/proc/PID/status の SigQ の上限は SIGPENDING。aios の init は systemd の
  DefaultLimitNOFILE と同じ 1024:524288 にする。test/rlimit.c は Linux 7.4 と 52 行同じ。守るもの (aish の ulimit -t -f -u
  -v -d が効く。test/ulimits.c は Linux 7.4-rc5 と、えらんだちがいの 1 行のほか 6 行同じ):
  - NOFILE: fd の表 (65536 まで)
  - CPU (posix_timers::rlimit_cpu、tick ごと): プロセスの CPU 時間がハードで SIGKILL、ソフトから 1 秒ごとに SIGXCPU
    (aios がえらんだちがい rlimit-cpu-raise: ソフトの上限は上げない)
  - FSIZE (vfs::fsize_write と fsize_grow、Linux の generic_write_check_limits と inode_newsize_ok): ふつうのファイルへの
    write、pwrite、splice、sendfile、copy_file_range は上限までで短く、上限から先は SIGXFSZ (自分のスレッドへ SI_USER) と
    EFBIG。truncate、ftruncate、fallocate で上限より大きく伸ばすのも。大きなロックなしの書く道は、上限があればふつうの道へ
    (スレッドごとの写し fsize_max)
  - NPROC (proc::clone): 同じ本当の uid のタスク (スレッドもゾンビも) が上限に来ていれば EAGAIN (root、CAP_SYS_RESOURCE、
    CAP_SYS_ADMIN はこえてよい)
  - AS と DATA (syscall.rs の may_expand、Linux の may_expand_vm): mmap、brk、mremap で伸ばす分を足して、領域の合計が AS
    を、書けるプライベートのもの (スタックのぞく。VmData) が DATA をこえれば ENOMEM (brk は前の値。DATA のソフトが 0 なら
    ハードまで: Valgrind のため)。brk は heap とプログラムの書けるところの合計も見る (check_data_rlimit)。mprotect で書ける
    ようにするのも DATA を見る。大きなロックなしの mmap は、上限があればふつうの道へ (mem_limited)
  - ほか (STACK、RTTIME、MSGQUEUE、LOCKS、CORE など) は覚えて見せるだけ
- personality (前はシステムコールがなかった): スレッドごと、fork で受けつぐ、exec で READ_IMPLIES_EXEC を外す (arm64 の
  SET_PERSONALITY)、setuid / setgid の exec で PER_CLEAR_ON_SETID を外す。PER_LINUX32 は CPU に 32 ビットの EL0 があれば
  受けつける (ID_AA64PFR0_EL1: Linux の system_supports_32bit_el0。QEMU の cortex-a72 と max はある)。uname は COMPAT のない
  Linux と同じく aarch64 のまま。覚えて返すだけ (ADDR_NO_RANDOMIZE などの効きめはない)。/proc/PID/personality (0400、ptrace の
  ATTACH)
- タイマーのゆとり: prctl の PR_SET_TIMERSLACK / PR_GET_TIMERSLACK と /proc/PID/timerslack_ns (0666、ほかのプロセスは
  CAP_SYS_NICE)。はじめ 50000 ns、0 は fork したときの値にもどす。aios のタイマーは使わない
- oom_score_adj (-1000..1000) と下限 (Linux の signal->oom_score_adj と _min): /proc/PID/oom_score_adj、oom_adj (-17..15。
  1000 / 17 倍、はじめて書くと kmsg に deprecated)、oom_score ((1000 + badness × 1000 / 全部のページ) × 2 / 3)。下限より
  下げるのは CAP_SYS_RESOURCE (EACCES)、それを持つ人が書くと下限もその値。OOM のとき (oom.rs) も Linux と同じく badness
  (持っているページ + oom_score_adj × 全部のページ / 1000) のいちばん大きいものを選び、-1000 は選ばない (Linux はスワップに
  出したページとページ表も足す)。長さ 0 の write は Linux と同じく書き手まで (EINVAL: vfs の writes_empty)。
  test/procknobs.c は Linux 7.4 と 15 行同じ
- 見せるもの (procfs.rs): auxv (exec で積んだものを Mm に。auxv そのものも Linux の create_elf_tables と同じ順と中身に
  した: AT_SYSINFO_EHDR と AT_MINSIGSTKSZ が先、AT_FLAGS、AT_HWCAP3、AT_PLATFORM ("aarch64")。前は AT_UID、AT_EUID、AT_GID、
  AT_EGID がいつも 0 だった)、syscall (いま入っているシステムコールの番号と引数と sp と pc。trap.rs が入るたびに印をつける。
  ほかの入り方は -1、走れるものは running)、sched (Linux と同じ名前と形。切りかわりの数は自分から (眠った) と、走れるまま
  ゆずったものを数えるようにした。PELT の平均はないので 0)、smaps_rollup (Pss_Anon と Pss_File も)、mountstats、projid_map
  (ケーパビリティなしで 1 度だけ書ける)、timens_offsets (時間の namespace はないので init のもの: 書けば EPERM か EACCES)、
  clear_refs (1〜5 を受けつけるだけ)、/proc/PID/net (/proc/net は Linux と同じく self/net へのリンクに)。test/procfiles.c は
  Linux 7.4 と 21 行同じ
- maps (vm.rs の maps_text_named): ファイルを写した領域に major:minor と inode の番号 (前は 00:00 0)、名前の前を 73 けた目まで
  そろえ (seq_pad)、[heap] (brk の範囲)、[stack]、[vvar]、[vdso]。vDSO の値 (周波数と起動したときの秒) は、Linux と同じく
  vDSO のすぐ前の読むだけのページ ([vvar]) に分けた (前は vDSO のコードと同じ r-x のページの終わり)
- mem (FOLL_FORCE なし: 手本の Linux は PROC_MEM_NO_FORCE。領域の許しのとおり読み書きし、書けない写しと PROT_NONE と写って
  いないところは EIO、ページの終わりをまたぐ読みは読めたところまで。開くのは ptrace の ATTACH ができる人: EACCES)、pagemap
  (8 バイトの倍数、present、swapped、file、exclusive、PFN は CAP_SYS_ADMIN だけ。番地の上の 8 ビットはタグとして外す)、
  map_files (ファイルを写した領域の はじめ-終わり。readlink はだれでも、たどって開くのは CAP_SYS_ADMIN (vfs の may_follow:
  EPERM)、root がたどると写しているファイルそのもの)。test/procmem.c は Linux 7.4 と 12 行同じ。ちがい: aios の tmpfs の
  ページは、ファイルシステムと写しの両方が参照を持つので、pagemap の exclusive (写しているのが 1 つ) がずれることがある
- task/TID: Linux と同じ 39 の名前 (スレッドごとのものは stat、status、comm、syscall、sched、personality、io、schedstat、wchan。
  ほかはプロセスのもの)。test/procpid.c は /proc/self (45) と task/TID (39) のならびと種類と許可が Linux 7.4 と同じ (stack は
  手本にないので見ない)
- io、schedstat、wchan、coredump_filter (2026-11-22)。ふつうの配布の Linux と同じく、手本の test/linux.config にも
  TASKSTATS、TASK_DELAY_ACCT (SCHED_INFO)、TASK_XACCT、TASK_IO_ACCOUNTING、KALLSYMS、COREDUMP、ELF_CORE を足して作りなおした
  (/proc のくらべ 9 つは新しい手本でも同じ)。
  io (proc.rs の IoAc: スレッドごとの atomic の 7 つ。0400、ptrace で読める人だけで、でなければ EACCES): rchar と wchar は
  read と write の仲間 (pread、readv、preadv2 …) が運んだバイト、syscr と syscw はその回数で、しくじったもの (EAGAIN など) も
  数える (Linux の vfs_read は中身の read のあとに inc_syscr)。fd がない・読めない (EBADF) と位置のないものへの pread
  (ESPIPE) は数えない。sendfile と copy_file_range は両方に。大きなロックなしの道 (syscall::fast) もふつうの道も、出口の
  1 か所 (syscall.rs の io_account) で数える。read_bytes はディスクから読んだバイト (block.rs)、write_bytes は ext4 の
  キャッシュのきれいなブロックを書いて dirty にしたとき (Cache::apply の Mark::Data。Linux の folio_account_dirtied と同じく
  tmpfs は数えない)、cancelled_write_bytes は書き出す前に切りつめで捨てた dirty のブロック (forget_blocks)。/proc/PID/io は
  スレッドグループのもの: 生きているスレッド、終わったスレッド、wait で回収した子 (とその子孫) の分 (Linux の
  wait_task_zombie が親の signal->ioac に足す)。task/TID/io はスレッドのもの。
  schedstat: 走った時間 (cpu_ns)、走れるようになってから走るまで待った時間、走らせた回数 (スケジューラが走らせるたびに:
  Linux の sched_info_arrive)。wchan: 走っているか ptrace で読めなければ 0、眠っていれば Linux 7.4 の関数の名前を、いま
  入っているシステムコールから (nanosleep は hrtimer_nanosleep、wait4 は do_wait、パイプの read は anon_pipe_read、futex は
  futex_wait_queue、epoll は ep_poll …。改行なし)。coredump_filter: アドレス空間の印 (既定 00000033、0644、kstrtouint の
  16 進・8 進・10 進、下の 9 ビット、fork と exec で受けつぐ)。aios は core を作らないので、覚えて見せるだけ。
  直したもの: exec で受けつぐはずの PR_SET_THP_DISABLE の印が、exec で外れていた (load_image が、前のアドレス空間を外した
  あとに見ていた)。test/procio.c は Linux 7.4 と同じ答え
- timers は 2026-11-23 に (CHECKPOINT_RESTORE: test/kcmp.c)、cgroup は 2026-11-25 に (下の「cgroup v2 の核」。手本の
  test/linux.config に CGROUPS を足して /proc/self は 46 こ、task/TID は 40 こ: test/procpid.c は新しい手本でも同じ)。
  まだ: /proc/kallsyms (手本は KALLSYMS で持つ) など

madvise と prctl も Linux の答えに (2026-11-15。前は知らない値も 0 で受け、多くを何もせず 0 にしていた):

- madvise (syscall.rs の sys_madvise、vm.rs の advise): Linux の do_madvise と同じ順で、知らない値・そろっていない番地・
  あふれる長さは EINVAL、長さ 0 は 0、写していないところがあれば写したところにしてから ENOMEM。DONTNEED (と _LOCKED) は
  捨てる、FREE は私有の無名だけ (aios は捨てずに中身を残す: Linux もメモリが足りるうちは)、REMOVE はファイルのないもの
  EINVAL・共有で書けるファイルでなければ EACCES (穴をあけるのはまだ: EOPNOTSUPP)、DONTFORK / DOFORK (fork した子に
  領域ごと写さない: Vma::dontcopy)、WIPEONFORK / KEEPONFORK (私有の無名だけ。子では 0 から: Vma::wipe。MAP_DROPPABLE の
  ものは外せない)、POPULATE_READ / WRITE (先に写す。読めない・書けない領域は EINVAL)、ほかの知らせ (NORMAL、RANDOM、
  SEQUENTIAL、WILLNEED、DONTDUMP、DODUMP、COLD、PAGEOUT) は何もしない。GUARD_INSTALL / REMOVE (Linux 6.13 の見張りの
  ページ) はまだなので EINVAL (glibc は mprotect で見張りのページを作る)。HUGEPAGE、MERGEABLE、HWPOISON などは手本の Linux
  の設定にもないので EINVAL。test/madvise.c は Linux 7.4 と 8 行同じ
- prctl: 知らないものは EINVAL (Linux と同じ。手本の設定にない SET_VMA、TID_ADDRESS、MEMORY_MERGE、SVE なども)。
  PDEATHSIG (0〜64。スレッドごと、fork した子は 0、id が変われば 0。親のプロセスが終わると、みなし子をわたすときに
  そのプロセスへ SI_USER で送る: Linux は子を作ったスレッドが終わったときに送るが、aios の子は代表スレッドのものなので、
  プロセスが終わったとき。aios がえらんだちがい pdeathsig-thread)、CHILD_SUBREAPER (代表スレッドに。終わったプロセスの子は、いちばん近い SUBREAPER の先祖
  (生きているもの) へ、なければ init へ: Linux の find_new_reaper)、KEEPCAPS と SECUREBITS (CAP_SETPCAP がなければ
  EPERM)、CAPBSET_READ / DROP、CAP_AMBIENT (ambient はない: IS_SET は 0、RAISE は EPERM)、TIMING、THP_DISABLE (持ち
  ものごと、fork と exec で受けつぐ)、TSC (いつも読める)、MCE_KILL、IO_FLUSHER と SET_MM (CAP_SYS_RESOURCE がなければ
  EPERM)。securebits、capability の境界、MCE_KILL は覚えて見せるだけ。test/prctl.c は Linux 7.4 と 13 行同じ
- shm の nattch (shm.rs の attaches) が、ほかのプロセスの領域の木を hold なしで読んでいた (そのプロセスのロックなしの
  munmap と同時になると、木をたどる途中でこわれてカーネルが止まる: ctests の shm で 1 度)。/proc/PID/maps と同じく hold で
  ロックなしの書き手を止めてから数える

Linux にあって aios では ENOSYS だったシステムコール (2026-11-15。test/sysnos.c が 0〜499 の番号をみな引数 -1 で呼び、
ENOSYS のものを Linux 7.4 とくらべる)。順に Linux の答えにそろえていく:

- 小さなもの (test/sysmisc.c、Linux と 9 行同じ): brk はユーザーの外 (-1 など: ページにそろえるとあふれる) をいまの brk の
  ままに (前は heap を外してしまい、プロセスが落ちた)。getcpu (CPU の番号と節 0)、sched_rr_get_interval (SCHED_OTHER は
  0: Linux の CFS も 1 jiffy に満たない slice は 0)、restart_syscall (やりなおすものがないので EINTR)、setdomainname と
  uname の domainname と /proc/sys/kernel/domainname (既定は Linux と同じ "(none)"、UTS の namespace ごと)、vhangup
  (CAP_SYS_TTY_CONFIG がなければ EPERM。持っていても端末はまだ切らない)。sethostname も Linux と同じく許しを長さより先に
  見る
- mlock、munlock、mlock2 (MLOCK_ONFAULT)、mlockall (MCL_CURRENT、MCL_FUTURE、MCL_ONFAULT)、munlockall、mmap の
  MAP_LOCKED と MAP_POPULATE (test/mlock.c、Linux と 20 行同じ): Linux の mm/mlock.c と同じ順と答え (RLIMIT_MEMLOCK が 0 で
  CAP_IPC_LOCK もなければ EPERM、こえれば ENOMEM (MAP_LOCKED と mremap は EAGAIN)、すきまはそこまでかけて ENOMEM、ページを
  先に写す (写せない PROT_NONE は ENOMEM))。Vma::locked と onfault、Mm::def_lock (MCL_FUTURE: 新しい mmap と brk にも。速い
  mmap はふつうの道へ)。mlock した領域はスワップへ出さず、ファイルのページも外さない。fork と exec では受けつがない。
  /proc/PID/status の VmLck、smaps の Locked (Pss) と VmFlags の lo・lf (dc と wf も)
- mincore (test/mincore.c、Linux と 7 行同じ): 前はいつもみな 1。PTE にページのあるものと、ファイルの写しでページキャッシュ
  にあるもの (写しの表か、Inode::resident: tmpfs は持っているページ、ext4 はブロックのキャッシュにあるもの) が 1。書けない
  ほかの人のファイルの写しはみな 1 (Linux の can_do_mincore)。すきまはそこまで書いて ENOMEM
- nice とスケジューラの決まり (test/nice.c、Linux と 11 行同じ): getpriority と setpriority (前はいつも 20 と 0) を Linux の
  set_one_prio と同じに (PRIO_PROCESS / PGRP / USER、nice は -20..19 にまるめ、ほかの人のものは EPERM、nice を下げるのは
  RLIMIT_NICE の中か CAP_SYS_NICE (でなければ EACCES))、sched_setscheduler・sched_setparam・sched_getscheduler・
  sched_getparam・sched_setattr・sched_getattr (Linux の __sched_setscheduler と同じたしかめ: FIFO / RR は RLIMIT_RTPRIO か
  CAP_SYS_NICE、SCHED_IDLE から戻るのは RLIMIT_NICE の中、SCHED_RESET_ON_FORK、sched_attr の大きさ (E2BIG と 56 の書き
  もどし)、sched_runtime は SCHED_OTHER の slice)。Proc::nice・policy・rt_priority・reset_on_fork・slice_ns (スレッドごと、
  fork とスレッドで受けつぐ)。スケジューラは nice の重み (Linux の sched_prio_to_weight。SCHED_IDLE は 3) で recent を
  進める (CFS の vruntime と同じ考え): CPU より多い忙しいループで nice 0 と nice 19 は 2435 対 40 tick (Linux の重みは
  1024 対 15)。FIFO / RR / DEADLINE は覚えて答えるだけで、回し方は CFS のまま。/proc/PID/stat の priority・nice・
  rt_priority・policy と /proc/PID/sched の se.load.weight・policy・prio・se.slice も
- CPU の割りあて (test/affinity.c、4 CPU の Linux 7.4-rc3 と 10 行同じ): sched_setaffinity は前は何もせず 0、
  sched_getaffinity は pid を見ずに動いている CPU みなを返していた。いまは Proc::affinity (走ってよい CPU のビット。Linux の
  cpus_mask。fork とスレッドで受けつぎ、exec でも変えない)。get は len が CPU の数より少ないか 8 の倍数でなければ EINVAL、
  答えは走ってよいもののうち動いている CPU で 8 (cpumask の大きさ)。set は Linux の順 (いないスレッドは ESRCH、持ち主か
  CAP_SYS_NICE でなければ EPERM、len が短ければその分だけ、動いている CPU がなければ EINVAL)。スケジューラは走れる列が
  ひとつなので、pick がこの CPU で走ってはいけないものをとばす (idle の CPU も、走ってよいものがなければ眠る)。起こすときは
  走ってよい CPU のうち眠っているものを (smp::wake_idle_in)、なければ走ってよい CPU のうち一番使っているものにゆずらせる。
  自分をいまの CPU から外したら、ゆずって走ってよい CPU を起こし、ほかの CPU で走っているスレッドなら、その CPU に
  EL0 へ戻るときにゆずる印 (Linux の migration_cpu_stop のかわり)。/proc/PID/status の Cpus_allowed と Cpus_allowed_list も
- 時計を合わせる (test/settime.c、Linux と root でない形 9 行、root の形 15 行同じ): settimeofday、clock_settime、adjtimex、
  clock_adjtime と gettimeofday の tz。Linux と同じ順 (時刻がおかしければ EINVAL、それから CAP_SYS_TIME: tz だけでも
  EPERM、tz は ±15 時間、合わせられるのは CLOCK_REALTIME だけ、CPU の時計は EPERM か EINVAL、clock_adjtime のほかの時計は
  EOPNOTSUPP)。壁の時計は timer::REAL_OFF (起動からの時計との差、ns) になり、set_realtime で変える (細かい時刻の床も同じ
  だけ動かす)。vDSO の vvar も差を 1 語 (秒 << 30 | ns) で持ち、合わせればどのプロセスの vDSO もすぐ見る (差が負なら
  システムコールへ)。adjtimex は Linux の ntp.c の値を覚えて答える (status は STA_UNSYNC から、maxerror は 1 秒ごとに
  500 増え、時計を合わせると ntp_clear、答えは TIME_ERROR (5) か TIME_OK)。ADJ_SETOFFSET は時計を動かす。周波数や
  オフセットで時計の進みを変えること (slew)、TAI の差を CLOCK_TAI に足すこと、壁の時計で決めたタイマーを合わせなおす
  こと (clock_was_set) はまだ
- syslog (klogctl。test/syslog.c、Linux と root でない形 4 行、root の形 6 行同じ): kmsg.rs の輪から Linux の do_syslog と
  同じに。dmesg_restrict (/proc/sys/kernel/dmesg_restrict、既定 0) が 0 なら READ_ALL と SIZE_BUFFER はだれでも、ほかは
  CAP_SYSLOG がなければ EPERM (知らない番号も)。行は "<6>[秒.µs] 本文" (aios のメッセージはレベルを持たないので KERN_INFO)。
  READ_ALL は入る分だけ終わりの行から、READ は読んだところから先を (なければ 50 ms ずつ見て待つ。はじめの行は切って
  渡せる)、READ_CLEAR と CLEAR は READ_ALL を空に、CONSOLE_OFF / ON / LEVEL は /proc/sys/kernel/printk の 1 つ目に (aios は
  シリアルにはいつもみな出す)。/proc/kmsg はこれまでどおり (Linux は root だけで読むと消える)
- 拡張属性 (xattr。test/xattr.c、Linux と ext4 で 16 行、tmpfs で 3 行同じ): setxattr・getxattr・listxattr・removexattr と
  l・f のもの、setxattrat などの *xattrat (Linux 6.13)。前は list は 0、get は ENODATA、set は EOPNOTSUPP、remove は ENOSYS
  だった。VFS (sysfile.rs) は Linux の fs/xattr.c と同じ順と答え (名前は 1〜255 バイト (でなければ ERANGE)、値は 65536 まで
  (E2BIG)、XATTR_CREATE と XATTR_REPLACE、xattr_permission: trusted.* は CAP_SYS_ADMIN、user.* はふつうのファイルと
  ディレクトリだけ、chattr +i / +a は EPERM、それから inode の許し。security.* は commoncap の許しと security.capability の
  形)。ext4 (extfs.rs) は Linux の fs/ext4/xattr.c と同じ置き方: まず inode の中 (128 + i_extra_isize から)、入らなければ
  i_file_acl のブロック (項は (番号, 名前の長さ, 名前) の順、項と値のハッシュ、ブロックのハッシュとチェックサム)、空になれば
  ブロックを放し、共有のブロック (数え > 1) は写してから変え、inode を消すときは放す。手本の Linux の設定にあわせて user.*
  と trusted.* だけ (security.* と ACL は EOPNOTSUPP。値を別の inode に持つ ea_inode もなし: ブロックに入らなければ
  ENOSPC)。tmpfs は手本と同じく持たない (EOPNOTSUPP)。aios が書いたものを e2fsck -fn は直すものなしと見、debugfs の
  ea_list で読める
- /proc/PID/status、stat、statm を Linux の形に (test/procstatus.c、Linux と 57 行同じ: 行の名前のならびと決まった値)。
  status は Linux の proc_pid_status と同じ行と順 (Umask、Ngid、TracerPid、FDSize、Groups、NStgid・NSpid・NSpgid・NSsid、
  Kthread、VmPeak から VmSwap までの 15 行 (Linux と同じく 8 けたの右寄せ)、CoreDumping、THP_enabled、untag_mask、Cap*、
  Cpus_allowed、切りかえの数)。Landlock (層の数) は aios が足したもの (aish が読む)。RssAnon・RssFile・RssShmem は
  ページキャッシュのページを写しているかで分ける (vm::PageTable::status_mem)、VmPeak は読んだときまでのいちばん
  大きなもの、VmHWM はページ表の hiwater (外す前に合わせる: 下の rusage)。aios はスタックの 8 MiB をはじめから領域にするので VmStk は Linux より大きい。stat の 25〜52 番目
  (rsslim、コードとデータの場所、シグナル (10 進)、wchan、exit_signal、processor、引数と環境の場所) も Linux の
  do_task_stat と同じく、場所はメモリを読んでよい人にだけ。statm も size resident shared text lib data dt に
- System V のメッセージの列とセマフォ (msg.rs と sem.rs。test/sysvipc.c、Linux と 21 行同じ): msgget・msgsnd・msgrcv・
  msgctl と semget・semctl・semop・semtimedop を Linux の ipc/msg.c と ipc/sem.c と同じ順と答えに (shm.rs と同じく IPC の
  namespace ごとの表と番号の配りかた)。msgrcv の型 (0、正、負はそれ以下でいちばん小さいもの、MSG_EXCEPT)、E2BIG と
  MSG_NOERROR、列がいっぱいなら待つ (IPC_NOWAIT は EAGAIN)、IPC_SET の msg_qbytes、IPC_RMID は待っているものを EIDRM で
  起こす。semop はみなできるときだけみなする、SEMVMX (32767)、GETNCNT と GETZCNT (待っているものを止めた操作で数える)、
  SEM_UNDO はプロセスが終わるときに足す (proc::register_exit_hook。SETVAL と SETALL は戻しを消す)、semtimedop の時間切れは
  EAGAIN。/proc/sysvipc/msg と sem も (ipcs)。MSG_COPY は手本の設定にない (ENOSYS)
- mseal (Linux 6.10。test/mseal.c、Linux と 8 行同じ): Vma::sealed。flags は 0 だけ、そろっていない番地とあふれる長さは
  EINVAL、すきまは ENOMEM (どこも封じない)。封じた領域は munmap・mprotect・mremap・MAP_FIXED の mmap・brk で縮めるのが
  EPERM (いっしょに頼んだ封じていないところも変えない: ロックなしの munmap はふつうの道へ)、読むだけの私有の無名の領域は
  捨てる madvise (DONTNEED、FREE、REMOVE、DONTFORK、WIPEONFORK) も EPERM。fork した子もそのまま、smaps の VmFlags に sl
- futex2 (Linux 6.7 の futex_wake、futex_wait、futex_requeue。test/futex2.c、Linux と 5 行同じ): futex.rs の待ち行列を
  そのまま使う。flags は FUTEX2_SIZE_U32 だけ (NUMA と MPOL の印は受けてノードは見ない)、mask と val は 32 ビットに
  入ること (でなければ EINVAL: ~0 の mask も)、futex_wake の nr 0 は起こさない、futex_wait の時間は絶対で
  CLOCK_MONOTONIC と CLOCK_REALTIME だけ、futex_requeue は waiters ごとの私有かどうかで
- process_madvise と process_mrelease (Linux 5.10 と 5.15。test/procmadv.c、Linux と 5 行同じ、root でも): process_madvise
  は Linux と同じ順で flags (0 だけ)、iovec (1024 まで、読めなければ EFAULT)、pidfd (EBADF、ゾンビは ESRCH)、mm_access
  (PTRACE_MODE_READ_FSCREDS: だめなら EACCES) を見て、ほかのプロセスにはこわさない知らせ (WILLNEED、COLD、PAGEOUT、
  COLLAPSE) だけを CAP_SYS_NICE で。iovec ごとに madvise (syscall の madvise_in を相手の表に) して、知らせたバイトの和
  を返す。process_mrelease は終わりかけ (SIGKILL か exit_group) なら 0 (aios はスレッドが終わるときにすぐ返す)、
  そうでなければ EINVAL、アドレス空間を持つスレッドがいなければ ESRCH
- setns と nsfs (Linux 3.0 と 5.8 の pidfd。test/setns.c、Linux と 16 行同じ、root では 19 行): /proc/PID/ns/X を開くと
  nsfs の口 (ns.rs の NsInode: その namespace を持っておく。0444 のふつうのファイルで inode の番号が namespace の番号、
  /proc/self/fd/N は "uts:[N]"、statfs は NSFS_MAGIC)。setns は Linux の nsproxy.c と同じ順: fd がなければ EBADF、nsfs の口
  なら flags は 0 かその種類、pidfd なら flags は入るものの組 (0 や知らないものは EINVAL、相手を ptrace で読めなければ EPERM、
  ゾンビは ESRCH。ユーザー、mnt、uts、ipc、pid、net の順に)、ほかの fd は EINVAL。入るには持ち主のユーザーの namespace と
  自分のところの CAP_SYS_ADMIN (ns_capable: aios は uts、ipc、net、pid にも持ち主を持たせた。ユーザーの namespace の中では
  その namespace のもの、外からは作った人か capability)。mnt は CAP_SYS_CHROOT も要り、cwd と root を分けていれば EINVAL、
  入ると cwd と root はその /。pid はいまの (自分の) ものか、その下のものだけ (上は EINVAL)。ユーザーの namespace は同じ
  ところへもう一度は EINVAL、スレッドがいても EINVAL。みな入れられたときだけ変える (Linux の nsset)。ipc に入るときの
  SEM_UNDO の後始末 (exit_sem) はまだしない
- pivot_root (test/pivotroot.c は chroot したマウントの中で、test/pivotns.c は namespace の / そのもの (bwrap、runc の
  pivot_root(".", ".") と umount2(".", MNT_DETACH)) を。Linux と 11 行、6 行同じ、root で): may_mount (EPERM)、new_root と
  put_old をたどり (ENOENT、ENOTDIR)、Linux の do_pivot_root と同じ順: new か put_old が根と同じマウントにあれば EBUSY、根が
  マウントの根でない、new がマウントの根でない、put_old が new の下にない、は EINVAL。aios のマウントは「ディレクトリの
  id にかぶせる」もので、パスは文字なので、表を組みかえる: new のマウント (N) を根のマウント (R) のいたところへ (at を
  もらう)、R を put_old にかぶせ (重ねたもの (".", ".") は R が上)、ほかのマウントのパスも、その namespace のプロセスの
  cwd と root の文字も、N の下は根の下へ、R の下は put_old の下へ書きかえる (Linux はディレクトリで覚えているので変わら
  ないもの。根そのものだったものは N: chroot_fs_refs)。根が namespace の / なら、N がその namespace の根になる
  (vfs::MountNs の top。vfs::root() はいまのプロセスの namespace の根を返す。番号も N のものに)。はじめの namespace の /
  からは EINVAL にした (えらんだちがい: Linux はふつうの / ならできるが、aios の大きなロックなしの道 (statc、fastdir) は
  はじめの namespace の / を ROOT と見ているので)。開いている fd のパスの文字は書きかえない。umount2 は MNT_DETACH で
  下のマウントもいっしょに外し (Linux の umount_tree)、UMOUNT_NOFOLLOW を見て、知らない flags は EINVAL に
- name_to_handle_at と open_by_handle_at (test/fhandle.c、ext4 と tmpfs で Linux と 22 行同じ、root でも): ファイル
  ハンドルは Inode の encode_fh / decode_fh (Linux の export_operations)。ext4 は FILEID_INO32_GEN (番号と generation の
  8 バイト。AT_HANDLE_CONNECTABLE のファイルは親も入れた 16 バイトの FILEID_INO32_GEN_PARENT、上の印 FILEID_IS_CONNECTABLE
  と、ディレクトリなら FILEID_IS_DIR)、tmpfs は 12 バイト (generation 0: aios の tmpfs は番号を使いまわさない。親つきは
  解けないので EOPNOTSUPP)、ほか (/proc など) は AT_HANDLE_FID のときだけ番号の 8 バイト (ほかは EOPNOTSUPP)。たしかめは
  Linux の do_sys_name_to_handle と同じ順 (flags、CONNECTABLE と FID / EMPTY_PATH は EINVAL、たどる、EOPNOTSUPP、handle を
  読む EFAULT、128 をこえる EINVAL、入らなければ要る大きさと種類 255 で EOVERFLOW)。mount_id は statx と同じ番号。
  open_by_handle_at は handle_bytes が 0 か 128 をこえる・種類が負か知らない印は EINVAL、mount_fd (EBADF)、
  CAP_DAC_READ_SEARCH (EPERM)、mount_fd のあるマウントで解く: ext4 は番号から (予約、数をこえる、消したもの、
  generation のちがいは ESTALE)、tmpfs は根から名前をさがす (種類は見ない: Linux と同じ)。開いたものにつけるパスは、
  tmpfs はさがしたもの、ほかはパスの覚え (いまもそこをさすもの)、ディレクトリは .. をたどってマウントの根まで (名前を
  変えたあとも新しいパス)、ふつうのファイルで見つからなければマウントの根 (dirfd にはならないので名前は引かない)。
  ユーザーの namespace の中の CAP_SYS_ADMIN でよい場合 (Linux の may_decode_fh の HANDLE_CHECK_SUBTREE) はまだない
- 新しい mount の API (newmount.rs、extra。test/newmount.c、root で Linux と 40 行同じ): fsopen (EPERM、flags、ENODEV) で
  fs のコンテキストの口 (Kind::Ops の FsCtx)、fsconfig は Linux の順 (cmd ごとの key・value・aux のそろい、知らない cmd は
  EOPNOTSUPP、fs のコンテキストでなければ EINVAL、作ったあとは EBUSY)。値は共通の印 (ro、rw、sync ...)、tmpfs の size、
  mode、uid、gid ほか、proc の hidepid ほか、source。知らないものは EINVAL で、口を read すると
  "e tmpfs: Unknown parameter 'x'" (Linux と同じ書き置き)。FSCONFIG_CMD_CREATE で作り、fsmount (印は
  MOUNT_ATTR_*、atime は 1 つ) で、はなれたマウント (vfs::detached_*: パスは先頭が NUL の "\0mnt:N" で、ふつうのパスや
  覚えとまざらない。口が閉じたら捨てる) の O_PATH の口に。その中に作れる。move_mount は、はなれたものなら置き
  (from の口のパスも置いたところに)、ほかはマウントの根を下のマウントごと移す (プロセスの cwd と root の文字も。
  to が from の下なら ELOOP、ディレクトリかどうかがちがえば EINVAL)。mount(2) の MS_MOVE も同じもの。open_tree は O_PATH
  の口、OPEN_TREE_CLONE ならそこを写したはなれたマウント (bind。AT_RECURSIVE で下のものも)。fspick はマウントの根の
  ファイルシステムの口で、FSCONFIG_CMD_RECONFIGURE の ro / rw はファイルシステム (Linux の SB_RDONLY: vfs の SB_RO。
  bind したほうからも書けない。mountinfo の終わりの欄)。mount_setattr はマウントの印を変える (大きさ、知らない印、
  atime のきまり、マウントの根でなければ EINVAL)。マウントの印 (Mount の attrs: nosuid、nodev、noexec、noatime、
  nodiratime、relatime、nosymfollow) は mountinfo に Linux の順で出し、mount(2) の MS_NOSUID ほかもそこへ。まもるのは
  noexec (exec は EACCES、実行できるように写すと EPERM)、nodev (デバイスを開くと EACCES)、nosuid (exec の setuid と
  setgid を見ない)。ないもの: 伝わり方 (受けるだけ)、idmap のマウント、MOVE_MOUNT_BENEATH、FSMOUNT_NAMESPACE、
  nosymfollow をまもること、fsmount の口が開いているあいだの umount の EBUSY (aios の口のパスは "\0mnt:N" のまま)
- open_tree_attr (Linux 6.15。newmount.rs、test/opentreeattr.c、root で Linux と 9 行同じ): open_tree と、写した
  マウントへの mount_setattr を 1 回で。Linux の順で、attr がないのに大きさがあれば EINVAL、open_tree のたしかめ (flags、
  CLONE は EPERM、たどる)、それから attr を mount_setattr と同じに (read_attr: E2BIG、EINVAL、EPERM、EFAULT。なにもしない
  attr はそのまま開く)。OPEN_TREE_CLONE なら写したはなれたマウントに印をつけ (AT_RECURSIVE なら下のものにも)、move_mount
  で置くと mountinfo にその印 (もとはそのまま)。CLONE でなければ、印は置いてあるマウントそのものに (マウントの根で
  なければ EINVAL)。attr がなければ open_tree と同じ (open_tree はこれを attr なしで呼ぶ)
- remap_file_pages (Linux 4.0 からは mmap でまねるもの。syscall.rs、test/remapfp.c、tmpfs と ext4 で Linux と 14 行同じ):
  Linux の mm/mmap.c と同じ順で prot (0 でなければ EINVAL)、start と size をページに落として長さ 0・あふれ・pgoff の
  あふれは EINVAL、頭の領域が MAP_SHARED のファイルでなければ EINVAL、LSM、範囲がすきまなく同じファイル・同じ印の領域
  (前に写しなおして分かれたものも) でなければ EINVAL、封じた領域は EPERM。そこをファイルの pgoff から mmap の MAP_FIXED
  と同じ道で写しなおす (prot と mlock は領域のもの、MAP_NONBLOCK でなければ先に読む)。/proc/PID/maps の位置も
- listns (Linux 6.19、7.4 の形。ns.rs、test/listns.c、root で Linux と 21 行同じ) と nsfs の ioctl: namespace の番号 (Linux
  の ns_id。ns::ns_id) は、はじめのものが Linux と同じ 1〜8 (ipc 1、uts 2、user 3、pid 4、net 7、mnt 8)、新しいものは作った
  順に 10 から (unshare の作る順も Linux の create_new_namespaces と同じ mnt、uts、ipc、pid、cgroup、net に)。listns は使われて
  いる namespace (はじめのもの、プロセスが入っているもの、nsfs の口が開いているもの、それらの持ち主のユーザーの
  namespace) を番号の順に、ns_type でしぼり (1 つの種類ならその種類の中で)、ns_id の次から (なければ ENOENT)。
  見えるのは自分のいまのものか、はじめの pid の namespace の CAP_SYS_ADMIN ならみな。user_ns_id (LISTNS_CURRENT_USER
  も) ならその持ち主のものだけ。たしかめる順も Linux と同じ (EINVAL、EOVERFLOW、EFAULT、E2BIG、知らない種類は
  EOPNOTSUPP)。nsfs の口の ioctl は NS_GET_NSTYPE、NS_GET_ID、NS_GET_MNTNS_ID、NS_GET_OWNER_UID。statmount の
  mnt_ns_id も同じ番号。cgroup の namespace は 2026-11-25 から (はじめのものは ns_id 5)。ないもの: time の namespace
  (その種類だけでしぼると EINVAL)、NS_GET_USERNS と
  NS_GET_PARENT (口を返すもの)、プロセスもいない口もないのに Linux が「使っている」と見るもの (ソケットが持つ net など)
- fchroot (Linux 7.4。sysfile.rs、test/fchroot.c、root で Linux と 8 行同じ): 開いているディレクトリ (O_PATH でもよい) を根に。
  Linux と同じ順 (flags は EINVAL、fd がなければ EBADF、ディレクトリでなければ ENOTDIR、通れなければ EACCES、
  CAP_SYS_CHROOT がなければ EPERM)。fd が FD_FAILFS_ROOT (-10004) なら、なにも見えない根 (Linux の failfs。vfs::FAILFS:
  パスにならない字を根の印に): 絶対パスと / で始まるリンクはみな EOPNOTSUPP、cwd からの相対パスと .. (名前空間の
  ルートまで) はそのまま、/proc/PID/root は failfs:/。これは CAP_SYS_CHROOT がなくても、no_new_privs で (でなければ
  EPERM)、fd の表をほかのスレッドと分けておらず (EINVAL)、chroot の中でなければ (EPERM) できる。chroot(2) のたしかめる
  順も Linux と同じに (引く、ディレクトリか、通れるか、CAP_SYS_CHROOT。前は CAP が先で、通れるかを見ていなかった)。
  getcwd は根の外の cwd (chroot の前の cwd、failfs の根) なら ENOENT (aios がえらんだちがい getcwd-unreachable。Linux は
  "(unreachable)" をつけたパスを返す。前の aios は本当のルートからのパスを返していた)。消されたディレクトリに
  いれば (rmdir したもの、消したディレクトリの fd へ fchdir したもの、同じ名前で作りなおされていても) Linux と同じく ENOENT
  (前は前のパスを返していた)。chdir と fchdir でディレクトリの inode を持ち (proc::Files の cwd_ino: Linux の fs->pwd の
  かわり)、そのリンクの数が 0 なら消えたもの。大きなロックなしの getcwd (file::fast_getcwd) は、たしかめてから
  ディレクトリが消えていなければ (vfs::dirs_gone) そのまま。test/getcwd.c (ldiff --root、tmpfs と ext4) は Linux と同じ
  (18 行)。aish の pwd も bash と同じく、消されたディレクトリでは -P がしくじり、-L (既定) は $PWD。aios は fs_struct を
  fd の表といっしょに持つので、「fs を分けている」は fd の表を分けているか (CLONE_FILES だけで分けた子も数える)
- chroot と / で始まるリンク (test/chrootlink.c): パスの覚え (vfs の PATHS) の鍵にプロセスの根が入っていないので、
  / で始まるリンクを通った答えを、根のちがう人が使っていた。chroot の外の人が先に /R/a (→ /tmp/x) をたどると、R に
  chroot した人の /a が外の /tmp/x になった (chroot の外が見える。逆に、中の人が先なら外の人に R/tmp/x)。いまは、
  / で始まるリンクを通った覚えに印 (abs) をつけ、chroot の中では使わず、chroot の中でたどったものは覚えない
- ptrace (test/ptrace.c、root で Linux と 18 行同じ。これで Linux にあって aios で ENOSYS のシステムコールはない): tracer の
  たのみは ptrace.rs (extra)、止まるところは core (signal::ptrace_stop と proc::ptrace_sleep)。TRACEME (親が tracer。2 度目は
  EPERM)、ATTACH (SIGSTOP を送る) と SEIZE (止めない。PTRACE_O_* をいっしょに)、uid と gid がみな同じで dumpable か
  CAP_SYS_PTRACE (でなければ EPERM。自分のスレッドグループ、もうつながっているもの、カーネルのスレッドも)。tracee は
  受けとるシグナルごとに止まって tracer に見せ (wait の status は (sig << 8) | 0x7f、WUNTRACED なしで、子でない tracee も
  wait できる。tracer に SIGCHLD の CLD_TRAPPED)、CONT の data のシグナルにする (0 なら捨てる、ちがう番号なら tracer が
  送った SI_USER として)。exec のあとは自分に SIGTRAP (SEIZE と PTRACE_O_TRACEEXEC でなければ)。PTRACE_SYSCALL は
  システムコールの入口と出口で SIGTRAP (TRACESYSGOOD なら | 0x80) で止まる (trap.rs。ptrace されているあいだは大きな
  ロックなしの道を通らない: CRED_PTRACE)。INTERRUPT (SEIZE したものだけ) は PTRACE_EVENT_STOP で止める (眠っていれば
  起こす)。KILL は Linux 7.4 と同じくいつも SIGKILL。止まっている tracee だけに (でなければ ESRCH): PEEKDATA と POKEDATA
  (/proc/PID/mem と同じ道。読めなければ EIO)、GETREGSET と SETREGSET の NT_PRSTATUS (x0〜x30、sp、pc、pstate。
  iov_len は写した長さに。ほかの note は EINVAL)、GETSIGINFO、SETOPTIONS (知らない印は EINVAL)、DETACH。PEEKUSR
  ほか知らないものは EIO。tracer が終われば tracee は離れる (PTRACE_O_EXITKILL なら殺す)。/proc/PID/status の
  TracerPid。知らせ (test/ptrace2.c、Linux と 10 行同じ): PTRACE_O_TRACEFORK / VFORK / CLONE なら新しい子も同じ tracer に
  つながり (SIGSTOP で、SEIZE なら PTRACE_EVENT_STOP で止まる)、親はシステムコールから戻る前に PTRACE_EVENT_FORK ほかで
  止まる (GETEVENTMSG は子の pid)。TRACEEXEC は新しいプログラムで PTRACE_EVENT_EXEC (値は前の tid)、TRACEEXIT は終わる
  前に PTRACE_EVENT_EXIT (値は wait の status。SIGKILL なら止まらない)。子でない tracee の終わりは tracer が先に wait で
  受けとり (本当の親はそれまで回収できない)、無視するシグナルも ptrace されていれば捨てずに tracer に見せる。POKETEXT と
  POKEDATA は書けない写しにも書く (MAP_PRIVATE ならそのページを写しなおす: FOLL_FORCE。ブレークポイント)。
  GETREGSET / SETREGSET の NT_PRFPREG (v0〜v31、fpsr、fpcr: 528 バイト) と NT_ARM_SYSTEM_CALL (入口で番号を変える。
  -1 なら呼ばない。ユーザーの x8 は変えない)、PTRACE_GET_SYSCALL_INFO (入口 80、出口 33、ほか 24 バイト)。
  test/ptrace3.c (Linux 7.4-rc3 と 7 行同じ): SETSIGINFO (止まりの siginfo を書きかえ、シグナルの知らせなら続けたときに
  それが届く: si_code や値も)、PEEKSIGINFO (まだ届いていないシグナルの siginfo を off 番目から nr こ、ためた順に。
  PEEKSIGINFO_SHARED でプロセスに来たもの。知らない flags と nr < 0 は EINVAL)。そのために RT シグナル (32 から) は
  同じ番号も 1 つずつためる (signal.rs の sig_more: Linux の sigqueue の列。値も順も。4096 こまで。/proc/PID/status の
  SigQ にも数える)。PTRACE_O_TRACEVFORKDONE は vfork の子がアドレス空間を離れたら親が PTRACE_EVENT_VFORK_DONE
  (GETEVENTMSG は子の pid。PTRACE_EVENT_VFORK は待つ前に)。seccomp の SECCOMP_RET_TRACE は PTRACE_O_TRACESECCOMP の
  tracer がいれば PTRACE_EVENT_SECCOMP で止まり (GETEVENTMSG はフィルタの値)、tracer が番号を -1 にしたら呼ばない (x0 は
  tracer が書いたもの)、変えたら新しい番号と引数でフィルタをもう一度 (こんどの TRACE は通す)。tracer がいなければ ENOSYS
  (前はいつも ENOSYS)。ptrace されているもののグループの止まり (SIGSTOP など) も tracer に知らせる (Linux の
  do_jobctl_trap: SEIZE なら PTRACE_EVENT_STOP で、グループがもう動いていれば SIGTRAP。でなければシグナルの番号で) し、
  tracer が続けさせたら走る。LISTEN (SEIZE したものの PTRACE_EVENT_STOP の止まりだけ、でなければ EIO) は止まったまま
  SIGCONT を待ち、来たらまた PTRACE_EVENT_STOP で知らせる。PTRACE_O_SUSPEND_SECCOMP は CHECKPOINT_RESTORE のない
  Linux (手本) と同じ EINVAL。
  test/ptrace4.c (Linux 7.4-rc3 と 10 行同じ。手本の Linux に PERF_EVENTS を足した: HAVE_HW_BREAKPOINT はそれが選ぶ):
  ハードウェアのもの。arm64 のデバッグの仕組みは core の hwdebug.rs (Linux の debug-monitors.c と hw_breakpoint.c の
  レジスタと例外: 起動で OS lock を外す、スレッドの切りかえで MDSCR_EL1 の SS と MDE と、有効なブレークポイント /
  ウォッチポイントを前から詰めて CPU に載せ、前のスレッドの残りは消す)、tracer の口と検査は ptrace.rs。
  PTRACE_SINGLESTEP (pt_step: はじめてなら SPSR.SS を 1 に。1 命令ごとに SIGTRAP の TRAP_TRACE、si_addr は次の pc、
  また SS を 1 に戻す)。svc を 1 命令進めると、システムコールの出口で疑似のステップ (SI_USER の SIGTRAP、pid 0: Linux の
  report_syscall の user_single_step_report) で、svc で SPSR.SS は 0 なので次の SINGLESTEP は走る前に同じ pc で止まる
  (Linux と同じく +28 で 2 回)。シグナルをつけて SINGLESTEP すると、ハンドラの 1 命令目で止まる (si_code は SIGTRAP、
  si_pid はそのスレッド: Linux の signal_setup_done の ptrace_notify)。CONT ほかで 1 命令ずつをやめ、SETREGSET の
  pstate の SS は 1 命令ずつかで決める。NT_ARM_HW_BREAK と NT_ARM_HW_WATCH (GETREGSET / SETREGSET: dbg_info は
  ID_AA64DFR0_EL1 の DebugVer << 8 | スロットの数 (cortex-a72 は 6 と 4)、16 のスロットの番地と ctrl)。Linux の
  perf のふるまいのとおり: 書きは番地、それから ctrl の順で、はじめて書くスロットは無効のまま作り (4 バイト、実行か
  読み書き)、無効なものも数えてスロットの数をこえると ENOSPC。ctrl は BAS の 1 のならび (1〜8 バイト。下の 0 の数だけ
  番地を進める) と種類 (ブレークポイントは実行だけ、ウォッチポイントは読み書きだけ、でなければ EINVAL。EL のビットは
  見ない)。番地は実行は 4、読み書きは 8 バイトにそろえて BAS をずらし (読みかえすとそろえた番地とずらした BAS)、
  ずらして 8 ビットをはみ出すと EINVAL (Linux 7.4 で入った検査: 前の長さのまま番地を変えても)、カーネルの番地は
  EINVAL。iov_len は 4 の倍 (でなければ EINVAL)。当たると SIGTRAP の TRAP_HWBKPT (si_addr はブレークポイントなら pc、
  ウォッチポイントなら FAR。ウォッチポイントは読み書きの種類が合って見張るバイトにかかるもの、なければいちばん近い
  もの)。ウォッチポイントは書く前に止まる。ptrace のものは自分で越えない (消して 1 命令進めるのは tracer)。fork した
  子にはわたさず、exec で消える。あわせて: CONT などで続けさせたら、tracee がまだ起きていなくても止まっていないものと
  して ESRCH (Linux の wake_up_state)。siginfo の形を si_code で決める (Linux の siginfo_layout: kill で送った
  SIGSEGV などは si_addr でなく si_pid と si_uid。カーネルの SIGTRAP でも番地がなく pid があればそちら: 共用体)、
  ptrace の知らせの止まり (PTRACE_EVENT_*、システムコールの入口と出口、グループの止まり) の si_pid と si_uid も
  Linux の ptrace_do_notify と同じく入れる。のこりは doc/todo.json の syscall-gaps
- perf_event_open (241。test/perf.c、Linux 7.4-rc3 と 15 行同じ。手本の Linux は PERF_EVENTS を入れ、PMU (ARM_PMU) は
  aios にまだないので切ってくらべる): perf.rs (extra)。ソフトウェアの数 (task-clock、cpu-clock、page-faults、
  page-faults-min / maj、context-switches、cpu-migrations、alignment-faults、emulation-faults、dummy、bpf-output) を
  数える。数はイベントごとに数えず、スレッドの数 (proc.rs の cpu_ns、pgfault と min_flt と maj_flt (EL0 からの
  フォルト: すべてと片づいたもの。大きなロックなしの道も)、nvcsw + nivcsw、nr_migrations) を読んだときの差で出す:
  動いている (有効で、グループならリーダーも有効) あいだの差を足し、変わるたびに写しなおす。時間 (time_enabled と
  time_running) は Linux のタスクの文脈と同じく、そのスレッドが走った時間。exclude_user ならフォルトは 0、
  exclude_kernel なら切りかえと移りは 0 (カーネルの中で起きる: Linux と同じく、paranoid 2 のふつうの人には
  コンテキストスイッチが見えない)。attr は Linux の perf_copy_attr のとおり (size 0 は VER0、64 より小さいか 4096
  より大きいと size に 176 を書いて E2BIG、知らない先が 0 でなければ E2BIG、予約のビット、sample_type、read_format、
  inherit_thread、remove_on_exec と enable_on_exec、sigtrap)、perf_event_open の順 (flags、paranoid 2 で
  exclude_kernel がなければ EACCES、freq と period、group_fd は perf の fd でなければ EBADF、pid はスレッドの番号で
  いなければ ESRCH、cpu、種類: ソフトウェアだけで、ハードウェア・キャッシュ・RAW・トレースポイントと知らない種類は
  ENOENT、config が 12 から先も ENOENT、ほかのスレッドは CAP_PERFMON か ptrace の READ で読めるときだけ (EACCES)、
  CPU ごとのもの (pid -1) は paranoid で EACCES)。fd は anon_inode:[perf_event] (O_RDWR、PERF_FLAG_FD_CLOEXEC)。
  read は Linux の形 (値、TOTAL_TIME_ENABLED、RUNNING、ID、LOST。GROUP なら数とリーダーの時間とメンバーごとの値と
  ID) で、足りなければ ENOSPC、write は EINVAL、lseek は ESPIPE。ioctl は ENABLE、DISABLE、RESET (PERF_IOC_FLAG_GROUP
  でグループのみな)、ID、REFRESH と PERIOD (サンプリングのものだけ)、SET_OUTPUT、SET_FILTER と SET_BPF と
  PAUSE_OUTPUT と QUERY_BPF (EINVAL)、MODIFY_ATTRIBUTES (ソフトウェアは EOPNOTSUPP)、ほかは ENOTTY。グループの
  メンバーはリーダーが有効なときだけ数え、リーダーを閉じるとひとりだちする。inherit なら fork した子も数え (proc.rs の
  フック: fork で足し、スレッドの終わりで数をまとめる。inherit_thread ならスレッドだけ)、enable_on_exec は exec で
  1 度だけ有効に、remove_on_exec はもう数えない。prctl の PR_TASK_PERF_EVENTS_DISABLE / ENABLE は自分が開いたものを
  みな。/proc/sys/kernel の perf_event_paranoid (2)、perf_event_max_sample_rate、perf_event_mlock_kb (516)、
  perf_event_max_stack、perf_cpu_time_max_percent、perf_event_max_contexts_per_stack と、/sys/bus/event_source
  (devices の breakpoint と software は /sys/devices/NAME へのリンク: type、perf_event_mux_interval_ms、subsystem、
  uevent)。まだないもの (doc/todo.json の syscall-gaps): PMU のハードウェアの数、サンプリング (mmap の輪、オーバーフローの
  シグナル)、CPU ごとのもの (root でも EOPNOTSUPP)
- perf の PERF_TYPE_BREAKPOINT (test/perf2.c、Linux 7.4-rc3 と 7 行同じ): ハードウェアのブレークポイントと
  ウォッチポイントで数える。数えるスレッドの hwdebug.rs の State に perf のもの (イベントの id、種類、CPU の値、
  当たった数) を置き、切りかえで ptrace のものといっしょに前から詰めて CPU に載せる。当たったら数えて 1 命令越える
  (Linux のふつうのオーバーフローの手当て: ブレークポイントかウォッチポイントをみな止め (E を落とし)、1 命令ずつで
  すすめ、1 命令すすんだら戻す: bps_disabled、wps_disabled、try_step_suspended_breakpoints。ptrace の 1 命令ずつの
  さいちゅうなら suspended_step で、すすんだら ptrace にも知らせる)。ウォッチポイントは読み書きの種類が合って
  見張るバイトにかかるもの (なければいちばん近いもの)。止めているあいだは CPU に置かない (動いているかは、有効で
  グループのリーダーも有効か)。自分のものを変えたら戻る前に CPU に。スロットは Linux の reserve_bp_slot と同じく
  スレッドごとに ptrace と perf を合わせて数え (止めたものも)、こえると ENOSPC。bp_type の EMPTY と INVALID と
  まぜたもの、bp_len の 0 と 9 から、ずらして 8 バイトをはみ出すもの、カーネルの番地は EINVAL (番地と長さの検査は
  hwdebug::parse に移し、ptrace と perf でいっしょに)。inherit なら fork した子にも置く。exec で消えるのは ptrace の
  ものだけ (perf のものは残る)
- perf のサンプリング (test/perf3.c、Linux 7.4-rc3 と 11 行同じ): perf record の形。輪は perf の fd の mmap
  (MAP_SHARED だけ: FileOps::mmap_shared_only。位置 0、1 + 2^n ページ、inherit のスレッドのものはだめで EINVAL。2 度目は
  同じ大きさなら同じ輪)。頭のページは Linux の perf_event_mmap_page (cap_bit0_is_deprecated、size 96、data_offset は
  4096、data_size)、data_head をカーネルが進め、data_tail をユーザーが進める。空きがなければなくして数え、次に書ける
  ときに PERF_RECORD_LOST を先に (写しが読むだけなら上書き)。起こすのは watermark (既定は輪の半分) をこえたときと、
  サンプルが wakeup_events になったとき (poll は Linux の perf_poll: 起こしの印をとって POLLIN、数える相手がもう
  いなければ POLLHUP)。PERF_RECORD_SAMPLE は Linux の perf_output_sample の順 (IDENTIFIER、IP、TID、TIME、ADDR、ID、
  STREAM_ID、CPU、PERIOD、READ、CALLCHAIN (pc から x29 の frame record をたどる: perf_callchain_user)、RAW、REGS_USER、
  STACK_USER、WEIGHT、DATA_SRC、TRANSACTION、REGS_INTR、PHYS_ADDR、DATA_PAGE_SIZE、CODE_PAGE_SIZE、AUX)。きっかけは
  ページフォルト (trap.rs。サンプリングのものがあるあいだ、フォルトは大きなロックの道で: proc::PERF_SAMPLING)、EL0 で
  鳴った tick (task-clock と cpu-clock: 間だけ走ったら。Linux の hrtimer も高分解能のタイマーのない手本では jiffies
  ごと)、perf のブレークポイント (hwdebug.rs から: ADDR は bp_addr)。freq なら時計は 1e9 / freq ns、ほかは 1。sigtrap は
  SIGTRAP (si_code TRAP_PERF、si_addr、si_perf_data は sig_data、si_perf_type は種類: signal.rs の siginfo の形)。
  attr.task なら PERF_RECORD_FORK (fork したとき、親を数えているもの) と EXIT、attr.comm なら exec の COMM
  (COMM_EXEC の印)、sample_id_all なら記録の終わりに sample_id。輪のページは写しがなくなってから返す (drm.rs と同じ)
- fcntl の持ち主と O_ASYNC (test/fasync.c、Linux 7.4-rc3 と 24 行同じ): fasync.rs (core。Linux の fs/fcntl.c)。前は
  F_SETOWN / F_GETOWN / F_SETSIG / O_ASYNC がなかった (EINVAL)。持ち主 (Fown: 番号、スレッドかプロセスかグループか、つけた人の
  uid と euid、F_SETSIG のシグナル) は開いたファイルごと (OpenFile::fown、dup と fork でいっしょ。はじめて要るときに作る)。
  F_SETOWN (負はグループ、0 は外す、INT_MIN は EINVAL、いない番号は ESRCH: スレッドもゾンビもグループもセッションもいる番号)、
  F_GETOWN (持ち主が終わって回収されたら 0、ゾンビはまだいる)、F_SETOWN_EX / F_GETOWN_EX (F_OWNER_TID / PID / PGRP。まだなら
  TID の 0)、F_GETOWNER_UIDS (Linux の CHECKPOINT_RESTORE のもの: 手本の Linux にはない)、F_SETSIG / F_GETSIG (0 から 64)。
  O_ASYNC は fasync のあるもの (パイプ、ソケット、inotify、/dev/random と /dev/urandom) だけ (F_SETFL と FIOASYNC。ないものは
  F_SETFL では何もせず、FIOASYNC は ENOTTY。open(2) の O_ASYNC は印だけ残る: Linux と同じ)。表はものの番地を鍵に
  (パイプは読む口と書く口で 2 つ)、ファイルが最後に閉じたらいなくなる (Weak)。知らせは send_sigio: F_SETSIG のシグナルなら
  si_code POLL_IN ... (自分の si_code を持つシグナルは SI_SIGIO)、si_band (Linux の band_table)、si_fd (O_ASYNC にしたときの
  fd の番号)、なければ SIGIO (SI_KERNEL)。送ってよいのは持ち主をつけた人の uid / euid が合うとき (sigio_perm)。siginfo の形は
  SIL_POLL (signal.rs: ハンドラ、signalfd、ptrace)。パイプは書くと読む口に POLL_IN (EPIPE、EAGAIN、いっぱいで眠る前も)、
  読むと書く口に POLL_OUT (空で EAGAIN でも)、読む口か書く口の最後が閉じると両方に (Linux の pipe_write、pipe_read、
  pipe_release)。O_ASYNC の口のあるパイプはロックなしの読み書き (fast_rw、fast_splice) をしない (FAST_RW の 12)。inotify は
  できごとをためたとき (まとめたものはのぞく)。F_DUPFD_QUERY、F_CREATED_QUERY (open で作ったファイル: OpenFile::created)、
  F_GET_RW_HINT / F_SET_RW_HINT ((装置, inode) ごとに中で覚える。作ったファイルは消す) も。aios とちがうところ: 持ち主は番号で
  覚える (Linux は struct pid) ので、終わって番号がほかのプロセスに使われると、そちらに送る
- ソケットと端末の SIGIO / SIGURG (test/fasync2.c、Linux 7.4-rc3 と 32 行同じ): Linux の sk_wake_async の場所で。AF_UNIX は
  受けると POLL_IN (stream も dgram も)、相手の SHUT_WR で POLL_IN、両方なら POLL_HUP、stream の相手が閉じると POLL_HUP、
  いっぱい (EAGAIN か眠る前: fasync::nospace) のあと読まれて書けるようになると 1 度だけ POLL_OUT (unix_write_space)、MSG_OOB
  は持ち主に SIGURG (O_ASYNC がなくても: send_sigurg。ソケットの開いたファイルは持ち主をつけたときに覚える) と、F_SETSIG を
  したものに POLL_PRI。TCP はつながると listen のものに POLL_IN、つないだものに POLL_OUT、データで POLL_IN、urgent は SIGURG
  と POLL_PRI、urgent のバイトが来た POLL_IN、それからデータの POLL_IN (Linux の tcp_urg と tcp_data_queue)、FIN で
  POLL_IN か (両方閉じたか CLOSE なら) POLL_HUP とデータの POLL_IN (tcp_fin)、RST で POLL_ERR、窓があくと POLL_OUT。UDP は
  受けると POLL_IN。FIOSETOWN / SIOCSPGRP / FIOGETOWN / SIOCGPGRP (ソケットだけ)。O_ASYNC のソケットは AF_UNIX のロックなしの
  読み書きをしない (UnixCell::fasync を相手のロックを取らずに見る)。端末は O_ASYNC にしたとき持ち主がなければ、前にいる
  グループ (なければ自分) を持ち主に (Linux の __tty_fasync)。子の口 (とコンソール) はカノニカルなら行が終わるたびに、でなければ
  読めるものがあれば POLL_IN、親の口は子が書いたものとエコーで POLL_IN。aios とちがうところ: 読む人がソケットで待っているとき
  にも POLL_IN を送る (Linux は SOCKWQ_ASYNC_WAITDATA で送らない)
- ファイルのリース (test/lease.c、Linux 7.4-rc3 と 14 行同じ): locks.rs (Linux の fs/locks.c のリース)。F_SETLEASE /
  F_GETLEASE と F_SETDELEG / F_GETDELEG (struct delegation。d_flags と __pad は 0 でないと EINVAL)。開いたファイルごとに 1 つ。
  読むリースは書く口がどこにもないとき (自分も読むだけの口で)、書くリースはほかに開いた口がないとき (Linux の
  lease_open_conflict: 生きているプロセスの fd の表を見て数える)、ほかにリースがあれば書くリースはだめ、外すのを待っている
  ものがあれば新しいものもだめ (EAGAIN)。ディレクトリのリースは EINVAL (delegation は下)、ふつうのファイル
  でないもの (パイプ ...) とまちがった型も EINVAL、持ち主か CAP_LEASE でなければ EACCES、ないものを外すのは EAGAIN。つけると
  O_ASYNC の印がつき (知らせの表に入る)、持ち主がまだなければ自分のプロセスに (Linux の lease_setup)。外すと持ち主と
  F_SETSIG も消える (lease_modify)。ほかの人が開く (sysfile::open_found: 書く口はみな、読む口は書くリースと) か truncate
  すると、リースを持つものに POLL_MSG (si_band 0x441、si_fd) を送り、外すか読むリースに下げるまで待つ (O_NONBLOCK なら
  EWOULDBLOCK、F_GETLEASE はそのあいだ求める型を答える)。lease-break-time (秒、/proc/sys/fs、既定 45) で時間切れ: 外すもの
  は外し、下げるものは下げる。leases-enable が 0 なら新しいリースは EINVAL。閉じたら (最後の参照) 外れる。リースがあるあいだ
  は、ロックなしの open (file::fast_open) をしない (file::LEASES)。aios とちがうところ: exec で開くプログラムは書くリースを
  こわさない
- delegation (test/deleg.c、tmpfs と ext4 で Linux 7.4-rc3 と 24 行同じ): 前は F_SETDELEG もディレクトリは EINVAL、
  delegation をこわすのは開くと truncate だけだった。いまはディレクトリにも読む delegation を置ける (書くものは EINVAL、
  F_SETLEASE はいまも EINVAL: Linux の generic_setlease と fcntl_setlease)。名前と属性を変えるものは、その前に delegation
  をこわし、持ち主に POLL_MSG を送って外すまで待つ (Linux の try_break_deleg と break_deleg_wait。locks.rs の break_lease
  の delegation だけのもの、sysfile.rs の break_deleg): ディレクトリの中に作る (open の O_CREAT、mkdir、mknod、mkfifo、
  symlink、link、unix ソケットの bind)、消す (unlink、rmdir)、名前を変える (元と先のディレクトリ、動くものと上書きされる
  もの: ディレクトリでなければ)、link のつなぐもの、属性 (chmod、chown、utimes、setxattr と removexattr)。見るだけ (stat、
  readdir、中のファイルを読む・書く) と、下のディレクトリの中を変えるのはこわさない。F_SETLEASE のリースはこれではこわれ
  ない (Linux の break_deleg は FL_DELEG だけ)。リースがあるあいだは、ロックなしの作る・消す (fastdir の fast_create と
  fast_unlink) もしない
- dnotify (test/dnotify.c、Linux 7.4-rc3 と 20 行同じ。手本の Linux に CONFIG_DNOTIFY を足した): inotify.rs (Linux の
  fs/notify/dnotify)。fcntl の F_NOTIFY をディレクトリの fd に (ほかは ENOTDIR、0 か DN_MULTISHOT だけなら外す、
  dir-notify-enable が 0 なら EINVAL)。持ち主がまだなければ自分のプロセスに。同じ表の同じファイルにもう一度なら DN_* を
  足す (Linux の attach_dn)。inotify のできごとを届けるところ (deliver) で、中のもの (名前つき) かディレクトリ自身 (IN_ISDIR)
  のできごとなら、DN_CREATE (作る、名前を変えて入る)、DN_DELETE (消す、名前を変えて出る)、DN_MODIFY、DN_ACCESS、
  DN_ATTRIB、DN_RENAME (名前を変えて出るときに、DN_DELETE とは別のできごと: Linux の FS_RENAME) の持ち主に POLL_MSG
  (fasync::send_file)。DN_MULTISHOT がなければ 1 度で外れる。置いたプロセスがそのファイルの fd を閉じると外れる (dup した
  ほうでも: proc::Files::set から vfs::notify::closed。Linux の dnotify_flush)、ファイルの表がなくなっても。見張るあいだは、
  ロックなしの読み書きと作る・消すをしない (inotify と同じ数: ACCESS_WATCHED ほか)
- fanotify (test/fanotify.c を root で、Linux 7.4-rc5 と 853 行同じ。手本の Linux に CONFIG_FANOTIFY と
  CONFIG_FANOTIFY_ACCESS_PERMISSIONS を足した): fanotify.rs (Linux の fs/notify/fanotify)。fanotify_init (CAP_SYS_ADMIN
  がなければ EPERM、フラグの決まりとたしかめる順は Linux と同じ、event_f_flags に O_LARGEFILE を足す、口は
  anon_inode:[fanotify] の O_RDWR|O_NONBLOCK で lseek は何もしない) と fanotify_mark (ファイル・ディレクトリ・マウント・
  ファイルシステムの印、パスなしなら dirfd のもの (パイプも)、ADD / REMOVE / FLUSH (印の種類ごと)、ONDIR と
  EVENT_ON_CHILD、IGNORED_MASK と IGNORE と IGNORED_SURV_MODIFY (EISDIR、EEXIST、ENOTDIR の決まり)、書くために開いて
  いるファイルの IGNORED_MASK は印を作らない、EVICTABLE)。知らせは vfs::notify の 2 つめの口 (FAN: inotify と同じところ
  から。どちらかが見ていれば ACCESS_WATCHED ほかを数える)。親のディレクトリの印は ON_CHILD のときだけ見る (Linux の
  fsnotify_parent)、MODIFY で SURV のない無視の印を消す、fd で知らせるのはふつうのファイルとディレクトリだけ。まだ
  読まれていない同じプロセス・同じファイルのできごとにまとめる (起こさない)、max_queued_events をこえたら Q_OVERFLOW
  を 1 つ (pid 0、fd なし)。read はできごとごとにファイルを開いて fd を渡す (知らせで開いたものと O_PATH は知らせない:
  OpenFile の nonotify。Linux の FMODE_NONOTIFY)、REPORT_TID、REPORT_PIDFD (片づけられたプロセスのものも、cloexec)、
  REPORT_FD_ERROR。FIONREAD と poll と SIGIO、fdinfo (印は新しい順、mflags と fhandle)、fs.fanotify.* の sysctl。
  O_TRUNC と truncate と ftruncate は fd で知らせない (Linux と同じ: fsnotify_change)、readdir は ACCESS。
  許しを待つできごと (FAN_CLASS_CONTENT と PRE_CONTENT のグループ): OPEN_PERM (open: LSM のあと、リース・装置を開く・
  O_TRUNC の前。O_CREAT で作ったものも)、ACCESS_PERM (read、pread、readv、preadv、getdents、splice、sendfile、
  copy_file_range の読むほう: Linux の rw_verify_area)、exec で開くもの (プログラム、#! のインタプリタ、ld.so) は
  OPEN_EXEC_PERM と OPEN_PERM。vfs::notify::perm の口から、グループを優先の高いもの (PRE_CONTENT、CONTENT) から 1 つずつ
  聞き、答えまで眠る (kill でだけ起きる: TASK_KILLABLE。ほかのシグナルは戻ってから)。kill されたら、読まれる前のものは
  ためたものから外し、読まれたものは答えを捨てる。write の答えは fd で探す (FAN_ALLOW / FAN_DENY、PRE_CONTENT だけ
  FAN_DENY_ERRNO、FAN_AUDIT は AUDIT_FANOTIFY の記録、FAN_INFO の規則)。グループを閉じると待っているものは FAN_ALLOW、
  あふれてためられないものも許す。開いたときに許しを待てるグループの印がなかった口は、あとで印が置かれても
  ACCESS_PERM を聞かない (Linux の FMODE_NONOTIFY_PERM。Linux はファイルシステムごとに数え、aios はみなで 1 つ:
  vfs::notify::PERM_WATCHED)。
  exec で開くもの (exec::exec_open: プログラム、#! のインタプリタ、ld.so) は本当の口 (読むだけの OpenFile) で、許しの
  あと OPEN | OPEN_EXEC (Linux の vfs_open の fsnotify_open。inotify には IN_OPEN だけ見せる: inotify_mask_to_arg)。
  exec の中の読み (#! を見る頭、プログラムヘッダ、PT_INTERP の名前、ld.so の ELF のヘッダとプログラムヘッダ、
  PT_GNU_PROPERTY のノート: Linux の prepare_binprm と load_elf_binary と parse_elf_properties の kernel_read) は 1 つ
  ごとに ACCESS_PERM と ACCESS (exec::kread。プログラムの ELF のヘッダは読みなおさない: Linux の bprm->buf)。閉じる
  (CLOSE_NOWRITE) のは、プログラムと ld.so はアドレス空間 (proc::Mm::files: Linux の mm->exe_file と、写した vma の
  vm_file。fork した写しも持つ) を最後に持っていたものが終わるか exec したとき、#! のスクリプトは execve の終わり (Linux
  はどれも fput の task_work なので、積んだのと逆の順: O_CLOEXEC の口、前のプログラム、スクリプト)、しくじった exec と
  AT_EXECVE_CHECK はすぐ。O_TMPFILE で開くものも OPEN_PERM (だめなら作ったものは捨てて、閉じる知らせもない)、
  それから OPEN (Linux の vfs_tmpfile の finish_open と fsnotify_open)。入っているディレクトリの子として名前 "#番号"
  で知らせる (Linux の d_tmpfile。fd のパスは "DIR/#番号 (deleted)" のまま、linkat で名前をつけたあとも)。ほかの
  " (deleted)" のもの (memfd、System V の共有メモリ) は入っているディレクトリがない (vfs::notify::parent)。
  FID で知らせるグループ (FAN_REPORT_FID、DIR_FID、NAME、TARGET_FID。root でなくても作れる: 印は inode だけで、読める
  もの、ほかのプロセスの pid は 0): fd のかわりに情報 (struct fanotify_event_info_fid: f_fsid とファイルハンドル (Linux の
  exportfs_encode_fid、name_to_handle_at の AT_HANDLE_FID と同じもの)、DFID_NAME ならディレクトリのハンドルと名前、
  FAN_RENAME は OLD_DFID_NAME と NEW_DFID_NAME)。fd を渡せないできごともこれで: vfs::notify の entry (CREATE、DELETE:
  その項目の inode も、TARGET_FID のため)、rename (Linux の fsnotify_move の順: RENAME、MOVED_FROM、MOVED_TO、上書き
  したもののリンクの数の ATTRIB、MOVE_SELF)、dentry (chmod・chown・utimes・truncate の ATTRIB と MODIFY: 入っている
  ディレクトリと名前つき。Linux の fsnotify_change)、self_event (リンクの数の ATTRIB、MOVE_SELF)、gone (DELETE_SELF、
  それから印を外す)。印は Linux の fsnotify と同じところを見る (項目のできごとはそのディレクトリ、FAN_RENAME は新しい
  ディレクトリも、子を見ている親、マウント (パスのあるもの)、ファイルシステム)。親と名前は、親が子を見ているときと、
  DIR_FID のグループの印 (ディレクトリでないもの・マウント・ファイルシステムに置くと EVENT_ON_CHILD を足す: Linux と
  同じく fdinfo にも出る) が要るときにつける。知らせる形は Linux の fanotify_alloc_event と copy_info_records_to_user
  のとおり (DIR_FID だけのグループは知らせるディレクトリのないものを捨てる、名前のないディレクトリのものは "."、
  FAN_RENAME の元と新しいものは当たった印で)。同じ中身 (ディレクトリかどうかと RENAME かどうかも) のものはまとめる。
  印を置くときに f_fsid が 0 のファイルシステム (FUSE) はマウントとファイルシステムの印に ENODEV、ハンドルを解けない
  もの (proc など) は EOPNOTSUPP。f_fsid は statfs と同じもの (vfs::statfs: ext4 は s_uuid の前と後ろの xor、tmpfs は
  起動ごとの乱数とファイルシステムの番号から (Linux はマウントごとの乱数の uuid)、ほかは FUSE をのぞいてデバイスの
  番号から: Linux の simple_statfs ほか)。
  マウントの知らせ (FAN_REPORT_MNT: init は CLASS_CONTENT ほか、FID、REPORT_FD_ERROR といっしょなら EINVAL。root で
  なくても作れる): 印はマウントの namespace にだけ (FAN_MARK_MNTNS、/proc/PID/ns/mnt の fd。nsfs のものでなければ
  EINVAL、待てるのは MNT_ATTACH と MNT_DETACH だけ (ONDIR も EINVAL)、root でなければ EPERM、fdinfo は
  "fanotify mnt_ns:番号")。vfs のマウントの表を変えるところから vfs::notify::mnt で (Linux の mnt_notify): mount と
  bind は ATTACH、rbind は写した下のマウントも上から 1 つずつ、MS_MOVE と move_mount は動かしたマウント (上のもの
  だけ) に、pivot_root は前の根それから新しい根に ATTACH|DETACH、umount は DETACH (MNT_DETACH は下のものも上から)、
  はなれたマウント (fsmount、open_tree) を置くと ATTACH。fd は -1 で、マウントの番号 (statx の STATX_MNT_ID_UNIQUE の
  もの) の情報 (種類 7、16 バイト。pidfd の情報のあと) つき、まとめない。ほかの namespace のもの、unshare で写した
  ものは知らせない。aios のマウントはいつも private なので、伝わったマウントの知らせはない。
  中身の前の許し (FAN_PRE_ACCESS: FAN_CLASS_PRE_CONTENT のグループだけ。ONDIR といっしょは EINVAL、HSM を許す
  ファイルシステム (Linux の SB_I_ALLOW_HSM: aios は ext4) でなければ EOPNOTSUPP: tmpfs も): 開いたときに、その
  ファイル (inode、マウント、ファイルシステム、子を見ている親) に FAN_PRE_ACCESS を待つ印があった口 (OpenFile::hsm:
  Linux の FMODE_FSNOTIFY_HSM。あとで置いた印は開きなおすまで聞かない) の、読む (read、pread、readv、preadv、
  sendfile と splice と copy_file_range の読むほう、exec の中の読み: それから ACCESS_PERM)、書く (write、pwrite、
  writev、pwritev、splice と sendfile と copy_file_range の書くほう)、写す (mmap: 写すところ。ページにふれたときは
  知らせない) の前 (file::rw_perm と file::mmap_perm: Linux の rw_verify_area と fsnotify_mmap_perm)。ftruncate と
  truncate はパスで (新しい長さから 0 バイト: Linux の fsnotify_truncate_perm)、O_TRUNC で開くのは知らせない。
  ファイルのどこかを struct fanotify_event_info_range (種類 6、24 バイト: pidfd の情報のあと) で知らせる。はじめは
  ページの境目に切りさげ、終わりは切りあげ (Linux 7.4 で見たもの: ページの中の 0 バイトは 1 ページ、境目の 0 バイトは
  0)。答えは FAN_DENY_ERRNO の errno も (読むのに EIO、書くのに ENOSPC ...)。印がある口は、大きなロックなしの開く・
  読む・書く・写すをしない。
  aios がえらんだちがいは fanotify-read-error と fanotify-fd-perm (許しを待つできごとで読む人が開けなければ、答える fd が
  ないので許さない)。まだないもの: mmap で写したファイルの CLOSE (aios は fd を閉じたとき。Linux は写しを外したとき:
  vma の vm_file。ld.so が開いて写して閉じる libc など)
- FUSE (test/fuse.c を root で、Linux 7.4-rc5 と 211 行同じ。手本の Linux に CONFIG_FUSE_FS を足した): fuse.rs (Linux の
  fs/fuse)。/dev/fuse (10, 229、0666: Linux の devtmpfs は 0600 で、udev の規則が 0666 にする。aios には udev がないので
  カーネルが。テストは許しの bit を見ない) を開いた口を mount -t fuse (fuse.NAME も。MS_RDONLY ならファイルシステムも読むだけ) の fd= にわたすと、その下のシステムコールが
  要求 (fuse.h の 7.47 の形) になってサーバーに読まれる。マウントのオプション (fd、rootmode、user_id、group_id は要る、
  default_permissions、allow_other、max_read、subtype。ほかと blksize は EINVAL、fd が /dev/fuse でなければ EINVAL、閉じて
  いれば EBADF) と mountinfo の形は Linux と同じ。INIT はマウントのときに送って答えを待たず、ほかの要求は INIT の答えまで
  待つ (SIGKILL でだけ起きる)。/dev/fuse の read は割りこみが先、入れ物が max(8192, 80 + max_write) より小さければ EINVAL、
  入らない要求は待つ人に EIO、マウントの前は EPERM、切れたら ENODEV (read と readv は sysfile の 64 KiB ずつに分けない:
  FileOps::readv)。write の決まり (短い、長さがちがう、error が正か -512 以下は EINVAL、知らない unique は ENOENT、形の
  まちがいは書いた人に EINVAL で待つ人に EIO、割りこみの答えの ENOSYS と EAGAIN) と知らせ (INVAL_INODE、INVAL_ENTRY、
  DELETE) も。待つのは 3 つの段 (どのシグナルでも起きて INTERRUPT を送る、SIGKILL でまだ読まれていなければ取りさげて
  EINTR、あとは答えまで)。名前と属性は entry_valid と attr_valid のあいだ覚え (0 は覚えない、nodeid 0 の答えは「ない」を
  覚える)、READ と READDIR と READLINK のあとの stat は GETATTR で聞きなおす (Linux の inval_mask の atime)。開いた口
  ごとに OPEN / OPENDIR の fh (vfs::Inode::open_file が開いた口の inode を作る)、close のたびに FLUSH (その答えが close の
  答え: Inode::flush。dup3 と close_range で閉じたものも。exit と exec の O_CLOEXEC では送らない)、最後の口で RELEASE (待たない)。読むのはページのキャッシュ (先読みは max_pages と max_read まで、
  終わりより先は読まない、FOPEN_KEEP_CACHE でなければ開くときに捨てる) か FOPEN_DIRECT_IO、書くのはそのまま WRITE。
  READDIR は getdents64 から (Inode::getdents)、ioctl は _IOC の大きさで (FIONREAD は VFS が)、getxattr / listxattr は
  大きさのまま (ERANGE もサーバーが)、statfs は STATFS (Inode::try_statfs。ほかの人には種類だけ)、access(2) と chdir は
  ACCESS (F_OK も)。allow_other がなければ、uid / gid がみなマウントした人のものでないプロセスは EACCES。
  default_permissions がなければ mode を見ない (ふつうのファイルを動かすのだけは x がどれかに要る)。許しを見るときは
  (Inode::permission。default_permissions か、ふつうのファイルを動かすとき) 覚えた属性が古ければ GETATTR で聞きなおし
  てから、default_permissions で EACCES ならまだ聞きなおしていなければもう 1 度 (Linux の fuse_permission。根ははじめ
  rootmode だけで持ち主が 0 なので、root でない人のマウントの根を stat する前に通るとき。前は EACCES だった)。umount でどの
  名前空間からもなくなったら (Inode::unmounted)、/dev/fuse の口がみな閉じたら切る (待っている要求は ECONNABORTED、
  これからは ENOTCONN)。読み書きと getdents は開いたファイルを借りたまま眠らない (Inode::sleeps)。st_blksize は
  サーバーの答え (file::Stat の blksize)。ないもの: INIT で知らせる機能は aios が受けられるもの (ASYNC_READ、BIG_WRITES、
  HAS_IOCTL_DIR、NO_OPEN_SUPPORT、PARALLEL_DIROPS、MAX_PAGES、NO_OPENDIR_SUPPORT) だけで、READDIRPLUS、WRITEBACK_CACHE、
  POSIX_ACL、SPLICE、passthrough、io_uring はない。FORGET は送らない (マウントのあいだ覚える)、O_CREAT は CREATE でなく
  MKNOD と OPEN、mmap の MAP_SHARED、POLL、NOTIFY_STORE / RETRIEVE、fuseblk と fusectl もない。
  root でない人は fuse3 のパッケージ (libfuse) の setuid の fusermount3 でマウントする (setfsuid で自分になって
  /dev/fuse を開き、自分の書けるディレクトリに nosuid,nodev と user_id= / group_id= に自分で。fd は _FUSE_COMMFD の
  ソケットで返す)。外すのは fusermount3 -u (-z で lazy)。/etc/mtab の user_id= で自分のものかを見るので、ほかの人のものは
  「entry not found」。/etc/mtab は Linux のディストリビューションと同じく ../proc/self/mounts へのリンク (fs.rs が起動の
  ときに置く。前は起動のときのマウントを書いたふつうのファイルで、あとのマウントが載らなかった)。mcpfs (fuser) も root で
  なければこれを呼ぶ: `mcpfs-fusefs mount stdio:// ~/mcp -- aigpt server` で、アイの記憶の MCP のツールが
  `~/mcp/tools/read_core` のようなコマンドになる。サーバーが死ねば ENOTCONN で、`fusermount3 -u ~/mcp` で外す
- perf の PERF_RECORD_MMAP / MMAP2 (test/perf4.c、Linux 7.4-rc3 と 11 行同じ): perf record が新しく写したライブラリを知る。
  attr.mmap か mmap2 なら実行できる写し、mmap_data なら読み書きのものも (MISC_MMAP_DATA の印)。きっかけは mmap (Linux の
  mmap_region の perf_event_mmap)、実行できなかったところを実行できるようにした mprotect (mprotect_fixup)、exec の
  新しいプログラムの領域 (ここではまとめて番地の順に)。pgoff はバイト (無名なら番地: Linux の vm_pgoff << PAGE_SHIFT)、
  名前は /proc/PID/maps と同じ (proc::map_names、無名は //anon、装置の写しは anon_inode:[perf_event] など)。MMAP2 は
  maj と min、ino、prot、flags (MAP_SHARED か MAP_PRIVATE)。記録をとるものがあるあいだ (proc::PERF_MMAP) は、mmap の
  速い道 (syscall.rs の fast) をとおらない。vm.rs の MapRec と map_recs は /proc/PID/maps と perf でいっしょに
- perf のあふれの SIGIO と PERF_EVENT_IOC_REFRESH (test/perf5.c、Linux 7.4-rc3 と 12 行同じ): perf の fd は O_ASYNC を
  持てる (Linux の perf_fasync: fasync.rs の表、鍵はイベント)。サンプリングのものがあふれるたびに持ち主に POLL_IN (F_SETSIG の
  シグナルなら si_band と si_fd。Linux の perf_event_wakeup の kill_fasync)。IOC_REFRESH(n) は n を event_limit に足して
  動かし、あふれるたびに 1 減らして、0 になったら止めて POLL_HUP (Linux の __perf_event_overflow)。数えるだけのものと inherit
  のものは EINVAL。テストはページフォルトで (ブレークポイントは、シグナルで 1 命令越えが切れて同じところでまた当たる: arm64
  の Linux も同じ)
- perf の MMAP2 の build id (test/perf6.c、Linux 7.4-rc3 と 10 行同じ): attr.build_id と mmap2 なら、写したファイルが ELF
  (実行ファイルか共有ライブラリ) で NT_GNU_BUILD_ID があれば、maj / min / ino / ino_generation のかわりに build id の大きさ
  (1 バイトと 3 バイトの 0) と 20 バイト (のこりは 0)、PERF_RECORD_MISC_MMAP_BUILD_ID (0x4000) の印 (Linux の
  perf_event_mmap_output と lib/buildid.c)。ファイルのはじめの ELF ヘッダからプログラムヘッダの PT_NOTE を読む (写した
  ところがはじめでなくても)。無名のもの、ELF でないものはふつうの maj / min / ino。mmap2 なしの build_id は何もしない
  (vm::MapRec に写したファイル)
- perf の CPU ごとのイベント (test/perf7.c、root で Linux 7.4-rc3 と 8 行同じ): pid -1 と cpu >= 0 (perf stat -a、perf top)
  は、その CPU のみなの数 (proc::CPU_SW: ページフォルト、小さい / 大きいフォルト、切りかえ、ほかの CPU からの移り。自分の
  CPU のものだけを足す) と、時計 (cpu-clock、task-clock) は有効だった時間。paranoid が 0 より上なら CAP_PERFMON (でなければ
  EACCES)、ない CPU と pid も cpu も -1 は EINVAL。グループのリーダーは同じ相手 (スレッドか CPU)。CPU ごとのものは相手が
  終わらない (POLLHUP にならない)。サンプリングは、その CPU で EL0 で鳴った tick とフォルトで。pid と cpu の両方なら、その
  スレッドがその CPU にいるあいだの差だけ。テストは sched_setaffinity で CPU 0 に固定して (CPU の割りあてが要った)
- perf のサンプリングの間 (test/perf8.c、Linux 7.4-rc3 と 9 行同じ): 前は間を 1 つ持つだけで、freq のものは間 1 のまま
  (時計のものは 1e9 / freq ns)、PERF_EVENT_IOC_PERIOD はたしかめるだけだった。いまは Linux の hw.sample_period・last_period・
  period_left と同じ: のこりが 0 に届いたらあふれ、次の間は前の間で数える (perf_swevent_set_period)。PERIOD を読む決まった
  間のソフトウェアのものは、間で割らずに 1 回ごとに 1 つ (PERIOD はその数: Linux の perf_swevent_event、2011 年の「don't
  divide events if it has field period」)。freq のもの (page-faults など) ははじめ間 1 から、あふれるたび (前から 2 tick より
  短ければ、その時間に前の間の数) と tick ごと (その tick に見た数) に、1 秒に freq 回になる間 (数 × 1e9 / (時間 × freq)) へ
  差の 1/8 ずつなおす (perf_adjust_period)。時計のもの (task-clock、cpu-clock) は freq を 1e9 / freq ns の決まった間にして
  freq をやめ (perf_swevent_init_hrtimer)、サンプルの PERIOD ははじめの間のまま、IOC_PERIOD は間を変える (freq の上限を
  見ない)。ほかの IOC_PERIOD は freq か間を変えて、のこりを 0 に。時計のサンプルは前は tick (10 ms) ごとだけだったが、
  間が tick より短ければ timer::hr_arm で CPU のタイマを期限にも鳴らす (Linux の hrtimer のかわり。timer.rs は CPU ごとに
  次の tick と期限を持ち、期限だけで鳴ったときは tick にしない: 時間の数え、タイムスライス、時刻は tick だけ)。
- perf のあふれすぎの止め (test/perf9.c、root で Linux 7.4-rc3 と 7 行同じ。手本の Linux に HIGH_RES_TIMERS を足した:
  なければ時計のサンプルが tick ごとにしか来ず止まらない): あふれを CPU ごとの tick の番号 (Linux の perf_throttled_seq)
  で数え、時計のもの (hrtimer で鳴らすもの: throttle 1) は 1 tick に perf_event_max_sample_rate / HZ (切り上げ。aios は
  HZ 100 で既定 1000、手本は HZ 250) に届いたら、グループごと止めて PERF_RECORD_THROTTLE (time、id、stream_id。リーダー
  だけ) を書き、そのサンプルも書く。次の tick で PERF_RECORD_UNTHROTTLE を書いてまた動かす (perf_adjust_freq_unthr_events)。
  止まっているあいだも数は進む。ソフトウェアのできごとの 1 つめのあふれは止めない (perf_swevent_overflow の throttle 0)。
  perf_cpu_time_max_percent が 0 か 100 なら perf_event_max_sample_rate は書けない (EINVAL)。時計の期限は 10 us より
  短くしない (Linux の hrtimer と同じ)
- CPU の PMU (test/pmu.c、Linux 7.4-rc3 と 17 行同じ。手本の Linux に ARM_PMU と ARM_PMUV3 を足した): pmu.rs (Linux の
  drivers/perf/arm_pmuv3.c)。DTB の arm,armv8-pmuv3 があり ID_AA64DFR0.PMUVer が PMUv3 なら、PMCR.N (QEMU は 6) と
  PMCEID を読み、PPI (QEMU は 23) を有効に (2 つめからの CPU は初めてスレッドを走らせるとき)。perf の種類は armv8_pmuv3
  の 8 (Linux の空き番号: cpu_clock と task_clock が 6 と 7)、/sys/bus/event_source/devices/armv8_pmuv3 に type、cpus、
  format (event、long、rdpmc、threshold ...)、events (PMCEID にあるもの: QEMU の cortex-a72 は cpu_cycles だけ、max は
  stall も)、caps。PERF_TYPE_HARDWARE / HW_CACHE / RAW / 8 は Linux の __armv8_pmuv3_map_event と同じ (表にないもの・
  PMCEID にないものは ENOENT、範囲の外は EINVAL、RAW は下の 16 ビットでどれでも、CHAIN は EINVAL、拡げた番号 (config の
  上 32 ビット)、exclude_idle は EOPNOTSUPP、threshold は EINVAL)。exclude_user / kernel / hv は PMEVTYPER の U / P /
  NSH。グループはカウンタに入るか見る (止めたメンバーは数えない: Linux の validate_group)。数えるのはスレッドが走って
  いるあいだだけ: スケジューラがスレッドを走らせる前に、そのスレッドの有効なものをカウンタにわりあてて (cycles は
  PMCCNTR、ほかは PMEVCNTRn、64 ビットのものは PMUv3p5 より前なら 2 つをつなぐ) 書き、止まったら読んで足す (perf.rs の
  HW_RUNS: Linux の perf_event_task_sched_in / out)。間は Linux の armpmu_event_set_period (-left を書く。数えるだけの
  ものはカウンタの半分)、あふれは PMU の割り込み (EL0 で鳴ったらすぐサンプル、EL1 なら次に EL0 の tick か止まった
  ところで)。QEMU (TCG) の cycles は 1 ns に 1。mmap の頭のページには arm64 の時刻の変換 (cap_user_time、time_zero、
  time_short、time_mult と time_shift、57 ビットの time_mask: Linux の arch_perf_update_userpage) も。
  まだないもの: ACPI の機械の PMU (armv8_pmuv3_0)
- rdpmc (ユーザーから PMU のカウンタを読む。test/rdpmc.c、root で Linux 7.4-rc3 と 6 行同じ): /proc/sys/kernel/perf_user_access
  (0 か 1。Linux の arm64 と同じく既定 0)。config1:1 (rdpmc) のもの (スレッドのものだけ: CPU ごとのものは EINVAL) は、mmap
  のページの cap_user_rdpmc を 1、pmc_width を 64 ビットのものは 64、ほかは 32 に (perf_user_access によらない: Linux の
  arch_perf_update_userpage)。カウンタに入れたときと出したときに、ページの lock を 2 つ進めるあいだに index (カウンタの
  番号 + 1。PMCCNTR は 32) と offset (ユーザーは offset とカウンタを pmc_width で符号をのばして足す: 32 ビットのものの
  bias も) を書く (Linux の perf_event_update_userpage)。perf_user_access が 1 で rdpmc のものがカウンタにいるあいだは
  PMUSERENR_EL0 の ER と CR を立て、使わないカウンタは 0 にする (Linux の armv8pmu_enable_user_access: ほかのスレッドの
  数を見せない)。出すときは外す
- CPU ごとの PMU のもの (pid -1、cpu >= 0: perf stat -a と perf record -a の cycles。test/pmucpu.c、root で Linux 7.4-rc3 と
  7 行同じ): 前は CPU ごとのものはソフトウェアのものだけで、PMU のものは 0 のままだった。いまはその CPU でスレッドが走る
  あいだ、スレッドのものより先にカウンタに入れ (Linux の順: CPU の pinned、タスクの pinned、CPU の flexible、タスクの
  flexible)、スレッドが切りかわるたびに読んで足す (HW_RUNS の鍵はスレッドの番号のかわりに CPU: cpu_key)。読むときは、
  その CPU なら、いまのカウンタの差も (ほかの CPU のものは、その CPU で前に切りかわったときまで: Linux は IPI でその CPU に
  読ませる)。あふれはその CPU のものとして、走っているスレッドのサンプルに (perf record -a)。開いたとき・有効にしたときは、
  いまの CPU のものならすぐカウンタに。ちがい: 仕事のない CPU (idle) では数えない (exclude_kernel なら Linux も同じ)
- PMU のカウンタが足りないときの回し (multiplex。test/perfmux.c、Linux 7.4-rc3 と 6 行同じ): 前はスレッドが走りはじめる
  ときにイベントを 1 つずつ空いたカウンタに入れ、入らないものは数えないまま time_running は time_enabled と同じだった
  (perf stat の見積もりがくるう)。グループのメンバーも、入ったものだけ数えていた。いまは Linux の merge_sched_in と
  同じく、グループごとにまとめて入れ (pinned のものが先)、入らないグループがあればあとのものは入れず (can_add_hw)、
  そのスレッドの tick (EL0) ごとに、先頭のグループをうしろへ回す (perf_rotate_context。Linux は
  perf_event_mux_interval_ms の 4 ms ごと、aios は tick の 10 ms ごと)。time_running は、カウンタに入れずに待ったことが
  あれば、カウンタにいたあいだ (スレッドの走った時間で: HwRun の run と missed)。ずっと入っていれば time_enabled と同じ
  (Linux と同じ)。グループのメンバーは同じ時刻に入り出るので同じ。有効・無効にするときは、先にカウンタを読んで止めて
  から写す (グループのものを同じ時刻で)。止めて開いたもの (disabled) は、グループに入るかを見るとき数えない (Linux の
  validate_event と同じ、前から)
- tick より細かい眠り (test/hrsleep.c、Linux 7.4-rc3 (HIGH_RES_TIMERS) と 12 行同じ。test/cpuclock.c も 47 行同じに):
  前は眠りの期限がみな tick (10 ms) で、nanosleep(300 us) も poll(1 ms) も 10 ms 待っていた。いまは nanosleep、
  clock_nanosleep (TIMER_ABSTIME も)、poll、ppoll、select、epoll_wait、epoll_pwait2、futex の待ち (と PI ロック)、
  sigtimedwait の期限を起動からの ns で持ち (proc::sleep_until_ns: Proc::wake_ns。wake_at は切り上げた tick で念の
  ため)、眠る CPU のタイマをその時刻にも鳴らす (timer::hr_arm)。タイマの割り込みのたびに (tick でも期限だけのもの
  でも、どの CPU でも) 期限の来たものを起こし、まだのもののいちばん近いもので鳴らしなおす (proc::wake_expired_ns。
  精しい期限で眠るものがなければ見ない)。仕事のない CPU も、期限があればタイマを止めずにそのときだけ鳴らす。
  clock_getres は REALTIME、MONOTONIC、MONOTONIC_RAW、BOOTTIME、TAI が 1 ns (Linux の hrtimer_resolution)、COARSE は
  tick。tick のままのもの: ソケットの SO_RCVTIMEO と SO_SNDTIMEO、端末の VTIME (Linux も jiffies: sock_set_timeout、n_tty)
- tick より細かいタイマ (test/hrtimers.c、Linux 7.4-rc3 と 5 行同じ): 前は timerfd、POSIX タイマー、itimer (ITIMER_REAL) の
  期限を cpu0 の tick ごとに見ていて、1 ms のくり返しも 10 ms ごと (itimer と POSIX タイマーは間も tick にまるめ、getitimer の
  間が 10000 us) だった。いまは期限も間も起動からの ns で持ち、timer.rs の「精しい期限で呼ぶもの」の表 (timer::hr_hook。
  Linux の hrtimer の、鳴ったら呼ぶもの) に timerfd::hr と posix_timers::hr を置く: 決めたとき (timerfd_settime、
  timer_settime、setitimer) に timer::hr_at でその CPU のタイマを期限に鳴らし、タイマの割り込みのたびに (どの CPU でも)
  timer::hr_run が期限の来たものを呼ぶ。呼ばれたものは期限の来たものを鳴らし、のこりのいちばん近い期限を返す (それで
  鳴らしなおす。くり返しで割り込みが続かないよう、次は少なくとも 10 us あと)。くり返しの次の期限は間の目盛りの上 (Linux の
  hrtimer_forward: 遅れても目盛りはずれない)、とばした数は timer_getoverrun に。timerfd の read も期限 (ns) まで眠る。
  getitimer ののこりは、動いていれば少なくとも 1 us (Linux の itimer_get_remtime)。CPU の時計のものは前と同じ tick ごと。
  CPU のタイマ (timer.rs の HR) は期限を 1 つしか持たないので、3 つのことで期限が消えて、cpu0 の次の tick (10 ms) まで
  鳴らないことがあった (眠っている 100 us の itimer と POSIX タイマーが 100 ms で 40 回ほど。Linux は 530 回): 過ぎたが
  割り込みを止めたカーネルの中でまだ見ていない期限を、あとの期限で上書きした (hr_arm: itimer を受けとって鳴らしなおした
  すぐあとの nanosleep)、ひまな CPU が眠るとき過ぎた期限ならタイマを止めた (timer::idle)、ほかの期限で鳴ったとき来て
  いないものを忘れた。いまは過ぎた期限も割り込みで見るまで残し、眠るときも鳴らしたまま、hr_run が 1 tick より近い来て
  いない期限を鳴らしなおす (眠りの proc::wake_expired_ns と同じ)。カウンタの目盛りも切り上げる (切り捨てると、鳴った
  ときにまだ期限の数 ns 前で見すごす)。いまは 100 ms で 400〜500 回、10 ms のすきまはない
- POSIX タイマーのシグナルはタイマーごとに 1 つ、くり返しは受けとったときに鳴らしなおす (test/timerovr.c と test/itimerq.c、
  Linux 7.4-rc3 と 8 行と 6 行同じ): 前は鳴るたびにシグナルを送っていて、RT シグナルを止めたまま 1 ms のタイマーを 100 ms
  置くと 100 こたまり、si_overrun はいつも 0。itimer も SIGALRM を止めたまま鳴りつづけていた。いまは Linux と同じく、
  POSIX タイマーはシグナルを送ったら受けとられるまで止め (PosixTimer の queued。くり返しの期限は鳴った時刻のまま)、
  受けとるとき (signal::dequeue が posix_timers::dequeued を呼ぶ: signal::on_dequeue。Linux の posixtimer_deliver_signal)
  に間の目盛りで鳴らしなおして、とばした数を si_overrun と timer_getoverrun (Linux の it_overrun_last) に。signalfd の
  ssi_overrun も。送ったシグナルには印 (SigInfo の addr) をつけ、来ているあいだに timer_settime か timer_delete された
  ものは受けとるときに捨てる (sigpending には見えている: Linux の it_signal_seq)。来ているあいだの timer_gettime は、目盛りで
  先へ送ったのこりを見せる (Linux の common_timer_get)。itimer (ITIMER_REAL) も鳴ったら止め (getitimer ののこりは 0)、
  SIGALRM を受けとったときに鳴った時刻からの目盛りで鳴らしなおす (Linux の dequeue_signal。無視されて捨てられれば止まった
  まま)。ちがい: 無視されて捨てられた POSIX タイマーのシグナルは、tick (cpu0) で見つけて鳴らしなおす (Linux 6.13 からは
  無視しているあいだ止め、無視をやめたら鳴らしなおす)
- CHECKPOINT_RESTORE のもの (test/kcmp.c、Linux 7.4-rc3 と 44 行同じ。root でも): 手本の Linux に CHECKPOINT_RESTORE を
  入れた (ふつうの配布の Linux と同じ)。kcmp (272: kcmp.rs。Linux の CONFIG_KCMP) は、2 つのスレッドが開いたファイル
  (KCMP_FILE)、アドレス空間 (VM)、fd の表 (FILES)、cwd と root (FS)、シグナルのハンドラ (SIGHAND)、SEM_UNDO (SYSVSEM)、
  epoll に入れたもの (EPOLL_TFD: struct kcmp_epoll_slot。epoll でなければ EINVAL、入っていなければ ENOENT) を分けているかを、
  番地を起動ごとの乱数でまぜてくらべる (Linux の kcmp_ptr: 0 同じ、1 と 2 は並び)。見てよいかは ptrace の READ_REALCREDS
  (ほかの人のものは EPERM)。CRIU と、Mesa の DRM の fd くらべ (os_same_file_description) が使う。ちがい: aios は fd の表と
  cwd・root を 1 つ (proc::Files) に持つので FILES と FS は同じ答え、KCMP_IO はいつも同じ (Linux の io_context がないとき)。
  /proc/PID/timers (POSIX タイマーを新しいものから: ID、シグナルと値、notify、ClockID。CPU の時計は Linux の PROCESS_CLOCK
  -6 と THREAD_CLOCK -2)。timer_create の ID は使いまわさずに増やす (Linux の next_posix_timer_id。前は空いたいちばん小さい
  ID)、sevp がなければ値は 0 (Linux 7.4 と同じ。前は ID)。/proc/PID/task/TID/children (子の pid と空白。ちがい: aios は子の
  並びを代表スレッドに持つ)。/proc/sys/kernel/ns_last_pid (いまの PID の namespace でさいごに渡した番号。0666 で、書くのは
  CAP_CHECKPOINT_RESTORE か CAP_SYS_ADMIN。書けば次の fork はその次。ちがい: aios は番号を使いまわさないので、いまより前の
  値は受けて何もしない)。prctl の PR_GET_TID_ADDRESS (set_tid_address の番地)。そのとき見つけたもの: プロセスに来たシグナルを
  預けるスレッドを、sigwaitinfo などでそれを待っているものからも選ぶ (Linux の wants_signal。前はブロックしていないものだけ
  から選び、ほかのスレッドが既定の動作で終わらせていた)
- TCP がつながりの表から外れたあと (test/tcpunhash.c、Linux 7.4-rc3 と 18 行同じ): Linux 7.4 は、ソケットが ehash か listen の
  表から外れるとき (inet_unhash) の状態を覚え (unhashed_state)、つながろうとした・つながったものはもう listen できず
  (__inet_hash: EINVAL。ポートはとったまま)、listen していたものはもう connect できない (__inet_hash_connect: EINVAL)。
  aios も Inet の unhashed に覚える (tcp_done、tcp_disconnect、外の口の RST と終わり: CLOSE にする前の状態。CLOSE の
  ものと、ポートをとる前にしくじった connect は覚えない)。accept した子は新しく。sysdiff (ext4、op 100、種 300) で見つけた。
  そのとき、ほかに 2 つを sysdiff.c で: AF_UNIX の OOB を読みとばしたあとの FIONREAD (手本の Linux のまちがい unix-oob-inq)、
  エラーが残っていた TCP の send-notconn のまね (まねない)。これで種 8001〜8300 (op 100) は ext4 も tmpfs も 300 case 同じ
- atime (test/atime.c、root で ext4 と tmpfs とマウントの印で Linux と 5 行同じ): 前は持たなかった (stat の atime は mtime、
  utimensat の atime は捨てていた)。いまは ext4 は inode の i_atime (秒)、tmpfs は自分の属性に持ち、stat と statx に出す。
  utimensat は atime も決め、ctime をいまに (Linux の notify_change。前は ctime を変えなかった)。読んだら (read、pread、
  readv、mmap、getdents、splice、exec のプログラムと ld.so) vfs::file_accessed (Linux の file_accessed と touch_atime) が
  relatime の決まりで変える: atime が mtime か ctime より前 (同じも) か、1 日より前のときだけ、いまと同じなら書かない。
  strictatime のマウントはいつも、noatime と、nodiratime のマウントのディレクトリ、O_NOATIME、chattr +A、読むだけの
  マウントは変えない。書くのも stat も変えない。大きなロックなしの read、pread、getdents、mmap は、変えるかもしれなければ
  ふつうの道へ: ext4 の inode ごとに「変えなくてよい (いつまで)」を表に覚え (statc::atime_learn。inode を書けば版が
  進んで古くなる)、なければ inode の時刻をロックなしで読んで (fast_meta) relatime の決まりを見る。覚えるのは、どの
  マウントから読んでも同じになるわけだけ (ext4 を strictatime でマウントしたことがあれば覚えを使わない)。fsbench の
  read-4k (作ったばかりのファイルをはじめて読む) は 1.1 倍 (Linux も atime を書く)
- cwd からの相対パスの許可 (test/cwdperm.c、root で ext4 と tmpfs で Linux と同じ): Linux は cwd (と開いているディレクトリ)
  から先だけを通れればよい (0700 のディレクトリの中に cd してから setuid した人も、cwd の中は使える)。aios のパスの覚えと
  ロックなしの stat の表は根からのパスで引くので、上のディレクトリが通れないと EACCES だった。いまは、根からたどって
  EACCES になったときだけ、cwd の inode (許可を見ずに: vfs::cwd_inode) から 1 つずつたどりなおす (lookup_resolve: ..
  も Linux と同じく、通るディレクトリごとに x を見る)。通れる人の道 (覚えから答える) は変わらない。unlink と rmdir は、
  親に書けなくても、ないものは ENOENT (Linux は名前を引いてから may_delete)
- chattr の印と file_getattr / file_setattr (Linux 6.17。test/chattr.c、root で ext4 と tmpfs で Linux と 40 行同じ): ext4 の
  inode の印 (i_flags) を Linux の fs/ext4 と同じに: FS_IOC_GETFLAGS は見える印 (ふつうのファイルは PROJINHERIT を落とす)、
  SETFLAGS は見えない印 EOPNOTSUPP、変えられない印は落とし、種類に合わない印 (ファイルの DIRSYNC など) は EOPNOTSUPP、
  +i のあいだにほかの印を変えるのは EPERM。持ち主か CAP_FOWNER、+i と +a を変えるのは CAP_LINUX_IMMUTABLE (Linux の
  vfs_fileattr_set)、読むだけのマウントは EROFS。新しいものは親の印を受けつぐ (NODUMP、NOATIME、SYNC、DIRSYNC ...: Linux の
  EXT4_FL_INHERITED)。FS_IOC_FSGETXATTR / FSSETXATTR と file_getattr / file_setattr は xflags (共通の印) で、大きさは 24 から
  4096 (残りは 0 に、受けとるときは 0 でなければ E2BIG)、知らない xflags は EINVAL (ioctl は EOPNOTSUPP)、projid は project
  の機能がないので 0 だけ。+i (変えられない) は書くための open、前に開いた口からの write、truncate と ftruncate、fallocate、
  unlink、rename、link、chmod、chown、utimensat、xattr を EPERM に、ディレクトリなら中に作る・消すのも。+a (足すだけ) は
  O_APPEND のない書く口、O_TRUNC、F_SETFL で O_APPEND を外す、切りつめ、穴あけ、消す・名前を変える・リンク、chmod、
  時刻を決める utimensat が EPERM、書ける口での共有の mmap が EACCES、書きこみはどの口・pwrite でも終わりに (Linux の
  IS_APPEND。aios がえらんだちがい pwrite-append は印のないものだけ)。ディレクトリの +a は作るのはよく、消すのは EPERM。
  ないもの: ファイルごとのデータのジャーナル (JOURNAL_DATA を変える) と extent とブロックの表の入れかえ (EXTENTS を変える)
  は EOPNOTSUPP、+S と +D (書いたらすぐディスクへ) は印だけ、atime (aios は atime を持たない: stat の atime は mtime) なので
  +A も印だけ。tmpfs は手本の Linux の設定 (CONFIG_TMPFS_XATTR なし) と同じく印を持たない (ENOTTY / EOPNOTSUPP)
- statmount と listmount (Linux 6.8、7.4 の形。newmount.rs、test/statmount.c、root で Linux と 27 行同じ): mnt_id_req を
  Linux の copy_mnt_id_req の順に読み (大きさ E2BIG / EINVAL / EFAULT、知らないところ E2BIG、番号が 2^31 以下は EINVAL)、
  namespace は mnt_ns_id (なければ ENOENT)、mnt_ns_fd (nsfs の口。ほかは EINVAL)、いまのもの。statmount は Linux の
  do_statmount の順に入れる: ファイルシステム (st_dev と同じ装置、magic、SB_RDONLY)、マウント (64 ビットの番号と親、
  mountinfo の番号、印、伝わり方はいつも MS_PRIVATE)、文字 (種類、根、root から見たマウント先、オプション、その並び、
  もと。はじめに空の文字、それぞれ NUL で終わり、入らなければ EOVERFLOW、size は決まったところ 512 + 文字)、namespace
  の番号、STATMOUNT_SUPPORTED_MASK。STATMOUNT_BY_FD は口のマウント (はなれたマウントは ENOENT)。listmount はもとの
  マウント (LSMT_ROOT は根も) の下にあるものを番号の順に (LISTMOUNT_REVERSE は逆)、param の次から nr こまで。新しい
  namespace の番号は根のマウントから (Linux の copy_tree)。ないもの: 伝わり方 (peer、master、propagate_from は 0)、
  セキュリティのオプション、subtype、idmap
- tmpfs のオプション (tmpfs::Options): mount(2) の data も fsconfig と同じに読み (mode、uid、gid、size、nr_blocks、
  nr_inodes、noswap ほか。知らないものは EINVAL。前は data を読みとばして、いつも 1777 だった)、根の mode と持ち主に
  し、Linux の shmem_show_options と同じ文字 (",size=1024k,mode=755") をファイルシステムに覚えて、mountinfo の終わりの
  欄と /proc/mounts と statmount に出す。/proc/mounts の印も Linux の show_vfsmnt の形 (rw,nosuid,...,relatime と
  オプション)。aios は size と nr_inodes の上限は見ない (どの tmpfs も RAM の半分まで)。MS_RDONLY の新しい tmpfs は
  ファイルシステムも読むだけ (SB_RDONLY)、MS_REMOUNT は MS_BIND がなければファイルシステムも (do_remount)。remount も
  umount と同じく、前は根の inode でさがしていたので bind したあとのほうを変えていた。いまはパスのマウント
- 使っているマウントの umount (vfs::umount、test/umountbusy.c、root で Linux と 15 行同じ): Linux の do_umount と
  propagate_mount_busy のように、下のマウントがある (重ねたものも) か、その namespace のプロセスが中のものを使っていれば
  EBUSY。使っているものは proc::each_path_in_mnt: 開いたファイル (O_PATH も、マウントの根のディレクトリも。ほかの
  プロセスに受けついだものも)、cwd と root、写したファイル (fd を閉じた mmap、動かしているプログラム)。持ち主のマウントは
  パスをふくむいちばん深いもの、同じところに重ねたものはそのファイルのファイルシステムのもの (下のマウントで開いた
  ファイルは上のマウントを止めない)。bind はマウントごと、ほかのマウントの namespace の cwd は数えない。MNT_DETACH は
  使っていても外し (開いた fd はそのまま読める)、MNT_FORCE はふつうと同じ (tmpfs と ext4 は umount_begin がない)。
  MNT_EXPIRE は 1 回目に印をつけて EAGAIN、2 回目に外す (使っていれば EBUSY、DETACH か FORCE といっしょ、chroot の根
  なら EINVAL)。前は、外すマウントを根の inode でさがしていたので、bind した (根が同じ) あとのほうを外していた。いまは
  パスのマウント。ないもの: たどるたびに MNT_EXPIRE の印を消すこと (Linux の mntput)、装置 (/dev/null など)、名前の
  あるパイプ、bind したソケットで使っているもの (パスを持たない)
- vmsplice (splice.rs、extra。test/vmsplice.c、Linux と 23 行同じ): Linux の fs/splice.c と同じ順で flags (SPLICE_F_ALL
  のほかは EINVAL)、fd (開いていない・O_PATH・読めも書けもしない口は EBADF)、iovec (1024 まで、長さが負は EINVAL、
  ユーザーの場所の外は EFAULT) を見て、長さの和が 0 なら 0 (パイプでなくても)、パイプでなければ EBADF。書ける口なら
  手もとのメモリをパイプへ: 入れ物の 1 ページの中のかけらごとに足さない箱ひとつ (同じページでも入れ物がちがえば別の箱、
  あとの write もそこに足さない)、あいた箱の分だけ入れ、とちゅうでさわれなければそこまで、読み手がいなければ EPIPE と
  SIGPIPE。読める口ならパイプから手もとへ (入っている分を入れ物に順に)。待つのは SPLICE_F_NONBLOCK がないときだけで、
  fd の O_NONBLOCK は見ない (Linux と同じ)。入れるのはそのときの写し (aios がえらんだちがい vmsplice-snapshot)
- のこり (Linux にあって aios で ENOSYS): ptrace、file_getattr・file_setattr など
- gcc-libs (pkg/c/gcc-libs、GCC 16.2.0): musl 用の libstdc++.so.6 だけ (binutils と musl の sysroot から GCC のクロスを
  作り、libgcc と libstdc++-v3 まで。Alpine と同じく symvers なし)。libgcc_s.so.1 は libunwind のパッケージ (LLVM の
  libunwind) のものを使う (libstdc++ の外の記号で aios にないのは、なくてもよい WEAK の _ITM_ などだけ)。npm の
  linuxmusl 用の C++ のモジュールがそのまま動く: aios の VM で better-sqlite3 13.1.1 (sqlite 3.54.1) と sharp
  (libvips 8.18.7、PNG を JPEG に縮める)、musl の g++ で作った C++ (例外、スレッド、thread_local、random_device)

CI (.github/workflows/image.yml、arm64 の Ubuntu) が、ap をビルドして image/*.json を 2 回作り (1 バイトもちがわないか)、
docker run でためして (node の版・nonroot・https、シェルがないこと、static に静的な hello、cc に musl の hello)、
`ghcr.io/syui/aios-static`、`aios-cc`、`aios-node`、`aios-gitea` に版と latest で置く (skopeo で、digest を変えずに。同じ digest がもう
あれば置かない)。1 日 1 回作るので、ai/repo のパッケージが新しくなれば image も新しくなる。

```sh
docker run --rm ghcr.io/syui/aios-node:26.13.1 -e 'console.log(process.version)'
```

### aios の上で動かす (aibox --image)

docker も root もいらない。`aibox [OPTION]... --image IMAGE [ARG]...` (IMAGE のあとはみな image へ。docker run と同じ):

```sh
aibox --image ghcr.io/syui/aios-node:26.13.1 -e 'console.log(process.version)'   # なければ ap image pull で取る
aibox -b ~/app:/app:ro -e NODE_ENV=production --image ghcr.io/syui/aios-node:26.13.1 /app/main.js
aibox --image public.ecr.aws/docker/library/alpine:3.22 sh                         # よその image も (arm64 のもの)
aibox --image ./node.tar                                                          # ap image -o で作ったもの
ap image pull NAME... / ap image ls / ap image rm NAME...                         # 置き場 (~/.cache/aios/images)
```

- 置き場は OCI の image layout (`~/.cache/aios/images`: blobs/sha256 と index.json。名前は ref.name)。`ap image pull` は
  registry の API で、名前のない人として (401 なら WWW-Authenticate の Bearer の token。ghcr.io も Docker Hub も
  public.ecr.aws も)。index なら linux/arm64 のもの。blob は sha256 をたしかめてから置く。blob のリダイレクト (CDN) には
  鍵を見せない (http.rs: ほかのホストへ行くとき Authorization を落とす)。アーカイブ (パスは / ./ ../ で始めるか .tar で
  終わる) は置き場に入れて `localhost/TITLE:VER` の名前に。`ap image rm` は名前を消し、どの名前も使わない blob とひろげた
  根を消す
- 根: 層を `~/.cache/aios/rootfs/HEX` (manifest の sha256) に一度だけひろげる (自分のもの。whiteout も。層のパスが
  リンクを通るときは根の中でたどる。setuid、デバイス、FIFO は入れない)。proc、dev、tmp、etc/hosts、etc/resolv.conf、
  WorkingDir を作っておく (Docker の init の層と同じ)
- uname は linux の形 (sysname Linux、release `7.4.0-aios-...`: image は Linux のためのもの。glibc を静的につないだものは
  release の版を見る)。`--uname aios` で aios の形のまま
- 動かしかた: ユーザーの namespace で外の自分を image の User (の uid と gid。名前は image の /etc/passwd と group) に、
  マウントの namespace で根を自分の上に bind して読むだけに、/tmp は空の tmpfs、/dev は空の tmpfs に外の null zero full
  random urandom tty をファイルの bind で、/etc/hosts と /etc/resolv.conf は外のもの、家 (/etc/passwd の) が空のディレクトリ
  なら tmpfs、`-b HOST:PATH[:ro]`。PID と UTS (ホスト名は image の名前)、`--no-net` なら NET も分けて (lo だけ)、中の 1 番に /proc を
  マウントし、chroot、WorkingDir へ。書けるのは /tmp、/dev、家、`-b` (:ro でないもの) だけ (landlock。読むだけの根は
  EROFS)。seccomp はいつもの (aibox の DEFAULT_DENY) に chroot も (chroot だけの container なので、中で chroot できると
  外の / へ出られる)。環境は image の Env と PATH・HOME・HOSTNAME・TERM、`-e K=V` (`-e K` は外の値)。`-u USER[:GROUP]`、
  `--entrypoint CMD`。終わりの番号とシグナルは中のものと同じ (SIGTERM なら 143)
- カーネルで足したもの (どれも Linux と同じに。`test/ldiff.sh container` が Linux 7.4 と 54 行まるごと同じ):
  ユーザーの namespace の中の chroot (Linux の ns_capable(CAP_SYS_CHROOT): `unshare -r chroot DIR`)、ファイルの bind
  マウント (ファイルにはファイルを、ちがえば ENOTDIR。O_CREAT で開いてもかぶせた上のものに書く)、mount(2) の tmpfs の
  持ち主はマウントした人 (中では中の自分)、chroot の中の unshare(CLONE_NEWUSER) は EPERM (入れ子より先)、書く口の open の
  順 (O_TRUNC なら許可より先に EROFS、許可、ETXTBSY、EROFS、それから LSM: 前は landlock の EACCES が EROFS より先だった)、
  landlock の中の chroot (Linux の landlock は chroot を見ない)
- はかったもの (2026-11-12、aios の VM): `ghcr.io/syui/aios-node:26.13.1` を pull して (54 MB) ひろげて動かすまで 10〜25 秒
  (ネットワークしだい)、2 回めからは `node -e 0` まで 0.6〜0.8 秒、Alpine の `true` は 0.01 秒。node は nonroot (65532) の
  中の pid 1、/proc には自分だけ、/etc に書くと EROFS。Alpine 3.22 (public.ecr.aws) の busybox の sh、ps、id も動き、
  `exit 7` は 7、SIGTERM は 143
- 動かしているあいだも、外のプロセス (はじめのマウントの namespace) の大きなロックなしの open と作る・消すはそのまま
  (2026-11-13 に直した: 前は中の読むだけの根のために、外の速い道も切れていた。test/cwdrace.c はコンテナを動かしたままで
  0 → 84220 / 87939 の open がロックなし。test/createrace.c の otherns が、unshare して読むだけに bind したほかの
  namespace の中は EROFS、外では作って消せてロックなしの道を通ることをたしかめる。Linux でも同じに通る)
- まだ: overlay がないので根は読むだけ (書くのは /tmp、家、-b)

### 分けた NET の中から見えるもの (2026-11-12)

Linux の新しい netns と同じに: 口は lo だけで、はじめは DOWN (`flags 0x8`、operstate DOWN、qdisc noop、番地も道も近所も
ない)。127.0.0.1 へは ENETUNREACH、bind は EADDRNOTAVAIL、[::1] は EADDRNOTAVAIL。SIOCSIFFLAGS か RTM_NEWLINK (ip link
set lo up) で UP にすると 127.0.0.1/8 と ::1/128、local の表の道 (127.0.0.0/8、127.0.0.1、broadcast) と ::1/128 ができる。
DOWN にもどすと ::1 と broadcast は消え、127.0.0.1/8 と local の道は残る (inetdev は番地を消さない)。見えるのは netlink
(RTM_GETLINK・GETADDR・GETROUTE・GETNEIGH・GETMULTICAST、ip route get)、getifaddrs と if_nameindex、ioctl (SIOCGIFCONF、
FLAGS、ADDR、INDEX、NAME、TXQLEN)、/proc/net (dev、route、if_inet6、ipv6_route は木の根の null の道も、arp は見出しだけ)。
はじめの NET の知らせ (口・番地・道の変わり) は、ほかの NET の netlink のソケットには送らない。変えてよいのは、その NET を
作れた人 (ユーザーの namespace の中か no_new_privs: Linux の ns_capable(CAP_NET_ADMIN))。中で変えられるのは lo の
UP / DOWN だけ (番地や道を足すのは EOPNOTSUPP: aios の番地と道の表はまだ 1 つ)。`test/ldiff.sh netnsview` が Linux 7.4 と
111 行まるごと同じ (手本の Linux の sit0 は見ない)。aibox の `--no-net` は lo を UP にしてから CMD を動かす。

あわせて足したもの (はじめの NET でも): SIOCGIFTXQLEN (lo も eth0 も 1000)、SIOCSIFFLAGS (root。UP のままならよく、DOWN には
できない: EOPNOTSUPP)、RTM_NEWLINK (同じ)、/proc/net/arp (IPv4 の近所。flags は ATF_COM と ATF_PERM)

つぎは npm のある node、atproto や gitea のような本物のサービスの image、x86_64。

## カーネルの地図 (kernel/kernel.json)

カーネルのファイルと手当てを、AI が先に読んで見通せるように 3 つに分けた一覧 (1 行に 1 つ)。
動いている aios では `/proc/ai/kernel` (だれでも読める)。

| type | 中身 | 1 行 |
|---|---|---|
| `core` | 起動して /init が動き、シリアルに書けるのに要るもの。いつも小さくしていく | 1 つのファイル: name、src、what (測れるものは bench。切れるものは off: ns と vdso だけで、新しく作れなくする・写さないだけ) |
| `extra` | Linux の口 (syscall、/proc、ioctl、ファイルシステム)、aios の機能、ドライバ。なくてもカーネルは動く | 1 つのファイル: name、src、what (切れるものは off、測れるものは bench) |
| `quirk` | ある機械やプログラムのつごうで入れた手当て (Linux の quirk と同じ考え)。外せる条件 (`until`) がある | 1 つの手当て: name、src (いくつものファイル)、cause、what、until、test、off |

quirk のところには、ソースに札 `[quirk NAME]` をつける。`python3 test/kernel-json.py` (CI でも) が、kernel/src の .rs が
みなちょうど 1 度ずつ core か extra にあるか、quirk の札と一覧がそろっているかを見て、数 (core と extra の行) と、core が
extra を使っているところを出す。core は extra を名前で呼ばない (`CORE_USES_EXTRA_MAX` は 0: 2026-11-09 に 25 から
0 にした)。extra が要るときは、core に入り口 (フック、登録の表、FileOps のような操作の表) を作り、main.rs (か、その
extra が起きるとき) でつなぐ。core が extra に寄りかからないように、1 つのものの「いつも要るところ」と「なくても
動くところ」を分けることがある: しくじったわけは、書くほう (why、core: EINVAL を返すところはみな `why::inval()`) と、ためて
/proc/ai/why で見せるほう (whylog、extra)。セキュリティの部品 (LSM) は、core が名前で呼ばずに `security.rs` (Linux の
security.c) のフックを呼び (lsm_* のシステムコールは extra の lsm_syscalls.rs: Linux の security/lsm_syscalls.c)、LSM は main.rs が起動のときにつなぐ (Linux の CONFIG_LSM の順: landlock、
AppArmor。aios.off= で切ったものもつないだまま、切ったかは LSM がフックの中で見る)。フックの向こうへ移したものは
test/kernel-json.py の `BEHIND_HOOKS` に入り口といっしょに書き、core がまた名前で呼べば落ちる (security.rs の apparmor、landlock、
seccomp、audit、auditfilter、debug.rs の trace、prof、fail、sysrq、why.rs の whylog、vm.rs の swap、file.rs の FileOps の
装置やソケットと FileLocks の locks、syscall.rs の表 (Linux の COND_SYSCALL) の epoll、timerfd、inotify、splice、
posix_timers、lsm_syscalls など)。見せるだけのもの (/proc、/proc/ai、/sys の中身: Linux の fs/proc や lock_stat) は、数える
のは core、見せ方は extra (procfs、aiproc、sysfs、lockstat) に置く。seccomp と audit は LSM ではない
(Linux も): security.rs の中の別の入り口 (Linux の include/linux/seccomp.h と audit.h: seccomp_permit_syscall、
audit_syscall_entry、audit_getname など) で、main.rs が register_seccomp と register_audit でつなぐ。namespace (ns) は Linux と
同じく core (pid、uid、ホスト名の読みかえと mount の namespace。LSM は作るときだけ見る: security::namespace_init)。LSM が
プロセスやファイルに持たせるもの (AppArmor のラベル、landlock の層、開いたときに覚えたもの) は、core の中立の名前の欄
(Cred の label・label_ctx・sandbox、OpenFile の label・lsm_deny) に入れ、中はその LSM だけが知る。フックの順も、見る
ときも Linux と同じ (landlock が先、はじめの Err が勝つ。O_CREAT は作る前に security::path_mknod、開くのは作ったあとに
security::file_open: 開けなくても作ったものは残る。link と rename でディレクトリをまたぐのは、MAKE_* や REMOVE_* が
なければ EACCES、REFER がないか移したものの権利が先でふえる (Linux の no_more_access) なら EXDEV。test/llorder.c)。大きなロックなしの道が seccomp と landlock の有無を
見るのは、Cred ではなく Proc::cred_work (Linux の TIF_SECCOMP と同じく atomic な印: TSYNC がほかのスレッドの cred を
書くのと競らない)。
Linux で持ち主のところにある値やつなぎは、aios でも持ち主に置く: /proc/sys の値 (fs.suid_dumpable は exec.rs、
kernel.sched_* は proc.rs、vm.min_free_kbytes は kalloc.rs、fs.inotify.* は inotify.rs) は持ち主が持ち、sysctl.rs は名前と
置き場を結ぶ表だけ (Linux の sysctl の表と同じ)。UEFI から起動したときのコマンドラインとランタイムサービスの RAM は、
EFI スタブ (efi.rs) が覚えたものを main.rs が dtb (set_cmdline: Linux の EFI スタブが /chosen/bootargs に書くのと同じ役) と
kalloc (reserve: Linux の memblock_reserve) へ渡す (dtb と kalloc は UEFI を知らない)。vDSO は Linux の arm64 と同じく core
(exec が写し、signal がシグナルから戻る入口に使う。off はそのまま)。
調べもの (Linux の Kernel hacking にあたるもの) も同じ形: core は trace・prof・fail を名前で呼ばずに `debug.rs` の入り口
(Linux の tracepoint.h の trace_*() と fault-inject.h の should_fail*() にあたる trace_switch、span、should_failslab など) を呼び、
main.rs が register_trace・register_prof・register_fail でつなぐ。止まっているあいだは、それぞれの場所で ON (debug.rs の
TRACE_ON・PROF_ON・FAIL_ON。それぞれが /proc/ai/ctl で立てる) を 1 回見るだけで、前と同じ重さ。しくじったわけをためるもの
(whylog) は why.rs の入り口 (done、fast_missing) から (main.rs の register_log)。/proc/ai の JSON の文字列 (esc) も debug.rs。
装置の割り込みと時計も登録の表: 装置は起こすとき (起動のときか modprobe のとき) に irq::request (Linux の request_irq) で
割り込みの番号と呼ぶものを置き、trap.rs は表を引くだけ (タイマ、IPI、uart のほかは名前を知らない)。tick ごとに回すもの
(timerfd の期限、割り込みの来なかったディスクの要求、5 tick ごとの smoltcp の poll と TCP の再送) は timer::every で置き、
timer.rs は置いた順に呼ぶ (Linux では装置やプロトコルがそれぞれ回す timer_list)。
メモリの回収 (ページキャッシュ、写しているファイルのページ、スワップへ追い出す: Linux の vmscan.c) は core の vm.rs
(reclaim、balance) で、スワップの区画とスロット (swap.rs: Linux の swapfile.c) は vm.rs の入り口 (vm::Swap。Linux の
include/linux/swap.h が CONFIG_SWAP なしでは何もしないのと同じ) の向こう (main.rs の register_swap)。ファイルシステムの
キャッシュ (ext4 のブロック) は、ルートの ext4 がマウントしたときに vm::register_shrinker で置く (Linux の shrinker)。
ext4 のロック (眠るときに手放す読み書きロック: fs_lock、fs_lock_shared) は、大きなロックと同じくスケジューラが眠るときに
手放すので、大きなロックのとなり (smp.rs) に置く (中の分け方は extfs.rs)。/proc/bkl に出す数 (ディスクを眠って待った読み、
AF_UNIX のロックなしの読み書き) も smp.rs に置き、装置やソケットが数える (Linux の vm_event の数と同じ)。CPU のぜい弱性
(cpuvuln) は Linux の arm64 の proton-pack.c と同じく core。fd を閉じたあとの片づけ (AF_UNIX の gc) は file.rs の closed と
release_deferred から (Linux の fput から f_op->release)。
ファイルシステムも登録の表: 装置のないもの (proc、sysfs、securityfs、efivarfs) は main.rs が vfs::register_filesystem で
置き (Linux の register_filesystem)、mount(2) と起動のときの /proc や /sys は vfs::mount_nodev で引く (知らない種類は ENODEV)。
ディスクのルート (root の区画の ext2 / ext4 と FAT の boot の区画) は block::mount_root (Linux の init/do_mounts.c の
mount_root) が読んで fs::init にわたす。/dev の装置のノードは、装置を見つけたもの (block の区画、modprobe で起こした gpu・
sound・input) が fs::add_dev で置く (Linux の devtmpfs。/dev ができる前なら覚えておいて、できたときに作る)。
システムコールも、なくても動くところ (epoll と eventfd、timerfd、signalfd、inotify の init1 と rm_watch、socket、module) のものは
それぞれのファイルにあり、main.rs が syscall::register で番号ごとに置く (Linux の COND_SYSCALL: 置いていなければ、ない
システムコールとして ENOSYS)。開いたものの中身は、core のもの (ファイル、パイプ、端末、/dev/null など、pidfd) のほかは
file::Kind::Ops (FileOps: Linux の file_operations) で、それぞれ (epoll、eventfd、timerfd、signalfd、inotify、装置、ソケット: AF_UNIX、
TCP と UDP、ICMP と raw、netlink) が FileOps (読み書き、readiness、poll の印、fdinfo、/proc/PID/fd の名前、ioctl、mmap、
release、ソケットの readv と writev、持ち主と許可、splice ...) を書き、file.rs と sysfile.rs はその関数で呼ぶ。AF_UNIX の
fd を閉じたあとの gc (システムコールの終わり) と大きなロックなしの read / write は、main.rs が file::register_release_deferred と
register_fast_rw_sock で unix.rs のものを置く。fd から自分のものを取りだすときは Kind::ops (Linux の file->private_data)。装置 (ディスクと区画、
画面、キーボードやマウス、音) も FileOps で (位置のあるもの、ioctl、mmap、release ...)、/dev のノードの番号から開くものは、
装置が起こすときに file::register_chrdev (画面 29、input 13、音 116) と register_blkdev (区画) で置く (Linux の
register_chrdev、register_blkdev)。ファイルの出来事 (作る、消す、書く、開く、閉じる、属性、名前を変える) の知らせは、
core が vfs::notify (Linux の fsnotify) を呼び、main.rs がつないだ inotify へ渡す。/dev/stdin や /proc/self/fd/N で
名前のないものを開くところ (quirk tty-root-fdlink) は、main.rs が sysfile::register_fd_link で procfs.rs のものを置く。
大きなロックなしの作る・消す・開く・stat (fastdir.rs) は、fastdir::FastFs の入り口 (fast_create、fast_unlink、fast_open、
fast_lookup ...: Linux の RCU-walk が i_op を呼ぶところ) を呼び、ルートの ext4 がマウントしたときにつなぐ。
リポジトリの `.aios.json` の `kernel` は、この一覧の名前を
type ごとに並べたもの (`core`、`extra`、`quirk`。同じスクリプトがそろっているかを見る)。

### だれが守るか (kernel/src/cell.rs)

カーネルは大きなロック (BKL) 1 つで守ってきたので、表の多くは `static mut` だった。`static mut` には Rust のコンパイラが
何も言わないので、BKL を外した道 (syscall::fast、ロックなしのフォールト、ロックなしの作る・消す) がうっかり触っても気づけ
ない (2 つの CPU が同時に BTreeMap を書けば、そこで壊れる)。そこで、だれが守るかを型に書く:

| 入れもの | 守り手 | 中を出すとき |
|---|---|---|
| `Bkl<T>` | 大きなロック | 呼んだ CPU が BKL を持っているかを見る。持っていなければ、呼んだ場所 (ファイル:行) を 1 度 kmsg に出し、`/proc/bkl` に `unlocked FILE:LINE 回数` で数える (機械は止めない) |
| `Once<T>` | 1 度だけ入れる | 入ったあとは、どの CPU もロックなしで読む (ルートの ext4 など) |
| `Early<T>` | 起動のとき (ほかの CPU を起こす前) だけ書く | 読むのはロックなし (DTB の写し、UART・割り込みの番地、RAM の上限、ディスクの区画、vDSO のページ)。ほかの CPU が動いてから書けば、呼んだ場所を知らせる |
| `PerCpu<T>` | CPU ごとに 1 つ | 自分の CPU の分だけを、割り込みを止めて (ヒープの置き場、まとめて作った乱数、いまのスレッド、スケジューラの文脈)。割り込みが止まっているかは触るたびには見ない (QEMU では DAIF を読むのが重く、システムコールが 2 割遅くなった)。かわりに `test/kernel-json.py` が、割り込みを開けるのはスケジューラが眠るところと SpinLock の戻しだけであることを見る |
| `Raw<T>` | 番地を渡した先のきまり | Rust からは参照を作らず、番地だけ (ヒープの区画、カーネルのスタック、プロセスの表) |
| `SpinLock<T>` | 自分のロック | kmsg の輪、パスの覚えの版の表、ヒープの「どこで取ったか」の表 |

`test/vm-check.sh` の `bkl-unlocked` と CI の VM test (C のテストとロボットのあと) は `/proc/bkl` に unlocked があれば落ちる。
`echo "bkl selftest" > /proc/ai/ctl` は BKL をいったん放して `Bkl` を触り、見はりが気づくかを確かめる (`bkl: selftest ok`)。
AF_UNIX と AF_INET の表、ファイルのロック、inotify、timerfd、tty、入力、futex、vfs (マウント、パスの覚え)、ファイルの
共有ページ、swap、ドライバ (gpu、net、sound、sd、virtio-blk)、ホスト名など 59 を `Bkl` にし、のこりも上の入れものか
atomic (ディスクの読み書きの数、tmpfs のページの数、CPU 間の割り込みの宛先) にした。vm-check、C のテスト、ロボットの
800 case、smpbench (4 つの CPU) で 1 度も unlocked は出なかった。`static mut` は 145 から 1 つ (boot.rs のアセンブリが
持つページ表 `boot_l1_hi`。extern の中なので型を変えられない) になり、`test/kernel-json.py` が数を見て
(`STATIC_MUT_MAX`)、増えれば落ちる。kmsg の輪は、はじめの値をみな 0 にして .data から .bss へ (カーネルの写しが 256 KiB 小さく)。
Linux は、どのデータをどのロックが守るかをコメントに書き、lockdep は実行時にロックの順を見るだけ。aios は型に書くので、
守り手のない道は、動かせば分かる。

### ディスクを待つ眠り (ps の D)

キャッシュにない ext4 のファイルを読むとき、virtio-blk の要求の終わりを眠って待つ (大きなロックをほかの CPU に渡す)。
その眠りが、シグナルの来たプロセスでは EINTR ですぐ戻り、大きなロックを持ったまま回りつづけていた。要求の終わりを
受ける割り込みもタイマも大きなロックを待つので、だれも終わりを見とどけず、`cat` の読むとちゅうに Ctrl-C しただけで
機械ごと止まった。いまはシグナルで起きない眠り (`proc::sleep_nointr`。Linux の TASK_UNINTERRUPTIBLE) で待ち、
シグナルはシステムコールから戻るときに受ける。そのあいだは `/proc/PID/stat` と `ps` で `D` (disk sleep)。
`test/vm-check.sh` の `disk-read-signal` は、まだ読んでいない大きなファイルを読むとちゅうで止める (前のカーネルでは止まる)。

### 眠って書く書き出し (fsync と sync のあいだも、ほかは動く)

前は ext4 の書き出し (ジャーナルへのコミットと、もとの場所への書きこみ) を、大きなロックを持ったまま virtio-blk の
終わりを回って待っていた。ディスクがおそい (HDD) と、`fsync` 1 回のあいだ、ほかの CPU のシステムコールもみんな止まる。
いまは眠ってよいところ (`fsync` / `fdatasync` / `syncfs` / `sync` / `RWF_SYNC` / `RWF_DSYNC` / `O_DSYNC` と `O_SYNC` の
write / reboot。システムコールのいちばん上だけ: `proc::flush_sleepable`) からの書き出しは `ExtFs::flush_sleeping` で、書くものを先に写してから、大きなロックを
はなして眠って書く (`block::write_wait`)。そのあいだもほかのプロセスは同じファイルシステムを読み書きできる。決まりは:

- **同じときの写し**: 書くデータのページと、ジャーナルに入れるメタ (inode、ディレクトリ、ビットマップ、グループ記述子、
  スーパーブロック) を同じときに写す。データが先、そのあとコミット (data=ordered と同じ: こわれても古いデータが見えない)。
  書いているあいだに変わったものは、汚れたままにして次の書き出しで書く。
- **書いているブロックは追い出さない** (`writeback`)。そのあいだに消されたページは、書き終わるまで放すのを待つ (`wb_held`)。
  ページの参照数は増やさない (vm.rs は参照数で共有ページを放すかを決めるので、増やすと inode が放されず orphan がのこった)。
- **スーパーブロックの recover の印** は、いまのものではなく、最後にコミットしたスーパーブロックの写し (`sb_disk`) に立てて
  書く (いまのものはまだコミットしていない orphan の頭を持っていて、e2fsck が「orphan のつながりがこわれている」と言った)。
- **書き出しは 1 つずつ** (`flushing`)。眠ってよいところは前のが終わるのを待ち、眠れないところ (メモリが足りないとき、
  ほかの道からの `maybe_flush`) は飛ばして次にまかせる (`/proc/ai/fs` の `skipped_flushes`。眠ったものは `slept_flushes`)。
  入れ子の書き出し (`vm::sync_shared` の中の write から) は眠らない。
- reboot は、眠って書いたあとにもう一度、眠らずに全部書く (書いているあいだに汚れたものを、電源を切る前にのこさない)。
- **放したブロックは、放したことがコミットされるまで取らない** (`Cache::freed`。眠って書いている写しの前に放したものは
  `freed_wb` で、そのコミットのあと。Linux の ext4 と同じ)。書き出しはファイルの中身をコミットより先に書くので、extent の
  葉を放してすぐ別のファイルの中身に使うと、コミットの前に電源が切れたとき、ディスクではまだそれを葉として指している
  inode に、ほかのファイルの中身が入る (e2fsck: invalid extent node)。前のカーネルの書き出しも同じ順 (その 3 回では
  出なかった) で、眠って書くようになって、書き出しのあいだに消す・使いなおすが増えて見えた。ほかに空きがないときだけ、
  放したばかりのものも取る。

`test/flushrace.c` (`vm-ctests.sh` に入っている) は、書くもの 4 つ (作る・のばす・切りつめる・書きなおす・消す・名前の入れかえ・
MAP_SHARED) と `sync` / `syncfs` / `fsync` / `fdatasync` を回すもの 2 つを同時に動かし、最後に中身を確かめて目録をのこす
(`-v` で起こしなおしたあとに確かめる)。30 秒で眠った書き出しが 8000 ほど、中身のちがいは 0。電源を抜くのは
`test/powercut.sh [KERNEL] [N]`: おそくしたディスク (`throttling.iops-write=200`) で flushrace を回しているとちゅうに
QEMU を SIGKILL して (`test/vm.py stop` は `poweroff` するので、電源を抜くことにならない)、外から e2fsck -fy。
放したブロックの決まりの前は 6 回のうち 4 回 invalid extent node、いまは 12 回ともこわれていない (ジャーナルを書く
とちゅうで切れたものは、再生してから)。2026-11-14: 12 回に 1 回ほど、e2fsck が「needs_recovery flag is clear, but
journal has data」と言った (こわれてはいない: 再生すればよい)。コミットのとき、ジャーナルの頭 (jbd2 のスーパーブロックの
s_start) を書いてから ext4 のスーパーブロックに回復の印を立てていたので、そのあいだで切れたもの。印を先に立てる順にした
(切れても「印があってジャーナルが空」: e2fsck も aios のマウントもだまって印を消す。Linux はマウントしているあいだずっと
印を立てておく)。
`O_DSYNC` と `O_SYNC` (open か F_SETFL) で開いたファイルへの write / pwrite / writev / pwritev も、書けたらディスクまで書いて
から戻る (sysfile::write_sync。Linux の generic_write_sync。writev はおわりに 1 度)。前は `RWF_DSYNC` のときだけで、`O_DSYNC`
で開いても書き残したまま戻っていた。`/proc/meminfo` の `Dirty` と `Writeback` も出す (前はいつも 0。ext4 の書いていない
ブロックと、いま書いているブロック: vfs::dirty_bytes が、マウントしているファイルシステムに 1 度ずつ聞く)。
`test/osync.c` (1 MiB 書いて Dirty が増えるか) で Linux 7.4-rc5 と 8 行のうち 6 行同じ (ちがう 2 行は setfl-sync)。

`test/fsyncstall.c` は、`fsync` を回すあいだに別のプロセスのシステムコール (大きなロックを取る `uname`) が何 ms
止まったかを測る。おそいディスクのまねは `AIOS_DISK_OPTS=throttling.iops-write=N bin/run.sh` (QEMU のドライブの引数に足す)。
1 秒に 50 回書けるディスクで 10 秒: 前は `uname` が 109 回しか通らなかった (いちばん長く止まったのは 374 ms) のが、
いまは 237 万回 (いちばん長くて 8 ms。`fsync` を回さないときは 257 万回)。`fsync` の数はほぼ同じ (58 と 56)。

### 書き出しのスレッド (flush、pid 2)

`fsync` を呼ばない書き手のぶんは、まだ眠らずに書いていた。書いたものがたまる (メタはジャーナルの 1/4 か 512 ブロック、
中身はキャッシュの 1/4) か 5 秒たつと、そのとき書いていたシステムコールの中 (`maybe_flush`) で、大きなロックを持ったまま
ディスクを回って待つ。暇なときの 1 秒ごとの書き出し (`vfs::idle_sync`) も、cpu0 のスケジューラのループで同じに書いていた
(そのあいだ、ほかの CPU は大きなロックを待つ)。Linux では書き手は待たず、ジャーナルのスレッド (jbd2 の kjournald2) と
writeback のスレッドが、ほかのものを止めずに書く。

いまは aios にもカーネルのスレッドがある (`proc::kthread`。Linux の kthread_run): ユーザー空間へ戻らず、スケジューラから
受けとった大きなロックを持って走り、眠るあいだは放す (眠るシステムコールと同じ)。アドレス空間は空、fd はない。init の
すぐあとに作るので pid 2 (Linux の kthreadd と同じところ)、親はいない (ppid 0: init の `wait` には出てこない)。
`/proc/PID/cmdline` は空で `/proc/PID/stat` の flags に PF_KTHREAD (ps は `[flush]` と出す)、`/proc/PID/exe` は ENOENT、
シグナルは送れても何も起きない (`kill -9 2` も)、OOM のときに選ばれない。いまは 1 つ、書き出しのスレッド `flush`
(`vfs::flusher`) だけ:

- `maybe_flush` は書かずに頼む (`vfs::kick_flusher`。もう頼んでいれば何もしない)。書き手はディスクを待たない。
- 暇なときの 1 秒ごとも頼むだけ。スレッドは頼まれなくても 5 秒ごとに起きて書く (Linux のコミットの間隔: 大きなロックなしの
  `pwrite` や MAP_SHARED で書いたものは `maybe_flush` を通らないので、いつも暇がない機械でも 5 秒のうちに書く)。
- スレッドは `sync_all_wait` で書く (`fsync` と同じ、眠って書く書き出し)。書いているあいだに頼まれれば、すぐもう 1 回。
- 追いつかずに 2 倍までたまったら、書いた人だけを、そのシステムコールの終わり (何も借りていない `trap.rs`) で、スレッドが
  次の回を終えるまで眠らせる (`vfs::balance_dirty`。Linux の balance_dirty_pages: 書く速さをディスクに合わせる。シグナルか
  1 秒でやめる)。待たせないと、スレッドが書いているあいだにたまるものに上限がない (書いていないページはキャッシュから
  捨てられず、メモリがなくなる)。それでも 3 倍までたまったら、書き手がそこで書く (ジャーナルに入りきらないほどためない)。
  スレッドがまだいない起動のとちゅうも、そこで書く。
- `/proc/bkl` の `(kernel thread)` は、スレッドが 1 回まわるあいだに大きなロックを持っていた時間。

`test/fsyncstall -n` (fsync しない書き手が 4 KiB ずつ書き足すあいだ、別のプロセスの `uname` が何 ms 止まるか) を、
1 秒に 50 回書けるディスク (`throttling.iops-write=50`)、4 CPU で 12 秒: 前は `uname` がいちばん長くて 0.4〜2.3 秒止まった
(書き手のシステムコールの中の書き出しが、大きなロックを持ったままディスクを待った)。いまは 25〜61 ms。書き手を待たせる
前は、たまった中身がスレッドの書くあいだに上限の 3.6 倍 (58 MiB) までふくらんだ。いまはちょうど 2 倍で止まり、書き手は
ディスクの速さに合わせて書く (12 秒に 5.8 万回)。そのぶん `uname` は前の 6 倍通る (4.7 万回から 27 万回。書き手を
待たせる前の 9 万回からも 3 倍)。Firefox (headless で 1 ページ、3 回のまんなか) は大きなロックを待った割合が 16.3% から
12.4%。のこりの長い止まりは、大きなファイルを切りつめる・消すとき (下)。

### 大きなファイルを切りつめる・消す (extent ごとに放す)

前は、切りつめ (`ftruncate`)、消す (最後の参照がなくなったとき)、穴あけ (`fallocate` の PUNCH_HOLE) で、ブロックを
1 つずつ放していた (`free_block`: ビットマップ、グループ記述子の空きの数、スーパーブロックの空きの数を、ブロックごとに
書きかえ、キャッシュの表からも 1 つずつ外す)。いまは extent 1 つぶんをまとめて (`free_blocks`。Linux の ext4_free_blocks
も extent ごと): ビットマップはグループごとに 1 度、まん中を 1 バイトずつ 0 に (`clear_bits`)、数もグループごとに 1 度
足す。キャッシュの表 (`Cache::forget_range`) とページキャッシュ (`vm::file_changed`) からは、範囲をまとめて抜く
(`BTreeMap::extract_if`。1 つずつ `remove` すると、木を何万回もたどりなおした)。覚えている順の列 (`order`) を
作りなおすのも、のこったものの 4 倍をこえてから (前は 2 倍: extent ごとに覚えている数が半分になって、1 つのファイルで
何度も作りなおした)。

`trunc` (64 MiB を書いて `fsync` してから、`ftruncate` で 0 に、もう一度書いて `close` してから `unlink`) を、同じ
QEMU (cortex-a72) の Linux 7.3 とくらべると: 前の aios は切りつめ 90〜107 ms、消す 88〜134 ms で Linux (85〜90 ms と
86〜96 ms) とほぼ同じ。いまは 22〜41 ms と 31〜38 ms。16 MiB では 24 ms と 43 ms が 6 ms と 7 ms (Linux は 23 ms と
24 ms)。そのあとの e2fsck -fn はきれい (fsx の frag で深い extent の木を切りつめ・穴あけしたものも)。

### 書き足していくファイル (つづいた空きをさがす、葉をその場で)

書き足すブロックは、ひとつ前のブロックの隣 (goal) をねらう。前は goal が使われていると、そのあとのいちばん近い空きを
1 つとったので、すき間の 1 ブロックの穴をひろい歩いた: aios.img の上で 4 KiB ずつ 16 MiB 書き足したファイルが 47 の
extent になった。いまは Linux の mballoc (ext4_mb_normalize_request) のように、goal が使われていたら、ファイルの
ここまでの大きさ (2 のべき、8 MiB まで) くらいつづいて空いているところのはじめをとる (`alloc_block_run`。なければ
見つかったうちでいちばん長いところ。空きの数が足りないグループは見ない)。そのあとはまた goal が空いているので、extent は
そのまま伸びる。fallocate も、とる長さぶんの空きをさがす。同じ 16 MiB は 6 の extent (そのあとのファイルも 5)。

extent が inode に入りきらない (5 つ以上の) ファイルでは、書き足すたびに葉のブロックの最後の extent をのばす。前は
葉の 4 KiB を写して書きもどし、そのたびに crc32c を計算していた (1 回 18 µs)。いまは葉をキャッシュの上でその場で
書きかえ (`ext_extend_leaf`)、チェックサムはディレクトリのブロックと同じく、ジャーナルやディスクへ写す直前に 1 回だけ
(`Cache::lazy_csum`。Linux は書きかえるたびに計算する): 4 µs。新しいブロックのページを 0 にするのも kalloc の 1 度だけ
(前は 3 度)。大きなロックなしの pwrite が書いたページに書き出す印をつけるの (`take_fast_writes`) は、inode ごと・
ページの順に並べ、inode は 1 度だけ読み、同じ extent の中は木をたどりなおさない (前は列がいっぱいの 4096 ページで 12 ms)。

`append` (16 MiB を 4 KiB ずつ書き足して、3 回上書き) の 1 回の書き足しは、aios.img の上で 1 回目が 94〜111 µs から
68〜77 µs に、2 回目 (1 回目のファイルを消したあと) が 56〜77 µs から 50〜55 µs に。同じ QEMU (cortex-a72) の Linux 7.3
(作ったばかりの ext4) は 55〜68 µs。上書きはどちらも 11〜14 µs だが、いちばん長く止まる 1 回は Linux の 0.3〜1 ms に
対して aios は 9〜21 ms (大きなロックなしの pwrite の列がいっぱいになったとき): 次に見るところ。

### 上書きで止めない (印は少しずつ、ページはそのままディスクへ)

その長く止まる 1 回は、2 つが重なっていた。1 つは、大きなロックなしの pwrite が書いたページの列 (vm.rs の `written`)
が 4096 ページでいっぱいになると、次の 1 回が大きなロックの道へ行き、4096 ページにまとめて書き出す印をつけていた
(`take_fast_writes`、7 ms)。Linux は書くたびにページに PG_dirty をつけるので、まとめて待たせない。いまは列を 512 ページ
(2 MiB) にして、少しずつ (1 回 1 ms ほど。あわせての手間は同じ)。もう 1 つは、書き出しのスレッドが大きなロックを持ったまま
長く走っていたこと: 書くブロックを集めるとき、ページを 1 つずつ表から引き、書いている印 (writeback) の木に 1 つずつ入れて
(3〜4 ms)、書き終わると 1 つずつ外し (2 ms)、中身は 1 MiB ずつバッファに写してから書いていた (1 MiB で 0.4 ms、
はじめてさわるメモリなら QEMU で 10 ms)。いまは、ページは番号の順に表といっしょに歩いて拾い、書いている印はつづいたところ
(`Ranges`) で持ち、終わったらまとめて空に。中身は写さずに、キャッシュのページをそのまま virtio-blk に渡す (scatter-gather:
キューを 8 から 256 にして、1 つの要求に 254 ページまで。デバイスの seg_max まで。言わなければ Linux と同じく 1 つずつで、
写して書く。SD も写して書く)。

`append` の上書きでいちばん長く止まる 1 回は、CPU 1 つの VM (Linux とくらべるときと同じ) で 9〜22 ms から 2〜3.5 ms
に (Linux 7.3 は 0.3〜1 ms)。上書きの 1 回あたりも 13〜20 µs から 11〜14 µs に。CPU 4 つでは、ふつうは 2〜6 ms で、
ときどき 10〜20 ms がのこる (止まっているあいだ、その CPU にはカーネルの出来事がなにもない: QEMU の CPU のスレッドが、
ホストの 4 つの CPU を QEMU のディスクの仕事と取りあっているのだと思う)。書いた中身は、起こしなおして読みなおしても同じ (sha256)。

### 棚にないファイルも大きなロックなしで開く (名前の表と ext4 の inode から)

fsbench の open-close (作ったファイルを開いて閉じる) が、10/21 の 17.5 µs から 57〜62 µs になっていた (Linux 7.3 は 23.6 µs)。
1 つずつ戻してたどると d89a5c7 から: 大きなロックなしで作ったファイルを statc の表に入れるようにしたので、stat は
ロックなしで答えるようになったが、そのぶん、パスの覚え (vfs の `PATHS`、大きなロックの中のもの) に一度も入らない。大きな
ロックなしの open は、閉じたファイルの棚 (`file::Shelf`) にあるものしか出せないので、はじめて開くものは大きなロックの道で
パスをたどりなおしていた (vfs:lookup 27 µs)。Linux の open は、dcache と inode だけでロックなしに開く。

いまは、棚になければ `fastdir::fast_open` が新しく開く: statc の表がそのパスはリンクをたどらずに (表の印 plain: たどった
パスがパスそのもの) ext4 のふつうのファイルに着くと答えたら、親のディレクトリも表で引き、ext4 のロック (いっしょに) と
そのディレクトリのロックの中で、名前がいまもその inode をさし、呼んだ人が読める (書ける) ことを ext4 の名前と inode の覚え
から確かめて (`ExtFs::fast_open`)、ふつうの道と同じ OpenFile を fd に置く。消すものとはすれちがわない: ロックなしの unlink は
同じディレクトリのロックの中で、だれも使っていないことを確かめてから消し、大きなロックの道の unlink と rename は ext4 のロックを
ひとりで持つ。書く口 (O_WRONLY、O_RDWR) も同じ道で: 動かしているプログラム (ETXTBSY) かは、プロセスをなめずに、
アドレス空間を作る・落とすたびに数える inode の箱を見る (`proc::maybe_executing`。Linux の i_writecount のように)。
読むだけのファイルシステム、変えられない・足すだけのファイル、リンクを通るパスはふつうの道へ。書いたあとは inode の版が
進んで表の stat が古くなるが、開くのに要るのは名前と inode の番号だけなので、新しく開く道は使える (許しは ext4 の中で
見なおす。棚から出すのは stat がいまのものときだけ)。ただし読むだけの口で開くときは、表の stat が古ければ stat の道と同じく
いまの inode のものに書きなおしてから (`statc::open_now`: inode の覚えか、親のディレクトリのロックの中で ext4 から)
棚を見る。前は書きなおさなかったので、名前を覚えたあとに書いたファイルは、新しく開く道がいつもうまくいき、だれも
覚えなおさず、開きなおすたびに新しく開いて、閉じたものは棚をふさいでいた (test/opencache.c を 2 度動かすと 2 度目に
reopen-shelf が 0 of 200 で落ちた。いまは 1 度目から、覚えたあとに書きなおしたファイルで確かめる)。statc の表は 4096 から 8192 (4 MiB) に: fsbench の 1000 のファイルと
ないもの 1000 で 3000 ほどになると、組の 4 つからあふれた 16% がふつうの道 (50 µs) へ行っていた。
それから表の大きさを RAM から決める (`statc::init`。Linux の dcache のハッシュ表も alloc_large_system_hash で RAM から):
RAM 64 KiB に 1 つ (2 の累乗に切り下げ、65536 (32 MiB) まで)。2 GiB の VM で 32768 (16 MiB)。8192 より大きくならない
機械と、続いたページが取れないときは、いままでの 8192 のまま。zig の木 (2 万のファイル) の du は、8192 では 3 割が
ふつうの道へ行っていた (表からあふれたものを追い出しあう)。いまはみな当たり、du は 0.87〜0.94 → 0.56〜0.61 秒 (同じ VM の
Linux 7.4 は 0.74 秒)。表の数は /proc/bkl の「ロックなしの stat」の行に。

スレッドのあるプロセス (fd の表と cwd をほかのスレッドと分けている) は、大きなロックなしの stat も open もしていなかった
(rg -j4 は 2 万のファイルをみな大きなロックの中で開き、1 回 66 µs)。いまは表と cwd を見るところだけ門 (proc::Gate) を
通る: statc が cwd を読んでパスを畳み、開いているディレクトリを引くところ (そのあと ext4 で引くあいだは門の外)、それから fd を
置くところ。fd は Linux の alloc_fd と fd_install と同じく 2 つに分けた: 門の中でいちばん小さい空いた fd をとっておき
(`file::reserve`。表ごとに 4 つまで)、ext4 で開いてから、また門の中でそこへ置く (`file::place`)。とっておいた fd は、ふつうの道の
add (open、dup、F_DUPFD、ソケットなど) がとばし、dup2 / dup3 は Linux と同じく EBUSY。cwd と root を変える chdir、fchdir、
chroot は門を通す (`proc::Files::set_cwd`)。ふつうの道の open が空いた fd を選ぶのも門の中で (前は門の外で選んでから置いて
いたので、同じときに速い道が同じ fd に置くと、片方のファイルを閉じてしまった。test/cwdrace.c で見つけた)。opendir
(O_DIRECTORY の openat) の答えも statc に覚えさせる: rg や find はディレクトリを opendir してから中のファイルを開くので、
はじめて開くファイルも、親のディレクトリが表にあれば ext4 で名前を 1 つ引いて大きなロックなしで開ける (statc::learn_lookup。
Linux の lookup_slow)。test/cwdrace.c が、4 つのスレッドが cwd からの名前で開いて読み、stat するあいだに、もう 1 つのスレッドが
2 つのディレクトリを chdir で行き来して dup2 と close をしても、開いたものの中身と inode がどちらかのファイルのもので、fd が
重ならず、残らないかを見る (Linux 7.4 でも通る)。rg -c (zig の 2 万のファイル) は -j4 で 1.80 → 0.97 秒、-j1 で
4.26 → 1.94 秒 (同じ VM の Linux 7.4 は 1.15 と 3.44 秒)。
rg が開くたびに呼ぶもの (Rust の std の fcntl(F_SETFD)、musl の realpath がパスの段ごとに呼ぶ readlinkat と getcwd) も
速い道で: fcntl の F_GETFD、F_SETFD、F_GETFL (ファイルだけ) は fd の表の印と開いたファイルの口を見るだけ (表をスレッドで
分けていれば門の中で)、getcwd は cwd を写すだけ (chroot の中はふつうの道)、readlinkat は statc の表で、シンボリックリンク
でなければ EINVAL、なければ ENOENT (リンクの中身はふつうの道で。わけはふつうの道と同じものを /proc/ai/why に:
why::fast_not_link)。rg -j4 の大きなロックの中の fcntl は 2 万回 → 168 回。opendir (O_DIRECTORY の openat) も、表が
ディレクトリと答えれば大きなロックなしで開く (`ExtFs::fast_open` の want_dir: 読むだけの口で、ext4 の中で、いまもその
inode をさすディレクトリで、読めること。棚にはしまわない。test/openfast.c の opendir)。rg -j4 は 0.98 → 0.76 秒。のこりは
close (2 万回、8 µs: 表をスレッドで分けていると、ほかのスレッドのふつうの道が同じ OpenFile を写しているかもしれず、棚に
しまえない) と getdents64。

git status (musl と zig の std: 2600 のファイルと 290 のディレクトリ) では、1 回 72 ms のうち 47 ms 大きなロックを持って
いた。ディレクトリごとの opendir と .gitignore と getdents64 で:
(1) git は opendir を name/ (最後に /) で、いちばん上を . で呼ぶ。statc は / や . で終わるパスをみなふつうの道へ回し、
覚えもしなかった (親が表にないので、中の .gitignore もふつうの道へ)。いまは Linux の LOOKUP_DIRECTORY と同じく、最後の
名前をたどったディレクトリの答えだけを返す (`statc::Tail`。ディレクトリでなければふつうの道が ENOTDIR。. はそこを通れる
人だけ: Linux の link_path_walk は、最後の名前を引く前にもいまのディレクトリで may_lookup)。
(2) git は .gitignore を O_NOFOLLOW で開く (ディレクトリごとに 1 回、ふつうは「ない」)。O_NOFOLLOW の「ない」も大きな
ロックなしで ENOENT に (あるものはふつうの道: リンクなら ELOOP)。
(3) getdents64 も大きなロックなしで (`file::fast_getdents`、`ExtFs::fast_readdir`)。ふつうの道と同じ名前のハッシュの順と
位置 (d_off は次の項目の位置、終わりは i64::MAX) で、ext4 のロック (いっしょに) とディレクトリのロックの中で、ブロックの
キャッシュから読む。開いた口の位置は位置の札を取って進める (ふつうの道の覚え、OpenFile の dirents にはさわらない: 位置は
ハッシュなので、どちらで読みついでも同じ並び)。名前が UTF-8 でないもの (ふつうの道は置きかえた文字で答える)、ハッシュの順に
読まないディレクトリ、キャッシュにないブロックはふつうの道へ。musl の readdir はバッファが 2 KiB なので、大きなディレクトリは
何度も呼ぶ: 呼ぶたびにみなのハッシュを作りなおすと名前の数の 2 乗になるので、名前が 64 より多いディレクトリの並びは 8 つまで
覚える (`extfs::DIR_LIST`。(ファイルシステム, ディレクトリ, その inode の版) で引き、ディレクトリのブロックを変える
modify_dir_block が版を進める: .. を書きかえるだけで inode を書かないものもあるので)。5000 の名前のディレクトリの find は
0.048 秒。test/dentsfast.c が、バッファの大きさを変えた読み、とちゅうの d_off への lseek、読むとちゅうで消した名前、4 つの
スレッドの読みと作り消し、3000 の名前を 2 KiB ずつ読むのと、そのあとの消す・作る・名前を変えるで、IN_ACCESS の見張り
(あるとふつうの道だけで読む) をつけたときとバイトまで同じかを見る (ホストの Linux でも通る)。git status は 0.072 → 0.040 秒 (大きなロックを
持つのは 19 ms: close と page fault)。

それから、スレッドで表を分けたプロセスの close も大きなロックの外へ (`file::fast_close_shared`)。rg -j4 は 2 万のファイルを
閉じるのにみな大きなロックを取っていた (棚は自分だけの表のもの)。表から fd を外すときに気をつけるのは、表を読む 3 種類の人:
(1) 大きなロックの中で同じ表を読む人 (同じ表のスレッドの file_of: 門を通らずに OpenFile を写す) とは、mmap と同じ形で
すれちがわない: close する側は表の箱 (`smp::FILES_WRITING`) に印を立ててから、大きなロックの持ち主の表 (`smp::bkl_files`。
スケジューラが USER_PT といっしょに置き、exec と unshare で入れかえる) が自分の表なら、放すのを少し (500 µs まで) 待って
1 度だけやりなおす。大きなロックを取る側は、持ち主の表を置いてから箱の印が消えるのを待つ。(2) 大きなロックなしで読む人
(門の users) とは、門を書く側で通る (`proc::Gate::try_write`。変える人は 1 人ずつ: 大きなロックの中の set と add も、
ほかのプロセスの表に置く seccomp の addfd も、この印を取る)。(3) ほかのプロセスの表を読む procfs と pidfd_getfd
(Files::get_other) とは、棚のロックの中で外す。外した OpenFile は Rc の数を変えずに CLOSED に移し、次に大きなロックを
取ったシステムコールのはじめに落とす (`file::drop_closed`。Linux の fput の task_work と delayed_fput)。読むだけの口の
ext4 のふつうのファイル (reuse の印) で、ロックがなく、IN_OPEN / IN_CLOSE の見張りがないものだけ (書く口は閉じるときに
IN_CLOSE_WRITE や書くものの数が要る)。test/closeshared.c が、閉じたあとの EBADF、/proc/self/fd、いちばん小さい fd の
使いなおし、4 つのスレッドの開いて読んで閉じるのと dup2・fstat・fork、閉じては開きなおす fd を読むほかのスレッド、閉じて
消したファイルの場所がもどることを見る (ホストの Linux でも通る)。rg -j4 の大きなロックの close は 2 万回 → 1579 回
(のこりはディレクトリ)、大きなロックを待った時間は 680 → 114 ms、はじめての rg は 1.05 → 0.97〜1.01 秒 (Linux 7.4 は
0.96 秒)、2 度目は 0.85 → 0.81 秒。

はじめての open-close は 55 µs から 23 µs に、fsbench の open-close は 62 µs から 22〜24 µs に (Linux 7.3 は 23.6 µs)。
書く口で開くものがパスの覚えを引かなくなったので、write-4k も 120 µs から 92〜126 µs に (Linux は 140 µs)。答えは
test/openfast.c (リンクのディレクトリを通ったものの /proc/self/fd、許し、ETXTBSY、置きかえと消したもの。どれも 2 回目は
ロックなしの道で、Linux と同じ) と test/openrace.c (開くのと、ロックなしの unlink と作りなおし、rename での置きかえを
CPU 4 つで同時に。開いたものはいつも同じファイルの中身) で確かめる。閉じるのは、棚がいっぱいのときと書く口のものは
大きなロックの道のまま (flock や inotify の表をさわる)。

### 名前は表から、中身は inode から (開いたディレクトリからの stat と、書いたあとの stat)

開いたものがパスの覚えに入らなくなると、開いているディレクトリからの fstatat (find、ls -l、rm -r、fts の引きかた) が
パスの覚えを引けなくなって、fsbench の stat-at が 12〜24 µs から 51〜62 µs になった (Linux 7.3 は 11.6 µs)。statc の表は
いまのディレクトリか絶対のパスからのものしか引かなかったので、開いているディレクトリ (dirfd) のパスをつないで引くように
した (`statc::dir_base`): fd の表を門の中で見て (スレッドで分けていれば)、その OpenFile のパスがいまも表でそのディレクトリの inode
をさすときだけ (開いたあとで名前を変えて、前の名前に別のディレクトリを作っても、前のほうを引く)。openat の dirfd も同じ。

もう 1 つは、書いたあとの stat。表は stat まるごとを覚えているので、inode を書いて版が進むと古くなり、ふつうの道へ行って
いた。Linux の stat は dentry の先の inode から読むので、名前の答えが残っていれば速い。いまは、名前と inode の番号は
正しいので、ext4 が親のディレクトリのロックの中で名前がいまもその inode をさすことを確かめて、inode の覚え (meta() と同じ
もの) からいまの stat を読み (`statc::now_stat`、`ExtFs::fast_meta`)、表の stat も書きなおす (次はそのまま当たる)。

CPU 1 つで、書いたファイル 1000 の fstatat は 1 回目が 42 µs から 14 µs、2 回目が 10 µs から 7 µs に、書いたあとの stat が
18 µs から 12 µs に。test/openfast.c に、開いたディレクトリからのもの (名前を変えたあとも) と、書いたあとの stat の
大きさと時刻が fstat と同じことを足した。

### はじめて引く名前も大きなロックなしで (ないもの、あるもの)

表にない名前 (はじめての stat、とくにないものの stat: シェルの PATH さがし、ライブラリや #include のさがし) は、大きな
ロックの道でパスの覚えを引いてからたどっていた (fsbench の stat-missing は 47〜62 µs、Linux 7.3 は 52.6 µs)。Linux の
lookup_slow は、親のディレクトリの i_rwsem をいっしょに持って ->lookup を呼び、dentry (ないものも) を作る。いまは、
親のディレクトリが表にあれば `statc::learn_lookup` が、ext4 のロック (いっしょに) とそのディレクトリのロックの中で名前を
1 つ引き (`ExtFs::fast_lookup`。名前の覚えになければディレクトリのブロックから)、「ない」かその stat を答えて、表にも書く
(親の答えの印に、(ディレクトリ, 名前) の箱と引く前に読んだその版を足したもの。全体の版も引く前に読む: 引いたあとで作ったり
マウントしたりしたものは、書くときに落とすか、書いたものが古くなる)。リンクをたどるもの、マウント先 (かぶせたものの根が
答え。はじめの namespace のマウント先は、マウントの表を変えるたびに `vfs::is_mount_at` の表に写す。全体の版を進める前に)、
呼んだ人が通れないディレクトリの下は、ふつうの道へ。/proc/ai/why のわけも、ふつうの道がたどって見つけなかったときと同じ
(「... exists but has no entry named ...」)。

fsbench の stat-missing は 47〜49 µs から 24〜29 µs に (Linux 7.3 の半分)。test/openfast.c に、はじめて引く名前 (ない
もの、あるもの、リンク、通れないディレクトリの下) とマウント先 (/tmp、/dev、/run、/proc、/sys の stat が、開いたものと同じ
inode) を足した。

書いたあとの stat (表の stat が古いもの) は、まず ext4 の inode の覚え (metas) を、ディレクトリのロックなしで読む。読んだ
あとで、表の答えが書きなおされておらず (seq)、通ったところの版もいまも同じなら、名前はいまもその inode をさしている:
inode を返すものは、みな先に (ディレクトリ, 名前) の版を進める (ふつうの道の unlink と rename はもとから。ロックなしの
unlink も、ディレクトリのロックの中で inode を返す前に進めるようにした)。なので、返した inode をほかのファイルが使っても、
その stat を消した名前の答えにすることはない (Linux の seqcount と同じ考え)。覚えになければ、前のとおりディレクトリの
ロックの中で名前を確かめる。書いたファイル 1000 の stat は 13〜23 µs から 8〜9 µs に、fstatat の 1 回目は 15 から 12 µs に。
test/openrace.c は、ファイルの大きさを 100 + i にして、名前の stat がほかのファイルの大きさを答えないかも見る。

### futex の待ちの行列 (key のハッシュの箱と、スレッドごとの眠る場所)

Firefox を 4 つの CPU で動かすと、大きなロックをいちばん長く持っていたのは futex だった (3673 回、198 ms、1 回 54 µs)。
1 回のうち、起こす相手をさがすのに 36 µs、行列から出すのに 17 µs、入れるのに 15 µs。futex で待つスレッドはみな同じ
chan で眠っていたので、眠っているものの並びの 1 つの箱に futex で待つものがみな入り、起こすたびにそれをみなたどっていた。
行列も key ごとの BTreeMap と VecDeque、入れたものの BTreeMap、起こされたものの BTreeMap で、待つ・起こすたびに木を
いくつもたどってメモリを取っていた。

Linux は、待つもの (futex_q) を key のハッシュの箱 (futex_hash_bucket) に来た順につなぎ、起こすときは行列から出した
そのスレッドを起こす。いまは同じ形: 待つものは表の slab に置いて (空いた場所は使いまわす)、key のハッシュの 256 の箱に前後で
つなぐ (同じ箱にちがう key もまざるので key で選ぶ。REQUEUE はつなぎかえるだけ)。スレッドは Proc の表の場所ごとの chan で
眠り、起こされた印もその場所ごとの表に書く (futex_waitv の、起こされたものの番号)。待つ側は slab の場所と入れたときの番号を
持っていて、まだ自分のものなら出す。

Firefox (4 つの CPU) の futex は 1 回 54 µs から 37 µs に (合計 198 ms から 137 ms に)。のこりのほとんどは、眠っている CPU
を起こす IPI (GIC への書きこみ。QEMU の TCG では重い)。新しい test/futexrace.c は、mutex の取りあい、cond で受けわたす行列
(signal と broadcast)、時間切れで終わる待ち、生の CMP_REQUEUE を、いくつもの CPU で同時に動かす (起こしが消えれば alarm で
失敗)。

### robust futex (set_robust_list と、持ったまま終わったもの)

pthread の robust mutex (PTHREAD_MUTEX_ROBUST) は、持ったまま死んだスレッドがいても、次に取ったものが EOWNERDEAD を受けて
直せるようにするしくみ。glibc はスレッドのはじめと fork した子で set_robust_list に robust list の頭 (struct robust_list_head:
list の next、futex_offset、list_op_pending) を渡し、持っている robust mutex をその list につなぐ。前の aios は長さを見て 0 を
返すだけだったので、持ったまま死んだスレッドのものは取れず、待っているものはいつまでも眠った (c374c01)。

いまは Linux 7.4 の kernel/futex/core.c と同じ: Proc の robust_list に頭を覚え (syscall::fast でも)、スレッドが終わるとき
(clear_child_tid より先: futex_exit_release) と exec のとき (前のアドレス空間で: futex_exec_release) に list をたどる
(futex::exit_robust_list。2048 で止める。番地の 1 ビットめは PI の印、取りかけの list_op_pending は 2 度見ない)。
自分の tid の入った語には FUTEX_OWNER_DIED をつけ (FUTEX_WAITERS はのこす。cmpxchg で、ほかの CPU が変えたら読みなおす)、
PI でなく待っているものがあれば 1 つ起こす (共有の key で: glibc の robust mutex はいつも FUTEX_PRIVATE_FLAG なしで待つ)。
取りかけで持ち主のいない PI でない語は、変えずに起こすだけ (handle_futex_death)。fork の子は 0 から。get_robust_list は
自分のものと、ptrace で読めるもの (本当の uid と gid が相手の 3 つにみな合うか CAP_SYS_PTRACE、それから AppArmor の ptrace
の read) だけ (EPERM、ESRCH、EFAULT)。`test/robust.c` (14 行: 持ったまま終わるスレッド、待っているもの、MAP_SHARED の
プロセスの _exit・SIGKILL・exec、待っているプロセス、手で作った list の自分のもの・ほかのもの・PI・取りかけ、set と get の
まちがい) が Linux 7.4-rc1 と 1 バイトもちがわない。

### 自分だけの無名の mmap / munmap は大きなロックなしで

smpbench を 4 つの CPU で動かすと、大きなロックを待つ時間のいちばん多いものの 1 つは、無名の領域を作って外すだけの
mmap (待ち 88%: munmap 1 回 10 µs、mmap 4 µs) と、領域を何千も持ったプロセスの mmap-busy (226%) だった。それぞれ
自分のアドレス空間なのに、領域の木 (PageTable の vmas) と PTE を変えるのはみな大きなロックの中だった。

ロックなしにしたのは、スレッドで分けていない表 (Mm をだれとも分けていない) の、名前のない MAP_PRIVATE の無名の mmap
(MAP_FIXED でないもの。MAP_NORESERVE、MAP_STACK はよい) と、名前のない自分だけの無名の領域だけにかかり、スワップへ出した
ページのない munmap (vm::PageTable::fast_map、fast_unmap)。ファイルの写し、共有、名前 (Rc)、スワップのスロットは大きなロックで
守っているので、それがまざればふつうの道へ。スレッドがほかにいなければ、同じ表をいっしょに変えうるのは、大きなロックを
持ってほかから来るもの (メモリが足りないときの回収のスワップとファイルのページ、procfs、oom) だけ。それとはロックなしの
ページフォールトと同じ形ですれちがう: ロックなしの側は fast_users を増やしてから mutators を見て、0 でなければふつうの道へ。
大きなロックの側は mutators を増やしてから fast_users が 0 になるのを待つ。表を変えるメソッドはもとから中でこれをとっていたが、
ほかのプロセスの表を読むだけのもの (/proc/PID/maps と smaps、cmdline、stat、status、/proc/ai のプロセスの一覧、oom の大きさくらべ、
スタックや待っている futex の出力) はとっていなかったので、読むあいだ `hold` で止める。munmap は PTE を消してから、表を
載せている CPU を見て TLB を消し (ほかに載せている CPU がなければ自分の分だけ)、ページを返す。ほかのスレッドがいないので、
ロックなしで読む CPU を待つ (quiesce) ことはいらない (自分がそれなので、待てば止まる)。

4 つの CPU で、mmap は 1 回 19.7 µs から 14.9 µs、待ち 97% から 15%。mmap-busy は 30.0 µs から 14.6 µs、伸びは 1.04 から
1.39 に (Linux は 1.21)。新しい test/fastmap.c は、外した真ん中 (領域を分ける)、いくつもの領域と穴にかかる munmap、fork の
あとの COW のページ、ファイルの写しをまたぐもの (ふつうの道へ)、外したところの SIGSEGV と、3 つのプロセスが 3000 回ずつ作って
外すあいだに、親がそれぞれの /proc/PID/maps、stat、status を読みつづけるのを確かめる。のこりの大きなものは fork (clone と wait4)。

### fork のページ表は大きなロックの前に写し、exit と exec で返すのはロックを放してから

4 つの CPU の smpbench の fork (fork して子は _exit、親は waitpid) は、大きなロックを待つ時間が 257% で、clone が 1 回
250 µs、wait4 が 84 µs ロックを持っていた。どこに使っているかを分けるため、clone、exit、wait4 の中に prof の区間を入れた
(proc:fork_pt、fork_files、fork_slot、fork_run、exit_kids、exit_files、exit_mm、exit_notify、wait_scan、reap と、システム
コールの syscall:clone、syscall:wait4)。1 回の fork で、clone は 150 µs (ページ表の PTE を写すのが 73、子のスロットを作るのが
44 (そのうち 14 は子の tid を書くときの COW)、fd の表が 7)、exit は 121 µs (ページ表のページを返すのが 68、親に知らせるのが
40)、wait4 は 60 µs ほど。半分ちかくが、そのプロセスだけのページ表を写すのと返すのだった。

exit で返すほうは、はじめにページを返すあいだだけ大きなロックを放して取りなおしてみたが、取りなおすときにほかの CPU の
うしろに並びなおすので、exit_mm の時間は 68 µs から 192 µs にのび、伸びは少ししか変わらなかった。いまは、そのプロセスだけの
表 (Mm をだれとも分けていない) なら、ロックの中ではページ表の根を外すだけにして (vm::PageTable::release_deferred)、ページと
テーブルを返すのは、その CPU がどのみちロックを放すところ (ユーザーへ戻る、新しい子が forkret から走りだす、暇で眠る:
free_deferred) でする。Linux が exit した mm を次の切りかえのあとで捨てる (mmdrop) のと同じ。外すのは mm を None にするのと
同じロックの中なので、ほかの CPU (procfs など) が半分返した表を見ることはない。ページは kalloc (スピンロックと atomic の数) で
返せるが、スワップのスロットは大きなロックの中のものなので、そのときだけ取る。領域 (ファイルの Rc) はロックの中で捨てる。
この表をいま使っている人がいるか (mutating のまま眠っているもの、fast_users)、MAP_SHARED の写しの表にこの写しのページが
あれば (ページを返したあとに release_shared がいる) いつもの Drop で。fork した子が exec したときに捨てる前の表も同じ。

fork で写すほうは、大きなロックを取る前の syscall::fast で PTE を写した新しい表を作っておき (prefork。自分だけの表のとき)、
clone はロックを取ってから、領域 (ファイルの Rc は大きなロックの中) を写すだけにする (fork_from)。写すあいだはロックなしの
mmap と同じく fast_users を増やしておくので、そのあいだに大きなロックを持ってこの表を変えたり読んだりするもの (スワップの
追い出し、/proc/PID/maps、cmdline) は、写し終わるのを待つ。表を変えている人がいる、スワップへ出したページがある、メモリが
足りないときは作らずに、いつもの fork へ。親の PTE を書きこみ禁止 (COW) にしたので、TLB はそこで消す。clone が使わなかった
もの (clone が早くにしくじった、わざとしくじらせた) は、その例外のおしまいに trap.rs が捨てる (次の fork が古い写しを使わない
ように)。

4 つの CPU で、clone がロックを持つ時間は 1 回 250 µs から 81 µs、wait4 は 84 µs から 46 µs (TCG の上なのでゆれる)。fork は
1 つのプロセスで 578 µs から 480 µs、4 つで 361 µs から 328 µs (Linux 7.3 は 2941 µs と 1156 µs)。ロックを待つ時間はまだ 200%
あるので、のこりの子のスロット (alloc_proc と Proc を空に戻すこと)、親に知らせる (SIGCHLD と 2 つの wakeup)、wait4 の子さがしが
つぎ。新しい test/forkcow.c は、子が fork したときの中身を見ること (親があとで書いても)、子が書いても親が変わらないこと、
MAP_SHARED の無名とファイルの写しは親と子で同じページなこと、fork した子の exec、3 つのプロセスが 300 回ずつ fork と書きこみを
くりかえすあいだに親がそれぞれの /proc/PID/maps、status、cmdline を読むのを確かめる。

そのつづき (752aca9): glibc が fork した子とスレッドのはじめにかならず呼ぶ set_robust_list は、0 を返すだけなのに大きなロックを
取っていた (fork のたびに 7.5 µs): syscall::fast で答える (長さが 24 でなければ、ふつうの道で EINVAL)。CLONE_CHILD_SETTID の
書きこみ (fork の子ではそのページの COW: 14 µs) は、親の clone からはずして、子がはじめて走るとき (forkret) にロックを放して
から、ロックなしのフォールト (fast_fault) で写して書く (Linux の schedule_tail と同じ)。子のスロットは NPROC の表を頭から
見て、取ったものを Proc::UNUSED で書きなおしていたのを、LIVE のビットの 0 から取って書きなおさない (free_slot がもう空にした)。
clone がロックを持つ時間は 90 µs から 67 µs。`smpbench -a -o fork` と prof で分けた 1 回の fork のロックの中は、clone 61
(領域の写し 21.6、スロット 13.5、fd の表 6.9)、exit 80 (exit_notify 35、exit_mm 25: release_deferred 10、Mm を捨てる (領域の
木とファイルの Rc。ロックの外では捨てられない) 6、deactivate の TLB 4、exit_files 7〜10)、wait4 (子さがし 13 を眠る前と
起きたあとに 2 回、reap 13.5)。どれも 4〜14 µs のこまかいもので、fork はもう 4 つの CPU で Linux 7.3 の 4 分の 1 ほどの時間
(260〜330 µs と 1156 µs) なので、ここはいったん止める。のこり: wait4 の子さがしを親ごとの子の並びに、exit で init を毎回
起こさない (子を init にわたしたときだけ)、親を起こす wakeup が 2 回。

そのつづき (子の並び): wait4 は、待つたびに生きている Proc をみな見て自分の子を集め、番号の順にならべていた (眠る前と
起きたあとで 2 回、1 回 15 µs)。いまは Linux の children / sibling と同じく、親 (代表スレッド) が子の並び (Proc::kids。子は
Proc::sib でつなぐ) を持ち、clone で末尾につなぎ、free_slot で外す。wait4 はその並びを古い子から見るだけ (prof の
proc:wait_scan はなくした)。親が終わるときは、子を同じ順で init の並びの末尾へうつす (Linux の forget_original_parent)。
exit は、親を表から 2 回探して SIGCHLD を送り、親と、いつも init を起こしていた: 親は子の並びのつなぎから取り、init を
起こすのは終わっている (ゾンビの) 子をわたしたとき (Linux と同じく init に SIGCHLD も) だけ。ハンドラのない SIGCHLD
(無視される) は、send_group がスレッドを集めてから捨てていたので、代表がブロックしていなければ集めずに捨てる
(signal::send_chld)。直していて Linux とのちがいも 1 つ見つけた: 親が終わって init にわたされた子のスレッドの getppid が、
前の親のままだった (代表の ppid だけを 1 にしていた。Linux はスレッドみなの real_parent を変える)。

test/procwait.c の kids は、待てる子だけを古い順に (動いている子はとばす)、スレッドが fork した子を代表スレッドが待つのと
その逆、子のないスレッドの ECHILD、親が終わったあとの孫の getppid (代表スレッドとスレッド) と /proc/PID/status の PPid、
init にわたされたゾンビを確かめる。Linux 7.4-rc1 と同じ 109 checks, 0 failed (前のカーネルは getppid で 1 つ落ちる)。
`smpbench -a -o fork` の prof で、1 回の fork から wait4 の子さがし (15 µs を 2 回) がなくなり、exit_notify は 38 µs から 18 µs、
wakeup は 2.1 回から 1.1 回、exit_kids は 4.1 µs から 1.5 µs。bench smp の fork-x4 は 319 µs から 234 µs (伸び 1.6 から 2.1)、
wait4 がロックを持つ時間は 1 回 68 µs から 37 µs、ロックを待つ時間は 199% から 178%。

たしかめているあいだに test/random.c が一度だけ「AT_RANDOM が exec ごとにちがわない」で落ちた。見ると、AT_HWCAP2 を
足して auxv が 18 になったのに、スタックの並びの大きさは 17 のままで、おしまいの AT_NULL (0 が 16 バイト) が AT_RANDOM の
16 バイトに重なり、そのほとんどを 0 にしていた (ずれは環境の長さによる。glibc はここからスタックの番人をとる)。いまは数と
並びの型を 1 つの定数にした。test/random.c は AT_RANDOM に 0 のバイトが 4 つ以上ないことも見る。

### ファイルの写しの munmap と、ページ表を作るフォルトも大きなロックの外へ

bench smp の map-file (1 MiB のファイルを読むだけで MAP_PRIVATE に写し、256 ページにさわって munmap) は、4 つの CPU で
大きなロックを待つ時間が 174% あった。prof で分けると、1 回のうちロックの中は munmap が 58〜66 µs (vm:unmap)、mmap が 22〜29 µs、
ページフォルトが 1 回に 0.6 回ほど 33〜48 µs だった。フォルトのほとんど (fault-around で 16 ページずつ) はもうロックなしの
fast_fault だが、mmap がいつも先へ写す (mmap_next) ので 2 MiB ごとにまだ L3 のテーブルがなく、テーブルを作るのはロックの道
だった。bench のロックの表のいちばん上の pwrite64 (1 回 100〜200 µs) は、smpbench がはじめに 1 MiB のファイルを書いて伸ばす
ところで、測っているループの外 (ext4 で伸ばす書きこみ。doc/todo.json の bkl-file)。

munmap: スレッドで分けていない表の、自分だけの (MAP_PRIVATE の) ファイルの写しも、まるごと外すならロックなしの
fast_unmap で外す。ページキャッシュのページは参照を返すだけで、無名のときと同じ (PTE を消し、TLB を消し、ページを返す)。
ちがうのは、領域が持つ Rc (inode と /proc/PID/maps の名前) と、MAP_PRIVATE の穴の 0 のページの写しの表 (SHARED_FILE):
どちらも大きなロックの中でだけ変えるので、外した領域はそのまま vm::UNMAPPED にあずけ、次に大きなロックを取ったシステム
コールかフォルトの入口 (trap.rs。割り込みではなくプロセスの中: 消したファイルの inode を最後に放すとディスクにさわる) で
drop_unmapped が捨てる。一部だけ外す (領域を分けると Rc を写す)、共有、スワップへ出したページのあるところ、あずけたものが
1024 をこえたときは、いままでどおりロックの道。フォルト: fast_fault が途中のテーブルを作る (walk_fast: 0 にしたページを
compare-exchange でつなぎ、同じ表のスレッドに負けたら返す。テーブルは表を捨てるまで返さないので、つないだものはそのまま
使える)。ファイルの mmap は、inode の Rc を写すのでロックの道のまま (doc/todo.json の bkl-file)。

test/fastmap.c に、ファイルの写しの munmap (まるごと、一部、書いた写し、無名の領域とならぶもの、穴の 0 のページを外して
からファイルに書いて写しなおす、3000 回、消したファイルの写しを外すと inode が片づく (statvfs の f_ffree がもどる)) を足した。
aios (tmpfs と ext4) でも Linux 7.4-rc1 でも 0 failed。4 つの CPU の map-file で、ロックの表から munmap とフォルトが消え、
ロックを待つ時間は 174% から 115%。かかる時間は 1 つで 272〜292 µs と前 (285〜320) とかわらず、4 つでまんなか 181 µs から
165 µs ほど (のこりは TCG で全部の CPU に TLB を消させるところと、ページキャッシュのスピンロック)。

### munmap で空になったページ表を返す (Linux の free_pgtables)

ページ表のテーブル (L3 は 2 MiB、L2 は 1 GiB ぶん) は、作ったら表を捨てる (exit、exec) まで返さなかった。aios の mmap は
いつも先へ写す (mmap_next、MAXVA で頭にもどる) ので、mmap と munmap をくりかえすプロセスは 2 MiB ごとにテーブルをふやし、
1 MiB を 20000 回で 40 MB (MemFree がそれだけへったまま)、MAXVA (512 GiB) ぶんで 1 GiB までたまりえた。

いまは munmap (vm::PageTable::unmap と、ロックなしの fast_unmap) のあと、外した範囲にかかる 2 MiB と 1 GiB のまどのうち、どの
領域もかからないものの L3 / L2 を親から外して返す (unlink_tables)。PTE があるのは領域の中だけなので、そのテーブルは空 (念の
ため中を見て、空でなければ残す)。返す前に、表をたどる CPU のキャッシュ (walk cache) を TLB ごと消し (flush_all_in。ほかの CPU
が載せていなければ自分のものだけ)、大きなロックの道ではロックなしでたどっている CPU を待つ (quiesce: ページを返すときと同じ。
外したあとにたどりはじめた CPU は 0 を読む)。fast_fault がロックなしで作るテーブル (walk_fast) とは mutating ですれちがう。
返したまどをまた写せば、フォルトがテーブルを作りなおす。ただし、小さな mmap と munmap をくりかえすと、そのたびにテーブルを
返して作りなおすことになる (bench smp の mmap が 23 µs から 82 µs になった) ので、いちばん新しく写した領域の終わり (つぎの mmap
が来るところ) の 2 MiB のテーブルはとっておき、そこから動いたら次の unlink_tables で返す (とっておくのはいつも 1 つ)。Linux は
上から写して外したところをまた使うので、同じことが起きにくい。

/proc/meminfo に PageTables (テーブルのページの数: 根もふくむ) を足した。新しい test/pagetables.c (13 行: 1 MiB の mmap と
munmap を 20000 回、ファイルの写し 5000 回、スレッドがいるとき 5000 回で PageTables が 256 kB もふえない、テーブルを返した
まどをまた写すと 0、となりの 2 MiB のまどの中身はそのまま、ほかのスレッドが読みつづけるあいだに 2000 回写して書いて外しても
0 か書いたものか SIGSEGV しか見えない) は Linux 7.4-rc1 と同じ。1 MiB を 20000 回のあとの MemFree のへりは 40080 kB から
4 kB (とっておいた 1 つ)。bench smp の mmap と mmap-busy は前とゆれの中で同じ。

### スレッドで分けた表の無名の mmap / munmap も大きなロックの外へ

Blender 5.3 の EEVEE を llvmpipe で動かすと、Blender と llvmpipe のスレッドが musl の malloc の 120 KiB の mmap と munmap を
くりかえし、/proc/ai/bkl で 4 つの CPU がそれぞれ 60% ほど大きなロックを待っていた (munmap 48 万回、ロックの中で 1 回
120 µs。シェーダーを作るスレッドは時間の 9 割ほどがカーネルの中)。ロックなしの mmap / munmap は、表をだれとも分けていない
プロセスだけだった。スレッドがいると、ほかのスレッドが同じ表を同時に読む: ロックなしのフォルト (fast_fault) と
copy_*_nofault は領域の木 (vmas) と PTE を、大きなロックを持ったスレッドは fault や user_pa で vmas を読み、物理アドレスを
引いてユーザーのページに直に書く。そこでページを返すと、返したページに書いてしまう。

スレッドで分けた表は、ロックなしで変える人がひとりで変える (vm::PageTable::write_enter。fast_map_threads と
fast_unmap の threads):
- fast_users に入って mutators を見る (大きなロックを持って変える・読む側の mutating と hold とは、いままでどおり)。
- fwriter を compare-exchange で立てる。ほかのロックなしの書き手とは、立てたほうだけが入る。
- 立ててから smp::bkl_pt を見る。大きなロックを持っている CPU が、プロセスの中で使っている表 (smp.rs の BKL_PT) で、
  スケジューラがプロセスへ切りかえるとき (set_user_pt)、大きなロックを取ったとき (lock、try_lock) に置き、放すときと
  スケジューラにもどったとき、exit で 0 にする (exec では新しい表に)。大きなロックの側は置いてから fwriter を見て、
  ロックなしの書き手が終わるのを待つ (vm::wait_writer。書き手は割り込みを止めて走り、眠らず、大きなロックを取らない)。
  どちらかがかならず相手を見るので、同じ表のスレッドが大きなロックを持って vmas を読んだり、引いた物理アドレスに
  書いたりしているあいだに、ほかのスレッドがロックなしで領域を外してページを返すことはない。gpu.rs のように途中で
  大きなロックを放して取りなおしても、lock が置きなおす。
- ロックなしで読む人 (read_enter: fast_fault、copy_in / copy_out_nofault、readable_nofault、fast_mremap_fail) は、
  fwriter が立っていれば入らずに待つ。書き手は、もう入っている人が出るのを待つ (fast_users が 1)。

これで変えているあいだ、この表をたどる人はほかにいないので、PTE を消して TLB を消せば、ページもテーブルもすぐに返せる
(自分だけの表と同じ道: unmap_fast_inner、map_free)。mmap_next もそのあいだに読み書きする。

はじめは munmap と mmap の半分ほどが大きなロックの道へ回った。だれかひとりが大きなロックの道で表を変える (mutating) と、
そのあいだのロックなしのフォルトと書き手もすぐに大きなロックの道へ行き、こんどはそれが mutators や BKL_PT でほかを止める
行列が続いていた (/proc/bkl のフォルト 80 万回)。fast_fault と write_enter は、大きなロックの側が終わるのを 1 度だけ
(500 µs まで: vm::spin_until) 待ってからやりなおす。眠るまま mutating を持つもの (ディスクを読むフォルト) には、待ちきって
からふつうの道へ。

新しい test/threadmap.c (4 つのスレッドが 120 KiB を作って印を書いて外すのを 2000 回ずつ、作っては外す領域にほかの
スレッドがカーネルを書かせる (pipe からの read) と読ませる (pipe への write) あいだに、新しい領域の印がこわれないか、
自分の領域に書くスレッドとほかのスレッドの作って外すのがまざる、/proc/self/maps を読みつづける) は、aios でも
Linux 7.4-rc1 でも 0 failed。churn の 8000 回の munmap と mmap で大きなロックを取ったのは、前のカーネルの 8000 と
8000 から 0〜22 と 0〜20 に。threadmap 全体で sys の時間は 19.9 秒から 4.5 秒、かかった時間は 8.3 秒から 7.4 秒。

Blender 5.3 の EEVEE を -b で (320x240、4 サンプル、neoverse-n1 の 4 CPU の VM、ホストのキャッシュが温まったもの) くらべると、
大きなロックを取った munmap と mmap は 25 万回ずつから 0 に、フォルトは 30 万回から 5600 回に、ロックを待つ時間は 5.7% から
0.9%、持っていた時間は 10.9% から 3.5% になった。かかる時間は 192.3 秒と 195.1 秒でゆれの中 (llvmpipe がシェーダーを作って
描くところが TCG で重く、-b ではロックはもともと詰まりではなかった)。はじめに見た待ち 240% (munmap 1 回 120 µs) は、
ホストで Blender のビルドが走って TCG が遅いときの GUI の F12 だった。

### AppArmor (Linux と同じプロファイル)

AppArmor のプロファイル (文字で書いた決まり) は、Linux と同じく apparmor_parser がバイナリにして
/sys/kernel/security/apparmor/.load (足す) か .replace (足すか入れかえる) に書き、.remove に名前を書くと外す
(kernel/src/apparmor.rs、securityfs.rs)。バイナリのほどき方は Linux 7.3 の policy_unpack.c と同じ (型の印のついた値の
並び)、ファイルの決まりは DFA (match.c。表は big endian) で、パスを通してたどりついた状態の許しを見る。apparmor_parser は
カーネルが名のること (apparmor/features) を読んで形を選ぶので、aios は v5〜v7 の版と許しの表 (permstable32 の 3。
Linux 7.3 も名のる)、ファイル (create read write exec append mmap_exec link lock)、capability (caps/mask)、ネットワーク
(network_v8 と、network_v9 の af_unix と af_inet)、signal、ptrace、mount、change_hat、change_profile と change_onexec を
名のる。apparmor_parser 5.0 は許しを別の表 (perms) で作り、DFA の accept はその番号になる。許しの表を知らない古い
apparmor_parser は許しを DFA の accept の表にうめこんだ形で作るので、policy_compat.c と同じく読むときに許しの表へ移す
(持ち主のときとほかのときの 2 つ組)。表は読むときに
みな確かめる (状態と行き先が表の中、差分の鎖がまわっていない、許しの番号が表の中: Linux の paranoid_load と同じ)。
.access には「このプロファイルでこの文字列は」を聞ける (libapparmor の aa_query_label)。/sys/module/apparmor/parameters/enabled
は Y、/sys/kernel/security/lsm は capability,landlock,apparmor (securityfs は起動のときにかぶせる)。apparmor/policy/ は Linux
の名前空間のディレクトリと同じ形で、profiles/NAME.N/ に name、mode、attach (子は その下の profiles/。N は読みこんだ順の
番号で、入れかえても変わらない: aa-status が見る)、namespaces/ と raw_data/ (どちらも空。バイナリはとっておかない)、
revision と .load .replace .remove がある。Linux 6.8 の LSM のシステムコール lsm_get_self_attr、lsm_set_self_attr、
lsm_list_modules もある (libapparmor は /proc/self/attr より先にこれを使う。答えるのは AppArmor だけで、中身は
/proc/self/attr と同じ「名前 (モード)」の改行なし。番号は capability 100、apparmor 104、landlock 110)。

プロセスのラベル (cred の apparmor) は fork で受けつぎ、使うたびにプロファイルを名前で引く (入れかえれば新しいものに、
外されれば unconfined に: Linux の proxy と同じ)。exec では、決まりのないプロセスならパスでつくもの (attach。いちばん
長く文字どおりに合ったもの、同じ長さならどれにもつけない: find_attach と leftmatch)、決まりのあるものなら exec の許しの
行き先 (ix はそのまま、px と cx は名前か子のプロファイル、ux は unconfined、見つからなければ ix か ux へ。大文字は
AT_SECURE で、ld.so が LD_* を見ない)。#! のスクリプトは、Linux と同じくスクリプトのパスで 1 度だけ。/proc/PID/attr
(と attr/apparmor) の current は「名前 (モード)」、exec に "exec NAME" を書くと次の exec で (onexec)、current に
"changeprofile NAME" を書くといま移る (決まりのあるものは change_profile の許しが要る。no_new_privs ならほかへは移れない)。

change_hat: プロファイルの中に `^NAME { ... }` と書いた hat (子のプロファイル "親//NAME") には、current に
"changehat TOKEN^NAME" (TOKEN は 16 進) を書くと許しなしで入れる。hat はいくつも \0 で区切って書け (libapparmor の
aa_change_hatv)、はじめにあるものに入る。入るときに前のプロファイルと TOKEN を覚え (attr/prev に見える)、hat の中からは
兄弟の hat へ移れ、"changehat TOKEN^" で前のプロファイルに帰る。どちらも同じ TOKEN のときだけで、ちがえば
`apparmor="KILLED" operation="change_hat" info="failed token match"` と記録して SIGKILL (当てずっぽうをふせぐ。Linux と
同じ)。ない hat は ENOENT、hat でない子は EPERM、子のないプロファイルからは ECHILD、決まりのないプロセスからは EPERM
(記録するのは、hat をいくつもためしたときか complain のときだけ: ひとつだけさがすのは、あるかをためすのにも使うので)。
"permhat" は入れるかを見るだけ。exec で前のプロファイルと TOKEN は消え、fork では受けつぐ。

決まりを見るのは open (開く口の許し: 読む、書く、O_APPEND は a、O_CREAT は c)、作る (O_CREAT、mknod、mkdir、symlink、
AF_UNIX の bind)、消す (unlink、rmdir)、rename (前は読んで消す、新しいほうは作って書く)、link (新しい名前とペアの古い
名前に l。subset なら許しが古いものの中)、truncate、chmod、chown、stat (getattr)、実行して写す mmap (m)、ロック (k、
書くロックは w も)。ディレクトリは名前の終わりに / をつけて見る。enforce なら EACCES と DENIED、complain なら許して ALLOWED、
audit をつけたものは AUDIT、deny したものは complain でも止めて記録しない、kill なら SIGKILL (またはプロファイルの
signal)。記録は Linux の dmesg と同じ形 (`audit: type=1400 audit(...): apparmor="DENIED" operation="open" class="file"
profile=... name=... pid=... comm=... requested_mask="r" denied_mask="r" fsuid=... ouid=...`) で、audit の記録の口
(下の「監査 (NETLINK_AUDIT)」: auditd がいなければ kmsg) に。
プロファイルのついたプロセスは、大きなロックなしの道 (syscall::fast) を通らない。

capability: aios では root (euid 0) がみなの capability を持つが、root かどうかで決めていたところは、みな Linux と同じ
capability を問う `Cred::capable(CAP_*)` にまとめた (kernel/src/cred.rs)。ファイルの許しは generic_permission と同じ順
(mode のビットで足りなければ CAP_DAC_READ_SEARCH、それから CAP_DAC_OVERRIDE)、持ち主やグループで足りるところは先に
そちらを見て、足りないときだけ問う (chmod と utimes などの持ち主は CAP_FOWNER、sticky も、chown は CAP_CHOWN、setgid を
残すのと書くときの setuid / setgid は CAP_FSETID、mknod のデバイスは CAP_MKNOD、setuid の仲間は CAP_SETUID / CAP_SETGID、
kill は CAP_KILL、mount や swapon や sethostname や namespace は CAP_SYS_ADMIN、chroot は CAP_SYS_CHROOT、reboot は
CAP_SYS_BOOT、モジュールは CAP_SYS_MODULE、ネットワークの設定は CAP_NET_ADMIN、raw ソケットは CAP_NET_RAW、1024 より下の
ポートは CAP_NET_BIND_SERVICE、プロファイルを変えるのは CAP_MAC_ADMIN)。landlock と seccomp の no_new_privs のかわりは
Linux と同じく記録しない問い。プロファイルのついた root は、そのプロファイルの `capability` の許しにあるものだけを持つ
(capget の effective と permitted もそれだけ。complain ならみな)。許されなければ Linux と同じ形
(`apparmor="DENIED" operation="capable" class="cap" profile=... pid=... comm=... capability=1  capname="dac_override"`)
で記録し、同じプロセスの同じものは 1 秒のうちは記録しない。/proc/sys や /proc/ai の root のたしかめは、Linux でも
capability ではない (ファイルの持ち主と許し) のでそのまま。

ネットワーク (network_v8: net.c、af_inet.c、af_unix.c): ソケットの作る、bind、connect、listen、accept、送る、受ける
(read と write も)、getsockname と getpeername、sockopt、shutdown を、(family、type、protocol) の DFA で見る (socket(2) の
ときは family と型の範囲のあと、その family があるかより先: aios にない AF_INET6 なども EACCES)。features で名のると
apparmor_parser はどのプロファイルにも net の印を入れるので、ネットワークの決まりのないプロファイルはソケットをみな
止められる (Linux と同じ)。stream をつなぐときは自分が connect send receive、相手 (パスの名前でなければ) のソケットの
ラベルの決まりで accept send receive、dgram を送るときは自分が send、相手のソケットのラベルで receive を見る (ソケットは
作ったプロセスのラベルを持ち、受けた口は listen しているもののラベル)。AF_INET の番地は、決まりのあるときだけ af_inet.c と
同じに確かめて (短いものは EINVAL、ほかの family は EAFNOSUPPORT) 記録に出す (laddr lport faddr fport saddr src daddr dest)。
記録は `apparmor="DENIED" operation="sendmsg" class="net" ... family="inet" sock_type="dgram" protocol=17 requested="send"
denied="send"` (AF_UNIX は addr= と peer_addr= と peer=)。

AF_UNIX (af_unix.c の network_v9): features で af_unix を名のるので、apparmor_parser 5.0 からは unix の決まり
(`unix (bind, listen) type=stream addr=@NAME,` や `unix (send) type=dgram peer=(addr=@NAME, label=NAME),`) を v9 の形で作る。
作るのは (family、type、protocol) まで、bind accept getattr shutdown は自分の番地 (抽象名は \0 から、名前のない
ものは \x01) とラベルまで、listen と sockopt はそのあとの cmd (listen は backlog、sockopt は optname の 2 バイトも)、connect と
送る受けるは cmd 1 のあとの相手の番地と、相手のラベルの名前まで DFA をたどる (しくじったところが info に)。パスの名前の
ソケットは unix の決まりでなくファイルの決まりで見る (bind は mknod と同じ作る、connect はソケットのパスへ w と r など:
unix_fs_perm)。v9 の印のないプロファイル (network_v9 を知らない apparmor_parser で作ったもの) は v8 の形のまま。
apparmor_parser 5.0 は `network unix stream,` からも unix のすべてを許す決まりを作るので、AF_UNIX を細かく止めたいときは
unix の決まりで書く (4.0 などの古いものは、反対に unix の決まりを network unix に書きおろし、deny の unix の決まりは落とす)。

AF_INET (af_inet.c の network_v9。aios がえらんだちがい apparmor-inet、下の表): Linux 7.3 (と次の apparmor-next) の
af_inet.c は番地を記録に書くだけで、許すかは (inet, type, protocol) で決め、features でも af_inet を名のらない。
すると apparmor_parser は `network inet stream ip=127.0.0.1 port=8080,` や `peer=(ip=... port=...)` の ip= と port= を
落として (inet, type) の決まりにする: allow は書いたよりも広く許し、deny は広く止める (`deny network (connect) inet
stream peer=(port=25),` が stream の connect をみな止める)。aios は af_inet を名のり、apparmor_parser 5.0 が作る番地の
決まり (network.cc の gen_net_rule) を、それを読む Ubuntu のカーネルの af_inet.c と同じ順でたどる: (inet, type) で
足りれば止め、protocol、自分の番地 (種類、port、長さ、ip。bind で特権の port は種類 1)、ラベル (いまは区切りだけ)。
listen と sockopt はそのあとの cmd と backlog か level と optname、connect と送る受けるは相手の番地 (種類 2。名前の
ない send と recv は「なし」で、決まりの `peer=(ip=none)`)、CMD_ADDR、自分の番地。ICMP と raw のソケットも同じ。
aios は Ubuntu の読みかたの 3 つのまちがいもなおした: (1) parser は bind を許す決まりの特権の port をみな種類 1 で書くが、
Ubuntu は bind のほかは種類 0 で読むので、`network inet stream port=80,` で bind できても listen や accept ができない。aios は
自分の port が特権なら種類 0 と 1 の両方で読んで、許しを合わせる (どちらかが許し、どちらも拒まないもの)。(2) parser は
条件のある deny の決まりで (inet, type) の「先を見る」印 (AA_CONT_MATCH) まで deny にするので、許しから印が消え、Ubuntu
ではその型の op がみな止まる。aios は許しが足りなければ印がなくても先を読み、先がなかったときだけそこの許しにする
(v8 の形のプロファイルは (inet, type) で止まり、Linux と同じ)。(3) parser は自分の番地の条件のない決まりの自分の
ところを「種類と port はなんでも」で書くので、相手の番地もそこにあたり、Ubuntu は peer=(...) の決まりでもどの相手にも
許す。aios は相手の番地のところでは止めず、CMD_ADDR と自分の番地まで見て決める。DENIED の info= には、どこでたどれ
なくなったか (failed local addr match、failed cmd selection match など) が出る。

signal (ipc.c): kill と tgkill で、uid のたしかめ (EPERM) のあと、送る側の決まりで相手のラベルの名前へ send、受ける側の
決まりで送る側へ receive (両方見る。だめなら EACCES)。シグナルの番号は Linux の表で (0 は exists、リアルタイムは rtmin+N)。

ptrace (task.c): aios に ptrace はないので、/proc/PID の「追える人だけ」のもの (Linux の ptrace_may_access) に効かせる:
environ と maps を開く (mm_access: ほかに CAP_PERFMON か CAP_SYS_ADMIN でもよい)、exe cwd root fd ns のリンク (read)、
stack (trace)。追う側の決まりで相手へ read / trace、追われる側の決まりで readby / tracedby。自分のプロセスは見ない。

mount (mount.c): mount(2) で、マウント先をたどったあと、may_mount (EPERM) より先に (Linux の path_mount と同じ順。
決まりのないプロセスも、マウント先がなければ ENOENT が EPERM より先になった)。remount、bind、伝わり方、move、新しい
マウントで見るものを分け、マウント先、元、fs の種類、フラグ、データの順に DFA をたどる (しくじったところが info に)。
umount はマウントの根でなければ EINVAL のあと。pivot_root はまだ見ない (Linux の apparmor_sb_pivotroot)。mount(2) は data (オプションの文字列) も
受けとるようにした (AppArmor の options= のため)。

network、signal、ptrace、mount の記録の形は、Linux 7.3.1 で同じことをして dmesg (klogctl) に出たものとくらべた
(shutdown の operation は "socket_shutdown"、AF_UNIX には path= を出さない、など)。

ほかのラベルで開いたソケットを read / write / readv / writev するときは、いまのプロファイルの network の決まりで
見なおす (Linux の aa_sock_file_perm: 読むのは receive、書くのは send、operation は "file_perm"。たとえば change_profile
のまえに開いたソケット)。開いたのが決まりのないプロセスなら、わたされたものとして見ない (__file_is_delegated)。入口は
rw_verify_area にあたる sysfile.rs の verify_area (test/apparmor.c の net-file-*)。

Linux とちがうところ (まだないもの): complain で exec の許しがないとき、Linux は学ぶための空のプロファイルに移るが、
aios はいまのプロファイルのまま (complain で、ない hat に change_hat したときも、Linux は学ぶための hat を作って入るが、
aios は記録して ENOENT)。xattr でつけるプロファイル (aios に拡張属性がない) はつかない。名前空間、重ねる (stack)、
rlimit、dbus、io_uring、userns、mqueue の決まりはまだで、features でも名のらない。network_v9 の af_inet のラベルの条件 (label= と peer=(label=)) はまだ見ない (区切りだけたどる。Ubuntu も)。capability の
DFA の決まり (caps/extended) も名のらない (apparmor_parser は古い 64 ビットの組で作る)。mprotect と、exec のときに開いた
ままのファイルを見なおすこともまだ。

Linux は exec のあと、新しいプロファイルでプログラム (と ld.so) を写すときに見なおす (開いたときのラベルとちがえば
binfmt_elf の mmap で r と m が要る。決まりのないプロセスが開いたものは、わたされたものとして見ない)。なければ戻れない
ところの先で SIGSEGV。aios も同じに、exec の行き先のプロファイルで r と m を見て (exec_map_ok)、だめなら file_mmap の
DENIED を記録して、exec のあとで SIGSEGV を送る。ふつうのプロファイルが abstractions/base で ld.so の mr を持つのはこのため。

新しい test/apparmor.c は、test/apparmor/test.profile (gen.sh が apparmor_parser 5.0 で、aios の features をそのまま abi に
して blob.h の aa_blob に。Linux では af_inet をのぞいた features で作った aa_blob_linux を読む。4.0 は network_v9 の
af_unix を知らない) を
読み、写したテストのプログラムにパスでついたプロファイルの中から、開く・作る・消す・rename・link・chmod・truncate・flock・
exec (ix px cx ux、許しのないもの、行き先で写せないもの)・change_profile の 40 の答えをくらべ、capability を chown
だけ許すプロファイル (aacap) と complain で、ほかの人の 0600 のファイルを読む・書く・chmod、chown、mknod、setuid と capget
の 18 の答えと、change_hat (hat に入る・兄弟へ・帰る、いくつも、token ちがいの SIGKILL、ない hat、hat でないもの、
hat のないプロファイル) の 22 の答えと、LSM のシステムコールの 11 の答え、ネットワーク (aanet: 24 と、相手の側の
決まり 3)、AF_UNIX (aaunix: 番地、cmd、相手の番地とラベル、deny、パスのソケットの 24)、AF_INET (aainet: 番地、port の
範囲、deny、特権の port、dgram の 27。うち 13 は aios と Linux で答えがちがい、Linux のものは広がった決まりの答え)、
signal と ptrace (aasig: 13)、
mount (aamnt: 11。読むだけのマウントはしない: aios はそれがあるとロックなしの作る・消すを使わなくなり、あとの
ctests が変わる) の答えをくらべ、決まりのないプロセスから onexec、complain、動いているプロセスのプロファイル
を外す (unconfined にもどる) のを確かめる。答えは Linux で見たもの:
test/linux.config に AppArmor を入れ (プロファイルを読まなければ、どのプロセスにも決まりはない)、test/linux-vm.sh の
rootexec で同じプログラムを root で動かすと、Linux 7.3.1 でも同じに通る (はじめは Px と Cx の 2 つだけちがい、上の
mmap の見なおしだとわかった)。

AppArmor の道具は apparmor のパッケージ (pkg/c/apparmor。AppArmor 5.0.2 の apparmor_parser、aa-status、aa-exec、
aa-enabled、aa-features-abi、aa-load を静的に /opt/c/bin に。プロファイルを書くための /etc/apparmor.d の abi、tunables、
abstractions も):

```sh
sudo ap -S apparmor
sudo apparmor_parser -r /etc/apparmor.d/NAME     # 書いたプロファイルを読ませる (-R で外す)
sudo aa-status                                   # どのプロファイルが、どのプロセスにかかっているか
aa-exec -p NAME -- CMD                           # プロファイルをつけて動かす
```

/etc/apparmor.d に置いたプロファイルは、起動のたびに apparmor.service (パッケージが入れて有効にする) が
`apparmor_parser --replace --write-cache -- /etc/apparmor.d` で読む (disable/ に同じ名前のリンクがあるものはとばす)。作った
バイナリは /var/cache/apparmor に書き、プロファイルとカーネルの features が変わらなければ次からはそれを読む。Linux の
apparmor.service と同じく Before=sysinit.target で、aios の init は Before=sysinit.target のものをほかのサービスより先に
起こして終わるのを待つので、サービスのプロセスにもパスでつくプロファイルがかかる (init は Before=X を X の After= として
も読む)。作るときに直したところ: libapparmor の af_protos.h は標準入力の <netinet/in.h> を $(CC) -E で見るが、Zig の cc は
標準入力ではこのマシンの /usr/include を読む (musl にない IPPROTO_L2TP が入る) のでファイルにして先に作る、共用体の中の
可変長の配列 (GCC だけのもの) を定数の長さに、apparmor_parser の .c は C++ なので -x c++ で、configure.ac が autoconf-archive
から使う AX_CHECK_COMPILE_FLAG はパッケージに入れた。カーネルのほうでは /proc/PID/fd/N のリンクの大きさを Linux と同じ 64 に
した (0 だと、libapparmor の path_from_fd が lstat の大きさから readlink を始めて足りなければ倍にするので、0 のまま回り
つづけ、--write-cache が止まっていた)。

### 監査 (NETLINK_AUDIT)

Linux の kernel/audit.c と同じ口 (kernel/src/audit.rs)。auditctl -s や auditd が NETLINK_AUDIT (9) のソケットで監査の
設定を読み書きし、login や sudo (PAM の pam_unix など) がユーザーの記録を送る。記録はみな 1 つの番号の数えで
`audit(秒.ミリ秒:番号): ...` の形になり、auditd がいればそのソケットへ、いなければ kmsg へ `audit: type=N ...` (dmesg で
見える)。AppArmor の記録 (type=1400) もここを通る。

- 設定 (AUDIT_GET、AUDIT_SET、FEATURE、LIST_RULES、SIGNAL_INFO、TTY_GET / TTY_SET) は CAP_AUDIT_CONTROL、ユーザーの記録
  (AUDIT_USER と 1100〜1199、2100〜2999) は CAP_AUDIT_WRITE がいる (なければ EPERM)。user namespace の中からは
  ECONNREFUSED (Linux と同じく、PAM が「audit がない」と思ってログインを止めないように)、古い AUDIT_LIST / ADD / DEL は
  EOPNOTSUPP、知らないものは EINVAL
- AUDIT_SET は enabled (0、1、2 は固定)、failure (0 だまる、1 printk、2 panic)、pid、rate_limit、backlog_limit、
  backlog_wait_time の順。変えたものは AUDIT_CONFIG_CHANGE (1305: `op=set audit_rate_limit=100 old=0 auid=... ses=...
  subj=unconfined res=1`) に残るが、残すのは audit が on のときだけ (on にしたときは前が off なので残らず、off にしたときは
  残る)。mask が LOST だけなら、なくした数を 0 にしてその数を ACK のエラーの欄で返す (Linux の古い形)
- auditd になるのは AUDIT_SET の pid に自分の pid を入れたもの (ほかの pid は EINVAL、いる auditd をほかのものに変えるのは
  EEXIST、やめられるのは auditd だけで EACCES)。名乗るたびに、いまの auditd に AUDIT_REPLACE (1329) を送ってつながりを
  たしかめる。auditd への記録の nlmsg_len は中身だけの長さ (頭の 16 バイトを数えない Linux の古い形)、組
  AUDIT_NLGRP_READLOG (1: 入るのは CAP_AUDIT_READ。journald が読むもの) へはふつうの長さで写す。組は 32 まで入れる
  (netlink_kernel_create が 32 より少ない組の数を 32 にする。NETLINK_NETFILTER も同じ)。組に入る・出るのも記録に
  (AUDIT_EVENT_LISTENER 1335: `nl-mcgrp=1 op=connect res=1`。出るのは NETLINK_DROP_MEMBERSHIP と閉じるとき)
- ユーザーの記録は audit が off なら捨てる (AUDIT_USER_AVC だけは off でも残す)。1 バイトしかなければ EINVAL、終わりの
  1 バイトは NUL にする (`msg='hello audi'`: Linux と同じく送った文字の終わりが 1 つ消える。ふつうは NUL をつけて送る)
- AUDIT_SIGNAL_INFO は auditd に SIGTERM / SIGHUP / SIGUSR1 / SIGUSR2 を送った最後のもの (uid、pid、AppArmor のラベル)
- 答え (GET など) は ACK のあと (Linux は答えを別のスレッドから送る)。受け口の中で出た記録も ACK のあと (Linux は kauditd が
  行列から送る): auditd をやめた (pid=0) 記録は kmsg に、いる auditd を変えようとした EEXIST の記録は ACK のあとで auditd に
- kmsg へは 5 秒に 10 こまで (printk_ratelimit: こえたものは捨て、次の窓のはじめに `kauditd_printk_skb: N callbacks
  suppressed`)。AppArmor の記録がたくさん出ても dmesg があふれない

- loginuid と sessionid (/proc/PID/loginuid と sessionid: pam_loginuid が書く。記録の auid= ses=)。書けるのは自分の
  ものだけ (ほかは EPERM、途中からは EINVAL、数でなければ EINVAL、大きすぎれば ERANGE)。決まっていなければだれでも、
  決まっていれば CAP_AUDIT_CONTROL (AUDIT_SET_FEATURE の loginuid_immutable ならだれも、only_unset_loginuid なら外す
  だけ)。決めるたびに新しい sessionid (1 から)、4294967295 を書くと外す。fork で受けつぎ、exec でも setuid でも
  変わらない。audit が on なら AUDIT_LOGIN (1006: `old-auid=... auid=... old-ses=... ses=... res=1`)
- システムコールの入れもの (Linux の audit_context): audit を一度でも on にしたあとに作ったスレッドにつく。audit が on
  なら、システムコールの入口で番号と引数 4 つと時刻を覚え、そのあいだにそのスレッドのことの記録 (設定の変更、
  AUDIT_LOGIN、組の出入り、AppArmor など) が出れば、それらと同じ時刻と番号で、出口に SYSCALL (1300: `arch=c00000b7
  syscall=64 success=yes exit=4 a0=... items=0 ppid=... auid=... comm=... exe=... subj=... key=(null)`)、PROCTITLE
  (1327: 引数の 128 バイトまで。はじめて出すときに作り、exec したら作りなおす: Linux と同じ)、EOE (1320: kmsg には
  出さない) を出す。ユーザーの記録 (AUDIT_USER_*) と TTY_SET はスレッドのことではないので出さない

- ルール (kernel/src/auditfilter.rs: auditctl -a / -d / -l の AUDIT_ADD_RULE / DEL_RULE / LIST_RULES と struct
  audit_rule_data)。組は USER (ユーザーの記録の種類で捨てる)、TASK (fork したスレッドに入れものを作らない・いつも出す)、
  EXIT (システムコールの出口: 番号のマスク、pid uid gid loginuid sessionid arch exit success a0〜a3 perm exe key などで
  合わせ、先に合ったものの ALWAYS / NEVER と key)、EXCLUDE (その種類の記録を出さない)。まちがったもの (古い ENTRY の
  組、知らない欄や比べかた、key の長さ、WATCH / DIR / EXE の道) は EINVAL、WATCH の親や DIR や EXE の親がなければ
  ENOENT、同じものは EEXIST、ないものを消すと ENOENT。足す・消すたびに `op=add_rule key="..." list=4 res=1`。値の決まり
  (LOGINUID_SET は 0 か 1、PERM は 15 まで、FILETYPE、FIELD_COMPARE、SADDR_FAM) も見て EINVAL (Linux は見ない:
  aios がえらんだちがい audit-field-value)。Linux と同じくせ: PREPEND は覚えるときに消えるので、つけたままでは消せない。マスクの上の 16 ビット (クラス) は arm64 の番号に
  ひろげる。システムコールのルールがあれば、入れもののあるスレッドは大きなロックなしの道 (getpid など) も入口と出口を
  通る

test/audit.c (root で) は、上のものをみな Linux 7.4-rc1 とくらべて同じ (152 行)。test/loginuid.c (root で) は
loginuid と sessionid、AUDIT_LOGIN、SYSCALL などの記録を組 READLOG で読んでくらべて同じ (115 行)。test/auditrules.c
(root で) はルールを足す・消す・一覧、まちがったもの、値の決まり (Linux では aios をまねる)、USER と EXCLUDE と
EXIT のフィルタをくらべて同じ (172 行)。

- パスの名前 (Linux の getname、audit_inode、audit_inode_child): 名前を集めているとき (ルールがあるか、記録が出たあと)、
  パスを取るシステムコールの名前を Linux と同じ順に覚えて、出口で CWD (`cwd="/tmp/ap"`) と名前ごとの PATH (`item=0
  name="/tmp/ap/" inode=... dev=... mode=040755 ouid=0 ogid=0 rdev=00:00 nametype=PARENT cap_fp=0 ...`) を、execve なら
  EXECVE (`argc=3 a0="prog" a1="--exec" a2=74776F20776F726473`: 空白などがあれば 16 進) も。open で作る (親の PARENT と
  CREATE)、ある・読む (NORMAL)、ない (UNKNOWN: inode なし)、相対パスの親は いまのディレクトリ、mkdirat (あれば PARENT
  だけ)、symlinkat (中身の名前が UNKNOWN、親、CREATE)、linkat (元の NORMAL、親、CREATE)、renameat2 (親 2 つ、元の DELETE、
  行き先の CREATE。上書きなら行き先の DELETE も)、unlinkat (親と DELETE)、chmod や chown は変える前の mode と持ち主。
  syscall::dispatch がシステムコールの前とあとに security::audit_names_pre / audit_names_post (audit.rs の audit_pre / audit_post) を呼ぶ (名前を集めているときだけ)
- 名前で合わせるルール: WATCH (auditctl -w FILE -p wa) は名前の inode がそのファイルのもの (いまあるもの、なければ
  前に見たもの: 消す・動かすシステムコールでも合う)、INODE、DEVMAJOR、OBJ_UID、FILETYPE も名前で。perm の w は
  ディレクトリを変えるもの (mkdir、unlink、rename など) もふくむ (Linux の write のクラス)

- DIR (auditctl -w DIR -p wa: Linux の audit_tree): たどって引いた名前 (NORMAL と PARENT) のどれかが木の根かその下に
  あれば合う (木の中で作る・chmod・mkdir、深いところ、木の外へ動かす、木の根そのもの)。木の外のもの、読むだけのもの
  (perm) は合わない
- ほかのパスのシステムコールの名前: openat2 (OPENAT2 の記録 `oflag=0101 mode=0644 resolve=0x0` も)、mknodat、
  utimensat (パスがなければ名前なし)、faccessat、faccessat2、chdir、chroot、statfs、inotify_add_watch、fchmod と fchown
  (fd のもの: `name=(null)` の PATH)。CWD は、いまの根から見たパス (chroot したあとならその中: Linux の d_path)
- 終わるとき (__audit_free): exit や exit_group の中なら、そのルールを見て記録を出す (success と exit はない)。待っている
  ところをシグナルで殺されたものは、Linux と同じく EINTR で出口を通るので `success=no exit=-4`

test/auditpath.c (root で) は子のパスのシステムコールと WATCH の記録をくらべて同じ (174 行)。test/auditdir.c (root で)
は DIR、ほかのパスのシステムコール、exit_group、殺されたときの記録をくらべて同じ (149 行)。test/auditexec.c (root で) は、
記録を出したあとに exec したスレッドの PROCTITLE が新しいプログラムのものになるのを確かめて同じ (24 行)。
test/auditexecat.c (root で) は exec の名前をくらべて同じ (111 行): #! のインタプリタと動的なプログラムの ld.so
(PT_INTERP) も PATH に足す (Linux の open_exec。ない ld.so は名前だけの UNKNOWN)、execveat の dirfd からの名前と
AT_EMPTY_PATH の `name=""`、EXECVE の引数のスクリプトの名前 (/dev/fd/N/NAME)。kmsg のかぎりがあるので、ところどころで
5 秒待つ。手本の Linux は AppArmor を入れると
AUDIT も入る (select)。のこり: xattr、mount、name_to_handle_at などの名前、
AUDIT_MAKE_EQUIV (EOPNOTSUPP)、AppArmor のラベルのルール (SUBJ_ROLE)、/proc/PID/task/TID/loginuid、TTY の入力の記録
(TTY_SET は覚えるだけ)、backlog (記録はすぐ出すので行列がない)。

### ファイアウォール (nftables)

いまの aios のネットワーク: 外 (eth0 の向こう) は virtio-net のフレームを smoltcp にわたし、中どうし (127.0.0.0/8、eth0 の
アドレス) はパケットを作らずに相手のソケットの行列へじかに入れる (inet.rs、unix.rs)。netlink は段階 0 で入れた (それまで
getifaddrs と if_nameindex も EAFNOSUPPORT でしくじっていた)。aibox は landlock でポートをしぼるだけで、名前空間に口 (veth)
はないので、転送と NAT はいまはいらない。ファイアウォールの仕事は、eth0 から入るものと出るもの。

Linux と同じ nftables にする (nft の道具がそのまま動き、Linux の決まりのファイルがそのまま使える)。段階:

- 段階 0 (できた): netlink (AF_NETLINK、kernel/src/netlink.rs) と NETLINK_ROUTE の口とアドレスの一覧 (RTM_GETLINK、
  RTM_GETADDR の dump と 1 つの RTM_GETLINK。道の RTM_GETROUTE はあとで: 下の「道の表」)。getifaddrs、if_nameindex、node の os.networkInterfaces() などが動く。
  ソケットのきまり (ポートは tgid から、bind、データグラムごとに受けて短ければ MSG_TRUNC、dump は中身と NLMSG_DONE の 2 つの
  データグラム、NLMSG_ERROR ともとのメッセージ、NETLINK_CAP_ACK、REQUEST のないものと短いものには答えない、root でなければ
  変える type は EPERM) は Linux 7.3.1 と同じ (test/netlink.c の 79 の答え)。口の番号は Linux と同じ lo 1、eth0 2 に
  そろえた (ioctl の SIOCGIFINDEX と /sys/class/net。前は eth0 が 1)。ioctl は名前で lo も聞ける。SIOCGIFCONF は eth0
  だけのまま (aios の ip、networkd、aios は、はじめのものを eth0 とみなす)。NETLINK_ROUTE と NETLINK_NETFILTER (段階 1)
  のほかの protocol は EPROTONOSUPPORT、口やアドレスを netlink で変えるのはまだ (EOPNOTSUPP。ioctl でできる)
- 段階 1 (できた): nfnetlink と nf_tables の表 (kernel/src/nftables.rs。Linux 7.3 の nfnetlink.c と nf_tables_api.c
  と同じ形と答え)。本物の nft (パッケージ nftables: nft 1.1.7、libnftnl 1.3.2、libmnl 1.0.5、jansson を静的に。
  /opt/c/bin/nft) がそのまま動く: `nft -f`、`nft list ruleset` (`-a`、`-j`)、add / insert / delete / flush。
  - batch: BEGIN (生成番号つきなら、ちがえば ERESTART) から END まで、いまの表を写したものに順に当て、みな通れば
    入れかえて生成番号を進める。しくじれば捨てて、しくじりを順に返す (ほかのものもみな見る)。変えるものは batch の
    中だけ、見るものは外だけ (どちらも外れれば EINVAL)。ぜんぶ CAP_NET_ADMIN
  - table (ip、ip6、inet。arp、bridge、netdev は手本の Linux に入れていないので EOPNOTSUPP。dormant、owner (持ち主の
    ソケットが閉じると消える。persist なら残る)、userdata)、chain (filter と route の型、フックと priority、policy、
    jump の先、use の数)、rule (末尾、先頭、position / position_id の前後、replace、handle と id で消す)、set と map
    (名前のないもの `__set%d` は使う決まりがなくなると消える、constant、interval、timeout、size、concat の長さ、
    verdict の map)、要素 (同じものは EEXIST か何もしない、interval の終わり、map の中身、消す、flush)
  - 番号 (handle): 表は全体で、鎖・決まり・集まりは表ごとに 1 から。しくじった batch でも進んだまま (Linux と同じ)
  - 式は immediate cmp payload meta bitwise byteorder lookup range counter log limit reject quota を読んで、Linux の
    dump と同じ形で返す (レジスタは 32 ビットの番号にしてから返す: NFT_REG32_00 は NFT_REG_1)。exthdr rt last は
    来たまま。ct などの手本の Linux に入れていないものは ENOENT
  - しくじりの答えは Linux と同じところで NLMSGERR_ATTR_OFFS (nft はそれで「^^^」の場所を決める)。ACK は NETLINK_EXT_ACK
    の形 (netlink.rs の ack)。dump は 3776 バイト (NLMSG_GOODSIZE) ずつ、set の要素の dump は Linux と同じく
    おしまいに要素のないメッセージと NLMSG_DONE を 1 つのデータグラムで
  - まだ: object (名前のついた counter や quota)、flowtable、set の要素ごとの式、dynset、nft monitor (組への知らせ)、
    NLM_F_ECHO、決まった要素を聞く get element
  - 確かめかた: `test/nftables.c` (root で。10 の case (段階 2 で jump の深さと reject のフックのたしかめを足した) の
    nft -f と list ruleset -a -j。出力がみな手本の Linux 7.3.1 と同じ: `LINUX_FILES="nft=NFT" test/linux-vm.sh rootexec latest test/bin/nftables /nft`)。手本の Linux の
    test/linux.config に NETFILTER、NF_TABLES (INET、IPV4、IPV6)、NFT_LOG (と NF_LOG_SYSLOG)、NFT_LIMIT、NFT_REJECT、
    NFT_QUOTA と IPV6 を入れた (sysdiff と netlink の答えは入れる前と同じ)
- 段階 2 (できた): 評価とフック。式を動かすところ (nftables.rs の VM) と、パケットが決まりをとおる道 (kernel/src/nfhook.rs)
  - VM: Linux の nft_do_chain と同じ: 20 の 32 ビットのレジスタ (判定は別)、決まりごとに式を順に (NFT_BREAK で次の
    決まり)、jump は 16 段まで (goto はもどらない)、return と鎖の終わりでもどり、基の鎖の終わりは policy。queue は
    受ける人がいないので drop (bypass なら accept)。式は immediate cmp payload (読む、書く: チェックサムも差分で直す)
    meta (len protocol priority mark iif oif iifname oifname iiftype oiftype skuid skgid nfproto l4proto pkttype cpu
    iifgroup oifgroup random time day hour sdif sdifname。mark priority pkttype は書ける) bitwise (and/xor、shift、
    and/or/xor) byteorder lookup (hash、rbtree の区間、pipapo (concat の区間)、catchall、判定の map、消える時刻)
    range counter log limit (ns の token bucket) reject quota last exthdr (TCP のオプション) rt (nexthop、tcpmss)
  - フックの順: ip と inet の表 (dormant でないもの) の基の鎖を priority の順、同じなら先に入れたもの (起こした表は
    後ろへ)。drop したらそこで終わり。どの表もなければパケットを作らない
  - たしかめ (nft_table_validate): 基の鎖からたどって 16 段より深い jump は EMLINK (基の鎖から届かない輪はよい)、
    reject は ip では input forward output だけ (inet は prerouting と ingress も)、rt は forward output postrouting、
    meta の pkttype を変えるのは prerouting、sdif は input と forward。commit でしくじれば、Linux と同じく batch を
    はじめからやりなおし、決まりと要素を足すたびにたしかめて、しくじったものがエラーを返す (番号 handle は 2 度目のぶんも
    進む)。段階 1 で commit のときに BEGIN に返していた ELOOP は、これで Linux と同じ EMLINK に
  - 道: eth0 から来たもの (net.rs の受け) は PRE_ROUTING (iif eth0) と、aios あて (自分のアドレス、ブロードキャスト、
    マルチキャスト。おかしな送り元・あて先は PRE_ROUTING のあとで捨てる) なら LOCAL_IN。頭のおかしいものと、ほかの
    あて先 (PACKET_OTHERHOST) は決まりの前に smoltcp が捨てる。eth0 へ出すものは LOCAL_OUT と POST_ROUTING: smoltcp が
    作る TCP と ICMP は出す前に、UDP は sendmsg のとき (Linux と同じく、出す側で落ちれば EPERM)。DHCP は出すものを
    通さず、受けるものは落ちても届ける (Linux の DHCP は AF_PACKET なので netfilter に関わらない)
  - 中どうし (lo。127.0.0.0/8 と eth0 のアドレス): aios はパケットを作らないので、Linux が lo に流すのと同じ形のものを
    作って LOCAL_OUT、POST_ROUTING (oif lo)、PRE_ROUTING、LOCAL_IN (iif lo。MAC は 0 の 14 バイト) に通す。mark と
    priority は受ける側にも残る。TCP は SYN (窓 65495、MSS・SACK・timestamp・window scale のオプション)、SYN-ACK、
    だれもいないときにカーネルが返す RST。どれかが落ちれば SYN をやりなおす (1、2、4 … 秒、127 秒で ETIMEDOUT)。
    つながったあとのデータも MSS ずつの segment (PSH ACK、timestamp つき) にして通し、受けた側の ACK も通す (`meta length`
    や payload の決まりも効く)。落ちた segment とそのあとのものは相手に届かず、送りなおしを待つ (200 ms から倍に、
    120 秒まで。15 回で ETIMEDOUT: Linux の tcp_retries2。待つあいだの SIOCOUTQ はその長さ、FIN はそのあと)。
    reject の RST が来ればつながりはこわれる (ECONNRESET)。UDP はデータグラムごと (だれもいないときの ICMP の
    port unreachable も)
  - reject: 判定は drop。返すもの (nf_send_reset の RST: id 0、DF、TTL 64、窓 0。nf_send_unreach → __icmp_send の
    ICMP: TOS は 0xc0 を足し、もとのものを 576 バイトまで) も決まりの道をとおる (自分あては lo の 4 つ、外へは eth0 の
    LOCAL_OUT と POST_ROUTING)。RST への RST、ICMP のエラーへのエラー、断片、ブロードキャスト、受けたもののチェックサムの
    ちがうものには返さない。外へ返す ICMP は相手ごとに 1 秒に 1 つ (はじめは 6 つまで)。届いた RST は ECONNREFUSED、
    ICMP は icmp_err_convert の errno (port は ECONNREFUSED、host と admin-prohibited は EHOSTUNREACH、net は
    ENETUNREACH)。UDP は connect したものと IP_RECVERR / IPV6_RECVERR だけ (致命でないものは RECVERR だけ)。smoltcp のソケットへの
    RST は smoltcp に受けさせ、ICMP は poll のあとで inet.rs が当てる
  - log: Linux の nf_log_syslog と同じ 1 行 (IN= OUT= MAC= (flags の macdecode なら MACSRC= MACDST= MACPROTO=) SRC= DST=
    LEN= TOS= PREC= TTL= ID= DF PROTO= …、ICMP のエラーは中のものを [] で) を kmsg に (dmesg で見える。シリアルの
    画面には出さない)
  - Linux よりよいところ: ファイアウォールが落としたものに当たったシステムコールは /proc/ai/why に「the firewall dropped
    the packet: nftables inet filter output handle 5」(policy なら policy drop) と残る (sendmsg の EPERM、connect の
    ECONNREFUSED など)
  - 受けるものの meta skuid / skgid: Linux の early demux (ip_rcv_finish_core: PRE_ROUTING のあと) と同じく、eth0 から
    来た自分あてのもの (PACKET_HOST、断片でないもの) の LOCAL_IN でだけ、TCP はつながり (SYN_SENT も) のソケット、
    UDP は connect して 4 つがみな合うソケットの持ち主 (inet::demux_owner)。PRE_ROUTING と lo から来たもの (dst がある
    ので early demux しない) と listen しているものには持ち主がない。`LINUX_FILES="nft=build/nft-static" test/ldiff.sh
    --root --net nftsk` (QEMU のホストのだれもいないポートへ connect して返る RST を、root と uid 4242 の子で) で手本の
    Linux 7.4-rc1 と 43 行同じ
  - まだ: exthdr の IPv4 オプションと書くもの、ingress、forward (転送しない)、外へつなぐ TCP の SYN のやりなおしの間は smoltcp の
    もの (counter の数が Linux とちがう)
  - 確かめかた: `test/nfteval.c` (root で。12 の case: 中どうしの TCP と UDP、eth0 のアドレス、外のだれもいないポート、
    QEMU を一回りして外から来る TCP と UDP (hostfwd: bin/run.sh の AIOS_FWD と test/linux-vm.sh の LINUX_NET)。答え
    (つながる、ECONNREFUSED、EHOSTUNREACH、時間切れ、届いた数、EPERM)、counter、log の行を、手本の Linux 7.3.1
    (test/linux.config に VIRTIO_NET と IP_PNP_DHCP を入れた) とくらべる: 50 のためしと counter と log の行が、みな
    同じ。netlink と sysdiff の手本の答えは、入れる前と同じ)。`test/nftables.c` にも jump の深さと reject の
    フックの case を足した
    あとで、つながったあとのデータの case を 2 つ足した (lo-data: 向きごとの counter と `meta length`、lo-retransmit:
    つながったあとに drop を入れて SIOCOUTQ を見て、消すと送りなおしで届く)。これも手本の Linux と 1 バイトもちがわない
- 段階 3 (できた): conntrack (kernel/src/conntrack.rs。Linux 7.3 の nf_conntrack_core.c、proto_tcp.c、proto_udp.c、
  proto_icmp.c、proto_generic.c、nf_conntrack_standalone.c と同じ答え) と nft の `ct` の式
  - 動くのは、ip か ip6 か inet の表に ct の式があるときだけ (Linux の nf_ct_netns_get: dormant の表でも)。フックは
    PRE_ROUTING と LOCAL_OUT の priority -200 (見て、なければ作る) と、LOCAL_IN と POST_ROUTING のいちばん後 (confirm:
    表に入れる)。そのあいだで落ちた新しいものは表に入らない。lo は出す側でついたつながりを受ける側もそのまま使う
  - つながりは向きごとの組 (送り元、あて先、protocol、ポートか ICMP の type・code・id) を 2 つ持つ。ctinfo は Linux と同じ
    (答えの向きは ESTABLISHED、元の向きは答えを見たら ESTABLISHED、それまで NEW)。`ct state` は invalid 1、
    established 2、related 4、new 8、untracked 64
  - TCP: tcp_conntracks の表 (2 つの向き × 6 つのフラグの組 × 10 の状態)、sIG (見なかったことに) と、前に見なかった
    SYN への SYN-ACK でそろえなおすこと、TIME_WAIT からの開きなおし (消してもう一度)、同時に開く (SYN_SENT2)、
    RST のたしかめ、RFC 5961 の challenge ACK、tcp_in_window (窓、window scale、SACK、外れは INVALID か IGNORE)、
    tcp_loose (途中から拾う)、時間切れの表 (ESTABLISHED 5 日、TIME_WAIT 120 秒 …、retrans と unacknowledged)、答えが
    RST だけのものは消す、ASSURED。頭のたしかめ (長さ、PRE_ROUTING のチェックサム、フラグの組)
  - UDP: 答えを見るまで 30 秒、答えを見てから 2 秒より後のパケットで 120 秒にのばして ASSURED。ICMP: echo などの問い
    だけがつながりになり (30 秒)、エラーは中の組から見つけたつながりの RELATED (外のあて先が合うものだけ)。ほかは
    generic (600 秒)
  - reject の返すもの (RST と ICMP) は、もとのつながりを持つ (nf_ct_attach: related)。RST で reject した TCP の
    つながりは CLOSE に (nf_ct_set_closing、10 秒)
  - `ct` の式: state direction status mark expiration (ms) l3proto protocol saddr daddr (ip saddr / daddr) proto-src
    proto-dst packets bytes avgpkt (使うと数えはじめる: nf_ct_set_acct) id。`ct mark set`、`notrack` (raw の priority
    で)。手本の Linux にない secmark label zone event は EOPNOTSUPP。dump は Linux と同じ形
  - 中どうし (lo) の TCP: つなぐときの SYN、SYN-ACK に、3 つ目の ACK と閉じるときの FIN、ACK、RST (Linux と同じ
    timestamp つきの 52 バイト) も、lo の決まりと conntrack に通す (落とされても止めない)。データの segment も通すので
    (ファイアウォールが入る前につないだものは途中から拾う)、conntrack の seq もデータの長さだけ進む
    (ESTABLISHED → FIN_WAIT … → TIME_WAIT)。ESTABLISHED で FIN を受けた側の ACK は、Linux の tcp_fin と同じく
    おくらせ (pingpong の delayed ACK: lo では 40 ms)、そのあいだに自分も閉じれば FIN が ACK を運ぶ (前はすぐ ACK を
    出していたので、すぐ閉じる 2 つのソケットで segment が 1 つ多かった)
  - /proc/net/nf_conntrack (root だけ。Linux と同じ行: ipv4 2 tcp 6 残りの秒 状態 組 [UNREPLIED] 組 [ASSURED] mark use)、
    /proc/sys/net/netfilter/nf_conntrack_{count,max,buckets,acct,checksum,tcp_loose,tcp_be_liberal,tcp_max_retrans,
    tcp_ignore_invalid_rst,tcp_timeout_*,udp_timeout,udp_timeout_stream,icmp_timeout,generic_timeout} と
    /proc/sys/net/nf_conntrack_max。max は RAM から Linux と同じ式 (16 KiB ごとに 1 つ、1 GiB より多ければ 65536)
  - 確かめかた: test/nfteval.c に 5 つの case (ct-state: よくある `ct state established,related accept` と policy drop、
    ct-keys、ct-notrack、ct-related、ct-list: /proc/net/nf_conntrack をならべたもの)。手本の Linux (test/linux.config に
    NF_CONNTRACK、NF_CONNTRACK_MARK、NF_CONNTRACK_PROCFS、NFT_CT) と 1 バイトもちがわない。外 (10.0.2.2) とのつながりの
    状態は、smoltcp と Linux の TCP のちがい (FIN の出しかたなど) がでるので数だけ
  - ctnetlink (Linux の nf_conntrack_netlink.c、NETLINK_NETFILTER の subsys 1: kernel/src/ctnetlink.rs) と conntrack の
    道具 (pkg/c/conntrack-tools: conntrack だけを静的に。中で libnetfilter_conntrack、libnfnetlink、libmnl): IPCTNL_MSG_CT_GET
    の dump (conntrack -L。nfgenmsg の家族のものだけ、AF_UNSPEC はみな。libmnl の 4096 の入れ物に入るように分ける) と
    1 つ (-G: 組で引く。use は 2、なければ ENOENT)、CT_DELETE (組で 1 つ、組がなければ家族のものみな: -D と -F)、
    GET_STATS (-C の数といちばん多いとき) と GET_STATS_CPU (-S: Linux と同じ 10 の数。aios が数えるのは invalid だけ、
    ほかはハッシュ表の作りの数で 0)。答えのつながりは CT_NEW (組 2 つ、status、のこり時間、TCP の状態と窓の倍率、
    数 (acct のとき)、mark、id、use)。手本の Linux に NF_CT_NETLINK と NF_CONNTRACK_EVENTS を足した。
    `LINUX_FILES="conntrack=build/conntrack-static nft=build/nft-static" test/ldiff.sh --root ctnl` (中どうしの TCP と
    UDP で -L・-o extended・-p・-f ipv6・--state・-C・-S・-G・-D・-F) で手本の Linux 7.4-rc1 と 71 行同じ
  - ctnetlink の知らせ (ctnetlink_conntrack_event: conntrack -E) と CT_NEW: つながりは知らせることをためておき
    (nf_conntrack_event_cache)、LOCAL_IN と POST_ROUTING の confirm で知らせる。表に入れると NEW (TCP は状態も)、答えを
    見た (REPLY)・ASSURED・TCP の状態が変わった (PROTOINFO)・nft の ct mark set で mark が変わった (MARK) は UPDATE、
    消すと DESTROY (時間切れ、TCP のやりなおし、RST、道具の -D と -F)。組は NFNLGRP_CONNTRACK_NEW / UPDATE / DESTROY
    (NETLINK_NETFILTER の組は 9 まで)、属性は Linux と同じえらびかた (DESTROY は数と TCP の状態、ほかは PROTOINFO の
    ときだけ状態、MARK か 0 でない mark)。道具がしたもの (CT_NEW で作る -I・変える -U、消す) は頭の portid がそのソケット
    (conntrack -E の [USERSPACE] portid=)。CT_NEW はなければ NLM_F_CREATE で作り (組 2 つとのこり時間がいる。status は
    変えられるビットだけ、TCP の状態、mark)、あれば NLM_F_EXCL なら EEXIST、でなければ変える (EXPECTED・CONFIRMED・
    DYING を変えるか SEEN_REPLY・ASSURED をはずすなら EBUSY)。`LINUX_FILES="conntrack=build/conntrack-static
    nft=build/nft-static" test/ldiff.sh --root ctev` (-E を動かしたまま中どうしの TCP をつないで閉じ、UDP、-I・-U・-D、
    -F の DESTROY は並べて。portid は *) で手本の Linux 7.4-rc1 と 48 行同じ
  - まだ: カーネルでしぼる CTA_FILTER (しぼるのは conntrack の道具もする) と 7.4 の CTA_FILTER_ZONE、helper (ftp など)、
    expectation (IPCTNL_MSG_EXP_*)、zone、label、ct count (connlimit)、NAT
- IPv6 (段階 2b、IPv6 の段階 1 のあと): aios の中の ::1 の TCP と UDP も、IPv4 と同じく lo の 4 つのフックに通す。
  パケットは Linux が lo に流すのと同じ IPv6 の頭 (traffic class、flow label、hop limit 64。MAC の型は 86dd)
  - ip6 と inet の表が見る (ip の表は IPv6 を、ip6 の表は IPv4 を見ない。::ffff:127.0.0.1 へのものは IPv4 のパケット)。
    `meta nfproto` は ipv6、`rt ip6 nexthop` はあて先、`rt tcpmss` は 60 を引く。L4 は拡張ヘッダー (hop-by-hop、
    routing、destination、AH、fragment) をとばして見つける
  - SYN は窓 65476 (SYN-ACK は 65464) と MSS 65476 のオプション (Linux の ::1 と同じ 80 バイト)
  - reject: nf_send_reset6 の RST (traffic class 0、flow label 0、hop limit 64) と nf_send_unreach6 の ICMPv6 の
    到達不能 (type 1、もとのものを 1232 バイトまで)。icmpx は IPv6 の code (no-route 0、port 4、host 3、admin 1)。
    マルチキャストのあて先、RST、ICMPv6 のエラーには返さない。受けた側は icmpv6_err_convert の errno (no-route は
    ENETUNREACH、admin と policy は EACCES (致命)、addr と beyond-scope は EHOSTUNREACH、port は ECONNREFUSED
    (致命))。つなぐ TCP は致命のもので終わり (EACCES など)、UDP は connect したものに致命のものだけ。だれもいない UDP
    へのカーネルの port unreachable も決まりの道を通る
  - log: nf_log_ip6_packet と同じ行 (SRC= DST= は 4 けたの 16 進を 8 つ、LEN= TC= HOPLIMIT= FLOWLBL= PROTO= …)
  - eth0 の IPv6 のフレーム (段階 2d、IPv6 の段階 2c のあと): 受けたものは PRE_ROUTING と、自分の番地か受ける
    マルチキャスト (ff02::1、自分の番地の solicited-node) あてなら LOCAL_IN (ip6_rcv_core のたしかめのあと。RA、NS、NA
    も決まりを通る: Linux と同じく、近所さがしの ICMPv6 を通さない policy drop では IPv6 がつながらない。通ったものだけを
    addrconf と近くの番地の表が読む)。smoltcp が出すもの (TCP、ICMPv6、近所さがし、addrconf の RS) は LOCAL_OUT と
    POST_ROUTING。UDP と raw の ICMPv6 は送るときに通して、落ちたら EPERM (ip6_local_out)。自分の番地へのもの
    (raw の ping6 など) は lo の 4 つ
  - eth0 の reject: RST と ICMPv6 は eth0 の向こうへ (LOCAL_OUT と POST_ROUTING を通して)。受けたもののチェックサムを
    確かめ、ICMPv6 は自分あて (PACKET_HOST) のものにだけ、相手ごとに 1 秒に 1 つ (はじめは 6 つまで:
    icmpv6_xrlim_allow)。自分が出したものを返す ICMPv6 の送り元は自分の番地 (icmp6_send)。返したものは raw の
    ソケットと、TCP と UDP のソケット (ICMPv6 のエラー) に届く
  - つなぐ途中の TCP を ICMPv6 のエラーでやめるときは、smoltcp の abort (RST を送る) ではなく close で (Linux の
    tcp_done は何も送らない)
  - /proc/ai/fw の落としたものの輪も IPv6 の番地とポート、icmpv6 の type と code を見せる
  - IPv6 の conntrack (段階 2e: nf_conntrack_ipv6 と nf_conntrack_proto_icmpv6): 組の番地は IPv6 のもの (拡張ヘッダーを
    とばして。断片はまとめないので見ない)、TCP と UDP は IPv4 と同じ状態表 (チェックサムは擬似ヘッダーの IPv6)、
    ICMPv6 は echo と node information の問いがつながり (30 秒: nf_conntrack_icmpv6_timeout)、エラー (type < 128) は
    中のパケットのつながりの related (外のあて先が合うもの)、近所さがしと MLD (130〜136、143) は untracked。ct の式の
    l3proto、original / reply の ip6 saddr / daddr (NFT_CT_SRC_IP6 と DST_IP6。IPv4 のつながりでは NFT_BREAK)、
    /proc/net/nf_conntrack の ipv6 の行 (ipv6 10、番地は %pI6 の形)、/proc/ai/fw のつながり
  - 確かめかた (conntrack): test/nfteval6.c の ct-state6 (lo の TCP と UDP、ICMPv6 の port unreachable の related、
    conntrack の行)、ct-keys6、eth-ct (fec0::2 への ping6 の答えが established、近所さがしを通す policy drop)。
    `--root --net nfteval6 /nft net` で手本の Linux 7.4-rc1 と 344 行、ネットなしで 210 行同じ
  - 確かめかた (eth0): `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net nfteval6 /nft net` (7 つの case:
    fec0::2 と fe80::2 への ping6 と counter、受けと出しの drop、出しの reject (icmpv6、tcp reset、UDP)、受けの reject
    (外へ返す ICMPv6 を output で数える)、近所さがしを通す policy drop、eth0 の log)。手本の Linux 7.4-rc1 と 289 行
    同じ。QEMU は TCP に fe80::2 から ICMPv6 の no route を返すが、Linux はそれが connect のあいだに着くと待ちつづける
    (時間しだい) ので、TCP は落とすか RST で断るものだけ
  - 確かめかた: `test/nfteval6.c` (root で。11 の case: accept と counter、input の drop と reject (tcp reset、icmpv6 の
    admin-prohibited・addr-unreachable・no-route、icmpx)、output の drop と reject、ip だけ・ip6 だけの表 (::1、
    127.0.0.1、::ffff:127.0.0.1 へ)、inet の policy drop と nfproto、log)。
    `LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root nfteval6 /nft` で手本の Linux 7.4-rc1 と 171 行同じ。
    IPv4 の nfteval (中どうしだけ: `--root --net nfteval /nft 0 0 0` で 370 行) と nftables (457 行) も同じまま。
    nfteval と nftables も、aios では nft が /opt/c/bin/nft にあればそれを使うので、ldiff に同じ引数で渡せる
- AI が見る口 (aios だけ): /proc/ai/fw と aish-sys の `fw` ツール。root と wheel の人だけ
  - 基の鎖ごとに通った数と policy まで来た数、決まりごとに当たった数 (counter がなくても) とさいごに当たってからの時間と
    式 (nft --debug=netlink と同じ形: `[ payload load 2b @ transport header + 2 => reg 1 ] [ cmp eq reg 1 0x00001600 ]`)、
    集まりの要素の数
  - 落としたものの輪 (新しい順に 64: いつ、フック、口、proto、送り元とあて先、TCP のフラグ、長さ、どの決まり (表、鎖、
    handle か policy)、reject、出したソケットの uid)。Linux は log の決まりや `nft monitor trace` を入れないと見えない
  - conntrack の数と状態ごとの数、つながり (64 まで)
  - trace: `/proc/ai/ctl` に `fw trace in eth0 tcp 10.0.2.2:40000 10.0.2.15:22 syn` (in / out、eth0 / lo、tcp / udp /
    icmp、フラグ) で、パケットを流さずに、いまの決まり (写したもの) にとおして、鎖と決まりごとに「どの式で外れたか、
    どの判定か」と答え (/proc/ai/fw の trace の行)。counter も limit も conntrack も変えない。つながらない・届かない
    わけを、AI がパケットを送らずに探せる
- そのあと: NAT と転送 (名前空間に口を作るとき)、IPv6 の conntrack と eth0 の IPv6 のフレーム

Linux とのくらべかた: 手本の Linux (test/linux.config) に nf_tables と virtio-net を入れ、同じ nft の決まりで、同じ相手
(QEMU のユーザーネットワークの 10.0.2.2) へのつなぎと受けの答え (つながる、ECONNREFUSED、時間切れ)、`nft -j list ruleset`、
counter の数をくらべる。nf_tables の大きさは、Linux 7.3.1 で nf_tables_api.c が 1 万 2 千行、netlink (af_netlink.c と
nfnetlink.c) が 3 千 8 百行、conntrack の核と TCP が 4 千 5 百行ほど。

Linux よりよくできそうなところ: (1) 止めたわけが見える: ファイアウォールで捨てたら /proc/ai/why に、どの table、chain、
rule (handle) かを書く (connect が時間切れになったプロセスにも)。Linux は黙って捨てる (log や `nft monitor trace` を自分で
入れる)。(2) 中どうし (lo) も同じ決まりで、パケットを作らない aios でも効く。(3) アプリごとの決まりは、いまでも
AppArmor の network_v9 の af_inet (ip と port。Linux の本体は効かせない: apparmor-inet) と landlock (TCP の bind と
connect のポート) でかけられる。nftables は、システムぜんたいの決まり (外から来るつなぎなど)。

決めたこと (syui、2026-11-01): nft と同じ API にする (aios だけの小さな決まりは作らない)。conntrack (段階 3) も作る。
外 (eth0) だけでなく、中どうし (lo) にもかける。

### 道の表 (NETLINK_ROUTE の RTM_GETROUTE、ip route get)

Firefox が「Network is offline」(services.settings の NetworkOfflineError) と言っていたわけ: Firefox の NetlinkService
(netwerk/system/netlink) は、AF_PACKET の RTM_GETLINK・RTM_GETADDR・RTM_GETROUTE の dump のあと、ROUTE_CHECK の番地への
道を 1 つの RTM_GETROUTE で聞き、答えが unicast で scope universe で RTA_OIF があるときだけ「つながっている」とする。
aios には RTM_GETROUTE がなく (EOPNOTSUPP)、AF_PACKET の RTM_GETADDR も空だったので、ページは読めるのに link down だった。

- 道は口のアドレスとゲートウェイから作る (kernel/src/netlink.rs の routes): Linux の fib_add_ifaddr と同じく、アドレス
  ごとに local の /32、broadcast、網の道 (lo は local の 127.0.0.0/8、eth0 は main の 10.0.2.0/24 proto kernel scope
  link src)、網の broadcast。DHCP のゲートウェイは ip=dhcp の ipconfig と同じ既定の道 (main、proto boot、scope
  universe、prefsrc なし)。IP_MULTIPLE_TABLES のない Linux と同じく local (255) と main (254) は 1 つの trie: dump は
  main を番地の順に、そのあと local (葉の中は長い prefix、同じなら表の番号の大きいもの)
- dump (inet_dump_fib): 中身と NLMSG_DONE の 2 つのデータグラム。RTM_F_PREFIX は空。strict (NETLINK_GET_STRICT_CHK:
  iproute2 の ip) なら ip_valid_fib_dump_req と同じたしかめ (頭の dst_len・src_len・tos・scope は 0、flags は
  CLONED と PREFIX だけ、属性は RTA_TABLE と RTA_OIF だけ。しくじりは DONE の errno) と選びかた (表、protocol、type、
  口。表は 255 のほかはみな main。CLONED は例外だけなので空)。strict ならいつも NLM_F_DUMP_FILTERED、選んだら DONE にも
- 1 つの道 (inet_rtm_getroute、ip route get): ip_route_output_key_hash_rcu と同じ順で、RTA_SRC (multicast や
  255.255.255.255 は EINVAL、自分のでなければ ENETUNREACH)、RTA_OIF (ない口は ENODEV。表で見つからなくても同じ網と
  みなす)、宛先なし (127.0.0.1 の local)、いちばん長い prefix、local は lo から (prefsrc か宛先そのもの)、ほかは
  prefsrc か inet_select_addr。__mkroute_output の 127.x を lo のほかから送るのは EINVAL、0.x.x.x は EINVAL、
  255.255.255.255 は broadcast。答えは rt_fill_info: table 254、scope universe、protocol 0、RTM_F_CLONED と RTCF_LOCAL・
  RTCF_BROADCAST (上の 16 ビット)、RTA_TABLE、DST、SRC、OIF、PREFSRC (src とちがえば)、GATEWAY、MARK、UID (呼んだ人)、
  CACHEINFO。RTM_F_FIB_MATCH は当たった道を fib_dump_info で (table は 254、type は出ていく道の type)。strict は
  inet_rtm_valid_getroute_req (長さは 0 か 32、table・protocol・scope・type は 0、属性は IIF OIF SRC DST IP_PROTO
  SPORT DPORT MARK UID だけ)。入ってくる道 (RTA_IIF) はまだ (EOPNOTSUPP)
- 家族: その家族の口がなければ PF_UNSPEC の口 (rtnl_get_link の fallback)。RTM_GETADDR は AF_INET が v4、AF_INET6
  が v6、ほかは rtnl_dump_all (v4 のあとに v6: 下の「IPv6」)。RTM_GETROUTE の dump は AF_INET6 が v6 の道 (lo の
  local ::1)、ほかは v4 の道。RTM_GETLINK は PF_BRIDGE (ブリッジがないので空) のほかはみな口の一覧。1 つの
  RTM_GETROUTE は AF_INET と AF_INET6 (ほかは EOPNOTSUPP)
- ついでに SIOCGIFNAME (番号から名前: glibc と musl の if_indextoname)。前は ENOTTY だった
- 近くの番地の表 (RTM_GETNEIGH: ip neigh、Firefox の network ID): ARP は smoltcp がする (その表は外から見えない) ので、
  eth0 を通る ARP のフレームから Linux と同じ表を作る (net.rs の受けと出しで netlink::arp_in / arp_out)。smoltcp が問い
  合わせを出したら INCOMPLETE (probes は ucast_probes の 3 から。知っていたものは PROBE)、自分の MAC あての答えで
  REACHABLE、自分への問い合わせで STALE (なければ作る)、ほかは表にあるものだけ STALE。時間で (net::poll から 100 ミリ秒
  ごとと、表を見るとき) REACHABLE は 30 秒で STALE (Linux は 15〜45 秒のどれか)、INCOMPLETE と PROBE は 3 秒で FAILED。
  状態か MAC が変われば RTM_NEWNEIGH を RTMGRP_NEIGH に。DELAY はない (aios は使うたびの確かめの問い合わせを出さず、
  smoltcp が自分の表の 60 秒ごとに問い合わせなおす)。dump は中身と DONE が 1 つのデータグラム (道とちがい
  RTNL_FLAG_DUMP_SPLIT_NLM_DONE がない)、家族は 0 と AF_INET だけ、strict と NDA_IFINDEX。get は neigh_valid_get_req
  のとおり (口がいる、属性は NDA_DST だけ、AF_INET のほかは EAFNOSUPPORT、NTF_PROXY は ENOENT)
- 道を変える (RTM_NEWROUTE / RTM_DELROUTE: ip route add / replace / del): rtm_to_fib_config と fib_create_info と
  fib_table_insert / delete のたしかめの順 (ECN、type、prefix のはみ出しは EINVAL、ゲートウェイが eth0 の網になければ
  ENETUNREACH、broadcast なら EINVAL、あれば NLM_F_EXCL で EEXIST、なくて NLM_F_CREATE がなければ ENOENT、消すものが
  なければ ESRCH)。aios が持てるのは main の表の、eth0 のゲートウェイを通る unicast の道 (smoltcp の道の表に入れる:
  net::set_routes、16 まで) と既定の道だけで、口だけの道、ほかの type や表、metric、prefsrc、同じ宛先の 2 つめ
  (NLM_F_APPEND)、アドレスから作った道を消すのは EOPNOTSUPP (aios のできないこと)
- 知らせ (rtnl_notify): netlink で道を変えたら RTM_NEWROUTE (NLM_F_EXCL|NLM_F_CREATE、replace は NLM_F_REPLACE) か
  RTM_DELROUTE を、送ったソケットのポートと seq で RTMGRP_IPV4_ROUTE に。ioctl (SIOCADDRT / SIOCDELRT / SIOCSIFADDR /
  SIOCSIFNETMASK) と DHCP で変わったら、前とくらべて RTM_DELADDR、RTM_DELROUTE、RTM_NEWADDR (RTMGRP_IPV4_IFADDR)、
  RTM_NEWROUTE をポート 0 で (netlink::changed)。組あての受けの nl_groups は組のビット
- 番地を変える (RTM_NEWADDR / RTM_DELADDR の AF_INET: ip addr add / replace / del): inet_rtm_newaddr と
  inet_rtm_deladdr のたしかめの順 (prefix が 32 より長い、IFA_LOCAL がない、valid が 0 か preferred > valid は EINVAL、
  口がなければ ENODEV、同じ網・長さ・番地があれば NLM_F_EXCL か REPLACE なしで EEXIST、消すものがなければ
  EADDRNOTAVAIL)。eth0 の番地は lease (DHCP か SIOCSIFADDR) と netlink で足したもの (net::Addr4) で、Linux の
  ifa_list の順 (primary のあとに secondary)。先にある番地と同じ網・長さのものは IFA_F_SECONDARY で、道は local
  (prefsrc は primary) と broadcast だけ。primary は fib_add_ifaddr の local、broadcast (brd があれば)、網、網の
  broadcast (IFA_F_NOPREFIXROUTE なら網の道なし)。replace は protocol と lifetime (有限なら PERMANENT がとれる) を
  変える。lifetime は check_lifetime と同じく、preferred が切れたら DEPRECATED、valid が切れたら消す。消すのは
  promote_secondaries 0 の Linux と同じく、primary なら同じ網の secondary もみな (fib_del_ifaddr の網、broadcast、
  local の順で、ほかの番地がまだ使う道はのこす)。lease を消すと DHCP とゲートウェイもやめ、eth0 の番地がなくなれば
  ip route add の道もだまって消える (fib_disable_ip)。送り元は道の prefsrc (secondary の番地へも primary から)。
  smoltcp にも番地を入れる (8 つまで: 127.0.0.1 と IPv6 の場所をのこす)。lo の番地、peer の番地 (point-to-point)、
  lease の lifetime を変えるのは EOPNOTSUPP (aios のできないこと)
  - 知らせ: RTM_NEWADDR (送ったソケットのポートと seq) のあとに足した道 (ポート 0、NLM_F_EXCL|NLM_F_CREATE)。消すと
    RTM_DELADDR のあとに消えた道
  - 確かめかた: `test/ldiff.sh --root --net rtnladdr` (10.0.2.50/24 (secondary) と 192.168.50.1/24 brd label eth0:1 を
    足し、dump、ip route get、送り元、自分の番地への TCP、EEXIST と replace、まちがいの errno、消す)。手本の Linux
    7.4-rc1 と 54 行同じ。ctests にも (root で)
- 確かめかた (つづき): `test/ldiff.sh --root --net rtnl` (10.0.2.3 にはじめて送ったときの ARP と知らせ、dump と get の
  しくじり、ioctl と netlink で既定の道と 192.168.7.0/24 を消して足す知らせ、しくじりの errno。おわりに既定の道を
  もどす)。Linux 7.4-rc1 と 195 行同じ。10.0.2.3 にもう問い合わせた VM では、はじめの知らせがちがって見える
- リンクの答え (rtnl_fill_ifinfo): Linux 7.4 の属性の並びと、lo と virtio-net の値 (NETNS_IMMUTABLE、ALLMULTI、GSO・GRO・
  TSO の大きさ、MAX_PACING_OFFLOAD_HORIZON と 7.4 の PACING_OFFLOAD、CARRIER の数、HEADROOM (virtio-net の hdr の
  12) と TAILROOM、PROTO_DOWN、XDP、PERM_ADDRESS、QDISC (noqueue と pfifo_fast)、AF_SPEC (IPv4 の conf と、IPv6 の
  flags・cacheinfo・conf・統計・token・addr_gen_mode)、MAP、PARENT_DEV_NAME (virtioN: Linux と同じく DTB の順に装置の
  あるものだけ数える virtio::linux_index) と BUS_NAME、中身のない DEVLINK_PORT と DPLL_PIN)。IPv6 の flags は
  IF_READY、IF_RS_SENT、RS のあとに RA を受けたら IF_RA_RCVD (addrconf::if_flags)
- マルチキャストの番地の一覧 (RTM_GETMULTICAST: ip maddr): AF_INET (in_dev_dump_ifmcaddr: どの口も 224.0.0.1)、AF_INET6
  (inet6_dump_ifmcaddr: 口の組 (addrconf::mc_list: ff01::1 と ff02::1、eth0 の番地ごとの solicited-node、ソケットが
  入れたもの) を新しいものから、users は入っているものの数、ff05:: の組は scope が RT_SCOPE_SITE)、7.4 の PF_PACKET
  (dev_mc_dump: eth0 の 33:33:00:00:00:01、01:00:5e:00:00:01、そのあとの IPv6 の組 (ff01:: はのぞく) の MAC を入れた
  順に。IFA_FLAGS の IFA_F_GLOBAL は 0)。どれも中身と DONE が 1 つのデータグラム、ヘッダーの prefixlen・flags・scope は
  0 (PF_PACKET はいつも、ほかは strict のとき見る)、index があればその口だけ (NLM_F_DUMP_FILTERED)。aios は IGMP を
  しないが、入っている組は Linux と同じ。IPv6 の組ができる・なくなると RTNLGRP_IPV6_MCADDR (38) に RTM_NEWMULTICAST /
  RTM_DELMULTICAST (inet6_ifmcaddr_notify: scope はいつも universe)。RTNLGRP_MAX は 7.4 の 39
- 確かめかた: `test/ldiff.sh --net rtnllink` (lo と eth0 のリンクの属性をみな、値も (統計と時刻は長さだけ、virtioN の
  番号と IF_RA_RCVD は見ない)、3 つの家族のマルチキャストと AF_UNSPEC の EOPNOTSUPP)。Linux 7.4-rc1 と 100 行同じ。
  ctests にも
- 確かめかた: `test/ldiff.sh --net route` (手本の Linux は ip=dhcp の virtio-net で、aios の VM と同じ 10.0.2.15/24 と
  ゲートウェイ 10.0.2.2。IPv6 のものは出さない)。dump (家族、strict の表えらび)、1 つの道 (19 の宛先と元と oif、
  fibmatch、strict のしくじり)、Firefox と同じ問いあわせで link up。Linux 7.4-rc1 と 232 行同じ。ldiff に --net を足した

### IPv6 (AF_INET6: ::1 と v4 の番地を写したもの、eth0 の IPv6)

多くのプログラムが IPv6 を先にためす (`::` や `::1` で待つ、名前の AAAA)。aios は AF_INET6 がなく EAFNOSUPPORT だった
(test/features.c で見つけた)。段階 1 は aios の中 (ループバック) と、IPv4 とのつなぎ。

- Linux と同じく 1 つのソケットに v4 の欄 (rcv_saddr、saddr、daddr) と v6 の欄 (rcv6、saddr6、daddr6: sk_v6_rcv_saddr
  など) がある (kernel/src/inet.rs)。IPv4 とのやりとり (`::ffff:a.b.c.d` へ、`::` で待つものへの IPv4) は v4 の欄で
  いつもの道を通り、名前だけ写した番地 (sockaddr_in6) で見せる。IPv6 だけのもの (v6) は v4 の欄が LOOPBACK4_IPV6
  (127.0.0.6) で、v6only なので IPv4 からは見えない。ポートの表は v4 と v6 で 1 つ
- socket(AF_INET6): SOCK_STREAM (TCP) と SOCK_DGRAM (UDP)、SOCK_RAW の IPPROTO_ICMPV6 (段階 2c、root)。ほかの raw は
  EPROTONOSUPPORT、ping ソケット (SOCK_DGRAM の ICMPv6) は ping_group_range (1 0) で EACCES。socketpair は EOPNOTSUPP
- bind (__inet6_bind): 24 バイトから、写した番地は v6only なら EINVAL、IPv6 の番地に bind すると v6only になる、
  fe80:: は口がなければ EINVAL、自分のもの (::1) でなければ EADDRNOTAVAIL、TCP に multicast は EINVAL。ぶつかりは
  inet_rcv_saddr_equal (ipv6_rcv_saddr_equal: `::` は v6only の写した番地でなければ重なる)
- TCP の connect (tcp_v6_connect): `::` は ::1、写した番地は IPv4 の connect (v6only なら ENETUNREACH)、写した番地に
  bind したものから IPv6 へは EAFNOSUPPORT、::1 のほかの IPv6 は ENETUNREACH。listen しているものは inet6 のもの
  (AF_INET6 だけ、その番地か `::`)、IPv4 のさがしかたは v6only をとばし AF_INET を先に。MSS は IPv6 のループバックの
  65476 (つないだ側は窓の半分の 32732)。子は AF_INET6 と IPv6 の設定を引きつぐ
- UDP (udpv6_sendmsg、__ip6_datagram_connect): sockaddr_in6、sockaddr_in (v6only なら ENETUNREACH / EAFNOSUPPORT)、
  AF_UNSPEC。受けた名前は sockaddr_in6 (IPv4 のものは写した番地)、IPV6_PKTINFO (in6_pktinfo)、IPV6_HOPLIMIT、
  IPV6_TCLASS。だれもいない ::1 へは、connect したものの次の送りが ECONNREFUSED
- SOL_IPV6: IPV6_V6ONLY (bind のあとは EINVAL)、UNICAST_HOPS (-1 は 64)、MULTICAST_HOPS (TCP は ENOPROTOOPT)、
  MULTICAST_LOOP、TCLASS (TCP は ECN を変えない)、RECVPKTINFO、RECVHOPLIMIT、RECVTCLASS、MTU_DISCOVER、RECVERR、
  FREEBIND。SOL_IP は IPv4 のもの。ほかの level は ENOPROTOOPT。SO_DOMAIN は 10
- /proc/net/tcp6、udp6 (番地は 32 ビットずつ)、sockstat6、if_inet6 (lo の ::1)。/proc/net/tcp と udp は AF_INET だけで、
  Linux と同じく 1 行を 149 と 127 文字に空白でそろえる (前はそろえていなかった)
- netlink: lo の ::1/128 (scope host、IFA_F_PERMANENT、IFA_PROTO 1)。RTM_GETADDR は AF_INET が v4、AF_INET6 が v6 (中身と
  DONE が 1 つのデータグラム)、ほかは両方。1 つの RTM_GETADDR (AF_INET6)。getifaddrs に lo の inet6 ::1 が出る。
  RTM_GETNEIGH の AF_INET6 は空の表 (ENOENT)。AppArmor は inet6 の決まりで見る
- IPv6 の道 (段階 2a、rt6_fill_node と inet6_rtm_getroute): lo の local ::1 (IPV6_MULTIPLE_TABLES のない Linux と同じく
  表 254、proto kernel、metric 0、RTA_PREF 0)。dump は中身と DONE が別のデータグラム (strict なら NLM_F_DUMP_FILTERED)、
  1 つの道は ::1 なら RTA_PREFSRC ::1 つき、ほかは ENETUNREACH
- ファイアウォール (段階 2b): ::1 の TCP と UDP も lo の 4 つのフックに通す (上の「ファイアウォール (nftables)」の
  IPv6)。ip6 と inet の決まり、reject の RST と ICMPv6、log が Linux と同じ
- eth0 の IPv6 (段階 2c、kernel/src/addrconf.rs: Linux の addrconf.c と ndisc.c の RA のところ)。smoltcp の proto-ipv6
  を入れ、近所さがし (NS と NA) と echo の答えは smoltcp が、ほかはここで:
  - link-local は起こしたときに fe80::/64 + MAC からの EUI-64 (addr_gen_mode 0。IFA_F_PERMANENT、IFA_PROTO 3)。道は
    fe80::/64 (proto kernel、metric 256) と ff00::/8 (RTN_MULTICAST)
  - RS を ff02::2 へ (SLLA つき。RA が来るまで 4 秒から倍に)。RA (link-local から、hop limit 255) を読む: cur hop limit は
    hop_limit と既定の道の RTAX_HOPLIMIT、router lifetime は既定の道 (proto ra、metric 1024、expires)、MTU、prefix
    (L はその道 (proto kernel、metric 256、expires)、A で /64 なら SLAAC の番地: prefix + EUI-64、IFA_F_MANAGETEMPADDR、
    IFA_PROTO 2、preferred と valid の lifetime。切れたら消す)、SLLA は近くの番地の表へ (ルーター)。QEMU の
    ユーザーネットワークでは fec0::5054:ff:fe12:3456/64 (fec0::/10 は site-local: scope 200、if_inet6 の 40)
  - DAD (重複アドレス検出: addrconf_dad_start / addrconf_dad_work / addrconf_dad_completed): 新しい番地 (link-local、
    SLAAC、nodad でない ip -6 addr add) は IFA_F_TENTATIVE で、0〜1 秒 (rtr_solicit_delay) 待って NS を 1 つ
    (dad_transmits。送り元 ::、あて先は solicited-node マルチキャスト、nonce つき: enhanced_dad)、1 秒 (RetransTimer)
    答えがなければ tentative をはずして RTM_NEWADDR と local の道の RTM_NEWROUTE を知らせる。そのあいだは送り元に
    えらばず、そこあては受けず (bind は EADDRNOTAVAIL)、local の道もない (tentative のまま消せば RTM_DELADDR だけ)。
    その番地への NA か、ほかの人 (nonce のちがう) の DAD の NS が来たら IFA_F_DADFAILED (kmsg に duplicate address)。
    RS は link-local の DAD がおわってから。`test/ldiff.sh --root --net dad6` で手本の Linux 7.4-rc1 と 40 行同じ
    (このとき見つけた: netlink の知らせが poll / epoll で待つ人を起こしていなかった。タイマーの中から来る知らせ (DAD の
    おわり) では poll が時間切れまで起きなかったので、deliver で poll_wake も)
  - MLD はしない (QEMU のユーザーネットワークではだれも聞いていない)
  - 送り元のえらびかた (ipv6_dev_get_saddr のうち scope と deprecated と prefix の長さ)、道のさがしかた (長い prefix、
    metric)。自分の番地へは lo (IPv4 と同じく相手の行列へじかに)、ほかは smoltcp。link-local は scope id がいり
    (なければ EINVAL、eth0 でなければ ENETUNREACH)、名前の scope id は eth0 (aios の口は 1 つ)
  - 外への TCP と UDP は smoltcp のソケット (送り元も決めて)。listen は `::` か eth0 の番地なら外からも受け、IPv6 の
    つながりは v4 の欄が LOOPBACK4_IPV6。eth0 から来た ICMPv6 のエラーは中のもとのパケットの組のソケットに
    (tcp_v6_err: つなぐ途中ならどのエラーでも止める。__udp6_lib_err: connect したものに致命のもの)。QEMU のホストに
    IPv6 がなければ、外へのつなぎは ICMPv6 の no route で ENETUNREACH になる (Linux も同じ)
  - raw の ICMPv6 (rawv6: ICMPv6 の頭から送り受け、チェックサムはカーネル、ICMP6_FILTER、IPV6_UNICAST_HOPS)。ping6 が
    外 (fec0::2、fe80::2) と自分の番地に届く
  - netlink: eth0 の番地 (scope、flags、IFA_PROTO、のこりの lifetime)、道 (上のもの、自分の番地の RTN_LOCAL: dump の口は
    eth0、get の答えは lo)、1 つの道 (prefsrc、via、RTA_METRICS)、近くの番地の表の IPv6 (nd_tbl: smoltcp が出す NS で
    INCOMPLETE、NA で REACHABLE か STALE、R はルーター (NTF_ROUTER)、RA の SLLA で STALE)。/proc/net/if_inet6 と
    ipv6_route (refcnt はいつも 1)、/proc/sys/net/ipv6/conf/{all,default,lo,eth0}/ (addrconf::CONF。Linux の
    ipv6_devconf) と net/ipv4/ping_group_range。conf は accept_dad、accept_ra、autoconf、dad_transmits、hop_limit
    (1〜255)、mtu (1280〜口の MTU、all と default は上限なし)、use_tempaddr を書ける (符号つきの数、ほかは EINVAL)。効くの
    は eth0 のもの: hop_limit と mtu (RA でも変わる)、accept_ra が 0 なら RA を見ない、autoconf が 0 なら SLAAC の番地を
    作らない、DAD は all か eth0 の accept_dad が 1 以上のときに dad_transmits 回 (0 なら NS なしで 0〜1 秒あとにおえる)。
    use_tempaddr は覚えるだけ。addr_gen_mode、disable_ipv6、forwarding は読むだけ (Linux は書ける)。ip -6 link の
    IFLA_INET6_CONF にも同じ値。`test/ldiff.sh --root --net sysctl6` で手本の Linux 7.4-rc1 と 88 行同じ
- ファイアウォール (段階 2d): eth0 の IPv6 のフレームも決まりを通る (上の「ファイアウォール (nftables)」の IPv6)
- 近所さがし (ARP と NS) のだまる時間 (1 秒) はあて先ごと (Linux の neighbour ごとの retrans_time)。smoltcp 0.12 (0.14 も)
  は表全体で 1 つで、1 つ問い合わせると、どのあて先にも 1 秒は問い合わせず、答えのないあて先を問い合わせなおすたびに
  またそうなるので、ほかのあて先はいつまでも問い合わせてもらえなかった (IPv4 の 2 つ目と IPv6 がみな止まった)。smoltcp は
  写し (kernel/vendor/smoltcp、ルートの Cargo.toml の [patch.crates-io]) で直した: 変えたところは
  kernel/vendor/smoltcp/AIOS.md。test/ndsilence.c (ldiff --net、ctests にも) が 10.0.2.200/.201 と fec0::200/::201 へ
  別々のソケットで続けて送り、0.3 秒あとに 4 つとも INCOMPLETE (Linux 7.4-rc1 と 3 行同じ)。nfteval6 の ping6 の待ちも
  2.5 秒から 1 秒にもどした
- 近所さがしの失敗 (Linux の neigh_invalidate): 1 秒ごとに 3 度 (mcast_probes) 問い合わせて答えがなければ、待っていた
  パケットを捨て、自分から自分へ「たどりつけない」を返す (arp_error_report → ipv4_link_failure の ICMP host unreachable、
  ndisc_error_report → ip6_link_failure の ICMPv6 address unreachable。送り元とあて先は捨てたパケットの送り元、中身は
  捨てたものの頭から 576 / 1280 バイトまで、ICMP のエラーと断片の 2 つめから先には返さない: net.rs の link_failure)。
  TCP の connect は 3 秒ほどで EHOSTUNREACH (なにも送らずに終わる: 写しの smoltcp に足した TcpSocket::forget。smoltcp の
  close と abort は SYN_SENT でも RST を送っていた)、raw のソケット (ping) はその ICMP を受け、つないだ UDP は (Linux と
  同じく host unreachable は致命でないので) 知らない。近所の表は FAILED のまま、次に送るものがまた問い合わせはじめる。
  smoltcp は写しで: あて先ごとに問い合わせた数をおぼえ (間があけば数えなおす)、3 度で NeighborFailed、そのパケットは
  送ったことにしてソケットの列から外し (前は答えのないあて先へのパケットが列の先にいつまでも残り、うしろも出なかった)、
  Interface::take_neighbor_failures で aios に渡す。近所の表 (smoltcp の neighbor cache) は 8 から 64 に
  (iface-neighbor-cache-count-64)。test/ndsilence.c (--root --net、ctests にも) が Linux 7.4-rc1 と 17 行同じ (raw の
  ソケットに来る順は時間しだいなのでならべる、DAD の終わりを待つ: Linux は DAD のあいだの番地を送り元にしない)。
  まだ: 1 つのソケットの列に同じあて先へのものがいくつもあると、捨てるのは先のものだけで、うしろはまた 3 秒問い合わせる
  (Linux は待っていたものをみな捨てる)
- conntrack (段階 2e): IPv6 も (上の「ファイアウォール (nftables)」の IPv6)
- netlink で変える (段階 2f: inet6_rtm_newaddr / deladdr、inet6_rtm_newroute / delroute) と知らせ:
  - ip -6 addr add: eth0 の番地 (nodad でなければ DAD のあいだ tentative)、IFA_FLAGS (NODAD、NOPREFIXROUTE、MANAGETEMPADDR など)、
    IFA_CACHEINFO の lifetime (valid がいつまでもなら IFA_F_PERMANENT)、IFA_PROTO。prefix の道 (proto kernel、metric 256、
    lifetime があれば expires) を作る。NLM_F_CREATE がなくても作り、もうあれば NLM_F_EXCL か REPLACE なしで EEXIST、
    REPLACE なら flags と lifetime を変える。prefix が 128 より長いと EINVAL、口がなければ ENODEV、::、::1、
    マルチキャストは EADDRNOTAVAIL。lo は EOPNOTSUPP
  - ip -6 addr del: 番地と長さのあうもの (なければ EADDRNOTAVAIL)。同じ prefix の番地がもうなければ prefix の道も
  - ip -6 route add / del: unicast の道 (metric の既定は 1024、proto は来たもの): ゲートウェイを通るものと、口だけの
    もの (ip -6 route add 2001:db8:2::/64 dev eth0: RTF_UP だけで、あて先へじかに。近所さがしはあて先そのもの)。
    link-local のゲートウェイに口がなければ EINVAL、口もゲートウェイもなければ ENODEV、同じあて先と長さと metric が
    あれば EEXIST (REPLACE なら入れかえ)。del はあうもののうち metric の小さいもの (なければ ESRCH)。RA の既定の道も
    消せる (つぎの RA でまたできる)。unicast でないものは EOPNOTSUPP。smoltcp の道の表には prefix ごとに metric の
    いちばん小さいもの (口だけの道は via が :: で、写しの smoltcp はそれをあて先そのものへ: kernel/vendor/smoltcp/AIOS.md)。
    `test/ldiff.sh --root --net onlink6` で手本の Linux 7.4-rc1 と 27 行同じ
  - 知らせ: RTMGRP_IPV6_IFADDR と RTMGRP_IPV6_ROUTE (番地を足すと prefix の道、RTM_NEWADDR、local の道の順、消すと
    RTM_DELADDR、local の道、prefix の道。道の RTM_NEWROUTE は NLM_F_EXCL|NLM_F_CREATE)。RA と lifetime の時間切れで
    変わったものは前とくらべて
  - 送り元のえらびかたに RFC 6724 の rule 2 (あて先の scope 以上で狭いもの: global のあて先には fec0:: より fd00::)
  - 確かめかた: `test/ldiff.sh --root --net rtnl6` (fd00::1/64 と fd00::3/64 を足して入れかえて消し、2001:db8:1::/48 via
    fe80::2 を metric 100 と 200 で足して消す。まちがいの errno、知らせ、dump、ip route get、送り元)。手本の Linux 7.4-rc1
    と 67 行同じ。ctests にも
- エラーの行列 (IPV6_RECVERR と IP_RECVERR、MSG_ERRQUEUE。Linux の __udp6_lib_err → ipv6_icmp_error と
  ipv6_recv_error): UDP が ICMPv6 のエラー (lo の閉じたポートへの port unreachable、ファイアウォールの reject、eth0 から
  来たもの) を受けると、RECVERR ならつないでいなくても行列に入れて sk_err にも (次の recv や send が ECONNREFUSED を
  返す)、でなければ致命のものでつないだものだけ sk_err に。読むと中身は送ったものの UDP の後ろ (ICMPv6 は 1184 バイト
  まで、ICMP は 520)、名前は送ったあて先、付帯データは IPV6_PKTINFO (たのんでいれば: その ICMPv6 のあて先と口) と
  SOL_IPV6 / IPV6_RECVERR (sock_extended_err、origin は SO_EE_ORIGIN_ICMP6、知らせてきた番地)。RECVERR を切ると行列は
  捨てる。`test/ldiff.sh recverr6` (v6 と v4) で手本の Linux 7.4-rc1 と 120 行同じ
- RA のユーザーに渡す項目 (RDNSS など。Linux の ndisc_is_useropt と ndisc_ra_useropt): RA の prefix (3)、RDNSS (25)、
  DNSSL (31)、6CO (34)、captive portal (37)、PREF64 (38) を、RA を読みおえてから 1 つずつ RTM_NEWNDUSEROPT で
  RTNLGRP_ND_USEROPT (20) に (struct nduseroptmsg、その項目のバイト、NDUSEROPT_SRCADDR)。DNS をつかう人 (rdisc6 や
  NetworkManager のようなもの) はこれを聞く。`test/ldiff.sh --root --net rdnss6` (raw の ICMPv6 で RS を送り、QEMU の
  RA の prefix の項目) で手本の Linux 7.4-rc1 と 7 行同じ (このとき見つけた: raw の ICMPv6 が IPV6_MULTICAST_HOPS を
  見ず、マルチキャストへはいつも hop limit 1 で、QEMU は RS に答えなかった)
- RA でもうある SLAAC の番地の lifetime を新しくすると (addrconf_prefix_rcv_add_addr の update_lft)、DAD のとちゅうで
  なければ RTM_NEWADDR (番地と flags は変わらないので、前とくらべる知らせには出ない)。rdnss6 で同じ (8 行)
- path MTU (packet too big: icmpv6_notify → __udp6_lib_err と rt6_update_pmtu): eth0 から来たもの (と、自分から自分へ
  送ったもの: raw の ICMPv6 で作ったものも lo で受ける) で、もとのあて先の path MTU を下げる (addrconf の例外の道:
  1280 より小さいものと、いまより小さくならないものは見ない、10 分で消える)。UDP には EMSGSIZE (IPV6_RECVERR の行列は
  ee_info に知らされた MTU。IPV6_MTU_DISCOVER が DONT でなければ致命、INTERFACE と OMIT は見ない)。IPV6_MTU
  (getsockopt) はつないだもののあて先への path MTU (つないでいなければ ENOTCONN)、ip -6 route get はその例外の道
  (RTM_F_CLONED、RTAX_MTU、expires)。TCP の MSS は smoltcp が変えられないので、そのまま。送るときに path MTU で
  断片にするのと EMSGSIZE は下の「MTU より大きい UDP」。`test/ldiff.sh --root --net pmtu6` で手本の Linux 7.4-rc1 と 22 行同じ
- マルチキャストの組 (Linux の net/ipv6/mcast.c): UDP のソケットが IPV6_JOIN_GROUP / IPV6_LEAVE_GROUP (struct
  ipv6_mreq。TCP は EPROTO) と MCAST_JOIN_GROUP / MCAST_LEAVE_GROUP (struct group_req。AF_INET6 でなければ
  EADDRNOTAVAIL) で組に入る・出る (ipv6_sock_mc_join / drop: マルチキャストでなければ EINVAL、同じ組に 2 度は
  EADDRINUSE、口が 0 なら道 (ff00::/8 は eth0) から、ない口は ENODEV、入っていない組を出るのは EADDRNOTAVAIL、口が 0
  なら新しく入ったほうを出る)。閉じると入っていた組をみな出る。口の組 (addrconf::mc_list) の users を足し引きし、
  できた・なくなった組は netlink が知らせる。組あてに送ると (ip6_finish_output2) hop limit は IPV6_MULTICAST_HOPS、
  IPV6_MULTICAST_LOOP で eth0 がその組に入っていれば自分にも (受けた口は eth0。決まりには通さない)、ff01:: は外に
  出さない。受けるのは (__udp6_lib_mcast_deliver) 同じポートの AF_INET6 のソケットみな (bind した番地が :: かその組、
  つないだ相手が合い、その組に入っているか IPV6_MULTICAST_ALL)。eth0 から来た組あての UDP も smoltcp にわたさずに
  inet.rs が同じように (チェックサムのおかしいものは捨てる)。IPV6_PKTINFO / IP_PKTINFO の口は受けた口 (外からの
  ものは eth0、前はいつも lo だった)。`test/ldiff.sh --net mld6` で手本の Linux 7.4-rc1 と 110 行同じ
- MLDv2 (Linux の mcast.c): eth0 に新しい組ができると CHANGE_TO_EXCLUDE (4)、なくなると CHANGE_TO_INCLUDE (3) の記録
  (送り元なし) を robustness (2) 回 (mld_ifc_event と mld_send_cr: すぐと、0〜1 秒あと。続けて変わったものは 1 つの報告
  に)。ff02::1 と ff01:: の組 (MAF_NOREPORT) と、もうある組に入るだけのものは報告しない。報告は ff02::16 へ、hop limit
  1、hop-by-hop の Router Alert つき、送り元は link-local (DAD のとちゅうなら ::)、ファイアウォールの OUTPUT を通る。
  ルーターの MLDv2 の問い合わせ (130、link-local から) には Maximum Response Delay までのでたらめな時刻に、general なら
  入っている組みな、組あてならその組を MODE_IS_EXCLUDE (2) で (QEMU には問い合わせるものがいないので答えあわせは
  していない)。MLDv1 のルーターには合わせない。起動のときの solicited-node の組は報告しない (Linux は DAD のはじめに
  する)。`LINUX_FILES="nft=build/nft-static" test/ldiff.sh --root --net mldrep6` (nftables の output の鎖の counter で
  数える。aios には nftables のパッケージがいる) で手本の Linux 7.4-rc1 と 107 行同じ
- 一時アドレス (RFC 8981。Linux の manage_tempaddrs、ipv6_create_tempaddr、ipv6_gen_rnd_iid): eth0 の use_tempaddr が
  0 より大きければ、RA で SLAAC の番地ができたとき (と、新しくしたときに一時アドレスがひとつもなければ)、同じ /64 に
  でたらめな IID (0、IANA の Ethernet のところ、subnet anycast はよける) の番地 (IFA_F_TEMPORARY、proto 0) を作る。valid は
  SLAAC のものと temp_valid_lft (172800) の小さいほう、preferred は SLAAC のものと temp_prefered_lft (86400) -
  desync_factor (max_desync_factor 600 より小さいでたらめな秒) の小さいほう (regen_advance: regen_min_advance 2 +
  regen_max_retry 3 × dad_transmits × 1 秒より短くなるなら作らない、max_addresses 16 まで)。RA が SLAAC の番地を新しく
  すると一時アドレスの lifetime もその上限までのばして RTM_NEWADDR、preferred がのこり regen_advance 秒になると次のもの
  を 1 つ作る。これらの sysctl も /proc/sys/net/ipv6/conf と IFLA_INET6_CONF に。送り元のえらびかたの rule 7: use_tempaddr
  が 2 から (か IPV6_ADDR_PREFERENCES の IPV6_PREFER_SRC_TMP) なら一時アドレスを先に、PREFER_SRC_PUBLIC ならあとに
  (rule 8 の prefix は番地の prefix の長さまで)。IPV6_ADDR_PREFERENCES (72) は TMP・PUBLIC・PUBTMP_DEFAULT、HOME・COA、
  CGA・NONCGA がぶつかれば EINVAL、getsockopt は TMP / PUBLIC / PUBTMP_DEFAULT と COA / HOME。カーネルが作った番地
  (link-local、SLAAC、一時アドレス) は DAD のあいだは知らせない (addrconf_dad_begin。ip -6 addr add のものは知らせる)。
  番地の一覧は idev->addr_list の順 (scope の値の大きいもの (site-local 0x40、link-local 0x20、global 0) が先、同じなら
  新しいものが先)。`test/ldiff.sh --root --net temp6` (RS を送って QEMU の RA で作る。IID は <temp>、lifetime は SLAAC の
  ものとくらべる。/proc/net/if_inet6 は Linux はハッシュの順なので並べる) で手本の Linux 7.4-rc1 と 83 行同じ
- MTU より大きい UDP (Linux の __ip6_append_data・ip6_fragment と __ip_append_data・ip_fragment): 送るときの MTU は
  IPv6 は path MTU (packet too big で下がったもの、なければ eth0 の mtu。IPV6_MTU_DISCOVER が PROBE からは口の MTU、
  自分あては lo の mtu。IPV6_MTU の frag_size (0 か 1280 から) がそれより小さければそれ)、IPv4 は 1500 (自分あては 65536)。
  IPV6_DONTFRAG (ソケットか sendmsg の付帯データ: int でなければ EINVAL) で入らなければ EMSGSIZE で、IPV6_RECVPATHMTU
  なら次の recvmsg が 0 バイトと IPV6_PATHMTU (struct ip6_mtuinfo: あて先、口、MTU。1 つだけ: ipv6_local_rxpmtu)。
  IPV6_MTU_DISCOVER / IP_MTU_DISCOVER が DO・PROBE・INTERFACE で入らないか、断片にしても 65535 に入らなければ
  EMSGSIZE。どれも IPV6_RECVERR / IP_RECVERR ならエラーの行列に SO_EE_ORIGIN_LOCAL (中身 0 バイト、ee_info は MTU、知らせて
  きた番地なし、付帯データの口なし、名前は IPv6 は送ったあて先とポートで scope 0、IPv4 はつないだ相手のポート。sk_err は
  変えない: sock_dequeue_err_skb)。getsockopt の IPV6_PATHMTU はつないだあて先への path MTU (番地は 0、つないでいなければ
  ENOTCONN)。ほかは eth0 で断片にする (net.rs の fragments: 決まりはまるごとのものを見たあと)。IPv6 は Fragment ヘッダ、
  上の層は ((MTU - 40) & !7) - 8 バイトずつ (1500 なら 1448)、identification はでたらめ。frag_size があると断片の大きさは
  それで決まるが、断片にするかは path MTU で決まる (1281〜1500 は 1 つのまま: ip6_finish_output のくせ)。IPv4 は 1480
  バイトずつ、DF をはずして MF と offset (smoltcp の写しは MTU より大きい IPv4 をまるごとわたすように: AIOS.md)。virtio の
  送る入れ物は 16 こなので、送り待ちの列 (64 まで) から入れ物があくたびに出す。前は IPv6 の大きなものでカーネルが
  panic し (virtio の入れ物より大きいフレーム)、IPv4 のものは黙って捨てていた。smoltcp の UDP の送る入れ物は 64 KB に
  (65527 バイトのデータグラム)。`test/ldiff.sh --root --net frag6` (断片は外に出るだけなので eth0 の tx_packets と
  tx_bytes で数える。近所さがしが入らないように IPv6 はマルチキャスト、IPv4 はブロードキャストへ。Linux の RS のくりかえし
  は router_solicitations を 0 にして止める) で手本の Linux 7.4-rc1 と 160 行同じ
- 確かめかた: `test/ldiff.sh inet6` (ネットワークのない手本の Linux とくらべる。ソケット、bind、ぶつかり、::1 の TCP、
  二つで一つ、connect のしくじり、::1 の UDP と IPV6_PKTINFO、netlink と getifaddrs、/proc/net、IPv6 の道。eth0 の
  ものは出さない)。Linux 7.4-rc1 と 170 行同じ。route、rtnl、netlink も同じまま。ファイアウォールは `test/nfteval6.c`
  (171 行同じ)。eth0 の IPv6 は `test/ldiff.sh --root --net inet6net` (手本の Linux も ip=dhcp の virtio-net で、MAC が
  同じなので番地も同じ。SLAAC を待ち、if_inet6、RTM_GETADDR、getifaddrs、道の dump と get、送り元、自分の番地への
  TCP と UDP、外への TCP、ping6、近くの番地、sysctl、ipv6_route): 78 行同じ。ctests にも (root で)

### CPU の印 (AT_HWCAP、AT_HWCAP2、/proc/cpuinfo)

プログラムは、この CPU で使える命令を AT_HWCAP と AT_HWCAP2 (getauxval) か /proc/cpuinfo の `Features` で知る。前の aios
は fp、asimd、aes、pmull、sha1、sha2、crc32、atomics と cpuid だけを出し (cpuinfo は `fp asimd` だけ)、AT_HWCAP2 はなかった。
なので dotprod (asimddp)、fp16 (asimdhp)、i8mm を見て道を選ぶもの (llama.cpp の ggml、zstd、dav1d など) は、Apple M や
cortex-a76 でも、いちばんおそい道を選んでいた。いまは Linux (arch/arm64/kernel/cpufeature.c の arm64_elf_hwcaps) と同じ
決まりで、cpuid のほかに ID レジスタから 42 の印を出す (kernel/src/exec.rs の CAPS。cpuinfo の名前と順も Linux と同じ)。カーネルが
使わせていないもの (SVE と SME、MTE、BTI、ポインタ認証、GCS、MOPS、WFxT) と、仕掛けのないもの (evtstrm) は出さない。
ssbs は出す (PSTATE.SSBS をスレッドごとに扱う: 下の「CPU のぜい弱性」。ID_AA64PFR1 の SSBS の欄も EL0 に見せる)。
EL0 の MRS で読む ID レジスタ (trap.rs の emulate_mrs) も同じものを見せる: ID_AA64ISAR2 の RPRES、BC、RPRFM、CSSC を
足し、ID_AA64PFR0 は DIT を足して、EL0 と EL1 を「AArch64 だけ」にした (aios は AArch32 のプログラムを動かさない)。
test/cpuid.c が、MRS で読んだ ID レジスタ、AT_HWCAP / AT_HWCAP2、/proc/cpuinfo の 3 つが合うかを見る (QEMU の
`-cpu max` で、aios も Linux 7.3 も同じ 35 の印)。TCG の VM の CPU は `AIOS_CPU=max` で変えられる (bin/run.sh。既定は
cortex-a72)。

### UEFI のランタイムサービスと efivarfs (/sys/firmware/efi/efivars)

UEFI から起動したとき (aiboot、systemd-boot、ファームウェアからじか)、ExitBootServices のあとも UEFI の変数を読み書き
できる。systemd-boot の `bootctl`、`efibootmgr`、systemd の `LoaderEntrySelected` などを読むものがそのまま動く:

- EFI スタブ (kernel/src/efi.rs) が、ExitBootServices のときのメモリマップからランタイムの領域 (EFI_MEMORY_RUNTIME)
  と、システムテーブル、ランタイムサービスの表、ファームウェアの名前、設定テーブル (ACPI、SMBIOS) を覚える。
  kalloc はランタイムの RAM を使わない (ページの表もそこを避けて置く)
- kernel/src/efirt.rs が、ランタイムの領域を物理アドレスと同じ仮想アドレス (1:1) に写した表を作り、呼ぶあいだだけ
  TTBR0 をそれにする (SetVirtualAddressMap は呼ばない)。カーネルの半分 (TTBR1) はそのままなので、引数のバッファは
  カーネルのもののまま。ひとつのロックで (割り込みも止める)、ユーザーの FP/SIMD のレジスタと x18 は戻す。
  起動のときに Linux と同じく `efi: EFI v2.7 by EDK II` と出す
- /sys/firmware/efi/ に `fw_platform_size` (64)、`systab` (root だけ。ACPI20= SMBIOS3= など)、`efivars/`
  (arm64 の Linux と同じもの)。efivarfs は起動のときに /sys/firmware/efi/efivars にかぶせる (Linux では systemd が。
  `mount -t efivarfs` も。UEFI から起動していなければ ENODEV)
- efivarfs (kernel/src/efivarfs.rs) は Linux 7.3 の fs/efivarfs と同じ: ファイルの名前は「名前-GUID」(GUID は
  大文字小文字をくべつしない)、読むと属性 (4 バイト) と中身、1 回の write が 1 回の SetVariable (頭の 4 バイトが属性。
  知らないビットは EINVAL、APPEND_WRITE で足す、中身 0 バイトで消す)、作っただけ・消したものは 0 バイトで、閉じると
  消える。Linux が知っている変数 (EFI の BootOrder、Boot####、Timeout、Lang など) のほかは変えられない印
  (FS_IMMUTABLE_FL) がつく: 書く・消すには `chattr -i` (FS_IOC_SETFLAGS) を先に。Boot#### と Driver#### は
  EFI_LOAD_OPTION の形を確かめる (Linux は名前の長さに NUL を足してくらべるので、* のない名前は確かめない。同じにした)。
  statfs は QueryVariableInfo (f_bsize 1)
- 確かめかた: `test/efivarfs.c` (root で。aios の中と、手本の Linux を `LINUX_EFI=1 test/linux-vm.sh rootexec`
  で UEFI のファームウェアから起こしたもので同じ答え: aios 73、Linux 74 (efivarfs をかぶせる 1 つが多い)。CI の
  ctests でも sudo で)。手本の Linux の設定 (test/linux.config) に CONFIG_EFI と
  CONFIG_EFIVAR_FS を入れた (-kernel でじかに起こすときは使わない。sysdiff の答えは入れる前と同じ)

### ACPI (UEFI の機械で DTB なしに起こす)

UEFI の機械はふつう DTB をわたさず ACPI の表だけをわたす (QEMU の virt も `acpi=on` ならそう)。2026-11-14 から、
DTB がなくても ACPI の表で起きる (Linux の drivers/acpi/tables.c と arch/arm64/kernel/acpi.c の、起動に要るところ):

- EFI スタブ (kernel/src/efi.rs) は、DTB がなく ACPI 2.0 の RSDP があれば進む (`aios: no device tree; using ACPI`)。
  RAM の大きさと使えないところは、ExitBootServices のときの EFI のメモリマップから (Linux の efi_init と
  reserve_regions): RAM の範囲と、そのうちのすき間、Reserved、ACPI Reclaim と NVS、MMIO、ランタイムを kalloc がよける
  (ACPI の表はあとも読めるように残る)
- EFI スタブは Image を RAM の先頭 + 0x80000 へ (bss まで、いまは 63.5 MiB) 写す。そこを AllocatePages でとれない
  とき (QEMU の AAVMF は RAM の先頭から 64 MiB のあたりをブートサービスのあいだ使う: カーネルが 64 MiB をこえたら
  起きなくなった。2026-11-22) は、メモリマップでそこがみな ExitBootServices のあとに使ってよいもの (Loader、
  BootServices の Code と Data、空き) で、読み込まれた Image と DTB に重ならなければ、そのまま上書きする
  (`aios: RAM base + 0x80000 is boot services memory; taking it after ExitBootServices`。Linux の EFI スタブも
  ブートサービスのメモリは空いたとみる。写す efi_enter はスタックを使わない)
- 時刻: ACPI は RTC (PL031) を表に書かないので、読めなければ EFI の GetTime から (Linux の rtc-efi:
  `efi: the time is from GetTime`)。QEMU の表 (BOCHS) なら PL031 も読めるので、ちがいを出す (`efi: GetTime T
  (the RTC says T, 0s apart)`)
- kernel/src/acpi.rs (core) が、UART より先に RSDP → XSDT → MADT (GICD と版、GICv2 の CPU インターフェイス、GICv3 の
  再配布器、使える CPU の MPIDR)、SPCR (PL011 か SBSA の generic UART の番地と割り込み)、FADT (ARM_BOOT_ARCH: PSCI と
  hvc / smc、DSDT)、DSDT と SSDT の AML のうち Device の Name(_HID)、_UID、Name(_CRS) (Memory32Fixed、DWord / QWord の
  Memory、Extended Interrupt) を読み、決まった大きさの表に写す。AML はインタプリタなしで名前だけをたどる (静的な表なら
  これで足りる。Method(_CRS) は読まない)
- dtb.rs の口 (reg_of、irq_cell、each_virtio、each_cpu、psci_method) は、DTB がなければ acpi.rs に聞く (Linux の
  fwnode のように)。compatible と _HID の対応は Linux のドライバの acpi_match_table と同じ (arm,pl011 は SPCR か ARMH0011、
  virtio,mmio は LNRO0005、arm,pl061 は ARMH0061)。GIC は MADT から。PL031 は ACPI に書かれない (Linux は EFI の GetTime)
  ので、QEMU の表 (OEM が BOCHS) のときだけ virt の決まった場所
- /sys/firmware/acpi/ は Linux 7.4 と同じ形: `tables/` (XSDT が指す表と DSDT。名前は表の名前で、同じ名前が
  いくつかなら SSDT1、SSDT2。中身はそのままのバイトで root だけ: 0400)、`tables/data/` と `tables/dynamic/` (空)、
  `pm_profile` (FADT の Preferred_PM_Profile)、`hotplug/force_remove` (0。1 を書くと EINVAL)、`hotplug/container`、
  `pci_root`、`processor` の `enabled` (Linux の既定の 0、1、1。root が数を書ける。数でなければ EINVAL)。
  /sys のディレクトリはみな 0755 (Linux の kobject と同じ。前は 0555)。test/acpi.c の 40 行は、同じ QEMU で ACPI で
  起こした手本の Linux 7.4-rc2 と同じ (2026-11-14)
- 確かめかた: `test/acpi-boot.sh [KERNEL]` (aios.img の写しの ESP の /Image をかえて、QEMU の `virt,acpi=on` と AAVMF
  で起こす。AIOS_GIC=3、AIOS_SMP、AIOS_ACPI_CMD でプロンプトでコマンド)、`AIOS_ACPI=on bin/run.sh` (UEFI で起こすとき。
  CI の Boot test も aavmf、edk2 に acpi を足した)、`test/acpi.c` (/sys/firmware/acpi のならびと表の頭、force_remove。
  aios は test/acpi-boot.sh、手本の Linux は `LINUX_EFI=1 LINUX_ACPI=1 test/linux-vm.sh rootexec`。test/linux.config に
  CONFIG_ACPI と、QEMU の DSDT の PCIe のホストブリッジの領域を読むための CONFIG_PCI)。QEMU の GICv2 と GICv3、
  CPU 2 と 4 で、プロンプト、ext4 のルート、DHCP、swap まで
- PCI と PCIe (kernel/src/pci.rs、extra。aios.off=pci で切れる): ECAM の場所は ACPI なら MCFG (区分 0)、DTB なら
  pci-host-ecam-generic の reg と bus-range (Linux の pci-host-generic)。QEMU virt の ECAM (0x40_1000_0000) は
  起動のときの装置の窓 (RAM の前の 1 GiB) の外なので、memlayout::map_device が TTBR1 の L1 のあき (RAM の後ろ) に
  1 GiB ずつ写す (Linux の ioremap)。バスをたどる順は Linux の pci_scan_child_bus と同じ (装置 0..31、多機能なら
  機能 0..7、そのあとブリッジの下。PCIe のルートポートと下りのポートの下は装置 0 だけ)。ブリッジのバスの番号は、DTB
  ではいつもつけなおし (Linux の PCI_REASSIGN_ALL_BUS)、ACPI はファームウェアのもの。設定空間の大きさ (256 か 4096)
  は Linux の pci_cfg_space_size と同じ。見つけたものを `pci 0000:00:00.0: [1b36:0008] type 00 class 0x060000
  conventional PCI endpoint` と kmsg に
- BAR とブリッジの窓 (2026-11-22): BAR と ROM の大きさを 1 を書いてはかり (Linux の __pci_read_base。はかるあいだは
  装置の読み書きを止める)、ブリッジの窓の大きさを下から決め (Linux 7.4 の pbus_size_io と pbus_size_mem、
  calculate_head_align。PCIe のホットプラグのスロットは IO 256、MEM 2 MiB、PREF 2 MiB の余り)、並べる単位の大きい順に
  ホストブリッジの窓へ置いて (pbus_assign_resources_sorted と __pci_assign_resource: 64 ビットのものは 4 GiB より上を
  先に、プリフェッチの合う窓を先に)、BAR とブリッジの窓のレジスタに書く。ホストブリッジの窓は DTB の ranges か、
  ACPI の PNP0A08 の _CRS (入れ子の Device をとばして読む)。ACPI でもファームウェアのものは使わずにみな割り当てなおす
  (Linux の pci_acpi_scan_root: _DSM の「残せ」がなければ。QEMU の EDK2 の割り当ては Linux とちがう)。ブリッジ制御の
  SERR# を入れる (pci_configure_serr)。PCIe のリンクの ASPM は、DTB なら両はしにある L0s と L1 を入れる (Linux 6.18
  からの devicetree の既定。QEMU は書いても読みなおすと 0 なので、Linux と同じく入れたものを覚えておく)
- /sys の装置に resource (BAR、ROM、ブリッジの窓)、resourceN と resourceN_wc (0600。IO の BAR は 1、2、4 バイトずつ
  口を読み書き、MEM は EIO)、rom (EINVAL)、reset と reset_method (flr、af_flr、pm、bus)、link/l0s_aspm と l1_aspm
  (0 と 1 を書ける)
- virtio-pci (2026-11-22、kernel/src/virtio.rs): virtio の装置を PCIe でつなぐ (UTM などの UEFI の仮想機械はこの形)。
  modern のつなぎかた (Linux の virtio_pci_modern.c): vendor の capability (id 9) が指す BAR の中の共通の設定、知らせ
  (queue_notify_off × notify_off_multiplier)、ISR (読むと割り込みが下がる)、装置の設定を写す。1af4:1040+種類 (modern)
  と 1af4:1000..103f (transitional: subsystem の装置の番号が種類) のどちらも。MEM の読み書きと bus master を入れ
  (pci_enable_device と pci_set_master)、割り込みは INTx (MSI-X は 0xffff で使わない)。INTx の線はブリッジをこえる
  たびにピンをまわし (pci_swizzle_interrupt_pin)、ルートのバスの装置の番地で DTB の interrupt-map (interrupt-map-mask
  と、親の GIC の #address-cells と #interrupt-cells を phandle から) か、ACPI の _PRT (VarPackage も。つなぎ先が
  名前なら、その Device (QEMU は GSI0..3、PNP0C0F) の _CRS の割り込み) を引く。INTx の線は装置どうしで分けあうので、
  irq.rs の request は同じ番号にちがう handler を並べて置ける (Linux の IRQF_SHARED)。探すのは virtio-mmio の口が先、
  そのあと PCI。PCI の初期化は乱数より前 (virtio-rng-pci も)。`AIOS_VIRTIO=pci bin/run.sh` (test/vm.py も、
  test/acpi-boot.sh も) で、ディスク、ネット、乱数、画面、キーボード、タブレット、音を virtio-*-pci に。DTB と ACPI の
  両方で、ext4 のルートと DHCP、virtio-rng、CI と同じ C のテスト (ctests) まで
- /sys/bus/pci (devices/NAME のリンク、drivers/ と slots/ (空)、drivers_autoprobe など) と装置のディレクトリは Linux
  7.4 と同じ形: ACPI は /sys/devices/pci0000:00、DTB はホストブリッジの platform の装置の下
  (/sys/devices/platform/4010000000.pcie/pci0000:00。その uevent と modalias は DTB のノードから)。装置ごとに vendor、
  device、class、revision、subsystem_*、config (root は全部、ほかは頭の 64 バイト。root は書ける)、uevent、modalias、
  irq、resource、PCIe ならリンクの速さと幅、ブリッジなら secondary / subordinate_bus_number と下の装置 (入れ子)、
  pci_bus/0000:BB と /sys/class/pci_bus。test/pci.c は、QEMU の virt (ホストブリッジだけ) と、装置を足したもの
  (pcie-root-port と下の virtio-rng-pci、pci-bridge と下の virtio-rng-pci、多機能の virtio-rng-pci 2 つ) で、DTB と
  ACPI の両方で手本の Linux と同じ (CPU の数と、aios が見せていない of_node・driver・firmware_node のリンクのほか。
  ACPI のブリッジのコマンドの bus master は、ファームウェアの起こしかた (aiboot か -kernel か) でちがう。2026-11-22)。
  手本の Linux に CONFIG_PCI_HOST_GENERIC を足し、-netdev がないときに QEMU が足す virtio-net-pci を `-nic none` で
  消した (aios の VM にはない)。QEMU に装置を足すのは AIOS_QEMU_ARGS と LINUX_QEMU_ARGS (ldiff の答えの鍵にも入る)
- まだ: ほんものの UEFI の機械、MSI と MSI-X (GICv2m と ITS)、virtio でない PCI の機器 (NVMe、xHCI)、virtio-pci の
  装置の /sys (Linux の .../0000:00:02.0/virtio1/...: いまは画面の DRM の親の名前が virtio-mmio の形のまま)、
  Method の _CRS と _DSM、/sys/firmware/devicetree。virtio-blk は 1 台だけ見る (はじめのもの)

### CPU のぜい弱性 (/sys/devices/system/cpu/vulnerabilities、SSBS)

`/sys/devices/system/cpu/vulnerabilities/` に Linux 7.3 と同じ 19 のファイル (meltdown、spectre_v1、spectre_v2、
spec_store_bypass と、x86 などのもの) を出す (kernel/src/cpuvuln.rs)。「当たるか」は Linux の arm64 と同じ決め方
(proton-pack.c と cpufeature.c): MIDR の安全なものの表、ID レジスタ (CSV2、CSV3、SSBS、ECBHB)、ファームウェアへの
問いあわせ (SMCCC 1.1 の ARCH_FEATURES で ARCH_WORKAROUND_1 / 2 / 3。PSCI と同じ hvc / smc)、CLRBHB (ID_AA64ISAR2)。
「対策」は aios がしているものだけを書く:

| ファイル | aios | Linux |
|---|---|---|
| meltdown | 当たれば KPTI で Mitigation: PTI (`kpti=0` なら Vulnerable) | 同じ |
| spectre_v1 | Mitigation: __user pointer sanitization (ユーザーのポインタはユーザーのページ表を引いてから、カーネルの写しで読み書きする: vm.rs の copy_in / copy_out) | 同じ文 (uaccess のマスク) |
| spectre_v2 | CSV2 か安全な表のものは Not affected。ほかはファームウェアの WORKAROUND_1 があれば Branch predictor hardening (ユーザーのアドレス空間を載せかえるときと、ユーザーからカーネルのアドレスで落ちたとき: 命令のフォルト、PC のそろい、ブレークポイント、ステップ、割りこみ)、なければ Vulnerable。Spectre-BHB (v2 が Vulnerable でないとき) は、ユーザーから入るベクタ (trap.rs の 5 とおりのベクタから起動のときに選ぶ) で、ハードウェア (ECBHB) / CLRBHB の命令 / CPU ごとの回数のループ (A76 は 24、A710 と V1 は 32 など) / ファームウェアの WORKAROUND_3 | 同じ (proton-pack.c と entry.S の __bp_harden_el1_vectors) |
| spec_store_bypass | SSBS があれば Linux と同じ「prctl で」: カーネルは SSBS を落として動き (SCTLR_EL1.DSSBS = 0)、ユーザーはふだん立てて、prctl で止めたスレッドだけ落とす。SSBS がなければ Vulnerable | SSBS がなければファームウェアの WORKAROUND_2 |

prctl の PR_GET/SET_SPECULATION_CTRL (PR_SPEC_STORE_BYPASS: ENABLE、DISABLE、FORCE_DISABLE、DISABLE_NOEXEC。
ほかの種類は ENODEV、ちがう値は ERANGE) と、/proc/PID/status の `Speculation_Store_Bypass` と
`SpeculationIndirectBranch` も Linux と同じ。印はスレッドごとで fork で受けつぎ、DISABLE_NOEXEC は exec で外れ、
PSTATE.SSBS はスケジューラが切りかえのたびに印から決めなおす (Linux の __switch_to と同じ)。sigreturn も SSBS を残す。
AT_HWCAP と /proc/cpuinfo に ssbs を出し、EL0 の MRS で読む ID_AA64PFR1 も SSBS の欄だけ見せる。
QEMU の cortex-a72、cortex-a76、cortex-a710、neoverse-n1、neoverse-v1、max で、aios と Linux 7.4-rc2 の答えがみな同じ
(`test/cpuvuln.c` の 41 行: 出すだけのテストなので、`AIOS_CPU=...` の aios と `LINUX_CPU=... test/linux-vm.sh exec ...`
の出力とくらべる。cortex-a72 は spectre_v2 と spec_store_bypass が Vulnerable (QEMU にファームウェアの手当てがない)、
A76 などは `Mitigation: CSV2, BHB` (ループ)、max は `Mitigation: CSV2, but not BHB`)。手本の Linux (test/linux.config) は
tinyconfig から作るので、Spectre-BHB の手当て (CONFIG_MITIGATE_SPECTRE_BRANCH_HISTORY) と KPTI
(CONFIG_UNMAP_KERNEL_AT_EL0) が切れていて、前は A76 でも `but not BHB` だった: ふつうの配布の Linux と同じく入れた。
ファームウェアの手当て (WORKAROUND_1 / 3) は、QEMU にファームウェアがないので、その機械 (ラズパイ 4 の A72 など) で
たしかめる。

KPTI (2026-11-22、Linux の UNMAP_KERNEL_AT_EL0。trap.rs と memlayout.rs): Meltdown に当たる CPU (安全な表になく CSV3 も
ない: A75、Falkor、A64FX など) では、ユーザーが動いているあいだカーネルを写さない。起動の引数 `kpti=0` / `kpti=1` で
決められる (Linux と同じ。当たらない CPU でも `kpti=1` で入る: たしかめるため。meltdown は Linux と同じく
Not affected のまま):

- ASID を 2 つ: TCR.A1 で ASID を TTBR1 のものにし、カーネルは 0、ユーザーは 1。KPTI のときはカーネルの写像 (TTBR1 の
  1 GiB のブロック、ラズパイの 2 MiB のブロック、あとから写す装置) をみな nG にする: ASID 0 の TLB にだけ入り、
  ユーザー (ASID 1) からは TLB にも見えない。ユーザーのページは vaae1 (すべての ASID) で消すのでそのまま。KPTI で
  なければ ASID はいつも 0 で、いままでと同じ
- ユーザーのあいだの TTBR1 は、トランポリン (16 KiB にそろえた 16 KiB) だけを同じ仮想アドレスに 4 KiB ずつ写す表
  (tramp_l1。boot_l1_hi のすぐ後ろに置き、asm は TTBR1 から 4096 を足し引きして切りかえる)。トランポリンには、カーネルの
  ベクタの 5 とおり (Spectre-BHB の手当ての種類) に 1 つずつのベクタがあり、ユーザーから入ると x30 を tpidrro_el0 に
  置き (trap_common がもどして消す)、TTBR1 をカーネルの表 (ASID 0) に、VBAR をカーネルのベクタにして、その同じ入口へ
  まっすぐ (間接でない分岐で) 跳ぶ。Spectre-BHB の手当てはいままでどおりカーネルのベクタの入口で (その前に間接分岐は
  ない)。帰るときは x29 を far_el1 に置き、トランポリンの tramp_exit で VBAR をトランポリンのベクタに、TTBR1 を
  トランポリンの表 (ASID 1) にして eret (Linux の tramp_exit と同じ)
- たしかめかた: `kpti=1` の QEMU (cortex-a72) で ctests が 149 こ通る、Meltdown に当たる QEMU の a64fx で起きて
  自動で入る (`CPU features: detected: Kernel page table isolation (KPTI)`)

### カーネルの砂場 (aios.off= と aish の box)

`off` のあるもの (extra と quirk と、core の ns と vdso) は、起動の引数 `aios.off=NAME,NAME` で切って、それがないカーネルのように起こせる
(kernel/src/parts.rs。システムコールはそれを入れずに作った Linux と同じ ENOSYS、装置は起こさない、quirk は手当てをしない。
切るとどうなるかはそれぞれの `off`)。起動のときに `parts: off NAME ...` と出る。切ってもほかが動くか、quirk がまだ要るかを
確かめるのは aish の `box` (aish-vm): 切って VM (`-snapshot`) を起こし、CI と同じテスト (vm-check と vm-ctests) を動かして、
何も切らないときにはない FAIL を出す (`each` で 1 つずつ全部: どのテストがどれを要るか)。手では `vm` の start に `off`。
起こしなおさなくても、使うたびに見るもの (システムコールのもの: epoll、inotify、landlock、module、ns、seccomp、swap、timerfd、
vdso と、quirk) は `/proc/ai/ctl` に `part NAME off` / `part NAME on` で動かしたまま切ったり入れたりできる (aish の `part`。
いまの様子は `/proc/ai/parts`)。起動のときに起こす装置 (net、virtio_rng、bcm2835_rng) と aiproc 自身はできない。

### ヒープが足りないとき (足す、捨てる、ENOMEM、予備と oom)

カーネルのヒープ (kernel/src/heap.rs。空きの管理は TLSF) は、起動のときに bss の 32 MiB と RAM の 1/32 (2 GiB で 64 MiB)。
前はそれを使いきると、Rust の `alloc` の既定どおりそこで panic していた (`fail ... heap` が見せたもの)。いまは取れないと順に:
まだだれも使っていない続いたページを区画として**足す** (8 MiB ずつ、RAM の 1/4 まで)、だれも写していないページキャッシュを
**捨てる**、それでもなければ、**耐えるところ** (`heap::fallible` の区間: read / write / splice の入れ物、exec の引数) には
null を返して `Vec::try_reserve` が Err になり、ユーザーには ENOMEM。**耐えないところ** (`Vec::push` など) には **予備**
(2 MiB) から渡して、次のシステムコールの入り口で kernel/src/oom.rs が、いちばんメモリ (rss) を持っているプロセス (init のほか)
を SIGKILL で終わらせて空ける (Linux の OOM killer と同じ考え。alloc の中では、カーネルの表を変えている途中かもしれないので
殺せない)。ふつうの道に空きが戻れば `heap: back to normal`。予備もなければ、そこで panic する (使っている量と割れぐあいを出して)。
tmpfs の inode は上限 (ヒープの大きさ / 1 KiB、64 MiB で 65536) で ENOSPC (作りつづけてヒープを使いきれないように。Linux の
`nr_inodes`)。様子は `/proc/ai/mem` の `heap` (`grown` 足した分、`reclaims` 遅い道の回数、`reserve_used`、`emergencies`、
`oom_kills`) と `tmpfs` の `inodes`。`fail ... heap` は耐えるところの、`fail ... oom` は耐えないところの道を、わざと起こす
(vm-check の ai-heap-enomem と ai-oom)。`ctl` の `heap hog N` は N MiB をわざと取って持っておく (足す道を試す: ai-heap-grow。
`heap hog 0` で返す)。

小さいもの (ヘッダこみ 512 バイトまで) は、CPU ごとの置き場 (heap.rs の PCPU: Linux の slab の CPU ごとの freelist と
同じ考え) から取って返す: 返されたブロックを CPU ごと・16 バイトきざみの大きさごとに 16 こまで持っておき、同じ大きさを
取るときはヒープのロックも TLSF も通らない (lockbench の heap alloc+free は 310 → 144 ns。パスを写すたびなどに使う)。
カーネルの中は IRQ を止めて走り (開けるのはアイドルで割り込みを待つあいだだけ)、alloc の中でほかへ切りかわらないので、
CPU ごとのものはロックなしで触れる。大きさの組は取るときと返すときの Layout から同じに決まる。置き場にあるあいだも TLSF
からは使っているもの (`/proc/ai/heap` の `cached`、ふつう数十 KiB)。heap trace と `fail` のあいだ、予備のブロックは通らず、
足りなくなれば (遅い道) その CPU の分を TLSF に返してから足しにいく。

足すのに要る続いたページは、物理ページのアロケータ (kernel/src/kalloc.rs) が buddy (Linux の mm/page_alloc.c と同じ考え)
なので作れる: 空きは 2^k ページ (4 KiB から 4 MiB) のかたまりで持ち、返ってきたかたまりは、となりの同じ大きさのかたまり
(buddy) も空いていればまとめなおす。かたまりの印 (頭のしるし、リストの次と前、大きさ) は空いているページの中ではなく、RAM の
おしまいの表 (ページあたり 8 バイト。Linux の mem_map のようなもの) に書くので、起動のときにも空いているページには触らない
(VM のホストは触ったところにだけメモリを用意する。はじめにページの中に書いたら、4 MiB ごとに 1 ページ触ることになって、2 GiB の
VM の起動が 8 秒おそくなった)。起動のときのヒープの区画は、buddy を作る前にカーネルのすぐうしろから切り出す (Linux の memblock
のように)。前はフリーリスト 1 本で、続いたものはまだ一度も使っていない領域からしか作れず、RAM を
ひととおり使ったあと (大きなビルドのあとなど) はヒープを足せなかった (捨てる・ENOMEM・予備と oom だけ)。いまはページキャッシュを
捨てたあとにも、まとまった空きでもう一度足しにいく。1 枚ずつ返ってきたものは、すぐにはまとめず少し (1 MiB) 置いておく
(すぐまた取るならキャッシュにのっている。Linux の per-cpu のリスト)。`ctl` の `page cycle` は空きのページを (少し残して)
みな取ってから返し (RAM をひととおり使ったあとの様子)、`page check` は空きの決まり (境目にそろう、重ならない、まとめ残しが
ない、数があう、参照の数が 0) を確かめる (vm-check の ai-page-buddy: page cycle のあとでも hog 100 が足して取れる)。
大きさごとのかたまりの数は `/proc/buddyinfo` (Linux と同じ形) と `/proc/ai/mem` の `ram.blocks` (aish の `mem` は、いちばん
大きな続いた空きとその数)。

### メモリこわれを調べる道具 (heap / page poison、とりおき)

ときどきカーネルのヒープがこわれる (doc/todo.json の mem-corrupt-stress) のを調べるために足した道具。ふだんは切ってあり、
/proc/ai/ctl に書くと入る (root で。切っているあいだは、返す・出すたびに atomic を 1 つ読むだけ):

- `heap poison on|off`: 返したブロックを 0x6b で埋め (返したものを読むと 0x6b6b… の番地で落ちる)、72 バイトからの
  ものには +16 に返した人の呼び出し 6 段と、終わりにしるしを書く。CPU ごとの置き場から出すときに、しるしのあるものが
  変わっていれば `heap: write after free: block … at +N word …; freed by …` (+0 が 1 つ減っていれば、返した Rc を
  あとで落とした人がいる)
- `heap quarantine SIZE`: poison のあいだ、中身が SIZE バイトのブロックを返さずにとりおき (2048 こ)、大きなロックを取る
  とき・放すときに頭の 16 バイトを見る。`heap: quarantine hit at unlock … pid … last syscall … path …` なら、そのロックを
  持っていたシステムコールが書いた (lock なら、ロックの外で書かれた)。0 で切る
- `page poison on|off`: 返したページを 0xa5 で埋め、頭に返した人と、しるしを書く。出すときに変わっていれば
  `kalloc: write after free`、数が 0 のページをさらに put しようとすれば返さずに `kalloc: put of a page with no
  references`、そのページを先に返した人も (最近返した 4096 のページの記録から)

呼び出しの番地は `aarch64-linux-gnu-addr2line -e build/aish-vm/kernels/work -f -C -i ADDR` で関数に (インラインに
なったものは、外の関数になる)。

見つけたもの (2026-11-09、mem-corrupt-stress): 大きなロックなしの munmap (vm::PageTable::fast_unmap) が呼ぶ split が、
分けない領域の Vma も写して落とし、ファイルの inode と名前の Rc の数を大きなロックなしで変えていた。Rc の数は atomic で
ないので、ほかの CPU が大きなロックの中で同じ数を変えると片方が消え、まだ持っている人のいる inode が返る。heap poison
では「write after free: … size 240 at +0 word 0x6b6b6b6b6b6b6b6a」(返した TmpInode の strong を、あとで落とした人が
1 つ減らした) になる。test/rcrace.c (写して外す子と、開いて閉じる子を同じファイルで) がこれを出す。大きなロックなしの
道では Rc を写さない・落とさない (動かすだけ)。

それがもどらないように、大きなロックなしで動く関数には fn の上に `// [lockless]` の印をつけ、test/lockless.py (CI の
lockless) が見る: 印のある関数の中に Rc と Weak の数を変えるもの (`.clone()`、`Rc::new`、`Rc::clone`、`Rc::downgrade`、
`.upgrade()`) を書かない、印のないカーネルの関数を呼ばない (どちらも、数を変えないもの・大きなロックを取ってから呼ぶもの
は、その行か上の注釈に `lockless-ok: わけ`)、入口 (trap.rs が大きなロックを取る前と放したあとに呼ぶもの: syscall::fast、
PageTable::fast_fault、uart::intr_fast、vm::free_deferred など。関数のポインタや dyn の向こうのものも ROOTS に) に印が
あり、印のあるものはみな入口からたどりつく (古い印をためない)。名前で引くので、同じ名前の関数がいくつもあればおおまか。
かくれた drop (None を入れる、Vec を落とす) は見ないので、印のある関数を書くときに見ること。印は大きなロックなしの道の
地図にもなる (いま 443 の関数)

### 速さを測る (bench と /proc/ai/prof)

速さは **測る → 記録する → くらべる → いちばん遅いところを見つけて直す → また測る** のくりかえしで上げる。そのための道具:

- **測るプログラム** (aios でも Linux でも動く。1 行 1 つの JSON で op ごとの 1 回の µs か MB/s)
  - test/fsbench.c: ファイルのよくある操作 (create、stat、ないものの stat、open、4 KiB の書き読み、readdir、深いパス、rename、
    unlink、mkdir、16 MiB の書き読み、fsync)
  - test/netbench.c: ループバック。パイプ、AF_UNIX、TCP、UDP の 1 バイトの往復を 2 つのプロセスで (`*_rr`) と 1 つのプロセスで
    (`*_local`: 切りかえなしの、ソケットの道だけ)、epoll で待つ往復、64 KiB と 4 KiB の流しこみ、connect から閉じるまで。
    パイプの往復はくらべるための土台 (プロセスの切りかえと起こしだけ)。`futex_rr` は 2 つのスレッドが futex で交互に起こし
    あう往復 (スレッドの切りかえと futex の起こしだけ: pthread のミューテックスや条件変数の土台)。`-r RUNS` でくりかえし、
    `-o OP,...` で選ぶ
  - test/smpbench.c: いくつもの CPU でいっしょに。getppid、umask、futex、stat、open、4 KiB の読み書き、作って消す、パイプ、
    AF_UNIX、mmap、fork を、1 つのプロセスと CPU の数だけのプロセス (それぞれ自分のファイルなど) で。伸び (1 つのときの何倍
    まわせたか) を Linux とくらべ、op ごとに /proc/ai/bkl の大きなロックを待った割合と、長く持ったシステムコール (どこから
    大きなロックの外に出すか)。TCG では QEMU も例外のたびに自分のロックを取るので、いちばん軽いもの (getppid) は Linux でも
    伸びない: くらべるのは伸びより、4 つのときの時間の比
- **aish の `bench`** (aish-vm。bench.rs): `kind` (fs か net) のプログラムを VM (`-snapshot`、`smp` 個の CPU、既定 1) で n 回
  動かして op ごとのまんなかをとり、`prof on` にした回で /proc/ai/prof の part ごとの CPU の時間の割合と、時間の多い区間を出す
  (net は op ごとに)。`against` で 2 つの aios のカーネルを、`linux` で同じプログラム (同じ libc の静的なもの) を手本の Linux
  (test/linux-vm.sh の latest) の VM で動かして op ごとにくらべる。VM はどちらも QEMU の cortex-a72、同じ CPU の数、2 GiB
  (`LINUX_CPU` と `LINUX_SMP`)。TCG (x86 の上で aarch64 をまねる) なので、本物の機械とは比がちがうことがある
- **記録** (`record`): doc/bench/KIND.jsonl に 1 回 1 行 (いつ、コミット (作業中なら dirty)、VM とホスト、aios と Linux の op ごとの値、
  時間の比、op ごとの part と CPU を使った区間の 1 回あたりの µs) を足し、doc/bench/KIND.md (表) を作りなおす。表には、いちばん
  新しい記録の aios と Linux と比、前の記録 (同じ VM と量のもの) からの比、part、CPU を使っている区間、「直すところの候補」
  (Linux より遅いもの、前の記録より 1 割より遅くなったもの)、これまでの値の並びが出る。記録はリポジトリに入れる
  (コミットしてから測って記録し、記録をコミットする)。`bench` はいつも前の記録からの変わりかたを `since_last` に出し、
  `show` で測らずに記録を見る
- **/proc/ai/prof**: 区間の名前は `part:what` (part は kernel.json の名前。test/kernel-json.py が確かめる)。self_us は CPU を
  使った時間で、眠っていた時間 (相手やディスクを待った: proc.rs の sched で CPU を手放してから戻るまで) は、いちばん内側の
  区間の `wait_us` に分ける (往復の bench で、相手を待つ時間が read の時間に見えないように)。システムコールの区間は
  syscall.rs の sys_span (sysfile、socket、epoll、futex)、中は inet:* (tcp_send、tcp_recv、deliver、wake、syn、accept、close、udp_*)、
  unix:* (send、recv、deliver)、file:pipe_*、proc:wakeup、それと vfs / extfs / vm / block / jbd2

kernel.json の `bench` のあるもの (vfs、extfs、inet、socket、unix と spinlock、heap、smp、mem) は、その速さを測るものがある。spinlock、
heap、smp、mem は lockbench (`echo lockbench > /proc/ai/ctl`。kernel/src/lockstat.rs) で、スピンロックを取って放す、ヒープから取って返す、
大きなロックを放して取りなおす、時計を読む (uptime_ns)、物理ページを 1 枚取って返す・1024 枚取ってから返す (kalloc) の 1 回の ns
(10 万回の平均)、64 KiB の memcpy (src が 1 バイトずれたものも) と 4 KiB を 0 にする memset (mem.S) の 1 回の ns を kmsg に出す。aish の `bench` はこれも 5 回動かして、まんなかを `lock` に出す (`against` があれば、それもくらべる)。
2 行めの trapbench (kernel/src/trap.rs の bench) は、システムコール 1 回のうちベクタの asm (レジスタを積んでおろす、eret) の
ほかの重さ: 偽の TrapFrame で trap_handler をそのまま呼んで、速い道 (getppid、ロックなし)、大きなロックを取る道 (umask)、
その中の dispatch だけ、ユーザーへ戻るまえ (resched、killed、signal) だけ、ESR を 1 回読む、CPU の番号を読む (7 回まわして速いもの)。

### Linux 7.4 に合わせる (7.4-rc1、2026-11-02)

Linux 7.4 は 11 月 1 日に rc1 が出た (安定版はまだ 7.3.1)。新しい機能は merge window で rc1 までに入るので、手本を 7.4-rc1 に
して答えあわせをした (test/linux-vm.sh の `mainline`)。システムコールの表 (scripts/syscall.tbl) は 7.3 と同じ。aios に
かかわる変わりめと、したこと:

- close_range: `CLOSE_RANGE_EXCEPT` (8。範囲の外のものに。範囲は残すもの) と `CLOSE_RANGE_CLOEXEC_ONLY` (16。FD_CLOEXEC の
  ものだけ閉じる。CLOEXEC とはいっしょに使えず EINVAL)。閉じるのは大きい番号から (close_range、exec の close-on-exec)。
  aios は前から知らない印を見ずに閉じていた (8 をわたすとみな閉じた) ので、7.4 と同じく EINVAL に。CLOSE_RANGE_UNSHARE も
  無視していたので、スレッドと分けている fd の表なら先に自分のものにする。`test/closerange.c` (22 の case: 新しい印、
  まちがった印、UNSHARE、スレッドから見た fd) が 7.4-rc1 と 1 バイトもちがわない (6.18 と 7.3 では新しい印は EINVAL)
- pread64 / pwrite64 / preadv / pwritev (fs/read_write.c): たしかめる順が、fd (EBADF)、負の off (EINVAL)、位置のないもの
  (ESPIPE) に (7.3 までは負の off の EINVAL がいちばん先)。sysdiff の `pwrite64(-1, ..., -1)` が EBADF になった。ついでに、
  aios は preadv と pwritev でも off の -1 を「いまの位置」にしていた (それは preadv2 と pwritev2 だけ。Linux の preadv(-1) は
  EINVAL) のを直した
- copy_file_range: 写すものが 0 バイトなら、書く側の大きさの上限 (EFBIG) を見ない
- SO_PASSPIDFD_THREAD / SO_PEERPIDFD_THREAD: 下の「相手を pidfd で見る」(2026-11-03)
- SECCOMP_FILTER_FLAG_RESTART_BEFORE_RECV: 下の「seccomp の user notification」(2026-11-03)
- Landlock の ABI 12: 下の「Landlock の ABI 12」(2026-11-03)
- まだ (aios にもとからないもの): OPEN_TREE_DROP_MNTNS_MOUNTS、ctnetlink の CTA_FILTER_ZONE、RTM_GETMULTICAST (PF_PACKET) と IFA_F_GLOBAL、リンクの IFLA_PACING_OFFLOAD
  (aios のリンクの答えはもとから一部の属性だけ)

たしかめたこと: sysdiff は CI と同じ 800 case (test/sysdiff/ を 7.4-rc1 で作りなおした) が 0 differ、aish の sysdiff (300) も
0 differ。test/nftables.c の出力 (457 行) と test/netlink.c (79) も 7.4-rc1 と同じ。test/nfteval.c (394 行)、
test/chosen.c (aios がえらんだちがいは 7.4 でもみな Linux とちがう)、test/inetsock.c (81) と test/unixsock.c (60) は、Linux 7.3.1
と 7.4-rc1 の答えが同じ (7.3.1 と同じだった aios はそのまま)。

### 相手を pidfd で見る (SO_PEERPIDFD、SCM_PIDFD、7.4 の _THREAD)

systemd や dbus-broker は、AF_UNIX の相手を番号 (SO_PEERCRED の pid は、相手が終わって番号が使いまわされると別人を指す)
ではなく pidfd で持つ。aios は ENOPROTOOPT だった。Linux 7.4-rc1 の net/core/sock.c、scm.c、af_unix.c、fs/pidfs.c と同じに:

- SO_PEERPIDFD (77): 相手 (connect した、listen した、socketpair を作った人。SO_PEERCRED と同じ時に覚える) を指す pidfd を
  fd の表に入れて返す (長さは 4 まで、いつも close-on-exec)。相手がいなければ ENODATA。相手がもう片づけられていても作る
  (Linux の PIDFD_STALE: シグナルは ESRCH、poll はすぐ POLLIN | POLLHUP)。SO_PEERPIDFD_THREAD (87、7.4) は、つないだ
  スレッドを指す PIDFD_THREAD の pidfd
- SO_PASSPIDFD (76) と SO_PASSPIDFD_THREAD (86、7.4): 受けたものに SCM_PIDFD (4) と SCM_PIDFD_THREAD (5) を足す。並びは
  SCM_CREDENTIALS、SCM_RIGHTS、SCM_PIDFD、SCM_PIDFD_THREAD。1 つ 20 バイトが入らなければ MSG_CTRUNC (送った人がわからなく
  ても)、msg_control が NULL でも MSG_CTRUNC。送ったものに資格情報がつくのは、どちらかがこの 3 つ (SO_PASSCRED もふくむ:
  7.4 の unix_may_passcred) のどれかのとき。名前のないものは autobind。accept した口は listen したものから受けつぐ
- stream は、SO_PASSPIDFD_THREAD なら、同じプロセスでも別のスレッドが書いたものをつなげない (7.4 の unix_skb_scm_eq)
- メッセージと相手の資格情報 (unix::Cred) に、送った・つないだスレッドの番号を足した。SCM_CREDENTIALS で自分のプロセスを
  名のれば、そのスレッドは自分
- AF_INET: SO_PEERPIDFD は ENODATA、ほかの 3 つは EOPNOTSUPP
- pidfd: PIDFD_THREAD (O_EXCL。F_GETFL に見える) の pidfd を持てるように。pidfd_open は PIDFD_THREAD でスレッドの番号を
  受け、代表でないスレッドを PIDFD_THREAD なしで指せば ENOENT (7.4)、終わってまだ片づけられていないものも開ける。
  pidfd_send_signal は PIDFD_THREAD ならそのスレッドに、ほかはプロセスに (kill と同じく、ゾンビには送れて何も起きない:
  前は ESRCH)。poll は終わったら POLLIN、片づけられたら POLLHUP も (前は終わったら POLLHUP も)

`test/peerpidfd.c` (71 行: pidfd_open、socketpair・listen・connect・accept・片づけたあとの SO_PEERPIDFD と _THREAD、
SO_PASSPIDFD の get / set、AF_INET の TCP と UDP、dgram の SCM_PIDFD (子が送って終わった、片づけたあと)、入れ物の大きさ
7 とおりの MSG_CTRUNC、SCM_RIGHTS といっしょの並び、スレッドが送ったもの、stream のつなぎかた) は Linux 7.4-rc1 と 1 バイトも
ちがわない。pidfd がどれを指すかは、子なら waitid(P_PIDFD) の si_pid、スレッドなら pidfd_send_signal で起きたハンドラの
gettid で見る。/proc/PID/fdinfo (pidfd の Pid:) と PIDFD_GET_INFO は下の「pidfd のことを答える口」(2026-11-03)。

### seccomp の user notification (NEW_LISTENER、RET_USER_NOTIF、7.4 の RESTART_BEFORE_RECV)

seccomp のフィルタが SECCOMP_RET_USER_NOTIF と答えたシステムコールを、別のプロセスに決めてもらう口 (Linux 5.0 から。コンテナの
道具 (podman、LXD、crun) が mount や mknod をかわりにするのに使う)。aios はフィルタはあったが、USER_NOTIF は ENOSYS だった。
AI がシステムコールを 1 つずつ見て「いいよ・だめだよ」を決める口にもなる。Linux 7.4-rc1 の kernel/seccomp.c と同じに
(kernel/src/seccomp.rs の「user notification」):

- `seccomp(SET_MODE_FILTER, NEW_LISTENER)` はフィルタをかけて listener の fd (close-on-exec、`anon_inode:seccomp notify`) を
  返す。上のフィルタにもう listener があれば EBUSY、TSYNC といっしょなら TSYNC_ESRCH がいる (なければ EINVAL)、待ちかたの印
  (WAIT_KILLABLE_RECV、RESTART_BEFORE_RECV) は NEW_LISTENER がなければ EINVAL。GET_ACTION_AVAIL は USER_NOTIF も 0、
  GET_NOTIF_SIZES は 80 / 24 / 64
- USER_NOTIF になったシステムコールは、知らせ (id、スレッド、seccomp_data) を並べて眠る。listener の持ち主が
  `SECCOMP_IOCTL_NOTIF_RECV` で受け (入れ物は 0 でなければ EINVAL。使う人がいなければ待たずに ENOENT: Linux 7.4 も同じで、
  seccomp_unotify(2) の BUGS の「ずっと待つ」は古い)、`NOTIF_SEND` で答える
  (値か、エラー (そのまま返す)、CONTINUE ならそのシステムコールをする。答えは 1 度だけ: 知らない id は ENOENT、受けていない
  ものは EINPROGRESS)。`NOTIF_ID_VALID` は受けて答えていないものなら 0。`NOTIF_ADDFD` は答えの前に相手の fd の表に fd を
  入れる (SETFD で番号を、SEND でそれを答えに)。`NOTIF_SET_FLAGS` は SYNC_WAKE_UP だけ
- poll: 受けていない知らせがあれば POLLIN、答えていないものがあれば POLLOUT、そのフィルタを使うスレッドがいなくなれば
  (回収されるまでのゾンビも使う人) POLLHUP
- listener を閉じると、待っているものはみな ENOSYS、それからの知らせも ENOSYS (listener がないのと同じ)
- 待つ眠りはシグナルで起き、知らせは消える (ERESTARTSYS: ハンドラが SA_RESTART でなければ EINTR)。RESTART_BEFORE_RECV
  (7.4) なら、受けられる前のものはハンドラのあとでいつもやりなおす (ERESTARTNOINTR: 新しい知らせになる)。
  WAIT_KILLABLE_RECV なら、受けられたあとは SIGKILL でだけ起きる (aios に SIGKILL でだけ起きる眠り proc::sleep_killable を
  足した: Linux の TASK_KILLABLE)
- fork した子も同じフィルタ (知らせの pid は子のスレッド)

`test/seccompnotify.c` (73 行) は Linux 7.4-rc1 と 1 バイトもちがわない。手本の Linux (test/linux.config) に seccomp が
入っていなかったので、CONFIG_SECCOMP と CONFIG_SECCOMP_FILTER を足した (test/sysdiff/ の手本はそれで作りなおして変わらない)。

### Landlock の ABI 12 (Linux 7.4)

aios の landlock は ABI 4 (ファイルと TCP) だった。Linux 7.4-rc1 の security/landlock/ と同じ ABI 12 に
(kernel/src/landlock.rs)。`LANDLOCK_CREATE_RULESET_VERSION` は 12、`_ERRATA` は 15 (直したもの 1 から 4: TCP は IPPROTO_TCP
だけ、scope のシグナルは同じスレッドグループを許す、つながっていないディレクトリ、whiteout (S_IFCHR の 0:0) を作るのは MAKE_REG)。

- `landlock_create_ruleset`: struct landlock_ruleset_attr は 7 つの欄 (56 バイト。handled_access_fs / net、scoped、
  quiet_access_fs / net、quiet_scoped、handled_permissions)。古い大きさ (8 バイトから) も受け、知らない続きが 0 でなければ
  E2BIG、4096 より大きければ E2BIG、attr が NULL なら EFAULT。quiet の欄は見張るものの中だけ (でなければ EINVAL)。fd の名前は
  7.4 と同じ `anon_inode:[landlock-ruleset]`、read と write は EINVAL (前は EBADF)
- `landlock_add_rule`: 印 `LANDLOCK_ADD_RULE_QUIET` (PATH_BENEATH と NET_PORT。quiet の欄がなければ EINVAL、許すものが 0 でも
  よい)。`LANDLOCK_RULE_NAMESPACE` (3。作ってよい CLONE_NEW*) と `LANDLOCK_RULE_CAPABILITY` (4。使ってよい CAP_*): permissions が
  ちょうどその 1 つで、束がそれを見張っていなければ EINVAL、allowed と quiet がどちらも 0 なら ENOMSG、知らないビットはだまって
  捨てる。NET_PORT は束が net を見張っていなければ EINVAL (前は EOPNOTSUPP)。デバイスを開いた fd (/dev/null) も PATH_BENEATH の
  場所になる
- `landlock_restrict_self` の印: LOG_SAME_EXEC_OFF、LOG_NEW_EXEC_ON、LOG_SUBDOMAINS_OFF (fd が -1 でもよい: 層は足さない)、
  TSYNC (同じプロセスのほかのスレッドにも同じ層、呼んだスレッドが no_new_privs ならそれも)、NO_NEW_PRIVS (no_new_privs が
  なくてもかけられ、うまくいけば立てる)。aios に記録 (audit) はないので、LOG_* と quiet は形だけたしかめて覚える
- 止めかた (新しいもの):
  - UDP: bind は BIND_UDP、connect と sendto / sendmsg の送り先は CONNECT_SEND_UDP (connect の AF_UNSPEC はよい)。名前の
    ないソケットは送る・つなぐときに autobind するので、ポート 0 の BIND_UDP も要る (write も sendmsg の hook を通る)。TCP の
    MSG_FASTOPEN は送り先の CONNECT_TCP。名前の長さと family のたしかめも Linux の current_check_access_socket と同じ順
  - RESOLVE_UNIX: 名前のある unix ソケットにつなぐ・送るのは、パスの決まりの RESOLVE_UNIX (ファイルの決まりにも書ける)。相手の
    ソケットを作ったプロセスがその層の中なら見ない (ソケットに作ったプロセスの層を覚える。accept したものは accept したプロセス)
  - IOCTL_DEV と TRUNCATE は開いたときに決める: open で、TRUNCATE と (デバイスなら) IOCTL_DEV の許しを開いたファイルに覚え
    (OpenFile の ll_deny)、あとの ftruncate と ioctl はそれで (渡された fd でも、層のないプロセスでも)。デバイスの ioctl のうち
    FIOCLEX、FIONCLEX、FIONBIO、FIOASYNC、FIOQSIZE、FIFREEZE、FITHAW、FIEMAP、FIGETBSZ、FICLONE なかま、GETFSUUID、
    GETFSSYSFSPATH はいつもよい (FIONREAD などデバイスに回るものはだめ)
  - scope: ABSTRACT_UNIX_SOCKET (抽象名前空間のソケットを作ったプロセスが層の外なら、つなぐ・送るのは EPERM。もうつないで
    いる相手はよい) と SIGNAL (相手が層の外なら kill などは EPERM。同じスレッドグループはよい)。「層の中」は Linux の
    hierarchy と同じく、その段の層が同じものか (restrict_self は新しい層を 1 つ作り、古い層をそのまま並べるので、ある段が同じ
    ならその下もみな同じ)
  - permission: NAMESPACE_USE は unshare と clone の CLONE_NEW* (ユーザーの namespace も)、CAPABILITY_USE は Cred::capable
    (commoncap が許したあとで止めるだけ。LSM の順は landlock、AppArmor) と、aios がユーザーの namespace の中で cap を見ない
    ところ (ほかの namespace を作る、自分の UTS の sethostname)。どちらも EPERM
  - ptrace (Linux の ABI 1 から): /proc/PID の environ や maps などを見るのは、相手が自分の層の中のときだけ
- ついでに直したもの: unshare は、しくじったら何も変えない (ユーザーの namespace だけ作って EPERM のとき、前は作ったものが
  残った)。`ioctl(FIOCLEX / FIONCLEX)` はどの fd でも close-on-exec を (前はデバイスやソケットで ENOTTY)

aibox はいままでどおり (ファイルの権利は TRUNCATE まで、TCP の connect と bind)。`test/landlockabi.c` (127 行: 入口のたしかめ 78 と、
止めかたを子のプロセスで 49。nobody で) は Linux 7.4-rc1 と 1 バイトもちがわない。手本の Linux (test/linux.config) に
landlock (CONFIG_LSM は landlock,apparmor) と、namespace の permission を見るためにユーザーと UTS の namespace を足した
(test/sysdiff/ の手本はそれで作りなおして変わらない)。

### Linux 7.4-rc4 に合わせる (2026-11-23)

手本の Linux (test/linux-vm.sh の `mainline`、aish の ldiff の既定) が 7.4-rc4 (11 月 22 日) になった。rc3 から rc4 の差分
(git.kernel.org の rawdiff、1.4 MB) のうち、aios にかかわるものと、したこと:

- Landlock の erratum 5 (`_ERRATA` は 31 に): REFER (ディレクトリをまたぐ rename と link) を「あつかわなくても止める」のは、
  ファイルシステムの権利をあつかう層だけ (Linux の landlock_upgrade_handled_layer_config)。前はどの層も止めたので、ネットワーク
  だけの層を重ねると、ほかの層が REFER を許していても EXDEV だった。aios は restrict_self で層を足すときに、ファイルシステムの
  権利をあつかう層だけ REFER も見張る。読んでいて、aios がそもそも「ファイルシステムの権利をあつかう層は REFER をあつかわなくても
  止める」(ABI 2 からの決まり。ABI 1 の束はディレクトリをまたげない) をしていなかったのも見つけて直した。`test/landlockabi.c` に
  REFER の 20 行 (147 行が 7.4-rc4 と同じ。rc3 とは ERRATA と、層を重ねた 4 行がちがう)
- Landlock の CAPABILITY_USE に capset (継ぐ組を広げるときの CAP_SETPCAP)、mmap_addr (mmap_min_addr より下の CAP_SYS_RAWIO)、
  vm_enough_memory のフック。aios は capability がまだ root ならみな (capset はいつも EPERM) なので、todo の caps に
- かわりのないもの: commoncap の securebits (CAP_SETPCAP を見るのは要るときだけ: LSM の記録のため)、TCP の bind の fastreuse
  の近道 (family、IPV6_V6ONLY、SO_BINDTODEVICE、SO_REUSEADDR もくらべる: aios は近道をもたず毎回みなくらべる)、Landlock の
  namespace の記録 (namespace_op=create / enter: aios に記録はない)

あわせて、手本の設定に CHECKPOINT_RESTORE を入れた (kcmp のため) ので、`PTRACE_O_SUSPEND_SECCOMP` が EINVAL から EPERM になった。
aios も Linux の check_ptrace_options と同じに: CAP_SYS_ADMIN がいり、呼ぶほうに seccomp がかかっているか、呼ぶほうも
SUSPEND_SECCOMP で ptrace されていれば EPERM。tracer がこの印をつけたあいだは seccomp を見ない (CRIU が restore するあいだ)。
PTRACE_SEIZE の知らない印は EIO (SETOPTIONS は EINVAL。前は SEIZE も EINVAL だった: `test/ptrace3.c` に 1 行)。

たしかめたこと: build/ldiff の 124 のテストを 7.4-rc4 で (ふつうの人 98、root 26)。Linux とちがったのは、aios だけの行を出すもの
(ns、mnt、uname、userns、pathcache、dentsfast)、回数や CPU の数を出すもの (openrace、cwdrace、statc、pci、cputime)、
引数なしでは手本の Linux でしくじるもの (clone3、futex、madvfree: 1 CPU の手本。dad6 は `--net`、cpuvuln は `LINUX_CPU`)、
手本の設定にないもの (sysnos、features) で、rc3 の Linux でも動かした clone3、futex、madvfree、dentsfast、dad6 は rc3 と同じ答え
(rc4 で変わったものではない)。affinity は手本の Linux を 4 CPU (`LINUX_SMP=4 test/ldiff.sh --fresh affinity`) にして同じ。
sysdiff は CI の 800 case の答えが rc3 と版の行のほかは同じ。新しい種 (9001〜9300、op 100、ext4) では 1 つ見つかった (rc3 でも
同じ答えで、前からのちがい): AF_UNIX の stream で MSG_OOB の 1 バイトを長さ 0 の入れ物で受けると、Linux はそのバイトを読んで
(なくして) 1 を返す (__skb_datagram_iter の short_copy: 入れ物の残りが 0 なら写せなくてもまちがいではない)。aios は EFAULT
だったのを同じにした。長い並び (種 10001〜10300、op 150、ext4) では、ほかにひとつ: O_APPEND をつけたソケットへパイプから splice
すると、Linux は EINVAL (do_splice は書く先の O_APPEND をみな EINVAL。sendfile の do_splice_direct も)。aios は O_APPEND の
ふつうのファイルへは aios がえらんだちがい copy-append で書くが、それをソケットや装置にもあてていた (EAGAIN) のを EINVAL に。
これで 300 case が同じ (tmpfs の種 9001〜9300、op 100 も)。

### Linux 7.4-rc5 に合わせる (2026-12-01)

手本の Linux (`mainline`) が 7.4-rc5 (11 月 29 日) になった。rc4 から rc5 の差分 (git.kernel.org の rawdiff、882 ファイル、
3.1 MB) のうち、ドライバとほかの CPU と KVM と bpf と trace をのぞいたものを読んだ。aios にかかわるものと、したこと:

- ext4 と generic_perform_write の直しで、手本のまちがい zero-range-eof と efault-extend が消えた (test/fsbugs.c: ext4 は
  みな ok、tmpfs は tmpfs-extend だけのこる)。efault-extend は ext4 だけ直ると思っていたが、mm/filemap.c の
  generic_perform_write が、終わりより先への書きこみで入れ物がまったく読めなければ write_begin の前に EFAULT にするように
  なったので、tmpfs も直った。test/sysdiff.c の linux_bugs から 2 つを外し、CI の答え (test/sysdiff/) を rc5 で作りなおした
- SO_PEERPIDFD (と SO_PEERPIDFD_THREAD) の getsockopt: 入れ物が 4 より短ければ、pidfd を作る前に EINVAL (Linux の
  sk_getsockopt_peerpidfd。前は作ってから番号を切ったので、閉じられない fd が残った)。相手がいなくても先に EINVAL。
  AF_INET の SO_PEERPIDFD も (短ければ EINVAL、でなければ ENODATA)。unix.rs と inet.rs。test/peerpidfd.c に 6 行
  (rc4 とは AF_UNIX の 4 行がちがう)
- UDP の bind のぶつかり (Linux の udp_lib_lport_inuse): 重なったものがどちらも SO_REUSEPORT で同じ持ち主のとき、前は
  それで「ぶつからない」と決めた (あとのぶつかるものを見のがした)。rc5 は、family、IPV6_V6ONLY、SO_REUSEADDR、番地
  (ワイルドカードでなく、そのもの) がそろったとき (udp_sk_reuseport_match) だけ「ぶつからない」で終わり、そろわなければその
  ソケットはとばして続ける。127.0.0.1 に SO_REUSEADDR だけ、0.0.0.0 に SO_REUSEADDR と SO_REUSEPORT、それから 127.0.0.1 に
  SO_REUSEPORT だけで bind すると、rc4 は通り、rc5 は EADDRINUSE。inet.rs の conflicts と reuseport_match。
  test/reuseport.c (UDP と TCP の 16 の並び。rc4 とは UDP の 4 行がちがう)
- かわりのないもの: TCP の SYN と SYN-ACK のやりなおしの数の上限 (sysctl を MAX_TCP_SYNCNT (127) まで) と、TCP_DEFER_ACCEPT
  の秒からやりなおしの数への上限 (255 → 127。aios の TCP_DEFER_ACCEPT はまだ 0 を返すだけ)、EPOLLEXCLUSIVE の起こしかた
  (WQ_FLAG_POLL_EXCLUSIVE: 起こすのは 1 つで、ほかの exclusive の数に入らない。aios の epoll は待つたびに見て回るので、
  待つものをみな起こす。Linux も「1 つ以上」としか約束しない)、
  ip_fragment の max_size の初期化、shmem の memcg、fork のしくじったときの片づけ、madvise(MADV_FREE) の折りたたみ
- 読んでいて見つけた aios の epoll_ctl のたりないところ (rc5 の変わったところではない): EPOLLEXCLUSIVE の決まりがなかった
  (印を覚えるだけ)。Linux の do_epoll_ctl のとおり、MOD に EPOLLEXCLUSIVE と、EPOLLEXCLUSIVE で入れたものの MOD は EINVAL、
  epoll の fd を EPOLLEXCLUSIVE で入れるのと、EPOLLIN、EPOLLOUT、EPOLLERR、EPOLLHUP、EPOLLWAKEUP、EPOLLET のほかの印を
  いっしょにつけるのは EINVAL に。自分を入れるのは ELOOP だったのを EINVAL に。そして、epoll の入れ子の輪を止めていなかった:
  a に b、b に a を入れられ、a で待つと、a を見て回る途中で b の中の a をもう一度借りて、カーネルが止まった (だれでもできる)。
  Linux の ep_loop_check と同じく、入れる epoll から下へたどって入れる先にもどれば ELOOP、下の深さと、入れる先の上の深さ
  (epoll は入れた epoll を覚える) をあわせて EP_MAX_NESTS (4) をこえても ELOOP (見て回る深さもこれでかぎられる)。
  test/epollctl.c (78 行: EPOLLEXCLUSIVE の 30 の組、自分と epoll を入れる、2 つと 3 つの輪、上から・下から・両方からの
  入れ子) は rc5 と同じ

たしかめたこと: sysdiff は CI の 800 case が rc4 と版の行のほかは同じ、ただしをしない答え (raw) とふつうの答えも同じ
(のこる 3 つのまちがいはこの 800 case には出ない)。aios の VM は 800 case が rc5 と同じ (0 differ)。ldiff のテスト
(test/*.c のうち、頭に Linux とのくらべかたがあるもの 111) を rc4 と rc5 の両方の Linux で動かしてくらべると、ちがったのは
版を出すもの (chosen)、速さを出すもの (append、appendbench、trunc)、rc5 で変わったもの (fsbugs、peerpidfd、reuseport) だけ
(sysdiff は引数がいるので上の CI の 800 case で)。
peerpidfd、reuseport、fsbugs、cgroup、pids は aios も rc5 と同じ。

### capability の 5 つの組 (2026-11-23)

前の aios の capability は「root (euid 0) ならみな持つ」だけだった (Cred の cap_perm と fs_caps の 2 つの印)。capset(2) は
いつも EPERM、capget は root ならみな、PR_CAPBSET_DROP と securebits は覚えて見せるだけ、ambient はなかった。docker や
systemd (CapabilityBoundingSet、AmbientCapabilities)、ping の cap_net_raw+ep、libcap の cap_set_proc を使うものは、root から
capability を落とせず、ふつうの人に capability を渡せなかった。いまは Linux の cred と同じ 5 つの組 (cap_inh、cap_prm、cap_eff、
cap_bset、cap_amb) と securebits を Cred に持ち、使えるのは effective のもの (cred::has_cap):

- capget: 版 1 (下の 32 ビット)・2・3、ほかの pid (ESRCH)、pid が負なら EINVAL、まちがった版は版 3 を書いて EINVAL (data が
  NULL なら 0)。effective と permitted は LSM (AppArmor) がせばめる
- capset: 自分だけ (ほかの pid は EPERM)、permitted は広げられない、effective は新しい permitted の中、inheritable は前の
  inheritable と bounding の中で、CAP_SETPCAP がなければ前の inheritable と permitted の中 (cap_inh_is_capped)。ambient は
  新しい permitted と inheritable の中にしぼる。版 1 は上の 32 ビットが 0。そのあと LSM の capset (Landlock の 7.4-rc4 の
  hook_capset: inheritable を広げるのは CAP_SETPCAP を使うこと)
- set*uid: uid・euid・suid がみな 0 でなくなれば permitted と effective を空に (SECBIT_KEEP_CAPS なら残す)、ambient はいつも
  空に。euid が 0 から出れば effective を空に、0 にもどれば permitted に (cap_emulate_setxuid)。setfsuid はファイルの
  capability (CAP_FS_MASK: CHOWN、DAC_*、FOWNER、FSETID、LINUX_IMMUTABLE、MKNOD、MAC_OVERRIDE) を出し入れ。
  SECBIT_NO_SETUID_FIXUP ならどれもしない。access(2) は実の uid が 0 なら permitted で (access_override_creds)
- exec (cred::exec_caps: Linux の cap_bprm_creds_from_file): pP' = (bounding & fP) | (pI & fI) | pA'、pE' = fE ? pP' : pA'。
  root (uid か euid が 0) は permitted が bounding と inheritable のみな、euid が 0 なら effective も (SECBIT_NOROOT ならしない。
  ファイルの capability のある setuid root のものを root でない人が使うときもしない)。ファイルの capability か setid なら
  ambient はなくなる。ファイルの permitted が bounding になくて effective のビットがあれば EPERM。no_new_privs か、
  CAP_SYS_PTRACE のない tracer に ptrace されていれば、権利の上がる exec でも permitted は前のものの中だけ (euid と egid も
  CAP_SETUID がなければ実の id に)。KEEP_CAPS は外れる。権利の上がる exec は AT_SECURE
- prctl: KEEPCAPS、SECUREBITS (ロック、知らないビット、CAP_SETPCAP は変えるのがふつうの人のビットのほかのときと、何も変えない
  とき: 7.4-rc4 の securebits_need_setpcap)、CAPBSET_READ / DROP (CAP_SETPCAP、番号のたしかめの順も Linux と同じ)、
  CAP_AMBIENT (RAISE は permitted と inheritable にあって NO_CAP_AMBIENT_RAISE でないとき)
- /proc/PID/status の CapInh〜CapAmb は組そのまま (前は LSM でせばめていたが、Linux の status は LSM を通らない)
- ファイルの capability (security.capability): ext4 に security.* の拡張属性 (index 6。手本の Linux に EXT4_FS_SECURITY を
  足した)。setxattr は版 2 (20 バイト) と版 3 (24 バイト) だけ (前は版 1 も受けていた: Linux の validheader は受けない)、
  CAP_SETFCAP がいる。getxattr は magic を版と effective のビットだけにし、版 3 の rootid が 0 なら版 2 で見せる
  (cap_inode_getsecurity)。exec では版 3 の rootid が 0 でなければ見ない、nosuid のマウントでも見ない。書く・切りつめる・
  chown (id を変えなくても) で消える (cap_inode_killpriv。chmod では消えない)。拡張属性のあるファイルはロックなしの書きたし
  (fast_append) を使わない (Linux の S_NOSEC のかわり)

`test/caps.c` (root で ext4: `test/ldiff.sh --root caps @home`。142 行: status、capget、capset、DAC と chown、setuid と
KEEPCAPS、seteuid と setfsuid、bounding、ambient、securebits、ファイルの capability) は Linux 7.4-rc4 と 1 バイトもちがわない。
ユーザーの namespace の中の capability も Linux と同じに (2026-11-23。前はユーザーの namespace を作っても組を変えず、中の
もの (マウント、chroot、UTS の名前など) は capability を見ずに許していた: exec で root でなくなっても、capset で落としても
できた)。

- 作ると (unshare、clone の CLONE_NEWUSER、setns で入る) 中ではみな持つ (Linux の set_cred_user_ns: inheritable と ambient
  は空、permitted・effective・bounding はみな、securebits は 0)。/proc/PID/status と capget もそれを見せる
- `Cred::has_cap` / `capable` (Linux の capable: はじめのユーザーの namespace のもの) は、はじめの namespace にいるときだけ。
  中の capability は、時計、装置の mknod、はじめの UTS の名前、ほかの人のプロセスなどには効かない。前に root だった人が
  ユーザーの namespace に入っても同じ (Linux と同じく、はじめの namespace の力はなくなる)
- 中のもの (`ns_cap`: Linux の ns_capable(current_user_ns())): set*uid と setfsuid、capset と prctl の CAP_SETPCAP
  (CAPBSET_DROP、SECUREBITS)、chroot、中で作った namespace (マウント、UTS、NET の口) は、その namespace の組のビットを見る
- ファイルの DAC を越える capability (CAP_DAC_OVERRIDE、CAP_DAC_READ_SEARCH、CAP_FOWNER) は、持ち主と組がその namespace に
  写っている inode だけ (Linux の capable_wrt_inode_uidgid)。uid_map を書く前は、自分のファイルでも mode 000 なら読めない
- exec と set*uid の「root」は、その namespace の 0 を写した外の uid (Linux の make_kuid(ns, 0))。写していなければ root は
  いない (exec で何も持たない)。中の root が exec すると permitted は bounding と inheritable、SECBIT_NOROOT なら何も

`test/capsns.c` (root でない人で: 作ったすぐあとの組、capget、写す前の DAC、はじめの namespace の sethostname /
settimeofday / mknod、中の UTS、写したあとの DAC、capset と CAPBSET_DROP、中の root の exec、SECBIT_NOROOT の exec) は Linux
7.4-rc4 と 15 行同じ。まだ: 中の setuid のビット (aios は中では見ない。Linux は持ち主が写っていれば効く)、版 3 のファイルの
capability の rootid がその namespace の root のもの、入れ子のユーザーの namespace (aios はつくれない)、chown の CAP_CHOWN
(写した別の uid へ)。

### cgroup v2 の核 (2026-11-25)

doc/todo.json の proc-pid ののこり (/proc/PID/cgroup) から。aios に cgroup のしくみがなかったので、Linux の
kernel/cgroup/cgroup.c のうち controller のないもの (手本の test/linux.config に CGROUPS だけを足したもの: ふつうの
配布の Linux もこれを入れる) を作った。cgroup.rs (extra) が木とファイルシステムを持ち、core はプロセスのいる番号だけ
(Proc の cgroup: cgroup のディレクトリの ino と同じで、Linux の cgroup_id。pidfd の CGROUPID もこれ)。

- 木とプロセス: 根は 1。fork とスレッドは親のところ、clone3 の CLONE_INTO_CGROUP (版 2 の 88 バイト。cgroup2 の
  ディレクトリの fd でなければ EBADF) ならそこ。cgroup.procs に pid を書いて移す (0 は自分、スレッドの番号はそのプロセス、
  ないものは ESRCH、数でなければ EINVAL、ゾンビは移さずに 0)。移すには、もとと行き先の共通の祖先の cgroup.procs に
  書けること (EACCES: Linux の cgroup_procs_write_permission。chown して任せたところの中では、ふつうの人も動かせる)。
  cgroup.threads は domain の cgroup どうしでは EOPNOTSUPP
- cgroup2 (mount -t cgroup2): 分けあう 1 つのファイルシステム (同じところにもう一度は EBUSY: vfs の mount_ro に Linux の
  do_add_mount の決まりを足した)。根は 0555 で ino 1、子は mkdir の mode と作った人の fsuid。ファイルは Linux の
  cgroup_base_files と同じ名前と許し (根は 9 こ、子は 14 こ)。ファイルは作れない (EACCES)、名前を変える・消すのは EPERM、
  chmod と chown はできる。mkdir は cgroup.max.depth と cgroup.max.descendants (max か 0 以上: 負は ERANGE) をこえれば
  EAGAIN、rmdir は中にプロセスか子の cgroup があれば EBUSY。オプションは nsdelegate (と controller のための名前: 受けるだけ)、
  知らないものは EINVAL と kmsg に "cgroup2: Unknown parameter"。statfs は CGROUP2_SUPER_MAGIC
- 中身: cgroup.controllers と cgroup.subtree_control は空 (+NAME は EINVAL)、cgroup.stat (nr_descendants と、プロセスが
  まだ指している消したものの nr_dying_descendants)、cgroup.events (populated: 中と子孫にゾンビでないスレッドがいるか、
  frozen)、cgroup.type (domain)、cpu.stat (usage_usec、user_usec、system_usec、nice_usec: いるプロセスの走った時間と、そこで
  片づけたものの時間。数えるのは proc.rs の CG_DEAD。根はみなの CPU の時間)、cgroup.stat.local の frozen_usec、
  cgroup.kill (1 で中と子孫のプロセスみなに SIGKILL。ほかの数は ERANGE、読むと EINVAL)
- cgroup.freeze: 1 で中と子孫のスレッドを凍らせる (proc.rs の set_freezing: 眠っているシステムコールからも出させ、
  シグナルの道 (signal.rs の deliver_now) の freeze_while_frozen で、とけるまで眠る: Linux の do_freezer_trap)。凍ったものの
  State は S、wchan は do_freezer_trap。ふつうのシグナルは、とけるまで受けとらない。SIGKILL と、ハンドラのない既定で終わる
  シグナル (SIGTERM など) は凍っていても終わらせる (Linux の complete_signal の sig_fatal)。凍った cgroup で生まれた子と、
  そこへ移ったものも凍り、出ればとける。cgroup.events の frozen は、凍らせていて中のスレッドがみな眠ったとき (中が空でも 1)
- 見えかた: /proc/PID/cgroup と task/TID/cgroup ("0::パス"。cgroup2 をはじめてかぶせるまでは空: Linux の
  cgrp_dfl_visible。消した cgroup にいるゾンビは " (deleted)")、/proc/cgroups (2026-11-26 から pids の行も)、
  /proc/filesystems (前はなかった。mount(2) で使える装置のないもの)、/sys/fs/cgroup (かぶせるところ)、
  /sys/kernel/cgroup/delegate と features
- cgroup の namespace (ns.rs: unshare と clone の CLONE_NEWCGROUP、setns、/proc/PID/ns/cgroup、listns、NS_GET_NSTYPE):
  根は作ったときにいた cgroup。/proc/PID/cgroup のパスは読む人の namespace の根から (外のものは /../NAME)、中でかぶせた
  cgroup2 の根も namespace の根。nsdelegate なら、namespace の根の任せてよいもの (procs、threads、subtree_control) の
  ほかは中から書けない (EPERM)、外の cgroup へは移せない (ENOENT)
- test/cgroup.c (root で: test/ldiff.sh --root cgroup) は Linux 7.4-rc4 と 287 行同じ (proc、mount、mkdir、procs、kill、
  freeze、clone3、ns、pidfd、perm。同じ VM でくりかえしても同じ)。手本を CGROUPS にしても、procpid、listns、setns、
  pidfdinfo、ipcns、statmount、procfiles、capsns、mountinfo、dumpable は同じ
- まだ: threaded (cgroup.type に threaded を書くと EOPNOTSUPP)、cgroup.events の知らせ (poll と inotify)、controller
  (cpu、memory、io。pids は下に)、v1 の名前つきの木 (mount -t cgroup は EINVAL)

### cgroup v2 の pids controller (2026-11-26)

doc/todo.json の cgroup ののこりの controller から、いちばん小さい pids (Linux の kernel/cgroup/pids.c) を。手本の
test/linux.config に CGROUP_PIDS を足した (ふつうの配布の Linux も入れる)。コンテナの道具 (runc / crun、systemd の
TasksMax、aibox) が fork bomb を止めるのに使う。

- 使えるようにする: 根の cgroup.controllers は "pids"。親の cgroup.subtree_control に "+pids" (空白で並べ、あとのものが勝つ。
  名前のまちがいと +/- のないものは EINVAL、親が渡していないものを + は ENOENT、子が +pids しているのに - は EBUSY) で、
  子に pids.max (0644)、pids.current、pids.peak、pids.events、pids.events.local (0444。持ち主は作った人) ができる。根には
  ない。-pids で消え、開いていた fd は ENODEV。+pids しなおすと数えなおし (max は max、events は 0、peak はいまの数)。
  cgroup.stat に nr_subsys_pids (自分と子孫の生きている入れもの) と nr_dying_subsys_pids、/proc/cgroups に
  "pids 0 (cgroup の数) 1"
- 数える: pids.current はその cgroup と子孫のタスク (スレッドも 1 つ。片づけていないゾンビの代表もまだ数え、終わった
  スレッドと autoreap のゾンビは数えない: Linux の pids_release までのもの。proc.rs の pids_counted)。とっておかず、
  読むたびに数える (NPROC は 512)。消した cgroup に残ったゾンビも、親から上で数える
- 止める: fork とスレッドを作るとき (proc.rs の clone が、ページ表を写す前に cgroup.rs の can_fork を呼ぶ。main.rs が
  register_fork_hook で置く)、子の入る cgroup (CLONE_INTO_CGROUP なら行き先) の入れものから根の手前まで、下から 1 つ足して
  pids.max をこえるところがあれば EAGAIN (Linux の pids_try_charge。こえなかった下のところの peak は上げたまま: しくじった
  fork でも peak は上がる)。pids.events は上限に当たったところとその上、pids.events.local はそこだけ。fork した入れもので
  はじめてしくじったときに kmsg へ "cgroup: fork rejected by pids controller in /パス"。pids.max は "max" か 0 から
  4194304 (Linux の kstrtoll: 0x と 8 進も。PIDS_MAX から上と負は EINVAL、あふれは ERANGE)。いまの数より下にもできる
- 移す: 上限は見ない。peak は Linux の pids_can_attach のとおり (1 つずつ行き先から上に足して、もとから上を引く: 共通の
  祖先は 1 つ多い時がある。pids を分けあうところどうしでは動かない)
- pids は threaded の controller なので、中にプロセスがいても +pids できる (子に中のものがいなければ。いれば EBUSY: Linux の
  cgroup_vet_subtree_control_enable)。そうするとその cgroup は thread root (cgroup.type が domain threaded) になり、子は
  domain invalid (移せない: EOPNOTSUPP)。+pids していて子に中のものがいる cgroup へは移せない (EBUSY: no internal
  process。Linux の cgroup_migrate_vet_dst。CLONE_INTO_CGROUP も同じ)
- pids_localevents でかぶせると (はじめの namespace で。かぶせるたびにそのとおり: mountinfo にも出る)、pids.events と
  pids.events.local はどちらも、その入れもので fork にしくじった数 (v1 と同じ見え方)。そのあいだの失敗は max に数えない
- test/pids.c (root で: test/ldiff.sh --root pids) は Linux 7.4-rc4 と 224 行同じ (root、files、fork、migrate、control、
  local。同じ VM でくりかえしても同じ)。手本に CGROUP_PIDS を足しても test/cgroup.c は 287 行同じ (/proc/cgroups の
  pids の行と cgroup.stat の nr_subsys_pids が増えた)、listns、pidfdinfo、procpid も同じ

### cgroup のファイルの知らせ (2026-12-01)

doc/todo.json の cgroup ののこりから。systemd は cgroup.events を inotify (IN_MODIFY) で見張り、中が空になった (populated 0)
ことや凍ったこと (frozen 1) を知る。poll の POLLPRI で待つものもある。Linux の cgroup のファイルは kernfs なので、その
しくみ (kernfs_notify と kernfs_generic_poll) に合わせた:

- 知らせの数: ファイルごとに 1 から (Linux の kernfs の on->event)。開いた口は、位置 0 から読んだときの数を覚える (開いた
  ばかりは 0: of->event)。数がちがえば poll は DEFAULT_POLLMASK に POLLPRI と POLLERR も (epoll の EPOLLPRI、select の
  exceptfds も)。なので、開いたばかりの口は、知らせのないファイル (cgroup.procs など) でも読むまで PRI。cgroup.procs と
  cgroup.threads は 1 行ずつ作るので、なにも読めなければ消えない (Linux の kernfs_seq_show は行ごと)。位置 0 でない読み
  (終わりでの read) でも消えない。消えたファイル (rmdir、-pids) はいつも PRI と ERR。vfs の Inode に poll_event と
  poll_seen を足し、OpenFile が seen_event を持つ。epoll にも入れられる (前はふつうのファイルとして EPERM)
- 知らせるとき: cgroup.events は populated か frozen が変わった cgroup とその祖先 (Linux の cgroup_update_populated と
  cgroup_update_frozen)。proc.rs の fork (clone の終わり)、exit (ゾンビになったとき: Linux の cgroup_exit)、
  freeze_while_frozen (凍った・とけた) が cgroup.rs の changed を呼ぶ (main.rs が register_cgroup_changed で置く。根の
  cgroup のものは何もしない)。cgroup.procs に書いて移したとき (もとと行き先)、cgroup.freeze に書いたとき (子孫も)。
  凍らせている中に mkdir したものは、はじめから凍っていて知らせない。pids.events は上限に当たった入れものから上、
  pids.events.local はそこだけ。pids_localevents なら fork にしくじった入れものの 2 つ
- inotify: そのファイル (見張っていれば) と cgroup のディレクトリ (名前つき) へ IN_MODIFY。Linux は 20 ms に 1 度に
  まとめることがある (cgroup_file_notify の CGROUP_FILE_NOTIFY_MIN_INTV)。aios はそのたびに
- test/cgevents.c (root で: test/ldiff.sh --root cgevents) は Linux 7.4-rc5 と 140 行同じ (populated、epoll と select、
  frozen、親と子、fork と exit、pids.events と pids_localevents。inotify はとどいたものの名前の順)。cgroup、pids、epoll、
  epollctl、fasync、pidfdinfo も同じ。まだ: sysfs のファイル (Linux は kernfs なので、開いたばかりは同じく PRI) は前のまま

### threaded の cgroup (2026-12-02)

doc/todo.json の cgroup ののこりから。cgroup v2 では、ふつうプロセスのスレッドはみな同じ cgroup にいるが、threaded の
controller (Linux では cpu、cpuset、perf_event、pids) のためには、スレッドを subtree の中にばらばらに置ける (Linux の
kernel/cgroup/cgroup.c の cgroup_enable_threaded ほか)。前は cgroup.type に threaded を書くと EOPNOTSUPP だった:

- 型: cgroup に dom (Linux の dom_cgrp: threaded なら入っている domain、0 は自分) を持たせた。cgroup.type は threaded、
  domain invalid (自分か祖先が threaded、または根でない祖先が thread root)、domain threaded (threaded の子がいるか、
  タスクがいて threaded の controller を子に渡している: thread root)、domain の 4 つ。threaded の中に作ったものと、
  thread root の domain の子は domain invalid (threaded にすれば使える)
- threaded にする: cgroup.type に "threaded" (前後の空白はよい。ほかの言葉は EINVAL、もう一度は何もしない、domain には
  戻せない)。中にプロセスがいる、親の domain が domain invalid か、中のものがいる domain の子を持つ (Linux の
  cgroup_can_be_thread_root。根は mixable なのでかまわない) なら EOPNOTSUPP。thread root そのものも threaded にできて、
  そのときは threaded の子孫もいっしょに新しい domain へ。threaded の子をみな消すと thread root は domain に戻る
- 移す: cgroup.threads は同じ domain の中だけ (ほかは EOPNOTSUPP)。行き先の domain が domain invalid なら EOPNOTSUPP、
  threaded の行き先は no internal process を見ない (Linux の cgroup_migrate_vet_dst)。CLONE_INTO_CGROUP も同じ。
  threaded のスレッドが作ったスレッドや fork した子はそこに生まれる
- プロセスは domain のもの: domain の cgroup.procs は threaded の子孫にいるプロセスも見せる (Linux の
  CSS_TASK_ITER_THREADED)。threaded の cgroup.procs は読むと EOPNOTSUPP だが、書くとプロセスのスレッドをみなそこへ。
  cgroup.kill は threaded では EOPNOTSUPP
- pids: threaded の cgroup にもスレッドがいるまま +pids できる。domain invalid には EOPNOTSUPP
  (cgroup_vet_subtree_control_enable)。スレッドがばらばらにいるプロセスを移すとき、pids.peak は Linux の pids_can_attach
  のとおり 1 つずつ: もとの cgroup (css_set) がリーダーからスレッドの順に出てきた順のまとまりで数え、どのタスクも
  pids の入れものが変わらなければ数えない (Linux はそのとき pids の can_attach を呼ばない)。前は「もとは 1 つ」として
  いた
- test/threaded.c (root で: test/ldiff.sh --root threaded) は Linux 7.4-rc5 と 197 行同じ (くりかえしても)。cgroup、
  pids、cgevents も同じ

### cgroup v2 の cpu controller (2026-12-02)

doc/todo.json の cgroup ののこりの controller から cpu を (Linux の kernel/sched/core.c の cpu_files と fair.c の
CFS_BANDWIDTH)。systemd の CPUWeight / CPUQuota、runc / crun の --cpus と --cpu-shares、aibox が使う。手本の
test/linux.config に CGROUP_SCHED、FAIR_GROUP_SCHED、CFS_BANDWIDTH を足した (ふつうの配布の Linux も入れる。RT_GROUP_SCHED
は配布の Linux も切る)。cpu も threaded の controller なので、きのうの threaded の cgroup のきまりがそのまま使える:

- 使えるようにする: 根の cgroup.controllers は "cpu pids" (Linux の ssid の順)。cgroup.subtree_control は controller の
  ビットにした (前は pids の印 1 つ)。書くときは Linux の cgroup_subtree_control_write のとおり、controller の順に
  ENOENT (親が渡していない) と EBUSY (子が渡している) を見る。+cpu で子に cpu.weight、cpu.weight.nice、cpu.idle、cpu.max、
  cpu.max.burst (0644。持ち主は作った人。根にはない)。cgroup.stat に nr_subsys_cpu と nr_dying_subsys_cpu、/proc/cgroups に
  cpu の行
- 重み: cpu.weight は 1〜10000 (ほかは ERANGE、kstrtoull でなければ EINVAL)。中では Linux の shares (100 が 1024: 近いほうへ
  まるめる) で持ち、cpu.weight.nice (-20〜19) は shares を nice の重みにする。読むといちばん近い nice (同じだけ近ければ小さい
  nice: 37 は 4)。cpu.idle は 0 か 1 (ほかは EINVAL)。1 で重み 3 (cpu.weight は 1、nice は 19)、そのあいだは重みを書けない
  (EINVAL)、0 にもどすと 100
- 上限: cpu.max は "quota period" (µs。Linux の sscanf の "%20s %llu" のとおり、はじめの言葉は数か "max"、期間が読めなければ
  前のまま、"50000x" は 50000)。1 ms より短いもの、1 秒より長い期間、MAX_BW (2^44 - 1) をこえるもの、quota より大きい
  cpu.max.burst は EINVAL。cpu.stat に nr_periods、nr_throttled、throttled_usec、nr_bursts、burst_usec (自分の上限で止めた
  ものだけ。根も 0 で出す)、cpu.stat.local に throttled_usec (祖先の上限で止められた時間も)
- スケジューラ: proc.rs の account_tick が、根でない cpu の入れものがあるときだけ、cgroup.rs の cpu_tick を呼ぶ (main.rs が
  register_cpu_hooks で置く)。重みは、スレッドの nice の重みに、根の手前までの入れもの (cpu を持つ祖先) ごとの取り分
  (入れものの shares / その中で走れるタスクの重みと、走れるものがいる子の入れものの shares の和) をかけたもの。aios の
  recent は重みに比べて増えるので、これで Linux の階層の CFS を 1 つの CPU に並べたときと同じ取り分になる。上限は、走った
  時間を上限のある入れもの (祖先も) につけ、Linux と同じく 5 ms ずつ借りて、借りられなければ止める (pick と runnable_here
  が選ばない。走っているものはゆずらせる)。期間の終わり (cpu0 の tick: timer::every) に quota を足し (前の期間に
  quota より多く使っていれば burst に数える)、止めていたものに足りる分をわたしてとき、眠っている CPU を起こす。2 つの
  期間続けて借りなければ期間を数えるのをやめる (Linux の cfs_b->idle)。ちがい: Linux は CPU ごとの cfs_rq で借り、tick
  より細かく数える。aios は 1 つにまとめ、10 ms の tick で数える
- test/cpucg.c (root で: test/ldiff.sh --root cpucg) は Linux 7.4-rc5 と 228 行同じ (くりかえしても。手本が 1 CPU でも
  LINUX_SMP=4 でも)。上限 20% のとき
  使った時間は Linux 19%、aios 20%、cpu.weight 300 と 100 の比は Linux 2.9 倍、aios 2.7 倍、idle はどちらも 0%
  (CPU 0 だけで回すもの。時間はおおまかな幅で出す)。cgroup、pids、cgevents、threaded も、cpu を入れた手本と同じ

### cgroup v2 の memory controller (2026-12-03)

doc/todo.json の cgroup ののこりの controller から memory を (Linux の mm/memcontrol.c と mm/page_counter.c)。systemd の
MemoryMax / MemoryHigh、runc / crun の --memory、aibox が使う。手本の test/linux.config に MEMCG を足した (ふつうの配布の
Linux も入れる)。MEMCG は BLK_CGROUP を選ぶので、io controller も (io.stat だけ: 手本に io の方針 (IOCOST、
BLK_DEV_THROTTLING) はない)。memory と io は domain の controller なので、threaded のきまりも変わる:

- 使えるようにする: 根の cgroup.controllers は "cpu io memory pids"。+memory で子に memory.current、peak、min、low、high、
  max、events、events.local、stat、oom.group、reclaim (0200) と memory.swap.current、high、max、peak、events (16 こ)。
  根には memory.stat と memory.reclaim と io.stat。+io で子に io.stat (空)。/proc/cgroups は v1 にもあるものだけ: cpu、
  blkio (io の v1 の名前)、pids (memory は MEMCG_V1 がないので出ない)。/sys/kernel/cgroup/delegate に memory.oom.group と
  memory.reclaim。マウントの memory_localevents (memory.events を events.local のように)、memory_recursiveprot、
  memory_hugetlb_accounting はオプションに見せる
- domain の controller: threaded の cgroup の cgroup.controllers には出ない (threaded の controller の cpu と pids だけ)、
  thread root で +memory は EOPNOTSUPP、タスクのいる cgroup で +memory は EBUSY (no internal process)、+memory した
  cgroup は threaded にできない、threaded にした cgroup の memory.* は消える。根の子は根が mixable なので threaded になれる
- 数える (memcg.rs、新しい extra): 入れものごとに使っているページの数 (Linux の page_counter: 子孫のものもふくみ、
  charge は根の手前まで足す)、いちばん多かったとき、memory.stat の数、memory.events。ページ (kalloc の番号) ごとに持ち主の
  入れものと種類を 16 ビットで持ち (Linux の folio の memcg_data)、kalloc::free が外す。数えるのは無名のページ (フォルトで
  作ったもの、COW の写し、スワップから戻したもの)、ユーザーのページ表 (memory.stat の pagetables と kernel)、tmpfs (shmem と
  file)。ページキャッシュとカーネルのスタック、slab は数えない (ちがい)。タスクの入れものは Proc の memcg (domain から上で
  memory を持つはじめのもの: 移す・+memory / -memory のたびに cgroup.rs がなおす)。移っても charge はもとのまま (Linux の
  v2 と同じ)。-memory / rmdir した入れものは、ページがなくなるまで残る (cgroup.stat の nr_dying_subsys_memory と、消した
  cgroup の nr_dying_descendants)。ページフォルトの速い道 (大きなロックなし) は memory.high もこえないときだけ charge する
- memory.max: こえる charge は大きなロックの道で events の max を数え、aios は入れものの中だけの回収をしないので oom を
  数えて OOM で殺す (Linux の mem_cgroup_out_of_memory: 中のプロセスで badness のいちばん大きいもの、同じならあとのもの。
  上限は memory.max とスワップ)。前に殺したものがまだ終わっていなければ待つ。殺されたのが自分ならシグナルの道で終わり、
  でなければ少し待って同じ命令から。memory.oom.group なら、殺したものの入れものから上で oom.group のいちばん上の中のみなを
  (殺したものも、もう一度 oom_kill に数える: Linux と同じ)。events は入れものと根の手前までに、events.local はそこだけ。
  memory.max を中のものより小さくすると、下回るまで oom を数えて殺して待つ
- memory.high: こえて charge したら (Proc の memcg_high)、ユーザーへ戻る前に、こえている入れものの events に high を数え、
  Linux の calculate_high_delay のとおり (こえた割合の 2 乗、10 ms までは待たない、2 秒まで) 待たせる
- 書きかた: memory.max / min / low / high / swap.max / swap.high は Linux の page_counter_memparse (前とうしろの空白を
  とって "max" か、simple_strtoull の base 0 と K / M / G / T / P / E、ページに切り捨て、あふれは max。1.5M、-1、MAX は
  EINVAL)。memory.oom.group は 0 か 1、memory.reclaim は "量 [swappiness=0〜200|max]" (0 のほかは EAGAIN: 回収しない。根は
  ページキャッシュを捨てる)。memory.peak と memory.swap.peak は口ごと (何か書くとその口だけ今の数から。ほかの書いた口は
  それまでの local の watermark を下回らない: Linux の peak_write)。memory.current、stat、events に書くと EINVAL
- memory.stat は Linux の memcg_stat_format の言葉と順 (anon から swpout_zero まで 54 こ)。数えないものは 0、無名と shmem は
  みな inactive_anon。根はシステムぜんたい (Linux の根の memcg は charge しないページも数える)
- test/memcg.c (root で: test/ldiff.sh --root memcg) は Linux 7.4-rc5 と 360 行同じ (root、files、parse、charge、tmpfs、
  oom、high、threaded。数はおおまかな幅で: Linux は 64 ページずつ charge して先にとっておく。aios は 1 ページずつ:
  えらんだちがいの memcg-exact-charge)。手本を変えたので、cgroup、
  pids、cgevents、threaded、cpucg も見なおした (cgroup.c の /proc/cgroups に blkio が出るのをなおして同じ)。前に
  使えない controller として書いていた +memory は +rdma に (EINVAL)

あわせて見つけた OOM のまちがい: test/oomfault で hog を殺したあと、ほかのものまで殺していた (前のカーネルでは親の
oomfault (272 ページ) が殺されて落ち、memory のあとではジョブのシェル (83 ページ) が殺されて ldiff の .st が書かれなかった)。
exit はページ表を外して DEFERRED に置き、ゾンビになってから、CPU が大きなロックを放したところでページを返す。oom::dying は
ゾンビを見ないので、そのすきにページの取れなかったフォルトが「前の相手はもう終わった」とみて、次にいちばん大きいもの (aios の
badness は持っているページだけなので、スワップに出ている親より小さなシェルのほうが大きい) を殺していた。返している途中の表の数
(vm::RELEASING) を数え、0 でないあいだは前の相手がまだとみて待つ (Linux の oom_evaluate_task も、殺したものの mm が
片づく (MMF_OOM_SKIP) まで次を選ばない)。なおしたあとは hog だけが殺され、oomfault は Linux と同じ ok (exit 0。hog の
大きさと書けた量は VM の RAM による)。

### 長い並び (op 150) で見つけた 4 つ (2026-11-23)

sysdiff を 7.4-rc4 で、ext4 の種 10301〜10600 と tmpfs の種 10001〜10300 (どちらも op 150) にのばして見つけたもの:

- tmpfs のディレクトリを lseek で DIR_OFFSET_EOD (S32_MAX) より先 (2^40 など) にして getdents64 すると、Linux は 0 (終わり。
  offset_readdir は ctx->pos が EOD より小さいときだけたどる)。aios は EOD ちょうどのときだけ終わりとしていたので、先頭から
  みな返した。EOD かその先は読まない
- ふつうのファイルの FIONREAD (大きさ - 位置) が int に入らないとき、Linux は INT_MIN か INT_MAX にする (do_vfs_ioctl の
  clamp_t)。aios は下の 32 ビットを返していた (2^40 の先では 0 になった)
- 一度つながった TCP が RST で閉じたあと bind しなおす (相手のポートが 0 にもどる: Linux の __inet_bind も) と、aios は
  そこへの send を ENOTCONN (aios がえらんだちがい send-notconn の「一度もつないでいない」) にしていた。Linux はつながった
  ことのあるものは EPIPE。aios は「つながったことがあるか」を相手のポートで見ていたのを、ソケットの印 (ESTABLISHED になったら
  立て、AF_UNSPEC の connect で下ろす) にした。connect にしくじったときに相手のポートを 0 にもどすこと (前にそのためだけに
  入れた、Linux とちがうところ) もやめた
- 手本の Linux のまちがい udp-cork-dst (下の表): つないだ UDP で、ほかのあて先へ MSG_MORE でためはじめると、それを出した
  あとも、あて先なしの write や send がためたときのあて先へ行く (Linux の udp_sendmsg は、つないだものの近道で
  inet->cork.fl をそのまま使い、cork.fl はためはじめたときのあて先のまま)。Linux で、つないだ UDP の q に MSG_MORE で z へ
  1 バイト、つづけて 4096 バイト (ここで出る)、そのあと write で 5000 バイト送ると、z が 4097 と 5000 を受け、つないだ相手は
  なにも受けない。aios はつないだ相手が 5000 を受ける

あわせて sysdiff.c は、case の終わりに開いている TCP を SO_LINGER 0 (RST) で閉じる: TIME_WAIT (60 秒) がのこると、あとの
case が乱数の口 (UDP がもらった口) へ TCP を bind したときに、たまたま EADDRINUSE になる (300 case を続けて動かすと 1 つ
出た。その case だけ動かすと同じ)。これで ext4 の 10301〜10600 と tmpfs の 10001〜10300 (op 150) は 300 case が同じ。

### マウントの番号と st_dev (/proc/PID/mountinfo、statx の STATX_MNT_ID)

systemd、findmnt、psutil、コンテナの道具は、マウントを /proc/self/mountinfo で知り、statx の stx_mnt_id と
STATX_ATTR_MOUNT_ROOT で「ここがマウントの根か」を見分ける。aios にはどれもなく、stat の st_dev はどのファイルシステムでも 1
だった (cp や tar は (dev, ino) で同じファイルかを見るので、ちがうファイルシステムの同じ番号のものを同じとみなしうる)。
Linux 7.4-rc1 の fs/proc_namespace.c (show_mountinfo) と fs/stat.c と同じに (kernel/src/vfs.rs):

- st_dev はファイルシステムごと: ブロックデバイスの上のもの (ext4、vfat) はその番号 (ルートの ext4 は 254:2)、ほかは
  Linux の名前のないものと同じく major 0 (minor はファイルシステムの番号から)。ソケット、パイプ、anon_inode、pidfd は
  それぞれの中の dev。statx の stx_dev_major / minor、fdinfo の epoll と inotify の sdev もそれで
- マウントに番号 (21 から。namespace を写すと新しい番号: Linux の copy_tree)。`/proc/PID/mountinfo`: 番号、親 (マウント先を
  ふくむ前のマウント。ルートの親は自分)、major:minor、根 (bind マウントは、もとのファイルシステムの中のパス)、マウント先
  (そのプロセスの chroot の根から。外のものは出さない)、`rw` か `ro` と `relatime`、`-` 種類 もと `rw` か `ro`。名前の空白、
  タブ、改行、\ は 8 進 (`\040`)。伝わり方 (shared: など) は、aios のマウントはいつも private なので出さない
- bind マウントのもとと種類は、もとのファイルシステムのもの (前は もと が "/パス"、種類が "none": /proc/mounts も)。
  MS_BIND|MS_REC (rbind) は、もとの下のマウント (もとをふくむマウントより上に重なっているもの) も写して、新しい番号で
  同じところの下へ (Linux の copy_tree。写すのは置く前。前は MS_REC を見ず、下のマウントはつれていかなかった)
- statx はいつも STATX_MNT_ID と stx_mnt_id (STATX_MNT_ID_UNIQUE を頼めば 2^31 + 番号)、マウントの根なら
  STATX_ATTR_MOUNT_ROOT (attributes_mask にはいつも)。fdinfo の mnt_id もマウントの番号 (開いたときのパスで)
- 大きなロックなしの stat の表 (statc) にも dev とマウントを (1 つの覚えは 64 語のまま: rdev と dev をカーネルの形の
  32 ビットずつで 1 語に、通るディレクトリの上限を 22 から 21 に)。覚えにない名前をルートの ext4 で引いたときは、ルートの
  ext4 が / にしか見えていなければルートのマウント。bind で同じファイルシステムがいくつにも見えているときは、statx は
  ふつうの道へ

`test/mountinfo.c` (75 行: 行の形、親、st_dev と major:minor、statx と fdinfo の番号、ユーザーとマウントの namespace の
中の tmpfs・bind・ro・umount・空白の名前、ほかのプロセスの /proc/PID/mountinfo) は Linux 7.4-rc1 と 1 バイトもちがわない
(`test/ldiff.sh mountinfo @home /tmp`。表の中身は Linux と aios でちがうので、番号はじかに出さず、そろい方を出す)。
まだ: nosuid、nodev、noexec などのマウントの印 (aios は見ていない)、ファイルシステムの印 (tmpfs の size= など)、
listmount / statmount。

### pidfd のことを答える口 (/proc/PID/fdinfo、PIDFD_GET_INFO、pidfd_getfd、pidfd_send_signal)

systemd の pidfd_get_pid は ioctl の PIDFD_GET_INFO で pidfd の指すプロセスを聞き、なければ /proc/self/fdinfo/N の `Pid:` を
読む。aios はどちらもなかった (/proc/PID/fdinfo そのものがなかった)。Linux 7.4-rc1 の fs/pidfs.c、fs/proc/fd.c、
kernel/signal.c、kernel/pid.c と同じに (kernel/src/pidfd.rs を足した。core):

- `/proc/PID/fdinfo/` (040555。一覧は fd/ と同じ) と `fdinfo/N` (0100444。読めるのは ptrace で READ できる人): `pos`、
  `flags` (8 進。fd の FD_CLOEXEC は O_CLOEXEC として)、`mnt_id`、`ino` (fstat の st_ino と同じ) と、ものごとの行: pidfd の
  `Pid:` と `NSpid:` (片づけられたら -1、見えなければ 0)、eventfd の `eventfd-count` (16 けたの 16 進) と `-id`、
  `-semaphore`、timerfd の `clockid`、`ticks`、`settime flags`、`it_value` (のこり)、`it_interval`、epoll の `tfd:` の行
  (EPOLLERR と EPOLLHUP はいつも入る)、inotify の `inotify wd:` の行、AF_UNIX の `scm_fds` (受ける行列の SCM_RIGHTS の数)。
  mnt_id はマウントの番号 (上の「マウントの番号と st_dev」)。inotify の file handle (`fhandle-bytes` など) はまだ
- `flags` と F_GETFL は、open で開いたもの (ファイル、デバイス) に 64 ビットの Linux がいつも足す O_LARGEFILE を見せる
  (しまうものは変えない: 棚の速い open は口をくらべるので)。O_PATH は O_PATH、O_DIRECTORY、O_NOFOLLOW だけ
- `PIDFD_GET_INFO` (`_IOWR(0xFF, 11, struct pidfd_info)`。大きさは 64、72、80、88 の版で、それより小さければ ENOTTY、
  大きければ知らない続きを 0 に): いつも番号 (pid、tgid、ppid) と資格情報、頼まれれば COREDUMP (PR_SET_DUMPABLE からの印:
  1 なら USER、0 なら SKIP) と SUPPORTED_MASK (0xff)。入らない欄の印は落とす。片づけられたあとは EXIT だけ (頼まなければ
  ESRCH): exit_code は wait の status で、片づけたとき (proc の free_slot) に覚える。Linux と同じく、それまでに pidfd を
  開いていたものだけ (pidfd がみな閉じたら忘れる)。ゾンビのあいだはまだ EXIT はない。CGROUPID はいつも (いる cgroup の
  ディレクトリの ino。片づけたあとの EXIT には、そのときの cgroup: 2026-11-25、test/pidfdinfo.c は CGROUPS の手本でも
  同じ)。namespace の fd を返す PIDFD_GET_*_NAMESPACE はまだ (ENOTTY)
- pidfd の st_ino はプロセス (スレッド) ごと (aios の pid は使いまわさないので番号そのもの。同じものを指す pidfd は同じ ino)
- `pidfd_getfd` (438): 相手の fd を写して close-on-exec で受けとる。ptrace で ATTACH できる相手だけ (実の uid と gid が
  相手の 3 つの id と同じで dumpable、でなければ CAP_SYS_PTRACE。landlock と AppArmor の ptrace の決まりも)。ゾンビは ESRCH
- `pidfd_send_signal` の flags (THREAD、THREAD_GROUP、PROCESS_GROUP のどれか 1 つ。PROCESS_GROUP は pidfd の指すプロセスの
  番号のグループへ) と siginfo (si_signo がちがえば EINVAL、ほかのプロセスへはカーネルの si_code (0 以上と SI_TKILL) は
  EPERM)。info がなければ THREAD は SI_TKILL、ほかは SI_USER。pidfd のかわりの PIDFD_SELF_THREAD (-10000) と
  PIDFD_SELF_THREAD_GROUP (-10001)。pidfd でない fd は EBADF (前は EINVAL)
- ついでに足したもの: `prctl(PR_GET_DUMPABLE / PR_SET_DUMPABLE)` (持ちもの (mm) ごと、fork で引き継ぎ。いつ変わるかは
  下の「dumpable と /proc/PID の持ち主」)。epoll に poll のできないもの (ディレクトリ、ext4 や tmpfs のふつうのファイル、/dev/null と
  /dev/zero、ブロックデバイス) を入れるのは EPERM (前の aios は入れて、いつも読める・書けると答えていた)

`test/pidfdinfo.c` (176 行: fdinfo を 13 種類の fd で、PIDFD_GET_INFO を自分・子 (動いている、ゾンビ、片づけたあと)・
スレッドと 4 つの大きさで、pidfd_getfd、pidfd_send_signal の flags と siginfo) は Linux 7.4-rc1 と 1 バイトもちがわない。
番号 (pid、ino、mnt_id) と uid はじかに出さず、あてはまるかを出す。

### dumpable と /proc/PID の持ち主

root から uid を変えたプロセスの中を、もとの人が見たり書いたりできないようにするしくみ (Linux の commit_creds、
begin_new_exec、task_dump_owner、__ptrace_may_access)。dumpable は持ちもの (mm) ごと (CLONE_VM の相手と分けあう)。

- 変わるとき: euid か egid が変わると (setuid、setresuid、setreuid と gid のもの。capability も aios では euid で決まる)
  `fs.suid_dumpable` (既定 0) に。setgroups や、同じ値への set*id、ruid と suid だけの変更では変わらない。exec では 1 に
  もどるが、exec の前の euid と uid (egid と gid) がちがう、プログラムかインタプリタ (ld.so) が読めない (Linux の
  would_dump)、setuid / setgid で euid / egid が変わったときは `fs.suid_dumpable`。`PR_SET_DUMPABLE` は 0 と 1 だけ
- /proc/PID の持ち主: そのプロセスの euid と egid。dumpable が 1 でなければ root (dr-xr-xr-x のディレクトリ: /proc/PID、
  task、fdinfo はそのまま)。なので uid を変えたあとは、自分の loginuid や uid_map を書けず、environ (0400) を読めない
  (`prctl(PR_SET_DUMPABLE, 1)` でもどる)。/proc/PID/fd は root のものになっても自分のプロセスなら入れる
  (proc_fd_permission)
- ほかのプロセスの environ、maps、cwd、root、exe、fd、fdinfo、ns の口と pidfd_getfd: 自分の euid と egid が相手の 3 つの
  uid と gid とみな同じで、相手が dumpable なときだけ (でなければ CAP_SYS_PTRACE)。それから landlock と AppArmor の ptrace。
  maps、environ、fdinfo/N は開くときに見る (Linux と同じ。前の aios は読むときに見て、maps は uid を見ていなかった)
- ついでに Linux とそろえたもの: environ と stack は 0400、comm は 0644 で書ける (同じスレッドグループから。はじめの
  15 バイト)、fd/N のリンクの mode は開いた口しだい (読めれば r-x、書ければ -wx)

`test/dumpable.c` (root で: 自分の資格を変える、変わらない・もどすだけのとき、ほかのプロセスから、exec のあと (読めない
プログラム、setuid のもの)、`fs.suid_dumpable` 2) は Linux 7.4-rc1 と同じ (82 行)。

### fsuid と fsgid

ファイルの許しと、作るものの持ち主に使う id (Linux の fsuid / fsgid。cred.rs)。前の aios は euid と egid を使い、setfsuid は
euid を返すだけだった。

- set*uid / set*gid で euid / egid にそろう (何も変わらない setresuid / setresgid は、Linux と同じく何もしない: euid が
  fsuid とちがえばそろえる)。setreuid の実 uid は、いまの uid か euid へだけ (前の aios は suid へも許していた)。exec でも euid / egid に。setfsuid / setfsgid は、uid・euid・suid・fsuid (gid のもの) の
  どれかへか、CAP_SETUID (CAP_SETGID) なら変える。答えはいつも前の値で、-1 と namespace で見えない番号は問うだけ
- ファイルの capability (CAP_CHOWN、DAC_OVERRIDE、DAC_READ_SEARCH、FOWNER、FSETID、LINUX_IMMUTABLE、MKNOD、MAC_OVERRIDE:
  Linux の CAP_FS_SET) は Cred の `fs_caps` で: fsuid を 0 からほかにすると外れ、0 にもどすと permitted (`cap_perm`: uid・
  euid・suid のどれかが 0 のあいだ) から入る (euid が 1000 でも)。euid が 0 からほかになると外れ、0 にもどると permitted に。
  exec で euid が 0 なら入る。ほかの capability はいままでどおり euid が 0 か。Linux と同じくせ: euid が 0 のまま
  setresuid で fsuid を 0 にもどしても、外れたファイルの capability はもどらない
- fsuid / fsgid で見るもの: ファイルの許し (generic_permission。access(2) は実の id)、組 (in_group_p は fsgid)、作るもの
  (ファイル、ディレクトリ、ソケット、パイプ、memfd) の持ち主、sticky、chown / chmod / utimes / O_NOATIME / FS_IOC_SETFLAGS
  の持ち主、AppArmor の owner、ほかのプロセスの /proc の口 (PTRACE_MODE_FSCREDS)、/proc/PID/status の Uid / Gid の 4 つめ、
  PIDFD_GET_INFO、audit の fsuid= fsgid= とルールの FSUID / FSGID / 比べかた。変われば dumpable も (commit_creds)

`test/fsuid.c` (root で: root の setfsuid と setfsgid、そのあとの許しと持ち主、外れた capability が setresuid でもどらない
こと、exec、euid 1000 から fsuid 0 にしたとき、ふつうの人、dumpable) は Linux 7.4-rc1 と同じ (55 行)。

### execveat

前の aios は execveat がなく ENOSYS だった (glibc の fexecve は /proc/self/fd/N の execve にもどる)。いまは Linux の
do_execveat_common と同じ (syscall.rs の `sys_execveat`、sysfile.rs の `exec_open`、exec.rs の `Target`):

- 名前を写すところで、空の名前は AT_EMPTY_PATH のときだけ (ほかは ENOENT)、それから flags (AT_SYMLINK_NOFOLLOW、
  AT_EMPTY_PATH、AT_EXECVE_CHECK のほかは EINVAL)、それから開く: dirfd からの名前 (EBADF、ENOTDIR)、空なら fd
  そのもの (O_PATH も。ふつうのファイルでなければ EACCES)、AT_SYMLINK_NOFOLLOW なら終わりのシンボリックリンクは ELOOP。
  引数と環境を写すのは開いたあと (読めなければ EFAULT)
- fd からの名前 (dirfd が AT_FDCWD でなく、名前が / で始まらない) は /dev/fd/N か /dev/fd/N/NAME になる
  (bprm->filename: AT_EXECFN と、#! のインタプリタにわたすスクリプトの名前)。dirfd が O_CLOEXEC なら、exec の
  あとは開けないので #! のスクリプトは ENOENT。comm はその名前の終わりの部分で、名前が空ならファイルの名前
  (Linux の comm_from_dentry)。execve でも AT_EXECFN ははじめの名前のまま (前は #! のインタプリタの名前だった)
- AT_EXECVE_CHECK (Linux 6.14): Landlock、ふつうのファイルで x があるか、AppArmor の移りかたまでをたしかめて 0 (中は
  見ないので、スクリプトも 0)
- #! のインタプリタと PT_INTERP の ld.so は cwd から開き (Linux の open_exec)、audit の PATH に名前を足す。ld.so を開けない
  ときの答えは、前の ENOENT だけでなく、開けなかったわけ (Linux と同じ)

`test/execveat.c` (23 の場合: 名前と fd と flags、まちがいの答え、exec したあとの comm と AT_EXECFN と引数) は
Linux 7.4-rc1 と同じ (46 行)。

### CPU の時計 (clock_gettime、clock_getres、timer_create)

前の aios は clock_gettime の CPU の時計にも起動からの時間を返し (glibc の `clock()` もまちがう)、知らない時計も 0、
clock_getres はいつも 1 ns、timer_create は時計を見ずに壁の時間で鳴らしていた。いまは Linux の posix-timers と
posix-cpu-timers と同じ:

- CPU 時間: スレッドが走った時間を ns で足す (proc.rs の `cpu_ns`: スケジューラが走らせはじめた時刻 `ran_at` から、
  もどってくるまで。ユーザーもカーネルも: Linux の sum_exec_runtime)。終わったスレッドの分は代表の `cpu_dead_ns` へ
- 時計 (timer.rs の `clock_of`): 0 REALTIME、5 REALTIME_COARSE、8 REALTIME_ALARM、11 TAI は壁、1 MONOTONIC、
  4 MONOTONIC_RAW、6 MONOTONIC_COARSE、7 BOOTTIME、9 BOOTTIME_ALARM は起動から、2 PROCESS_CPUTIME_ID と
  3 THREAD_CPUTIME_ID は自分の CPU 時間。負のもの (`clock_getcpuclockid` と `pthread_getcpuclockid`: ~pid << 3 |
  スレッド 4 | SCHED 2 など) はその pid の CPU 時間で、pid 0 は自分。スレッドの時計は同じスレッドグループのものだけ、
  プロセスの時計は代表 (ゾンビも、回収されるまで)。終わったスレッド、回収したプロセス、which 3、fd の時計、知らない
  番号 (10、12 から) は EINVAL。PROF と SCHED は走った時間、VIRT はユーザーモードの tick
- clock_getres: CPU の時計 (SCHED) は 1 ns、ほかは 1 tick (10 ms: aios のタイマは tick の境めで鳴る。Linux も高精度
  タイマがなければ tick)
- 大きなロックなしの速い道は、壁・起動から・自分のスレッドの CPU の時計まで (ほかはふつうの道)。vDSO は 0、1、4〜7 だけ
- vDSO (kernel/src/vdso.rs) は Linux の arm64 のものと同じ形: soname `linux-vdso.so.1`、DT_HASH と DT_GNU_HASH、
  版の表 (DT_VERDEF と DT_VERSYM: 名前はみな `LINUX_2.6.39`)、`__kernel_clock_getres` (いつもシステムコール)
  `__kernel_rt_sigreturn` `__kernel_gettimeofday` (tz があればシステムコール) `__kernel_clock_gettime`。Go の runtime は
  版の表があるつもりで読むので、前 (clock_gettime だけで版の表なし) は Go のプログラム (gitea) が起きてすぐ番地 0x2 で
  落ちていた。`__kernel_getrandom` (Linux 6.11 からの vgetrandom、2026-11-15): (NULL, 0, 0, params, ~0) で状態の大きさ
  (144) と mmap の prot (読み書き) と flags (MAP_DROPPABLE | MAP_ANONYMOUS) を返し、状態がページをまたげば -EFAULT。
  乱数は Linux は状態の ChaCha20 で vDSO の中で作るが、aios はいつも getrandom のシステムコールで (答えは同じく乱数、
  速さはシステムコールのもの)。glibc 2.41 からがこれを使う。mmap に MAP_DROPPABLE (型 8: 無名だけ、fork した子では
  0 のページから (VM_WIPEONFORK)。Linux はメモリが足りなければ捨てるが、aios は捨てない) と、型のたしかめ (MAP_SHARED、
  MAP_PRIVATE、ファイルの MAP_SHARED_VALIDATE、無名の MAP_DROPPABLE のほかは EINVAL: 前は見ていなかった) を足した。
  test/vgetrandom.c が Linux 7.4 と 8 行同じ。PT_NOTE の「Linux」の注釈 (種類 0) に手本の Linux の版 (LINUX_VERSION_CODE、7.4.0: ns::LINUX_VERSION) も
  (動的にリンクした glibc は起きるときにここからカーネルの版を読む)。test/vdso.c (Go と同じ読み方) が Linux 7.4 と
  36 行同じ (`note Linux 7.4` も)。vDSO の値は、すぐ前の読むだけのページ ([vvar]) に
- timer_create: MONOTONIC_RAW と COARSE、fd の時計は EOPNOTSUPP、知らない時計は EINVAL、ALARM は CAP_WAKE_ALARM
  がなければ EPERM。CPU の時計のタイマは、その時計の ns で期限を覚え、tick ごとに見て鳴らす (Linux も tick ごと)。
  くり返しは、こえた分の回数を overrun に
- clock_nanosleep: 眠れない時計 (THREAD_CPUTIME_ID、MONOTONIC_RAW、COARSE、fd の時計) は EOPNOTSUPP、知らない時計は
  EINVAL、それから timespec を見る (読めなければ EFAULT、秒が負か ns が 10 億からは EINVAL: nanosleep も)。プロセスの
  CPU の時計 (2 と負のもの) は、その CPU 時間になるまで tick ごとに見て眠る (自分のスレッドの時計は EINVAL)
- ユーザーとカーネルの時間 (proc.rs の `sys_ns`): EL0 からの例外のうち、大きなロックの道と割り込みの入口から出口まで
  (スケジューラの切りかえでも閉じる) をカーネルの時間に、走った時間ののこりをユーザーの時間にする (Linux の
  VIRT_CPU_ACCOUNTING_GEN のように出入りで)。大きなロックなしの速い道 (getpid などのシステムコール、ページフォルト)
  は測らずユーザーの時間に入る: QEMU (TCG) では時計を読むのに 200 ns ほどかかり、そこでも測ると getppid が 4 割
  遅くなった。前の tick で数えるやりかたは、カーネルの中では割り込みを止めているので、カーネルの時間もユーザーのものに
  見えていた (stime はいつも 0)。getrusage の ru_utime / ru_stime (SELF、THREAD、CHILDREN)、times の tms_*、
  /proc/PID/stat と task/TID/stat の utime / stime / cutime / cstime はこれから。子の分は回収するときに親へ (子が回収した
  孫の分も: Linux の wait_task_zombie)
- rusage のほかの欄 (proc::usage。Linux の kernel/sys.c の getrusage): ru_minflt と ru_majflt (ページフォルト)、
  ru_nvcsw と ru_nivcsw (眠ってゆずったのと、走れるままゆずった切りかえ)、ru_inblock と ru_oublock (ブロックの読み書きを
  512 バイトで: ioac の read_bytes と write_bytes)、ru_maxrss (KiB)。終わったスレッドの数は代表スレッドへ (ru_dead)、
  回収した子の数は親へ (ru_child、子が回収した孫の分も)。SIGCHLD を無視して自動で片づいた子はつかない (Linux と同じ)。
  /proc/PID/stat の minflt・cminflt・majflt・cmajflt もこの数。ru_maxrss のもとは、ページ表が数えておく持っている
  ページの数 (vm::PageTable の rss: PTE にページを入れる・外すところで足し引き。ロックなしのフォルトと munmap も) と、
  munmap・MADV_DONTNEED・切りつめで外す前に合わせるいちばん多かったとき (hiwater: Linux の update_hiwater_rss)。exec で
  捨てるアドレス空間と、終わるスレッドのアドレス空間のそれはプロセスの maxrss に (Linux の sig->maxrss)。前は
  VmHWM を /proc/PID/status を読んだときにだけ合わせていた (munmap したあとに読むと、その前のいちばん大きなときが
  見えなかった)。ru_ixrss・ru_idrss・ru_isrss・ru_nswap は Linux と同じく 0。ru_msgsnd・ru_msgrcv・ru_nsignals は BSD
  と同じく数える (えらんだちがいの getrusage-fields)。
  test/rusage.c (ページを 1000 枚さわったときのフォルト、32 MiB さわって munmap したときの maxrss、スレッドの分と
  RUSAGE_THREAD、眠ったときの切りかえ、子と孫と WNOWAIT と自動で片づいた子、exec のまえの maxrss、fork した子、
  /proc/self/stat) は Linux 7.4-rc5 と同じ (16 行)

`test/cpuclock.c` (時計ごとの答え、CPU を使ったぶんだけ進むか、眠っていれば進まないか、ほかのスレッドと子と回収した
ものの時計、CPU の時計のタイマ) は Linux 7.4-rc1 と同じ (47 行。ALARM の時計は RTC があるかしだいなので見ない)。 `test/cputime.c` (clock_nanosleep の時計ごとの答えとプロセスの CPU の時計で眠ること、ユーザーで回したときと
/dev/zero を読んだときの utime / stime、子の時間) も同じ (34 行)。

### GPU の道 (DRM と virtio-gpu の 3D)

いまの aios の画面は virtio-gpu の 2D (gpu.rs、/dev/fb0) だけで、GL と Vulkan は CPU で描く (Mesa の llvmpipe と lavapipe)。
GPU で描くには、Linux と同じ DRM (/dev/dri/card0 と /dev/dri/renderD128、major 226) が要る。順番は:

1. 調べる (2026-11-12): Linux の VM で virgl を動かし、Mesa と libdrm が使う ioctl と /sys をとる (`test/drm-linux.sh`)
2. カーネルの DRM (drm.rs、extra) と virtio-gpu の 3D (2026-11-12): render の口 (renderD128) で、Mesa が virgl で描ける
3. Mesa の virgl: pkg/c/mesa に virgl と GBM を入れた (`-Dgallium-drivers=llvmpipe,virgl`、`-Dgbm=enabled`)。
   /dev/dri がなければ、いままでどおり llvmpipe で描く
4. たしかめ: `test/egldraw.c` (EGL の surfaceless と GLES2 で 64x64 に描いて読み返す。ドライバによらず同じ答え) と
   `test/drmrender.c` (render の口の ioctl の答え。Linux と同じ 18 行)
5. KMS (kms.rs と edid.rs、2026-11-12): card0 で画面に出す。PRIME (dma-buf) も。kmscube が virgl でも llvmpipe でも回る。
   `test/drmkms.c` (KMS の ioctl の答え) は Linux と同じ 35 行、modetest の出力もまるごと同じ
6. atomic (DRM_CLIENT_CAP_ATOMIC: Wayland の compositor の多くが使う) とカーソル (2026-11-14): `test/drmatomic.c` は
   Linux と同じ 39 行。aiwm も DRM の上で (atomic で映し、カーソルは cursor plane)。3D のない virtio-gpu でも
   Linux と同じく /dev/dri を置く (`LINUX_GPU=2d test/drm-linux.sh` の答えと同じ)
7. syncobj (2026-11-22): fence を入れる箱 (Vulkan と explicit sync の compositor が使う)。`test/drmsyncobj.c` は Linux と同じ
8. venus (Vulkan を virtio-gpu の上で: blob の資源と host_visible、context_init。QEMU 9.2 から)
9. 本物の機械

ためすには、ホストに画面 (X か Wayland。なければ Xvfb) を用意して、GL のある画面で起こす: `AIOS_DISPLAY=sdl,gl=on`
(bin/run.sh は画面に gl=on などがあれば virtio-gpu-gl-device にする)。中で `sudo modprobe virtio_gpu` と `ap -S mesa`。
`DISPLAY=:99 AIOS_DISPLAY=sdl,gl=on test/vm.py start --kernel . --www DIR` のあと、egldraw の renderer が
`virgl (LLVMPIPE (...))` (このマシンに GPU がなければ、ホストも llvmpipe で描く) になり、0 failed。

aios の作り (drm.rs):

- virtio-gpu があれば /dev/dri/card0 と renderD128 を置く。VIRTIO_GPU_F_VIRGL を持っていれば、起こすときに capset
  (GET_CAPSET_INFO) を聞く。3D がなければ render の口は Linux の virtio_gpu の 2D のきまり (コンテキストは作らない、
  GETPARAM の 3D_FEATURES は 0、GET_CAPS と EXECBUFFER と TRANSFER_FROM_HOST は ENOSYS、RESOURCE_CREATE は 2D の形だけで
  RESOURCE_CREATE_2D、TRANSFER_TO_HOST は TRANSFER_TO_HOST_2D)。Mesa の virgl はそこであきらめて llvmpipe で描く
  (`MESA-EGL: warning: DRI2: failed to create screen` も Linux と同じに出る)。/sys は sysfs.rs の add_chrdev (Linux の
  device_create のうち、libdrm が読むところ: /sys/dev/char/226:N、/sys/class/drm/NAME、/sys/devices/platform/ADDR.virtio_mmio
  の uevent と subsystem、drm/NAME の uevent と dev)
- 開くたびにコンテキストの番号を決め、はじめて使うときに CTX_CREATE (名前はプロセスの名前)。閉じたら、ハンドルを
  コンテキストから外して CTX_DESTROY
- BO (GEM のもの) はカーネルのページ。RESOURCE_CREATE で RESOURCE_CREATE_3D と ATTACH_BACKING と CTX_ATTACH_RESOURCE。
  mmap はそのページをそのまま (vm::Backing::Pages)。GEM_CLOSE やファイルを閉じて落ちた BO は、写しがなくなってから
  RESOURCE_UNREF してページを返す (reap)
- 命令はどれもホストが答えるまで待つ。SUBMIT_3D と TRANSFER には fence の印をつけるので、答えはホストが描き終えた
  とき。だから sync_file はいつも「終わった」、WAIT は待たない。長い SUBMIT_3D は大きなロックを放して待つ。キュー
  (と要求・応答のページ) は gpu.rs の SEND が守る (/dev/fb0 の 2D の命令もいっしょに)
- KMS (kms.rs): Linux 6.18 の virtio_gpu と同じ番号のもの (plane 33 と 34、crtc 37、connector 38、encoder 39、EDID の
  blob 40、/dev/fb0 の framebuffer 41、プロパティ 1〜36)。はじめは /dev/fb0 を映していて、card0 の最後のファイルを
  閉じると /dev/fb0 にもどす (drm_lastclose)。SETCRTC と PAGE_FLIP は SET_SCANOUT と RESOURCE_FLUSH (dumb の BO は
  TRANSFER_TO_HOST_2D も)。flip のできごと (FLIP_COMPLETE、vblank はないので数は 0) はファイルの列に入れ、read で読む。
  master は card0 をはじめに開いたもの、GET_MAGIC と AUTH_MAGIC、SET_MASTER と DROP_MASTER も Linux と同じきまり
- モード (edid.rs): GET_EDID で聞いた EDID から、Linux の drm_edid.c と同じ順で (詳しいタイミング、CVT、標準、確立、
  CTA の VIC と 59.94 Hz の兄弟)、同じものをまとめ、たしかめて、ならべる。QEMU の EDID から Linux と同じ 26 こ。
  表 (DMT、確立タイミング、CTA の VIC) は Linux の drm_edid.c から写した
- PRIME: PRIME_HANDLE_TO_FD で BO を dma-buf の fd に (mmap、lseek の SEEK_END で大きさ、DMA_BUF_IOCTL_SYNC)、
  PRIME_FD_TO_HANDLE でもどす。Mesa の GBM は PRIME がないと virgl の画面でも dumb で作ってしまう (gbm_dri.c)
- atomic (kms.rs、Linux の drm_atomic_uapi.c と drm_atomic_helper.c と virtio_gpu の atomic_check): SET_CLIENT_CAP の
  ATOMIC (1 と 2。universal plane と aspect ratio もいっしょに) を言ったファイルにだけ、atomic のプロパティ (SRC_*、
  CRTC_*、FB_ID、IN_FENCE_FD、OUT_FENCE_PTR、CRTC_ID、FB_DAMAGE_CLIPS、ACTIVE、MODE_ID: 番号 9〜23) が見える。MODE_ATOMIC は
  いまの状態の写しにプロパティをあて、たしかめ (オブジェクトとプロパティがあるか、変えられるか、値の範囲、拡大しない、
  SRC が framebuffer の中か、crtc なしの plane に fb はない、モードを変えるなら ALLOW_MODESET)、TEST_ONLY でなければ
  映す。エラーの番号も Linux と同じ (ENOENT、EINVAL、ERANGE、ENOSPC)。MODE_ID はモードの blob (CREATEPROPBLOB で
  作る。カーネルが作ったものは使わなくなれば消す)、ACTIVE 0 は画面を消し、DPMS も ACTIVE についていく。PAGE_FLIP_EVENT
  は crtc があるときだけ。OUT_FENCE_PTR は sync_file の fd を返す (映す命令はホストが終えるまで待つので、いつも
  「終わった」: poll は POLLIN)
- カーソル: plane 34 (AR24、拡大なし、画面の外にはみ出してよい) を virtio-gpu のカーソルのキュー (virtqueue 1) へ
  (UPDATE_CURSOR と MOVE_CURSOR、ホットスポットも)。仮想の GPU なので、atomic のファイルには CURSOR_PLANE_HOTSPOT
  (HOTSPOT_X と HOTSPOT_Y) を言ったときだけ見せる (Linux と同じ)。古い MODE_CURSOR と MODE_CURSOR2 は BO から
  framebuffer を作って plane に (drm_mode_cursor_universal)

- syncobj (syncobj.rs、2026-11-22。Linux の drm_syncobj.c): fence を入れる箱 (2 値と timeline)。DRM_CAP_SYNCOBJ と
  SYNCOBJ_TIMELINE は 1 (Linux の virtio_gpu は DRIVER_SYNCOBJ と DRIVER_SYNCOBJ_TIMELINE)。CREATE と DESTROY (ハンドルは
  いちばん小さい空いた番号)、HANDLE_TO_FD と FD_TO_HANDLE (anon_inode:syncobj_file、O_CLOEXEC。EXPORT_SYNC_FILE と
  IMPORT_SYNC_FILE で sync_file と出し入れ)、WAIT と TIMELINE_WAIT (WAIT_ALL、WAIT_FOR_SUBMIT、WAIT_AVAILABLE、絶対時刻の
  期限で ETIME、シグナルで EINTR と SA_RESTART のやり直し)、RESET、SIGNAL、TIMELINE_SIGNAL、QUERY (LAST_SUBMITTED)、
  TRANSFER、EVENTFD と、EXECBUFFER の in (RESET) と out の syncobj。card0 でも使える (DRM_RENDER_ALLOW だけ)。GPU の命令は
  ホストが終えてから返るので、箱に入る fence はみな終わっている: 待つのは fence が入るまで (ほかのスレッドやプロセスが
  SIGNAL するまで) だけ。timeline の前の点もみな終わっているので、Linux の dma_fence_chain_walk と同じく、たどるとすぐ消える:
  箱はいちばん新しい点 (番号、同じ流れの前の点の番号、流れ、中の fence、終わった印) だけを覚える。そこから Linux の細かな
  答えも同じになる: 前の点を出すと stub の sync_file、新しい点は dma_fence_chain、順でない点を足すと番号は前より小さく
  ならない、点 0 の TRANSFER は 2 値の箱にも chain のまま入る (QUERY で番号が見える)、WAIT_ALL で待ったときの
  first_signaled ははじめに見たときのまま (なければ ~0)。終わった fence の名前は Linux 6.17 からの dma_fence_driver_name と
  dma_fence_timeline_name と同じく detached-driver と signaled-timeline (sync_file の名前は
  detached-driver-signaled-timeli に切れる)。timeline の点 (dma_fence_chain) は中身が終わっていても、だれかが終わったかを
  聞くまで印が立たない: ふつうの QUERY、WAIT、poll、置き場なしの FILE_INFO、EVENTFD は聞き、QUERY の LAST_SUBMITTED と
  WAIT_AVAILABLE は聞かない (名前が dma_fence_chain-unboundN-点 のままか変わるかまで Linux と同じ)。sync_file の MERGE も、
  終わったものどうしは Linux の dma_fence_unwrap_merge と同じくいちばん遅い時刻の stub 1 つに。test/drmsyncobj.c は Linux
  (LINUX_GPU=2d と 3D の test/drm-linux.sh) と同じ答え。ひとつだけ: 2 値の箱の HANDLE_TO_FD と FD_TO_HANDLE に点をわたすと、
  aios は本流の Linux 7.4 と同じく EINVAL (c2d3a7300695)。手本の Alpine の 6.18.64 は 0 (stable に入った 2e3649e23723 を、
  本流は ee8ade4d9678 でもどした)

Linux とのちがい (いまは): IN_FENCE_FD は -1 と終わった sync_file だけ。FB_DAMAGE_CLIPS は受けとるが、いつも画面ぜんぶを
写す。画面の大きさが変わったときのできごと (hotplug) もまだ。
Linux は命令を出してすぐ返り、fence が終わりを知らせる (aios はホストが終えるまで待つ: CPU と GPU が並んで動かないので、
たくさん出すものは遅い)。/dev/dri は 0666 (Linux は udev が video / render のグループに)。MAP_PRIVATE の mmap も断らない
(Linux は EINVAL)

`test/drm-linux.sh [OUT]` は Alpine (aarch64、musl) の linux-virt と Mesa を APKINDEX から依存を解いて tar で広げ (apk も
install のスクリプトも動かさない)、aios の Mesa (virgl) を /opt/c に入れて、QEMU の virtio-gpu-gl-device で起こす
(xvfb-run と `-display sdl,gl=on`: ホストの virglrenderer が GL で描く)。drmdevice、modetest、kmscube、egldraw、eglinfo を
strace して、OUT/t/ に NAME.st と NAME.out、/sys と dmesg を集める。気をつけること: QEMU の virtio-mmio はふつう legacy で
見せるが、Linux の virtio_gpu は VERSION_1 がないと何も言わずに断る (`-global virtio-mmio.force-legacy=false`。aios の
bin/run.sh も同じ)。Alpine の aarch64 の Mesa には virgl がない (`virtio_gpu: driver missing`)。

Linux の答え (Linux 6.18 virt、Mesa 26.2.6、QEMU 8.2。このマシンに GPU はなく、ホストも llvmpipe で描く):

- dmesg: `[drm] features: +virgl +edid -resource_blob -host_visible`、`-context_init`、画面 1 つ、capset 2 つ (VIRGL: 1 版
  308 バイト、VIRGL2: 2 版 1384 バイト)、fbdev のまね (fb0)
- ノード: /dev/dri/card0 (226:0)、/dev/dri/renderD128 (226:128)。Mesa は /dev/udmabuf と /dev/dri/card128 も見るが、なくてよい
- /sys: libdrm の drmGetDevices2 は /sys/dev/char/226:N/uevent (MAJOR、MINOR、DEVNAME=dri/card0、DEVTYPE=drm_minor)、
  device/uevent (DRIVER=virtio-mmio、OF_NAME=virtio_mmio、OF_FULLNAME=/virtio_mmio@a003e00、OF_COMPATIBLE_0=virtio,mmio、
  OF_COMPATIBLE_N=1、MODALIAS)、device/subsystem (→ bus/platform)、device/drm/ を読む (device/vendor と device/device は
  PCI だけ)。/sys/class/drm/ には card0、renderD128、card0-Virtual-1 (connector_id、dpms、edid、enabled、modes、status)、version
- DRM の ioctl: VERSION、GET_CAP (PRIME は 3)、GEM_CLOSE、SET_CLIENT_CAP、GET_UNIQUE
- virtio-gpu の ioctl: GETPARAM (1〜7: 3D_FEATURES、CAPSET_QUERY_FIX、RESOURCE_BLOB、HOST_VISIBLE、CROSS_DEVICE、
  CONTEXT_INIT、SUPPORTED_CAPSET_IDs)、GET_CAPS (VIRGL2)、RESOURCE_CREATE、MAP (答えのオフセットで DRM の fd を
  MAP_SHARED で mmap)、EXECBUFFER (out fence の sync_file を ppoll して閉じる)、WAIT
- KMS: MODE_GETRESOURCES、GETCONNECTOR、GETENCODER、SETCRTC、ADDFB2 (GEM の handle のまま。PRIME なし)、PAGE_FLIP と
  card0 の read (flip のできごと)。modetest は GETPLANERESOURCES、GETPLANE、OBJ_GETPROPERTIES、GETPROPERTY、GETPROPBLOB、
  GETCRTC も。llvmpipe で KMS に出すときは CREATE_DUMB、MAP_DUMB と mmap
- ioctl の番号 (type は 'd'): 0x00〜0x3f は DRM の core (VERSION 0x00、GET_UNIQUE 0x01、GEM_CLOSE 0x09、GET_CAP 0x0c、
  SET_CLIENT_CAP 0x0d)、0x40 からドライバ (virtio-gpu: MAP 0x41、EXECBUFFER 0x42、GETPARAM 0x43、RESOURCE_CREATE 0x44、
  WAIT 0x48、GET_CAPS 0x49)、0xa0 から KMS (GETRESOURCES 0xa0、GETCRTC 0xa1、SETCRTC 0xa2、GETENCODER 0xa6、
  GETCONNECTOR 0xa7、GETPROPERTY 0xaa、GETPROPBLOB 0xac、PAGE_FLIP 0xb0、CREATE_DUMB 0xb2、MAP_DUMB 0xb3、
  GETPLANERESOURCES 0xb5、GETPLANE 0xb6、ADDFB2 0xb8、OBJ_GETPROPERTIES 0xb9)
- 速さ: kmscube (20 枚) は virgl で 26〜57 fps、VM の中の llvmpipe で 9〜11 fps (ホストの込みぐあいでゆれる)
- aios でも egldraw は `virgl (LLVMPIPE (...))` で 0 failed (30 回つづけても、4 つならべても。メモリも減らない)。
  test/drmrender.c の答えは Linux と同じ (18 行)。/dev/dri のない aios では llvmpipe で描いて同じ答え
- aios の KMS: test/drmkms.c は Linux と同じ 35 行、`modetest -M virtio_gpu -c -e -p` の出力もまるごと同じ。kmscube は
  virgl で 84〜86 fps (3000 枚)、`GBM_ALWAYS_SOFTWARE=1 LIBGL_ALWAYS_SOFTWARE=1` の llvmpipe と dumb で 10.5 fps。
  終わると /dev/fb0 の画面にもどる。Alpine の kmscube と modetest は、aios の /opt/c の Mesa と libdrm で動かす
  (`LD_LIBRARY_PATH=/opt/c/lib:DIR`、DIR に libc.musl-aarch64.so.1 → /lib/ld-musl-aarch64.so.1)
- atomic とカーソル: test/drmatomic.c は Linux と同じ 39 行 (virgl でも 2D でも)
- 3D のない virtio-gpu (`LINUX_GPU=2d test/drm-linux.sh build/drm-linux-2d`: virtio-gpu-device): Linux も card0 と
  renderD128 を置く (`[drm] features: -virgl +edid`、capset 0)。drmkms と drmatomic の答えは virgl のときと同じ、drmrender は
  GETPARAM の 3D_FEATURES 0、GET_CAPS と EXECBUFFER は ENOSYS、RESOURCE_CREATE (buffer) は EINVAL。egldraw は llvmpipe で
  0 failed。aios も 4 つとも同じ答え

aiwm (desktop/src/lib/fb.rs): /dev/dri/card0 が開けて master になれれば、DRM の KMS で描く (`aiwm: 1280x800 (drm)`)。
DRM_CLIENT_CAP_ATOMIC と CURSOR_PLANE_HOTSPOT を言い、つながった connector の PREFERRED のモードで画面ぜんぶの dumb の
BO (XR24) を primary plane に MODE_ATOMIC (ALLOW_MODESET) で映す。描いたところは DIRTYFB (四角 1 つ)。カーソルは
64x64 の AR24 の dumb を cursor plane に置き、ポインタが動けば CRTC_X と CRTC_Y だけの atomic (virtio-gpu の MOVE_CURSOR)
なので、下の窓を描きなおさない (/dev/fb0 のときは絵に描いて、まわりを描きなおしていた)。card0 がない、atomic がない
(古いカーネル)、master になれないときは、いままでどおり /dev/fb0 (AIWM_FBDEV=1 でもそう)。aiwm が終わると card0 の
最後のファイルが閉じて /dev/fb0 の画面にもどる。QEMU の screendump には cursor plane は写らない (Linux でも同じ)

### 出すだけのテストの答えあわせ (test/ldiff.sh)

`test/ldiff.sh [--root] [--linux VER] [--fresh] NAME [ARG...]` は、出すだけのテスト (test/NAME.c) を作って (test/bin/NAME)、
手本の Linux (test/linux-vm.sh exec。既定は mainline) と、いま動いている aios の VM (test/vm.py start --www test。
`--kernel .` なら作業中のソースのカーネルを作って起こしなおしてから) で同時に
動かし、出力をくらべる。同じなら `same: N lines`、ちがえば `diff -u` (- が Linux、+ が aios) と両方の終わりの番号と aios の
stderr の終わり。Linux の答えは build/linux-answers/ にとっておき、プログラムと引数と Linux の版と test/linux.config が
同じなら動かしなおさない (aios だけ直したときは数秒で終わる)。引数の `@home` は ext4 のところ (Linux は /work、aios は
ホーム)。`--root` は Linux の rootexec と aios の sudo -n。前は、Linux の出力から `.config:` の警告と終わりの番号を手で
のぞき、aios の出力を vm.py get で取り出して diff していた。test/linux-vm.sh は、Linux を作るとき (15 分ほど) に、作り
はじめと終わりを stderr で知らせる (前は終わるまで何も出さず、止まっているのか見わけられなかった)。

`test/vm.py start --kernel .|FILE|COMMIT [--snapshot] [--off NAME,...] [--www DIR]` は、aish の `vm start kernel=` と同じ
作りかたと置き場 (build/aish-vm/kernels。コミットは build/aish-vm/wt で作る) でカーネルを作り、動いている VM を止めて
起こしなおす。aish の MCP がつながらないときも、これだけで作業中のカーネルをためせる (前は AIOS_INITRD=none と
CARGO_TARGET_DIR と AIOS_KERNEL と AIOS_QEMU_ARGS=-snapshot を手でそろえていた)。`vm.py job` は、job のプロセスグループに
ゾンビでないものがいるあいだは終わったと言わず、VM がいそがしくて読めなければ busy で答える。

くらべたあと、手本の Linux に足りない機能 (aios にはある) を 1 行で知らせる (`note: the reference Linux lacks what aios
has: ...`)。test/features.c (システムコールが ENOSYS か、namespace を作れるか、ソケットの family、LSM、/proc と /sys の
もの: 76 こを yes / no で) を両方で動かしてくらべる。手本の Linux は tinyconfig に test/linux.config を足したものなので、
テストが使う機能がないと、ENOSYS や EINVAL がテストの答えにかくれて同じに見える (CONFIG_USER_NS がなかったとき、
test/landlockabi.c の namespace の行が、どちらも「止められていない」に見えた)。そのときは test/linux.config に足す。
`test/ldiff.sh features` は、両方の機能の一覧そのものをくらべる (aios にないもの: IPv6、time の namespace、
/proc/self/mountinfo、NETLINK_AUDIT など)。

### Linux と答えあわせ (sysdiff)

test/sysdiff.c は、種 (seed) から決まるシステムコールの並び (open、openat2、read、write、pread、lseek、truncate、stat、statx、
mkdir、unlink、rename (RENAME_NOREPLACE / EXCHANGE)、link (AT_EMPTY_PATH も)、symlink、readlink、chmod、chown、utimensat、umask、
access、getdents (小さなバッファも)、dup、fcntl、pipe、fsync、fallocate (PUNCH_HOLE / ZERO_RANGE)、copy_file_range、sendfile、
splice (パイプとファイル、パイプどうし)、tee、readv / writev / preadv2 / pwritev2 (iovec の形: 1〜4 こ、長さ 0 のもの、
1025 こ、さわれないもの。RWF_HIPRI / DSYNC / SYNC / NOWAIT / APPEND / NOAPPEND / ATOMIC / DONTCACHE / NOSIGNAL と知らないビット。
NOWAIT で読むときは cold (まず fadvise DONTNEED で外して EAGAIN を見る) か warm (まず読んでおく))、mmap / munmap /
msync と、その写しの中の読み書き (mread / mwrite: MAP_SHARED と MAP_PRIVATE、PROT_*、長さと位置は表から、終わりの先も。
SIGBUS / SIGSEGV は受けて答えにする)、flock (LOCK_SH / LOCK_EX / LOCK_UN。いつも LOCK_NB) と fcntl のレコードロック
(F_SETLK / F_GETLK / F_OFD_SETLK / F_OFD_GETLK: 種類、whence、始まりと長さ (負の長さも)、l_pid。同じファイルを別に開いた
fd を多めに選び、なければそのファイルをもう一度開く op にして、取り合いが起きるように。F_GETLK の答えのうち pid は
self / other / -1 で)、プロセスとシグナル (fork する子は、すぐ終わる、自分にシグナルを送って死ぬ、止まる、待つ (SIGTERM、
SIGUSR1、SIGINT、SIGTSTP をそれぞれ既定 / 無視 / ハンドラ / ブロック。自分のグループやセッションを作ることも) のどれか。
kill (その子か、そのグループに。シグナルの番号は 0 とだめなものも)、wait4 / waitid (いつも WNOHANG。相手はその子、だれでも、
自分のグループ、その子のグループ、いない番号。options は WUNTRACED / WSTOPPED / WCONTINUED / WNOWAIT と知らないビット)、
自分の SIGCHLD の扱い (SIG_DFL / SIG_IGN / ハンドラと SA_NOCLDSTOP / SA_NOCLDWAIT)、setpgid / getpgid / getsid。子の番号は
kN、自分は me と出す)、AF_UNIX のソケット (socket / socketpair: SOCK_STREAM / DGRAM / SEQPACKET / RAW と知らない型、
protocol、知らないフラグ、AF_INET と知らない family。bind / connect の名前: パス、ディレクトリの中、リンクの先、ふつうの
ファイル、ないディレクトリ、抽象名前空間、autobind、長さ 0 の抽象、108 文字、AF_INET、長さ 1、AF_UNSPEC。listen の backlog、
accept4、send / sendto / sendmsg (MSG_OOB / DONTWAIT / NOSIGNAL / EOR / MORE / CONFIRM / PEEK、SCM_RIGHTS、SCM_CREDENTIALS
(自分と、ほかの pid)、知らない cmsg)、recv / recvfrom / recvmsg (MSG_PEEK / TRUNC / WAITALL / DONTWAIT / OOB / CMSG_CLOEXEC /
ERRQUEUE、付帯データの入れ物の大きさ)、shutdown、getsockopt / setsockopt、getsockname / getpeername、poll と FIONREAD。
いつも SOCK_NONBLOCK で作る)、AF_INET のソケット (ループバックの TCP と UDP。名前は 127.0.0.1 / 0.0.0.0 / 127.0.0.2 と、
ポート 0、だれもいない 1、root だけの 80、前の op のソケットのポート、ないアドレス (bind だけ)、長さ 4、family のまちがい。
ポートは名前で出す: #j は op j のソケットのポート、ほかは出てきた順に P1、P2 ...。inetpair はロボットの op で、つながった
TCP か UDP の 2 つを作る (socketpair の AF_INET 版: 送る・受ける・閉じるの奥まで届くように)。IPPROTO_TCP と IPPROTO_IP の
sockopt、IP_RECVERR と MSG_ERRQUEUE、MSG_OOB も。TCP はいつも TCP_NODELAY で、1 回に送るのは 4096 バイトまで、MSG_MORE
なし (Linux の Nagle とためたものは、相手の ACK が来たときに出る: 遅らせた ACK の時間しだい)。つながったあとの TCP_MAXSEG
は 32741 からは wnd と出す (相手の窓の半分までで、Linux の受ける窓は受けた skb の truesize の比で育つ: ページのつくりしだい)) を、
はじめの木 (a、b/、b/c、d -> b) の上で動かし、答えを 1 行ずつ出す。並びは種だけで決まる (動かした答えによらない) ので、同じ
種なら Linux でも aios でも同じシステムコールが同じ順に動き、2 つの出力の最初にちがう行がふるまいのちがいになる。答えは
アーキテクチャによらない形 (フラグは名前、stat は種類と許可とリンクの数と大きさ、ino や時刻は出さない) で、x86_64 の Linux と
aarch64 の aios でもくらべられる。手本は syzkaller (並びの作りかた。fd は前の op が開けたものを使う)、gVisor の syscall テスト
(本物の Linux で動かしたものを答えにする)、Csmith と C-Reduce (答えくらべと、ちがいを小さくする)。
プロセスの op は、子が落ちつくまで (/proc/PID/stat の状態が 眠っている・止まっている・ゾンビ・もういない で、3 回つづけて
同じになるまで。待つ子は、シグナルの扱いを決めおえた印を同期のパイプで送ってから) 待ってから次へ進むので、子の動く速さに
答えがよらない。子のハンドラが受けとったシグナルも同期のパイプで知る (handled)。case はそれぞれ自分のセッションを作り、op は
その中の別のグループのプロセスが動かすので、孤児のプロセスグループの決まり (止めるシグナルを捨てるか) が、ロボットを動かす
ところ (端末か init か) によらない。case の終わりには、のこった子をみな SIGKILL で終わらせて回収する。

aish の `sysdiff` (aish-vm) が、手本の Linux と VM (`-snapshot`) の aios で動かし (どちらもふつうの人で: Linux は nobody、
aios の中は ai。許可のしらべが同じになるように)、ちがいを (op、Linux の答え、aios の答え) でまとめ、多いものから、op を減らしても
同じちがいが同じ op で出るいちばん小さな並び (`SEED:I,J,...`) に縮める。手本は、既定で kernel.org の最新の安定版 (`base: latest`):
test/linux-vm.sh が arm64 の Linux を小さな設定 (test/linux.config) で作り (版ごとに一度、3 分ほど。build/linux/)、aios と同じ
QEMU の virt で起こして、その中で動かす (/init は test/linux-init.c。ext4 は 4 KiB のブロックの新しいディスク、tmpfs は /tmp)。
新しい安定版が出れば、次の `sysdiff` がそれを作ってくらべるので、手本はいつも最新になる。`base: 7.2.11` のように版を選ぶことも、
`base: mainline` (kernel.org の mainline。いまは 7.4-rc1: rc の tarball は git.kernel.org から、kernel.org は rc の sha256 を
出さないので HTTPS で取るだけ) や `base: 7.4-rc1` で、安定版になる前の新しい Linux とくらべることも、
`base: host` でこのマシンのカーネルにすることもできる。ほかの Linux (たとえば aios(main)) の答えでくらべるなら、そこで
`cc -O2 -o sysdiff test/sysdiff.c && ./sysdiff -n 30 DIR 1-300 > linux.txt` とし、`linux` にそのファイルをわたす。

ホームの ext4 (`fs` の既定) と /tmp の tmpfs (`fs: tmp`) の両方で、30 op と、長い並び (`ops: 80`) の種を見る。いまの aios は
Linux 7.2.11 (最新の安定版) と、ext4 で 500 の種 (30 op) と 3000 の種 (80 op)、tmpfs で 1000 の種 (80 op) のどれもちがわない。
CI の答え (test/sysdiff/、`test/sysdiff-ci.sh golden mainline`) は 7.4-rc5 のもの (下の「Linux 7.4-rc5 に合わせる」。
rc1 から rc5 まで、版の行のほかは同じ)。
手本を 6.18 (このマシン) から 7.2 にしたときに出たちがいは rename の順だけ: Linux 7 は名前を引いたすぐあと (`__start_renaming`) に
自分の上や下への rename (EINVAL、ENOTEMPTY) を見るので、`name/` の ENOTDIR より先になった。aios は新しい順に合わせた。
えらんだちがいを 6 つにしたあとも、どれもちがわない。そのとき見つかった同じファイルの中の sendfile (Linux は読むページの
写しをとらないので、読むところと書くところが重なると、同じ回に書いたものがまざる) は、Linux に合わせずに sendfile-self をえらんだ。
splice と tee を覚えさせたときに出たちがいは 4 つ: 読み手のいないパイプへの splice は、ファイルの終わりでも EPIPE (aios の速い道が
ファイルを先に見ていた)、rename の . や .. への EBUSY は、消したディレクトリの中の名前の ENOENT より先、終わりが / のリンク
(`d/`) の先に O_CREAT で作るのは EISDIR、それと、splice でパイプに入れたあとにファイルを切りつめると Linux はパイプの中身まで
変わる (splice-snapshot をえらんだ)。tmpfs では、truncate(2) で大きさが変わらないときは時刻も変わらない (ftruncate(2) は変わる。
ext4 はどちらも変わる) のも出た。同じころ、Linux 7.2.11 の ext4 の ZERO_RANGE のまちがい (下の表) も見つけた。
test/linux-vm.sh の exec で、ほかのテスト (pipeslots、openat2、fsx) もその Linux の中で動かせる。ディレクトリを読む位置も
Linux と同じ: ext4 (dir_index) は名前のハッシュの順で、位置は `(hash >> 1) << 32 | minor_hash` (終わりは i64::MAX)、tmpfs は
Linux 6.18 の simple_offset (名前ごとに 3 からの offset、新しいものから、終わりは S32_MAX)。ちがいのうち、まちがいでもあったもの:
消した ext4 のファイルの番号を使った新しいファイルを、大きなロックなしの read が前のファイルのページキャッシュから読めた
(ほかの人のファイルの中身が見えた)、tmpfs のファイルの 1 TiB 先に 1 バイト書くとページの表が 4 GiB に伸びてカーネルが止まった
(どちらもふつうの人にできた)、開いたまま rmdir したディレクトリに名前を作れた、いっぱいに近いパイプへの 4KiB (PIPE_BUF) までの
write を分けて書けた (いくつもの書き手のものがまざる。いまはパイプを Linux と同じく 4KiB の箱 16 こで数える: test/pipeslots.c)。

readv / writev / preadv2 / pwritev2 を覚えさせたとき (ext4 600 と 1000 × 30、300 × 80、tmpfs 400 × 30 でどれもちがわない):
preadv2 / pwritev2 の flags をカーネルが見ていなかった (RWF_NOWAIT も RWF_APPEND も黙って無視) のを直し、Linux 7.2 の
kiocb_set_rw_flags と同じ決まりにした (知らないビットは EOPNOTSUPP、APPEND と NOAPPEND はいっしょに使えない、NOWAIT は
ext4 のファイルとパイプと /dev/null などだけで tmpfs は EOPNOTSUPP、ATOMIC はできない、DONTCACHE は ext4 だけ、ext4 の
バッファ書きは NOWAIT ではできない)。NOWAIT で読むときは、ディスクを待つなら EAGAIN (そのときそのページを読んでおくので、
次は読める。Linux は先読みを出す)。DONTCACHE は新しく読んだブロックを残さない。posix_fadvise の DONTNEED は本当に
(まるごと入るページだけ。Linux と同じ) キャッシュから外すようにした (ロボットの cold がこれを使う)。パイプの readv で、
入れ物にさわれないとき取り出した中身を失っていたのも直した (取り出す前に入れ物をたしかめる)。読み手のいないパイプへの
writev は、さわれない入れ物でも EPIPE が先 (Linux の pipe_write)。えらんだちがいが 2 つふえ (pipe-fault、pipe-nowait)、
Linux のまちがいも 1 つ (efault-extend: さわれない入れ物の書きこみで、ファイルが位置まで伸びる)。

mmap を覚えさせたとき (ext4 600 × 30 と 300 × 80、tmpfs 400 × 30 でどれもちがわない): はじめに出たちがいは 5 つで、
mmap のしらべる順 (fd がだめなら長さ 0 より先に EBADF、O_PATH の fd は EBADF、読めない fd (O_WRONLY と O_ACCMODE) は
EACCES、ディレクトリやパイプは ENODEV)、写したファイルの終わりより先のページは SIGBUS (aios は 0 を見せていた)、msync の
フラグ (MS_SYNC と MS_ASYNC の両方や知らないビットは EINVAL、領域のないところがあれば ENOMEM)。それより大きいのは、
ロボットが見る前から分かっていた、read / write と写しの食いちがい: aios は MAP_SHARED の写しに別のページを使い、
write() で書いたものは写しに映らず、写しに書いたものは msync まで read() に見えなかった (MAP_PRIVATE は古いページを
見つづけた)。そこで「ファイルのページは 1 枚」にした (kernel/src/vm.rs の頭): ファイルシステムが持っているページ
(ext4 ならブロックのキャッシュのページ、tmpfs ならファイルのページそのもの。Inode::page_frame) を、read()/write() も、
MAP_SHARED の写しも、MAP_PRIVATE の読むだけの写しも、ページキャッシュも、みなそのまま見る (Linux のページキャッシュと
同じ作り。写すのに読みなおさず、同じ中身が 3 枚あることもなくなった)。写しに書いたページは、ファイルシステムに
書き出す印をつけなおす (msync、munmap、sync、ファイルシステムの書き出し。はじめて書いたときは更新時刻もいまに: Linux の
page_mkwrite)。穴 (ブロックのないところ) の写しは 0 のページを vm.rs が持ち、ブロックをとるときにファイルシステムがその
ページをそのまま使う (adopt_hole) ので、穴に write() しても写しに映る。0 のページを作るのは写すときだけで、read() で穴を
読むときは 0 を写すだけ (Linux と同じ。0 のページは inode を持ち、写すのをやめるときに表から外れるので、read() で作ると
だれも外さず、消したファイルが orphan のまま残った: sysdiff-ci のあと 28 個。test/orphan.c)。切りつめたところと穴をあけたところは、写しているところ
からみな外す (drop_file_pages: Linux の unmap_mapping_range。次に触れると SIGBUS、伸びればまた写せる)。ファイルの終わりの
先 (同じページの中) に写しで書いたものは、伸ばすとき (ftruncate、fallocate、終わりより先への write) に 0 にする (ext4 の
pagecache_isize_extended と同じ。tmpfs でも: Linux の tmpfs はそのまま中身にしてしまうので、手本のまちがい tmpfs-extend に)。
ブロックのキャッシュは、写されているページ (参照が表だけでない) を捨てない (fadvise DONTNEED と RWF_DONTCACHE も)。
ブロックのキャッシュは RAM の半分まで覚える (Linux のページキャッシュのように空いたメモリを使う)。前は 64 MiB (RAM の 1/8 か
16384 ブロック) までで、tar で展開したばかりの zig の木 (2 万のファイル) を cp -r すると、中身をみなディスクから読みなおして
いた (2.4 万回。cp -r は 22.6 → 20.3 秒、Linux 7.4 は 19.9)。64 MiB をこえた分は、空きのページが RAM の 1/16 を割ったら
足すたびに古いものを捨て (extfs の cache_full: パイプやソケット、ページ表は足りなくても回収しないので、空きを残す)、
メモリが足りなくなれば vm::reclaim の shrinker が捨てる。書いていない中身をためる上限は前のまま (dirty_base の 1/4)。
動かしているプログラムは、ページが 1 枚になったので書けば動いているコードが変わる: 書くために開く、切りつめるのは
ETXTBSY (Linux と同じ。aipkg はふつうのファイルも先に外してから入れるので、動いているものは古い inode を使いつづける)。
test/mmapcoh.c が、これを ext4 と tmpfs でじかに確かめる (Linux でも通る。tmpfs の「伸ばしたら 0」だけは Linux がちがう)。

書いたものもページキャッシュに残す (Linux と同じ。前は書くたびにそのファイルのページをみな捨てたので、書いてすぐ読む
16 MiB は Linux の 3.6 倍の時間だった)。ext4 (ブロックが 1 ページ) のページキャッシュのページはブロックのキャッシュの
ページそのものなので、write() はそれをその場で書きかえる: 捨てずに、書いたページも入れる (vm::file_writing と
file_written。ブロックのキャッシュは写されているページを捨てないので、表のページはいつもブロックのページ)。ファイルの版
(更新時刻と大きさ) はページごとでなくファイルに 1 つ (Linux の i_size と同じ: 書いて伸びても、ページを書きなおさない)。
命令キャッシュは、実行できるように写すときにだけあわせる (ページに印。Linux の PG_dcache_clean。read で読むだけのページは
しない)。mprotect で実行できるようにしたファイルの写しも、そのときにあわせる。read-seq (書いてすぐの 16 MiB) は
472 → 2086 MB/s (Linux 7.3 は 1721)、read-4k も Linux より速くなった。そのとき見つけたもの: tmpfs のファイルを写した
(MAP_PRIVATE) ページが、ファイルを消してもページキャッシュに残っていた (fsrace 1 回で 4 万ページ。inode がなくなるときに
捨てる)、vfat は同じ場所に作ったファイルが前のファイルのページを見えた (番号がエントリの場所なので: 消す、名前を変える、
作るときに捨てる)、さわれない入れ物の write / writev (EFAULT) で setuid と setgid が落ちなかった (Linux の file_modified は
写す前。いまは写す前に落とす)、pwritev2 の RWF_DONTCACHE を書くときは見ていなかった (いまは書いたページを、だれも写して
いなければ残さない)。ロボットの writev は、位置をとらないのに pwritev2 の位置で efault-extend をただそうとしていた (直した)。

パスの覚え (vfs.rs の PATHS: 正規化したパスから inode) から答える stat も、Linux の dcache より遅かった (深いパスで 1.8 倍)。
測ると、当たっているのに、パスを整える normalize (Vec に分けて join) と、覚えの BTreeMap が長いパス (前の部分が同じ) を
何度もくらべるのが重かった。いまは、normalize は 1 つの String にバイトで分けて足し (文字の上で畳めないパスかも同じ回で
見る)、覚えの鍵はパスのハッシュが先 (くらべるのはハッシュが同じもの 1 つ)、stat (resolve) はたどったパスを写さない。
開いているディレクトリから引くもの (fstatat の dirfd。find、rm -r、ls -l、fts) は覚えを使っていなかった: いまは、そのディレクトリの
パスの覚えがいまもそのディレクトリ (名前を変えられていない) なら覚えから答え、通れるかはそのディレクトリから先だけを見る
(Linux も開いているところより上は見ないので、上が通れない人も引ける。test/pathcache.c の dirfd-*)。fsbench の deep-stat は
16.9 → 8.5 µs、stat-at (fsbench に足した) は 31.9 → 14.3 µs。測る道具 (/proc/ai/prof) も直した: 区間の名前の表を頭から
1 つずつ見ていたので、あとから入った名前ほど区間のたびに重く、表 (64) より名前が多い (いまは 85) と、あふれた区間は
数えられなかった (256 にして、名前の場所のハッシュで引く)。

自分のことを読むだけのシステムコールも、Linux より 1〜2 µs 遅かった (umask 3.0 / Linux 2.5 µs、getpgid 3.5 / 1.6、
lseek 3.6 / 1.7)。trapbench で分けると、大きなロックを取る道はカーネルの中だけで 2.8 µs (速い道は 0.27) で、どれも小さな
ものの積みかさねだった。直したもの: (1) ユーザーへ戻るたびに signal::deliver が、止められたスレッドグループがないかを
プロセスの表を見て回って探していた (stop_while_stopped)。いまは止まっているグループの数 (STOPPED_GROUPS) が 0 なら探さず、
届けるもの・やり直すもの・戻すマスクがなければ見るだけで戻る (Linux もスレッドごとの印を見るだけ)。(2) /proc/bkl のために
例外ごとに時計 (cntvct) を 2 回読んでいた。QEMU の TCG では 1 回 150 ns ほどで、出入りのほかのものぜんぶにくらべて 4 割になって
いた。いまは待たずに取れたものの 8 回に 1 回ほど (smp::SAMPLE。くじは xorshift: 決まった順だと、交互に呼ぶもの (read と
write など) の片方だけが測られる) だけ測って 8 倍して足す。待ったものはいつも測る。Linux もプロセスの時間は出入りのたびに
測らず、時計の割り込みで数える (tick)。(3) dispatch が TrapFrame の 31 のレジスタを写していた (引数の 6 つだけに)、trace・
strace・oom・fail・unix の gc の「なにもしない」の確かめが関数を呼んでいた (確かめだけを呼ぶ側に入れる)、ESR / FAR を
1 回の例外で 6 回読んでいた (TCG では読むたびに HCR_EL2 を確かめる関数を呼ぶ。ESR を 1 度、FAR はフォルトのときだけ)。
速い道 (syscall::fast) も、まだ速い道かわからないうちに 31 のレジスタを写し、番号ごとの数を atomic で足していた (数えるのは
/proc/sysstat を読みはじめてから、速い道で終わったものだけ)。(4) 自分が代表なのに、代表を表から探していた
(current_leader。getpgid(0) など)。getpgid(0) と getsid(0) は getppid と同じく速い道で答える (Linux も rcu_read_lock だけ)。
lseek の SEEK_SET / SEEK_CUR (と、ページキャッシュが大きさを知っている SEEK_END) と、開いていない fd の close (EBADF) も、
fd の表と開いたファイルをだれとも分けていなければ速い道で (pread と同じ。Linux も分けていなければ f_pos_lock を取らない)。
ふつうのファイルの read は、fd の表をほかのスレッドと分けていても (門を通って)、fork で開いたファイルを分けていても速い道で:
開いたファイルの位置の札 (file::pos_fast。Linux の f_pos_lock) を取って読み、位置を使うふつうの道 (read、write、readv、
writev、lseek、getdents64、preadv2 / pwritev2、sendfile、splice、copy_file_range のうち、ふつうのファイルとディレクトリ:
syscall::pos_guard。Linux の fdget_pos) は、札を持つ速い道が終わるのを待ち、終わるまで速い道に位置を使わせない (速い道は
眠らないのですぐ終わる。ふつうの道が持っていれば、速い道はふつうの道へ)。test/posrace.c が、スレッドとプロセスで同じ fd を
読んで、どのブロックもちょうど 1 回ずつ読めるかを見る (Linux 7.4 の splice は札を取らないので、そこだけはこわれないかだけ)。
(5) ext4 の inode の meta (stat、lseek の大きさ) を、使うたびに metas の木 (BTreeMap) から引いていた。いまは ExtInode が
自分の meta を覚え、どれかの inode を書く (write_inode) たびに進む版 (meta_ver) が同じあいだはそれを使う (Linux の struct inode
の i_size などと同じに、開いたファイルの fstat は読むだけ)。(6) 開いているディレクトリからの fstatat が、当たっていても String を
4 つ作って捨てていた (ディレクトリのパスの写し、畳んだパス、鍵、たどったパスの写し)。いまは畳んだパスは使いまわしの入れもの
(vfs.rs の NORM) に作り、覚えは鍵を作らずに引き (PathKeyRef と Borrow)、開いたファイルを借りたまま引いて、答えは inode だけ。
ふつうの stat (lookup_by) も、当たれば鍵を作らない。大きなロックの道はカーネルの中で 2.8 → 0.7 µs、速い道は 0.27 → 0.10 µs。
umask 1.7 µs、getpgid 1.0、close(-1) 1.1、lseek 1.1、fstat 2.3、fstatat の dirfd 6.8〜7.4 (Linux 7.3 は 2.5、1.6、1.6、1.7、2.4、6.8)。

いくつもの CPU で動かすと (doc/bench/smp.md)、大きなロック (smp.rs、Linux 2.0 と同じ 1 つのロック) の中を通るものは 1 つずつしか
動けない。stat は 4 つのプロセスで 1 つのときの 0.81 倍しかまわせず (Linux は 2.11 倍)、時間は Linux の 1.71 倍で、大きなロックを
待った時間は CPU 1.6 個ぶんだった。Linux は RCU-walk で、ロックを取らずにパスをたどり、とちゅうで変わっていれば (d_seq) ロックを
取ってたどりなおす。aios はパスの覚え (vfs.rs の PATHS) の答えを、ロックの外から読める表に写して、同じ考えで答える (statc.rs):
ふつうの道の newfstatat が答えたら、その答えと、それが正しいあいだの印 (通ったディレクトリの版、inode の中身の版、だれでもは
通れないディレクトリの許し、全体の版) を seqlock の表 (AtomicU64 の並び。Rc にも RefCell にもヒープにもさわらない) に書き、
次の newfstatat と statx は速い道 (syscall::fast) で、表にあって印がみないまと同じで、呼んだ人がその許しで通れれば、それを
struct stat か struct statx にして返す (C の stat は newfstatat、aish や coreutils など Rust の std::fs::metadata は statx)。
「ない」(ENOENT) も覚える (シェルの PATH さがし、ライブラリや locale のファイルさがしで、いちばん多い stat。答えるときは
ふつうの道と同じわけ `missing_cached` を /proc/ai/why に残す)。
版は、vfs が名前やディレクトリの属性を変えるたびと、ext4 が inode を書くたび (write_inode。meta の覚えを捨てるところと同じ) に
進み、マウントでみな古くなる。ある答えは ext4 のファイルだけ (tmpfs や /proc は中身が変わっても印が変わらない。「ない」は
パスの覚えにあれば、どのファイルシステムでも)、はじめのマウントの
namespace、chroot なし、ユーザーの namespace の外 (uid が読みかわる) だけで (fd の表 (cwd もそこ) をスレッドで分けていれば、
cwd を読むあいだだけ門 (proc::Gate) を通る。chdir、fchdir、chroot は門を通して変える: proc::Files::set_cwd)、/dev と /proc のパス、..、開いているディレクトリからのもの、`fail` の
決まりがあるときはふつうの道へ。test/statc.c が、変える人と見る人を別の CPU にして (chmod、時刻、大きさ、リンクの数、名前を
変えてもどす、消して作りなおす、リンクの付けかえ、途中のディレクトリの取りかえ、だれでもは通れないディレクトリを root が
覚えてから uid 65534 が引く、止めずに変えつづけるあいだ、chdir、ユーザーの namespace の中と外。stat と statx の両方で) 古い答えが出ないかを確かめる
(Linux でも同じに通る)。stat は 1 つで 4.9 → 2.6 µs、4 つで 6.0 → 2.5 µs (Linux 7.3 は 8.0 と 4.0)、待った時間は 158% → 7%。
VM の中の 1 回: /etc/passwd の stat 9.6 → 2.5 µs、statx 9.3 → 2.3、ないものの stat 7.0 → 2.6。

4 KiB の pwrite は 1 つで 15.0 µs (Linux 7.3 は 7.1)。/proc/ai/prof を細かく分けると、ext4 は書くたびに inode を書いていた:
同じ秒の中で、大きさもブロックの場所も変わらない書きかえでは、inode は 1 バイトも変わらないのに、inode のブロックを
ジャーナルに入れ、meta の覚え (と stat の覚え) を捨て、次の呼び出しが読みなおしていた。Linux は時刻が変わったときだけ
inode を書く (file_update_time)。いまは変わったときだけ書く。ページキャッシュに書いたことを知らせるところ (vm::file_written) も、
書いたページがどれも、もう表にあるファイルシステムのページそのもので版も同じ (その場の書きかえ) なら、表をさわらず
命令キャッシュの印を落とすだけに。pwrite は inotify のために開いたときのパスを写していた (書けたあとに借りる)。
write-4k は 1 つで 15.0 → 9.9 µs、4 つで 24.6 → 16.4 µs。まだ大きなロックの中なので伸びない (残りはユーザーの 4 KiB を
いったんヒープに写すこと、inode を読むこと、ブロックのキャッシュの表)。
umask も大きなロックの中だった (4 つで Linux の 1.55 倍)。umask は fd の表のもの (Linux の fs_struct と同じくスレッドで
分ける) なので、表をだれとも分けていなければ変えるのは自分だけ: 速い道で答える (1 つで 1.6 → 0.9 µs、4 つで 4.5 → 2.3 µs、
Linux 7.3 は 3.0)。

AF_UNIX のソケットも、みな大きなロックの中だった (1 バイトの往復が 4 つで Linux の 1.51 倍)。パイプはもう、眠らずにすむ
read / write を大きなロックなしで動かしている (Pipe::fast_rw と PipeCell)。ソケットも同じ形にした: まずソケットを
Rc<RefCell<Unix>> から Arc<UnixCell> (自分のスピンロック) に (送ったメッセージは送った口を持つので、大きなロックなしでも
その数を変えられるように。借りるのはいつも 1 人になるので、同じソケットを同時に 2 度借りていたところ (名前のない
SO_PASSCRED、listen の行列がいっぱいか、自分につないだ dgram の相手の名前、自分に送る dgram の資格情報) は 1 度ずつに)。
それから、つないだ SOCK_STREAM の、fd も資格情報も MSG_OOB もないバイトの read / write を速い道で (unix::fast_rw): 書く人は
写してから自分の wmem を先に足し、相手の行列に入れる。読む人は自分の行列から写して、送り手の wmem を返す。ロックは
いつも 1 つずつ。眠る人 (stream_recv と wait_wmem が、眠る前にソケットのロックの中で数える)、poll で見ている人
(file::PollWatch)、epoll に入れたもの (mark_epolled) があれば、起こしは大きなロックを持つ CPU に頼む (smp::defer_wake)。
fd のないメッセージは落ちるときに INFLIGHT (gc の数) にさわらない (0 を引くのも、大きなロックなしでは書きもどしになる)。
読んだメッセージを落とすのは相手 (こちらの peer が持っている) のものだけなので、送り手の最後の参照にはならない。
test/unixrace.c が、別の CPU で眠ったり起きたりするとき (1 バイトの往復、16 MiB を書いて書き手が眠る、poll、epoll、
2 つのスレッドが同じソケットに書く) に起こしそこねず中身がそろうかを確かめる (Linux でも同じに通る)。unix は 1 つで
9.6 → 4.3〜5.7 µs、4 つで 13.5 → 4.9 µs (Linux 7.3 は 7.1)。/proc/bkl の「AF_UNIX のロックなしの読み書き」に数。

4 KiB の pwrite も大きなロックの中だった (4 つで Linux の 3.70 倍)。Linux はページキャッシュのページに写して、書き出す印
(PG_dirty) をつけるだけで、ロックはそのファイルの i_rwsem。aios の ext4 は、ブロックが 1 ページなら、ページキャッシュ
(vm.rs の PRIV) のページがブロックのキャッシュのページそのもので、時刻は秒までなので、同じ秒の中で大きさを変えない
書きかえは inode を 1 バイトも変えない (上の段)。そこで、ext4 が大きなロックの中で書いたあと (write_at)、そうなる inode
(setuid / setgid なし、IN_MODIFY の見張りなし、RWF_DONTCACHE でない) なら、その秒の「許し」(vm::WritePermit: 秒、
statc の inode の箱の版、全体の版) をページキャッシュの表に置く。次の pwrite64 は速い道で (file::fast_pwrite と
vm::write_fast)、ユーザーのところがみな写っていて、許しがいまの秒で新しく、大きさの中で、ページがみな表にある
ファイルシステムのページそのものなら、表のロックの中でユーザーから直接そのページに写し、ページを「書いた」列に入れる
(参照をひとつ持つ: 捨てられないように)。ext4 は書き出す前 (maybe_flush と flush。fsync、sync、暇なとき、再起動も) に列を
受けとり、いまもそのブロックのキャッシュのページそのものなら、中身のブロックとして書き出す印 (data) をつける。
印は書き出す前に落とすので、書き出しのあいだに書いたものは、また列に入って次に書かれる。列が長いか 5 秒より古ければ
ふつうの道へ (そこで書き出す)。ext4 がそのファイルを変えるとき (write_op の入り口。書く、切りつめる、chmod、時刻、
swapon) は許しを捨てる: 表のロックを取るので、いまロックなしで書いているものは終わっていて、そのあとはふつうの道
(大きなロックで 1 つずつ) を通るので、同じところへの書きこみはまざらない (Linux も i_rwsem で 1 つずつ)。
IN_MODIFY の見張りを置くと、みなの許しが古くなる (できごとはふつうの道が出す)。O_DSYNC / O_DIRECT、fd の表を
分けたスレッドの表を変えている途中、`fail` の決まりがあるときもふつうの道へ。test/pwfast.c が、でたらめな場所と長さの
2 万回の書きかえ、秒が変わったら時刻が進むこと、setuid の印が落ちること、inotify、MAP_SHARED、2 つのスレッドが同じ
ところ (ページをまたぐ) に書きあうあいだに終わりを伸ばすもの、4 つのプロセス、半分写っていないバッファ、fsync で
書き出されること (/proc/ai/fs の数) を確かめる (Linux でも同じに通る)。再起動のあとも中身が残ることも確かめた。
write-4k は 1 つで 26.9 → 6.6 µs、4 つで 34.8 → 5.6 µs (同じホストで、前のカーネルとくらべて)、大きなロックを待った時間は
161% → 7%。記録 (doc/bench/smp.md) では 4 つで Linux 7.3 の 1.02 倍 (前は 3.70 倍)。
/proc/bkl の「ファイルのロックなしの pwrite」に、書いた数とふつうの道へ行ったわけ。

open と close も大きなロックの中だった (open-close が 4 つで Linux の 1.86 倍)。Linux は RCU-walk でパスをたどり、
struct file を作る。aios で open を大きなロックの外に出せないのは、開いたファイル (OpenFile) が inode を Rc で持つから:
作れば inode の参照の数が変わり、その数はほかの CPU が大きなロックの中で変えている。そこで aios は、作らずに使いまわす
(Linux にはないしかけ。file::Shelf、閉じたファイルの棚): 読むだけの口で (O_RDONLY と O_CLOEXEC、O_LARGEFILE、
O_NOCTTY だけで) 開いた ext4 のふつうのファイルを閉じるとき、自分だけが持っていて (dup も fork も epoll もしていない)、
flock / OFD / POSIX のロックを置いたことがなく、IN_OPEN / IN_CLOSE の見張りもなければ、OpenFile を落とさずに fd の表の
棚 (8 つまで) にしまう (大きなロックなしの close)。同じパスを同じ口でまた開くとき (大きなロックなしの openat)、statc の
表が、そのパスはいまも同じ inode をさしていて (途中のディレクトリの版、inode の版、マウントの版)、呼んだ人が途中を通れて
読めると答え、棚に同じパスと inode と口のものがあれば、棚から出して位置を 0 にし、いちばん小さい空いた fd に置く。
どちらも Rc の数は変えず、動かすだけ。表に置くのも棚から出すのも、表ごとのスピンロックの中で。ふつうの openat は答えを
statc に覚えさせ (newfstatat と同じく、「ない」も)、表が「ない」と答える openat は大きなロックなしで ENOENT (ライブラリや
モジュールさがしで多い)。棚のものを捨てるのは大きなロックの中だけ: ファイルを消してリンクが 0 になるとき (extfs の
unlink_node。棚から捨て、いま開いているものにも、閉じたらしまわない印を: 消したファイルの場所がすぐ返るように)、
umount、IN_OPEN / IN_CLOSE の見張りを置くとき (それからはふつうの道)、exec と exit (表といっしょに)、棚がいっぱいの
ふつうの close (いちばん古いものを)。test/opencache.c が、開きなおしの位置と fd と O_CLOEXEC、棚にあるファイルを
消したらディスクの空きが戻ること、rename での上書き、chmod 000、inotify のできごとの数、flock と POSIX のロックが閉じると
外れること、dup、fork、ないパス、/proc/self/fd、4 つのプロセスが読むあいだに rename で入れかえつづけること (読んだ版が
古くならない) を確かめる (Linux でも同じに通る)。open-close は 1 つで 11.7 → 7.2 µs、4 つで 14.2 → 7.9 µs、記録
(doc/bench/smp.md) では 4 つで Linux 7.3 の 0.75 倍 (前は 1.86 倍)、大きなロックを待った時間は 174% → 5%。
/proc/bkl の「ロックなしの open / close」に数。
/proc/bkl の「ロックなしの stat」に、答えた数とふつうの道へ行った数。

ファイルを作って消す (create-unlink: O_CREAT | O_EXCL の openat、close、unlinkat) は、まだ大きなロックの中。外に出す前に、
答えは Linux と同じまま、ロックを持つ時間を短くした。はかると、1 回のうち openat と unlinkat がそれぞれ 130〜150 µs で、
ディスクは待っていなかった (書き出しは 4.5 秒に 3 回)。重かったのは、同じことを何度もしていたところ:
ディレクトリのブロックのチェックサム (metadata_csum の 4 KiB の crc32c、TCG で 14 µs) は、書きかえるたびに計算せず、
ブロックに「まだ」の印 (Cache の dir_csum) をつけておき、ジャーナルやディスクへ写す直前 (jbd2 の commit と write_blocks) に
1 回だけ計算する (Linux は書きかえるたびに計算する: ext4_handle_dirty_dirblock)。写すところごとに計算するので、書き出しの
あいだに眠ってほかが書きかえても、ずれない。ほかのものになったブロック (htree の索引、放したブロック) からは印を外す。
作ったものの持ち主 (euid と egid、setgid のディレクトリの下ならそのグループと、ディレクトリなら setgid) は、作るときの
inode に書く (Linux の inode_init_owner。前は作ったあとに chown と同じ道で inode をもう一度書いていた)。O_CREAT の openat は
親までを 1 度だけたどる (前は 2 度)。名前を足すときは、もうあるかと入るすき間を 1 度でなめ (前は、あるかを 2 度、すき間を
1 度)、消すときは見つけた場所をそのまま消し (前は 2 度なめていた)、ディレクトリの inode は読みなおさずに 1 度だけ書く。
unlinkat は、消すものの覚え (パスの覚え、dcache) を消す前に捨てる: 覚えが inode を持っていると、ext4 は消したファイルを
まだ使われているものとして orphan のリストに入れ、覚えを捨てたときに片づけていた (inode とスーパーブロックを 2 度ずつ
書く)。Linux の d_delete も、dentry を使っているのが自分だけなら、その場で inode を手放す。消すパスで引けない覚え
(名前を変えたディレクトリの下の古いパス、RENAME_EXCHANGE で入れかえる前の名前) も、ext4 がリンクを 0 にするところで
inode の id から捨てる (vfs::forget_ino。前は残って、消したファイルが orphan のままだった。test/orphan.c)。閉じたファイルの棚は、消す
inode が棚にありそうなときだけなめる (inode の id のハッシュで 256 の箱に分けた数。前は消すたびに、みなのプロセスの fd を
見ていた)。inode とブロックのビットマップは 64 ビットずつ探す (Linux の find_next_zero_bit。前は 1 ビットずつ)。
create-unlink は 1 つで 235 → 126〜166 µs、4 つで 430 → 196〜235 µs (同じホストで、ぶれるので何回か)。記録 (doc/bench/smp.md)
では 1 つで 290 → 148 µs (Linux 7.3 は 522 µs)、4 つで 369 → 209 µs、4 つで Linux 7.3 の 1.47 倍 (前は 3.22 倍)。4 つのとき
大きなロックを持っている時間は openat 1 回 88 µs、unlinkat 89 µs で、ロックはいつもだれかが持っている (92%)。Linux 7.3 は
4 つで 1 つの 3.7 倍伸びるので、ここから先は、作る・消すを大きなロックの外に出すしかない。ディスクのコピーで、作る・消す、600 の名前の
ディレクトリ (htree になる)、mkdir と rmdir、setgid のディレクトリをしたあと、外から e2fsck -fn できれいなことも確かめた。
はかるとき: /proc/ai/prof の区間は、TCG では 1 つ 10 µs ほどかかる (区間を 12 足すと、create-unlink の 1 回が 120 µs
増えた) ので、細かく区切るほど数がふくらむ。速さは prof を切ってくらべる。

それから、作る・消すを大きなロックの外に出した (kernel/src/fastdir.rs)。Linux は、ちがうディレクトリなら同時に動く
(ディレクトリごとの i_rwsem と、グループごとのロック)。aios はまず、ext4 の中を ext4 のロック (extfs.rs の fs_lock) で
1 つずつにした: ext4 に入るところ (Inode のメソッド、ExtInode を捨てるところ、ExtFs の外から呼ぶ関数) はみなこのロックを
取る。入れ子にでき (持ち主はスレッド)、眠るとき (proc::sched) は放して、起きたら取りなおす (大きなロックと同じ)。順は
大きなロック → ext4 のロック → fd の表のスピンロック。ExtFs の Rc の数も、このロックの中でだけ変える。O_CREAT の openat と
unlinkat は、大きなロックを取らずに (syscall::fast)、親のディレクトリを statc の表で引き (ふつうの道の O_CREAT の openat と
unlinkat が statc::learn_dir で覚えさせる)、ext4 のロックの中で ExtFs::fast_create / fast_unlink を呼ぶ。ふつうの道と同じ
書きかたで、書きかえる前にみな確かめる (読むブロックがみなキャッシュにある、名前がある / ない、すき間がある、消すものが
使われていない、書けて通れる)。どれかがだめなら何も変えずにふつうの道へ行き、答え (しくじりのわけも) はふつうの道が出す
ので、答えは Linux と同じ。名前が変わったことは、書きかえたあとに vfs::name_changed で知らせ (パスの覚え、getdents、statc の
版の順)、statc の表に書くふつうの道は、statc の版を読んでからパスの覚えがいまも正しいかを確かめる (vfs::fast_stat_trail)。
fd は大きなロックなしの open と同じく、表ごとのスピンロックの中で置く。ふつうの道へ行くもの: 作る・消すのできごとを待つ
inotify の見張りがいまある (数で見る: 2026-11-03 までは「置かれたことがある」で、見張りを外しても inotify を閉じても切れた
ままだった)、砂場 (landlock)、はじめのマウントの namespace に読むだけのマウントがある (速い道を使うのは、はじめの
namespace で chroot していないプロセスだけなので、ほかの namespace のものは見ない: 2026-11-13 まではどの namespace の
ものでも切れ、aibox --image (読むだけの根) が動いているあいだは外のプロセスも速い道を使えなかった。根が ext4 でないもの
(FUSE、tmpfs、proc) も見ない: 速い道がさわるのは ext4 だけ。2026-12-05 までは、ログインでマウントする ~/mcp (mcpfs は ro の FUSE)
があるだけで /home の下の開く・作るがみなふつうの道へ行き、CI の cwdrace と createrace が落ちた。mount -o ro で置いたあとに
数えなおしてもいなかった)、htree のディレクトリ、.. のあるパスや
/dev と /proc、開いたディレクトリからのもの、O_CREAT だけでもうあるもの、ないものを消す、ディレクトリ、開いているもの。
見張りと読むだけのマウントは、印を立ててから ext4 のロックを取りなおし、いま書きかえているものが終わるのを待つ。
statc の表のハッシュも直した: FNV-1a を右にずらして使っていたので、最後の 1 文字だけがちがう名前 (w0、w1 ...) が同じ
箱に入り、たがいに追い出していた (最後にまぜる)。
create-unlink は 1 つで 148 → 45〜47 µs、4 つで 209 → 57〜62 µs (同じホストで)。記録 (doc/bench/smp.md) では 1 つで
148 → 64.8 µs (Linux 7.3 は 444 µs)、4 つで 209 → 61.8 µs、4 つで Linux 7.3 の 0.57 倍 (前は 1.47 倍)、大きなロックを待った
時間は 237% → 20%。close はまだ大きなロックの中で、ExtInode を
捨てるところで ext4 のロックを待つ。4 つが同じディレクトリでも、ちがうディレクトリでも、ext4 の中は 1 つずつなので、ここから
先は ext4 のロックを細かくする (グループごと、ディレクトリごと)。test/createrace.c (いくつもの CPU で、同じディレクトリと
ちがうディレクトリに作って消し、読む人が名前を数える。許し、setgid、大きいディレクトリ、開いたまま消す、ハードリンク、
inotify、覚えた親の statx の mask) は Linux でも aios でも同じ答えで、したあとのディスクのコピーは e2fsck -fn できれい。
/proc/bkl の「ロックなしの作る・消す」に、作った数、消した数、ふつうの道へ行ったわけごとの数、ext4 のロックを待った時間。

4 つで作る・消すと、ext4 のロックの中の仕事が 1 つのときの 1.6〜2 倍かかっていた。しらべると、QEMU (TCG) では時計
(cntvct) を読むたびに QEMU の大きなロック (BQL) を取るので、1 回 110 ns の読みが、2 つの CPU で同時に読むと 580 ns、
4 つで 1.1 µs になり、読むところで 1 つずつになる (ユーザーの中で回るだけのものが 3 つあっても、ほかは 2 割ほどしか
遅くならない。待つ CPU の wfe も関係なかった)。作る・消すの 1 回は、ext4 のロックの中で時計を 7 度読んでいた (inode の
時刻 5 つ、書き出すころかの 2 つ)。Linux はファイルの時刻に、tick のときに覚えた時刻を使う (current_time。時計は読まない)
ので、aios も粗い時計 (timer.rs: どの CPU でも tick のたびに覚える) を、ext4 の時刻 (秒まで)、パイプとソケットの時刻、
ext4 の書き出すころかに使う。細かい時計でつけた時刻 (utimensat の NOW、ftruncate、tmpfs) は床に覚え、粗い時刻はそれより
前にならない (Linux の multigrain の floor と同じ: ちがう道でつけた時刻が逆にならない)。ロックを待った時間 (大きなロック、
ext4 のロック) とページフォルトの時間も、待つたび・フォルトのたびに時計を 2 度読んでいた (取ったあとの 1 度は、ロックを
持ったまま) ので、くじ (SAMPLE: 8 回に 1 回) にあたったものだけ測って 8 倍する (待った回数はいつも数える)。
create-unlink は 1 つで 72 → 55 µs、4 つで 64 → 61 µs ほど (同じホストで 3 回ずつかわりばんこに、中央値)。

それでも 4 つのとき、作る・消すは ext4 のロックで 1 つずつだった (1 回のうち、ロックの中が 40 µs ほど)。そこで ext4 のロックを
読み書きロックにした: ふつうの道 (大きなロックの中) はいままでどおりひとりで持ち、大きなロックなしの作る・消す (fastdir) と、
ExtInode を落とすところ (数を減らすだけのとき: close) はいっしょに持つ。いっしょに持つものどうしは、ディレクトリごとのロック
(64 本: Linux の i_rwsem)、inode を取る・返すロック (ALLOC: ビットマップ、グループディスクリプタとスーパーブロックの数、
Linux のグループごとのロック)、帳簿のロック (BOOK、META_BOOK、NAME_BOOK: キャッシュの書いた印、ExtInode の数、meta() の覚え、
名前の覚え) で分ける。ExtFs の RefCell はみな Shared (同じ使いかたで、いっしょに持っているときだけ帳簿のロックを取る) に、
Cell は atomic にしたので、ふつうの道のコードはそのまま。ひとりで持とうとするものは、いっしょに持つものがみな出るのを待つ。
はじめは帳簿のロックが 1 本で、1 回に 71 度取って 1 度に 4.7 回待っていた (ディレクトリのロックは 1 度も待たなかった)。
いっしょに持っているあいだはブロックのキャッシュの表に足したり捨てたりしない (足すのはディスクを読むとき、捨てるのは
ブロックを返すときで、どちらもひとりで持つときだけ: いっしょに持つ消す道は、リンクが 1 つで中身のブロックのないものだけ。
ほかはひとりで持ちなおして消す) ので、表は帳簿なしで引く。グループディスクリプタの場所の欄もマウントしてから変わらないので
帳簿なしで読み、書き出すころかも数だけ読む。ロックは順 (rank) の小さいものから取り、まちがえると panic。新しい inode の
generation の乱数は、CPU ごとにまとめて作る (Linux の get_random_u32: いままでは 1 つごとに鍵を進めて ChaCha20 のブロックを
作り、時計も読んでいた)。create-unlink は 4 つで 55〜58 → 30〜34 µs (同じホストで、かわりばんこに)。1 つのときは、帳簿の
ロックを取るぶん (1 回に 40 度ほど) 少し重い。記録 (doc/bench/smp.md) では 4 つで 61.8 → 34.5 µs、Linux 7.3 の 0.57 倍 → 0.28 倍、
伸びは 1.05 倍 → 1.89 倍 (Linux は 4.08 倍)、大きなロックを待った時間は 20% → 6% (close が持つ時間は 27.2 → 6.5 µs)。

4 つのとき Linux 7.3 より遅いのは write-4k だけになった (1.19 倍)。大きなロックなしの pwrite (vm::write_fast) は、1 回に
時計を 2 度読み (許しの秒と、書いたページの列の古さ)、4 KiB を写すあいだページキャッシュぜんたいのロック (PRIV) を持って
いたので、ちがうファイルでも 1 つずつだった。秒は粗い時計で読む (ext4 の時刻も粗い時計なので、同じ秒ならふつうの道が書いても
時刻は変わらず、答えは同じ)。写すあいだは、ファイルごとの書くロック (64 本: Linux の i_rwsem。同じファイルへの書きこみは
まざらない) だけを持ち、PRIV は許しと大きさを確かめて、写すページの参照を取るあいだだけ持つ (表から外されても捨てられない)。
ファイルシステムが書きはじめるとき (write_permit_drop)、ページを捨てるとき (file_changed)、IN_MODIFY の見張りが置かれた
とき (write_permits_revoke) は、そのファイルの (みなの) 書くロックを取って、写している途中のものが終わるのを待つ。書いた
印は写したあとにつける: ページがもうみな書いたページの列にあり、写すあいだにファイルシステムが列を受けとらなければ
(TAKEN が同じ)、PRIV を取りなおさない。ほかの道 (file_page) がページを表から外していても列には入れる (take_written は
そのまま渡し、まだブロックのキャッシュのページなら書き出す印がつく)。write-4k は 4 つで 4.5〜4.9 → 2.8〜2.9 µs (1 つは
4.4〜5.0 µs のまま。同じホストで、かわりばんこに)。記録 (doc/bench/smp.md) では 4 つで 4.5 → 2.5 µs、Linux 7.3 の 1.19 倍 → 0.64 倍、
伸びは 1.04 倍 → 1.83 倍 (Linux は 2.39 倍)。これで 4 つのときに Linux 7.3 よりはっきり遅いものはなくなった (futex-wake、pipe、
stat の 4 つは 1.01〜1.13 倍で、はっきりしたちがいなし: どれも、いちばん軽い getppid でも 4 つで 1 つより遅くなるところ
(QEMU の TCG の中で、システムコールが 1 つずつになるらしい) に、Linux といっしょにはりついている)。はじめは印をつけるたびに PRIV を取りなおしてページごとに表を引き、
1 つで 2 µs 遅くなっていた。

それから、ファイルの終わりへの書きたし (write) も大きなロックの外に出した (file::fast_write_file から ExtFs::fast_append)。
前は伸ばす write が 1 回 38 µs 大きなロックを持ち、4 つのプロセスがそれぞれ自分のファイルに 4 KiB ずつ書きたすと、合わせて
1 つのときの 0.37〜0.48 倍に減っていた。fastdir の作る・消すと同じく、ext4 のロックをいっしょに持ち、書きかえる前にみな
確かめて (append_fits: 最後の extent (木が深ければ、いちばん後ろの葉の) のすぐあとの物理ブロックが空いていて、そのまま
伸ばせる。読むブロックがみなキャッシュにある)、だめなら何も変えずにふつうの道へ。同じ inode の書きたしは dir_lock で 1 つ
ずつ (Linux の i_rwsem)。ブロックをとるところ (ビットマップと数) だけ ALLOC の中で、extent を伸ばす (根か葉をその場で:
ext_extend_leaf) のと中身を写すのは、その inode だけのものなので、ほかのファイルの書きたしといっしょに進む。fd の表と開いた
ファイルが自分だけのもの、1 MiB まで (はじめは 64 KiB。下の (7))、O_DSYNC / O_DIRECT でないもの、LSM のラベルのないもの、IN_MODIFY の見張りがない
とき (ふつうの道ができごとを出す) だけ。
空のファイル (extent がまだない: cp や tar が作ったばかりのファイル) へのはじめての write も (前は「extent がつづかない」で
ふつうの道へ: cp -r で 2 万回)。ふつうの道の map と同じく file_goal (プロセスごとのところ) から、alloc_block_run と同じ順で
k こつづいて空いたところをさがし (first_free: goal のグループの goal から、それから次のグループ (8 つまで) のはじめから。
ビットマップがキャッシュにないグループに来たらふつうの道へ)、extent を根に 1 つ足す。先取りはしない (1 度しか書かない
小さなファイルの先取りは、消しても次の書き出しまで返らない: test/createrace.c の mix-counts が見つけた。2 回目の書きたし
から)。新しくとったブロックのページは、ふつうの道の write と同じくページキャッシュの表 (vm の PRIV) にも入れる (入れないと、
書いてすぐ読むもの (cp の元) が大きなロックの道で読みなおした)。bsdtar で zig の木を展開したあと 3 つの cp -r を同時に
動かし、中身のハッシュが同じで e2fsck -fn がきれいなことを確かめた。

まちがえやすかったところ: (1) O_APPEND の位置。ふつうの道は、終わりを大きなロックの中で読んでから ext4 のロックを取って
書いていたので、そのあいだにロックなしの書きたしが入ると、同じところに上書きした (test/appendrace.c: 4 つの子が同じ
O_APPEND のファイルと自分のファイルに大きさのちがう記録を書きたし、読む子が read と MAP_SHARED で途中を見る、が見つけた)。
Linux と同じく、終わりはファイルシステムが書くときにロックの中で読む (Inode::write_append。眠ってやりなおすときも読み
なおす)。splice / sendfile / copy_file_range の copy-append (aios がえらんだちがい) は、書きおわるまでロックなしの書きたしを
止める (file::SlowAppend: 数を足してから ext4 のロックをひとりで取って放し、いま書きたしているものが出るのを待つ)。
(2) ブロックをとるとき、そこを MAP_SHARED で写している穴の 0 のページを引きとる表 (vm::adopt_hole) は大きなロックのもの。
とるのは終わりの先だけで、終わりの先は写せない (SIGBUS。切りつめたところは外す) ので、ロックなしのときは見ない
(/proc/bkl の touched without the big lock が見つけた)。(3) ブロックのキャッシュの表 (BTreeMap) は、いっしょに持つもの
どうしは帳簿のロックなしで引く (表を変えるのはひとりで持つときだけ、の約束だった)。書きたしは新しくとったブロックの 0 の
ページを表に足すので、引いているあいだに木の節が入れかわる (たまに「fast append ... broke off」が出た)。足すのは
map_edit の中で: 引く人の数を足してから印を見る、変える人は印を立ててから数が 0 になるのを待つ。いっしょに持っている
あいだは表から捨てない (ほかの CPU が引いたページを使っているかもしれない)。

速くするには、書きたしがそのまま伸びること (ふつうの道へ行くと ext4 のロックをひとりで持ち、みなを止める) が大事だった。
はじめは 4 つのとき 6 割がふつうの道へ行った: (a) 木が根だけ (extent 4 つまで) のものしか伸ばさなかった。少し細切れの
ディスクでは、ファイルはすぐ葉のある木になる。(b) ふつうの道は、使われていた goal のかわりに空きのはじめから取るので、同じ
グループに書きたすファイルどうしで、たがいの次の 1 ブロックをとりあった。(b) は Linux の mballoc の buddy と同じく、2 のべきの
大きさの空きをそのべきにそろえてとり、ファイルのはじめのブロックはプロセスごとにずらす (ext4_inode_to_goal_block の
colour。aios は delalloc がないので nodelalloc と同じ)。appendbench (4 KiB ずつ、8 MiB で ftruncate) は 1 つで 1 回 30〜33 →
19〜25 µs、4 つで合わせて 0.37〜0.48 倍 → 0.56〜0.96 倍 (はかるたびにばらつく)、write が大きなロックを持つ回数は 1/30〜1/60。のこりは ftruncate (8 MiB を
放すのに 1 回 3.8 ms ひとりで持つ) と、とりあい (0.5%) と書き出し。/proc/bkl に、ロックなしの書きたしの数と、ふつうの道へ
行ったわけを出す。

それから、同じ VM の Linux 7.4 とくらべた (test/linux-vm.sh exec で appendbench): Linux は 1 つで 22〜24 µs、4 つで合わせて
7〜7.8 µs (3.1 倍)、aios は 21 µs と 26 µs (0.82 倍)。Linux は delalloc で、write のときにブロックをとらない (書き出すときに
まとめて。このベンチは 8 MiB で切りつめるので、Linux は一度もディスクに書かない)。ロックごとに待った時間をはかって、大きい
ものから:
(1) ALLOC (CPU の 17%)。extent の木をたどるのと、0 のページを用意して extent を伸ばすのは inode だけのものなので ALLOC の外へ、
ビットマップの印は k ブロックを 1 度に (take_bits)。それから先取り (Linux の mballoc の inode の preallocation): ALLOC を
取ったとき、書く分のあとにつづく空きを 64 ブロックまでビットマップでとっておき (Resv。箱は dir_lock と同じ分け方)、次の
書きたしは ALLOC なしで使う。とってあるのはまだどのファイルのものでもないブロックなので、書き出しのはじめにみな返す:
ジャーナルのコミットに先取りは入らず、電源が落ちても、だれのものでもないブロックがビットマップにのこらない。ENOSPC の
ときも返してからとりなおし、ふつうの道も、次のブロックが先取りのはじめならそこを使う。
(2) KMEM: kalloc のページを 1 枚ずつ取る・返すのを、CPU ごとの列で (Linux の per-cpu のリスト pcp)。
(3) BOOK: ブロックのキャッシュの印 (dirty / data / lazy_csum) を、書きたしのあいだ CPU ごとにためて終わりに 1 度だけつける
(MarkBatch。前は 1 回の書きたしで 9 度取った)。キャッシュの表を引く印も CPU ごとに。帳簿のロックは少し回ってから wfe で
待つ (回りつづけると、TCG では持っている CPU まで遅くなる)。
(4) 書き出すころ: たまったら (Linux の dirty_background_ratio にあたるところ)、ロックなしの道は書き出しのスレッドを起こして
(vfs::kick_flusher_lockless: smp::defer_wake) そのまま書く。ふつうの道へ行くのは 2 倍 (書いた人を待たせるところ) から。前は
1 倍でふつうの道へ行き、起こすだけのために大きなロックに並んだ。
(5) ftruncate: 外したブロックのキャッシュのページは、ext4 のロックを放してから返す (1 回 2.6〜4.5 ms → 1.6〜3 ms)。
5 回のまん中で、1 つ 21.4 → 16.7 µs (Linux より速い)、4 つで合わせて 26.1 → 14.5 µs (0.82 → 1.15 倍、よいときは 9.7 µs)。
のこりは、ftruncate が ext4 のロックをひとりで持つあいだ (ロックなしの書きたしがみな止まる)、書き出しのスレッドの眠らない
ところ、extent のとりあいでふつうの道へ行く 0.5%。

(6) ftruncate (2026-11-14): /proc/ai/prof で中を分けると、ext4 のロックをひとりで持つ 1 回 2.3 ms のうち、ページキャッシュ
(vm.rs の PRIV) からそのファイルの 2048 枚を木から抜くところ (vm::file_changed) が 0.9 ms、外したブロックのキャッシュの
片づけ (印を消す、表から抜く、order を作りなおす) が extent 1 つで 177 µs (8 MiB で 1.8 ms) だった。ビットマップを書きかえる
ところは 5 µs ほど。(a) ページキャッシュは、ロックを取る前にいちど捨てておく (ロックの中の file_changed はそのまま: 書きこみの
許しを取り消し、ロックなしで写しているものを待ち、そのあいだに入ったものだけを捨てる)。(b) ブロックのキャッシュの片づけは、
ロックの中では範囲を覚えるだけ (Cache の forget_later) にして、ロックを放してから、いっしょに持って 64 ブロックずつ BOOK を
取りなおして片づける (drain_forgets。表は map_edit の中で)。放したブロックはコミットまでだれも取らないので、flush のはじめにも
残りを片づければ、新しい持ち主のページや印を消すことはない。ひとりで持つあいだは 1 回 2.3 ms → 0.19 ms、appendbench
(2 秒ずつ 3 回) で、4 つのときに ext4 のロックを待った時間は 1236 → 730 ms、4 つで合わせて 14.6 → 13.8 µs。

(7) 大きな write と、終わりからの pwrite (2026-11-22)。ロックなしの書きたしを 1 MiB まで (ExtFs::FAST_APPEND_MAX。ページの
入れ物はヒープに、とれなければふつうの道へ)、ちょうど終わりからの pwrite (ファイルを伸ばす) も同じ道で (file::fast_pwrite。
O_APPEND で開いたものも off に: aios がえらんだちがい pwrite-append)。先取りは書く大きさに合わせて、1 回の書きたしの 8 回分
(64 ブロックから 2048 ブロック = 8 MiB まで)。
たしかめるうちに、前からのこわれを見つけた: ふつうの道 (sysfile.rs の write_flags) は 64 KiB ずつファイルシステムに渡して
いたので、O_APPEND の 64 KiB より大きい write が何回にも分かれ、そのあいだにロックなしの書きたしが入って、記録がまざった
(test/appendrace.c に 64 KiB から 640 KiB の記録と、自分のファイルへの pwrite を足したら、ext4 で「broken record」。
tmpfs はこわれない)。Linux は 1 回の write のあいだ i_rwsem を持つので、まざらない。ふつうのファイルは 16 MiB まで 1 回で
渡す (ext4 の write は 1 回の中で ext4 のロックをひとりで持つ。入れ物がとれなければ、いままでどおり 64 KiB ずつ)。pwrite も同じ。
appendbench (2 秒、1 回の write の µs、1 つ / 4 つで合わせて):

| | 256 KiB | 1 MiB | 4 MiB |
|---|---|---|---|
| Linux 7.4-rc3 | 1019 / 294 | 3906 / 1114 | |
| aios の前 | 1201 / 1591 | 4870 / 4839 | 18519 / 19231 |
| aios | 466 / 412 | 1869 / 1903 | 14599 / 16000 |

1 つなら Linux の 2 倍ほど速い。4 つの伸びは 1.1 倍ほど (Linux は 3.5 倍): Linux は delalloc で、write のときにブロックを
とらず、このベンチの大きさではほとんど書き出さない。aios は書いたものを書き出しのスレッドがすぐディスクに書くので、4 つの
ときはディスクへの書き出しとそのあいだの ext4 のロックで止まる。

(6) 2026-11-23: 1 MiB の 4 つを /proc/ai/prof と /proc/ai/bkl で分けると、(a) 書いていない中身を 16 MiB (dirty_base の
1/4) ためると書き出しを起こし、32 MiB で書く人を待たせていた (Linux は使えるメモリの 10% と 20%: 2 GiB の VM で 200 MB と
400 MB ほど)。1 MiB を書く 4 つは 10 ms ほどで 16 MiB になり、ずっとディスクを待った。(b) ftruncate が大きなロックを 1 回
14.5 ms 持っていた (32 MiB の切りつめで、ページキャッシュの 8192 枚を捨て、放したブロックのキャッシュを片づけ、ページを
返す)。4 つが 32 回ごとに切りつめると、大きなロックがほとんどうまった。(c) ロックなしの書きたしの 1 割ほどが「extent が
つづかない」でふつうの道 (大きなロックと ext4 のロックをひとりで持って 1 回 4 ms。そのあいだほかの書きたしは ext4 のロックを
待つ) に落ちた: 先取りが書く大きさの 8 回分 (8 MiB まで) で、空のファイルへのはじめての書きこみはとらないので、4 つの
ファイルの先取りがとなりあい、使いきるとつづきがほかのファイルのものだった。
したこと: (a) 書いていない中身をためてよい数を、使えるメモリ (空きのページと覚えているブロック: Linux の
global_dirtyable_memory) の 1/10 に (2 倍で書く人を待たせるのは同じ。少なくとも前の 16 MiB。5 秒たてば書き出すのも同じ)。
すぐに切りつめたり消したりするもの (一時のファイル) はディスクに行かない (切りつめは書いていない印を捨てる)。
(b) 切りつめのページキャッシュを捨てるところと、放したブロックのキャッシュの片づけとページを返すところは、大きなロックを
放して (smp::unlocked。中はロックなしの道のものだけ: vm::file_changed、kalloc::put、ext4 のロックをいっしょに持つ
drain_forgets)。(c) 先取りを書く大きさの 32 回分 (32 MiB まで) に、空のファイルへのはじめての書きこみも 256 KiB からは
先取りする。1 MiB の 1 つ / 4 つ (2 秒、3 回): 前 1894 / 1912 µs (0.99 倍) → 1622〜2016 / 1288〜1479 µs (1.27〜1.36 倍)。
同じ日の Linux 7.4-rc4 は 4228 / 1092 µs (3.87 倍)。(a) をしないと 4 つは 1626〜1702 µs。
のこり: ふつうの道に落ちるもの (6% ほど) は、まだ使っていないグループ (BLOCK_UNINIT) のはじめと、切りつめで放してまだ
コミットしていない (放したばかり: held) ブロックにぶつかるところ。Linux は delalloc で書くときにブロックをとらないので、
すぐ切りつめるものはブロックをとりも放しもしない。

本物のビルドでも見た (test/zbench.c: zig 0.17 の zig cc で test/*.c の 112 こを -c でコンパイル。102 こ通り、10 こは musl
にないヘッダでどちらも通らない。同じ VM、4 CPU、cortex-a72、ext4)。

| | 1 つずつ | 4 つずつ | 伸び | 4 つのときの user / system / idle (CPU 秒) |
|---|---|---|---|---|
| Linux 7.4-rc2 | 215.3 秒 | 63.7 秒 | 3.38 倍 | 156 / 42 / 57 |
| aios | 146〜156 秒 | 48〜52 秒 | 3.25 倍 | 148 / 6.9 / 53 |

aios のほうが 1.3 倍ほど速く、カーネルにいる時間は Linux の 1/6。休んでいる時間は同じくらいで、終わりのほうで動いている
コンパイルが減るところ (ロックを待っているのではない: 大きなロックを待ったのは 4%、ext4 のロックはほぼ 0)。はかるうちに
見つけたもの: (1) /proc/stat の system がいつも 0 で、カーネルにいた時間が idle に入っていた (tick で、タイマの割りこみが
来たときにスレッドがいたかを数えていたが、カーネルは割りこみを止めて走る)。スレッドの cpu_ns と sys_ns を足すところで
CPU ごとにも足し (proc::RUN_NS、SYS_NS)、いま走っているものの分も入れて user、system、idle を出す。intr (割りこみの
番号ごとの数: irq::COUNTS)、ctxt (切りかえの数)、procs_blocked (シグナルで起きない眠り: ps の D) もいつも 0 だったので、
数えて出す。(2) xargs (uutils
findutils 0.11.0。上流の main も) は -P を受けとるが「NOT IMPLEMENTED」で、1 つずつ動かしていた: xargs -P 4 で 4 つの
sleep 1 に 4.1 秒。pkg/rust/findutils の xargs-max-procs.patch で、GNU と同じく max-procs こまで並べる (どれかが終わるのを
waitpid で待って次を。0 は上限なし。255 で終わるか殺されたものがあれば、走っているものを待ってから 124 / 125 で止める。
配布元のテストに 3 つ足して、みな通る)。aios の中で 4 つの sleep 1 は 1.1 秒、zig cc のビルドを xargs -P 4 で回すと
151 → 53 秒。

ふだんのしごとも同じ VM でくらべた (秒。zig 0.17 の tarball (2 万のファイル) を展開して、find、du、rg -c、cp -r、rm -r、
musl と zig の std (4 千のファイル) の git、zig cc で musl の libc と compiler_rt を作る、それから 37 のプログラムを make。
道具はどちらも同じ静的なもの: bsdtar、uutils の coreutils と findutils、rg、git、GNU make、zsh。Linux は 4 CPU の
cortex-a72 で ext4 の /work。test/workload.sh)。

| | tar -x | find | du | rg | rg -j1 | cp -r | rm -r | git add | git status | git log | zig の libc | make -j1 / -j4 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| Linux 7.4-rc2 | 28.1 | 0.71 | 0.74 | 0.96 | 2.40 | 19.9 | 7.40 | 11.0 | 0.07 | 3.89 | 336 | 69.2 / 20.7 |
| aios (11/10、はじめ) | 25.4 | 0.32 | 1.22 | 3.23 | 4.35 | 26.9 | 3.95 | 4.60 | 0.12 | 1.47 | 252 | |
| aios (f778c8f) | 25.5 | 0.38 | 1.02 | 1.20 | 2.21 | 25.7 | 4.68 | 5.03 | 0.16 | 1.70 | 244 | 52.1 / 16.2 |
| aios (2d9a29b) | 23.1 | 0.34 | 0.84 | 1.08 | 2.45 | 22.1 | 3.48 | 5.00 | 0.12 | 1.86 | 244 | 48.8 / 14.3 |

rg が遅かったのは大きなロック (rg -j4 で、持っている時間が 1 CPU の 93%、待った時間が 208%): スレッドが fd の表を分けて
いると、大きなロックなしの read も stat も open もしなかった。位置の札 (read)、opendir の答えを statc に、スレッドの
ある表の stat と open (上の「スレッドのあるプロセス」) で 3.23 → 1.20 秒 (同じ木をもう一度なら 0.97 秒)。のこっている
差は du (1.38 倍)、はじめての rg (1.25 倍)、git status (0.09 秒)。cp -r (1.29 倍) は、ext4 のブロックのキャッシュが 64 MiB
までで、展開したばかりの木の中身を読みなおしていた (RAM の半分までにして 20.3 秒)。2d9a29b (ブロックのキャッシュ、fcntl・
getcwd・readlinkat・opendir の速い道、空のファイルへのはじめての write) で du は 0.84 秒、はじめての rg は 1.08 秒、cp -r は
20〜22 秒 (はかるたびに 2 秒ほどゆれる)。はかるうちに見つけたもの: Linux の
VM (test/linux-vm.sh の init) は RTC を読まずに 1970 年から始まるので、ファイルの時刻がみな未来になり、zig cc は
キャッシュを信じずにプログラムごとに libc を作りなおしていた (1 つ 7 分)。init は /now があれば時計をそれに合わせる。

2026-11-11 は git status と du (上の「git status」と「表の大きさを RAM から」)。同じ日に同じ VM で前のカーネルとくらべた
(このホストは CPU 4 つを QEMU がみな使うので、表の日より遅く出る: git add は前のカーネルも 12 秒)。commit したすぐあとの
git status は 0.27 → 0.18 秒、2 度目からは 0.072 → 0.040 秒、du は 0.87〜0.94 → 0.56〜0.61 秒、はじめての rg は
1.28 → 1.06 秒、rg -j1 は 2.25 → 2.09 秒。rg -j4 でのこる大きなロックは close (2 万回、12 µs: スレッドで表を分けていると
棚にしまえない) と、はじめて開いて読むもの (ディスクを読む)。

2026-11-22 は cp -r を同じ日に同じ VM でくらべなおした (bkl-file (5) のあと。tar -x した zig の木を 3 回。Linux は
test/linux-vm.sh exec に LINUX_WORK_DIR (道具と tarball を /work に) と LINUX_WORK_SIZE=3G、LINUX_SMP=4、
LINUX_CPU=cortex-a72): Linux 7.4-rc3 は 20.2 / 21.1 / 18.8 秒、aios は 19.8 / 16.8 / 20.1 秒。ふだんのしごとで Linux より
遅いものはなくなった。

ファイルを写したところのページフォルト (Firefox の起動で 6 万回、大きなロックを持つ時間の 2.5 秒) をしらべると、大きなロック
なしの道 (fast_fault) のほうが、ロックの道より遅かった (MAP_PRIVATE で 1 ページ 40 µs)。PTE を書くたびに、すべての CPU の
TLB を消していた (tlbi …is) が、QEMU の TCG ではこれが全部の CPU を止めて合わせるので重い。arm64 では、無効な PTE と
アクセスフラグの落ちた PTE は TLB に入らないので、新しいページを入れるときは消さなくてよい (Linux も消さない)。消すのは
TLB に入っているかもしれない PTE を変えたときだけにし (flush_changed)、ロックなしの道でも、ほかの CPU がそのページ表を
載せていなければこの CPU の分だけにする (flush_va_unlocked: PTE を書いてから ACTIVE_ROOT を見る。載せる CPU は ACTIVE_ROOT を
書いてから TLB を消して表を読む)。40 → 4 µs。それから Linux と同じく、ファイルを読むフォルトでは、まわり (64 KiB のまど:
fault_around_bytes) のページも、ページキャッシュかブロックのキャッシュにあればいっしょに写す (ディスクは読まない。ファイルの
終わりより先と、.bss の始まりのページは写さない)。ロックなしの道は、まどのページをページキャッシュの木の 1 回の range で
引く (ページごとに引くと、4 つで表のロックに並んだ)。MAP_SHARED も写しの表を通して同じ。写したところで読むブロックが
キャッシュになければ、まわりの 32 ブロック (128 KiB) を、ディスクの上でつながっているぶんずつ 1 回で読む (Linux の mmap の
read-around。いままでは 4 KiB ずつで、Firefox の起動で 1 万 7 千回読んでいた: おそいディスクでは、そのたびに探しにいく)。
32 MiB のファイルを読むだけで写して 1 ページずつさわると、1 ページ 40 → 0.7 µs (Linux 7.3 は 2.2 µs)、4 つで 150 → 1.9 µs
(2.6 µs)、MAP_SHARED は 9.4 → 4.0 µs (2.0 µs)。Firefox (headless) の大きなロックの中のページフォルトは 25608 → 9068 回
(まわりで 7 万 7 千ページ)。

そのとき、ほかの重いところも 3 つ見つかった。mmap の場所は MMAP_BASE から上へ進むだけで、外したところを使わなかったので、
写して外すのをくりかえすプログラム (8 GiB の予約や、長く使った Firefox) は、下が空いていても 512 GiB の端で ENOMEM になった。
上の端までになければ、MMAP_BASE からさがしなおす (Linux もいつも空いているところからさがす)。munmap は、ページの表のない
ところを 2 MiB ずつたどっていた (L2 の表がなければ 1 GiB とばす)。それから munmap と exec (fork した写しを捨てる) は、
MAP_SHARED の領域のページをみな鍵にして 1 つずつ写しの表を引いていた (写していないページも)。表を range で引くと、256 MiB の
MAP_SHARED (1 ページさわった) の munmap が 6.6 ms → 93 µs (Linux 7.3 は 0.7 ms)、それを持ったままの fork + exec が
7.4 → 2.6 ms (7.6 ms)。smpbench に map-file (1 MiB の自分のファイルを写して 256 ページさわって外す) を足した。Linux は
その munmap で 1 ページずつすべての CPU の TLB を消す (TCG では全部の CPU を止める) ので、ここでは大きくちがう (aios は
ほかの CPU が載せていなければ自分の分だけ)。スレッドのあるプロセス (ほかの CPU でもスレッドが動いている) では aios も
すべての CPU に消させるしかなく、64 ページまでは 1 ページずつだったので、64 ページの munmap が 2.8 ms (Linux 7.3 は 4.0 ms)
かかった。本物の CPU では 1 ページ消させるのは 1 µs もかからず、全部消すと (aios は ASID を使わないので) すべての CPU の
すべてのプロセスの TLB を捨てることになるので、いままでどおりがよい。TCG では 1 ページごとに全部の CPU を止めて合わせる
(40〜80 µs) ので、全部消す 1 回 (100 µs ほど) のほうが 2 ページから安い。起動してすべての CPU が動いたら、すべての CPU に
1 ページ消させるのにかかる時間を測り (calibrate_tlbi)、5 µs をこえれば 2 ページから全部消す。64 ページの munmap は
2.8 ms → 115 µs、16 ページは 662 → 120 µs。

それでも Firefox で大きなロックをいちばん長く持っていたのは munmap (1 回 154〜218 µs) だった。munmap の中を区間に分けて
測ると、TLB を消すところではなく、写したファイルの鍵を集めるところ (shared_keys) が 1 回 62 µs で、いちばん重かった。
[start, end) にかかる領域をさがすのに、領域の表の頭から end まで (start より前の、かからないものもみな) 見ていた。
Firefox は領域が何千もあるので、munmap のたびに何千も見る。MADV_DONTNEED (discard) も同じだった。領域は重ならないので、
start より前に始まるもので start にかかりうるのは、最後の 1 つだけ (Linux の vma_find も start から引く)。そこから
見るようにした (vmas_in)。smpbench に mmap-busy (ファイルの小さな写しを 3000 持ったプロセスで mmap と同じこと) を足した:
129〜274 µs → 30 µs (領域のない mmap は 24 µs)。Firefox の munmap は 1 回 154〜218 → 76〜93 µs、ロックを持った合計は
980〜1290 → 400〜470 ms になり、いちばん長く持つものではなくなった。

munmap と、アドレス空間を捨てるとき (exit、exec) は、外すページと写しの表の鍵を、はじめにみな Vec に集めていた。
3.4 GB のモデル (ai.gguf) を写した llama-server を止めると、鍵が何十万にもなり、その Vec が 12 MB をヒープにほしがる
(2 MiB の予備にも入らない)。2 GB の aios ではモデルでメモリがいっぱいで取れず、`sudo poweroff` でカーネルが止まった
(memory allocation of 12582912 bytes failed、sys_munmap → shared_keys)。いまは Linux の mmu_gather と同じく少しずつ返す:
PTE を 0 にしたページを 128 枚ためたら TLB を消して返し (Gather)、写しの表は領域ごとの鍵の範囲 (shared_ranges) から
64 ずつ取り出して返す (release_shared_ranges)。どちらもヒープを使わないので、メモリが足りないときも外せる。
同じ形だった MADV_DONTNEED (discard) と、縮めたファイルのページをみなのアドレス空間から外すところ (drop_file_range) も
Gather で。
test/bigunmap.c は 64 MiB の MAP_SHARED に書いて、munmap、半分ずつの munmap、写したままの exit のあとに、みなファイルに
書き戻されたかを見る (まとめる数をなんども越える)。

写しているファイルのページは、写しているあいだ捨てなかった (MAP_SHARED は写しの表が、MAP_PRIVATE で読むだけのものは
ページキャッシュが参照を持ち、swap_out は自分だけの無名のページしか追い出さない)。そのため RAM より大きいファイルを
写して読むと (llama-server が 3.4 GB のモデルを読みこむ)、RAM が写しのページでいっぱいになり、ページが取れなくなった
フォルトはそのスレッドを SIGKILL にしていたので、たまたまスタックをのばした init が殺されてカーネルが止まった
(pid 1: out of memory → init exited with status 9。1G の VM で 1.5 GB を写して読むだけで起きた)。いまは Linux と同じく:
- スワップの前に、写しているファイルのページでしばらく触れていないものを外して捨てる (PageTable::reclaim_file。
  swap_out と同じ clock で、AF の立っているものは落とすだけ、落ちたままのものを外す。外すのは、写しの表にあって
  書いていないページと、書きこみ禁止のまま写したページキャッシュのページだけ。1 回に見る PTE は数をかぎる)。
  外したページは、ほかに写しているものがなければ写しの表 (release_shared) とページキャッシュ (shrink_cache) から捨て、
  ext4 のブロックのキャッシュもだれも持っていない古いものを捨てる (ExtFs::shrink。ふだんは上限をこえたときだけ
  1 つずつ捨てるので、手放したページがそこに残っていた)。次に触れればフォルトで読みなおす。
- それでもページが取れないフォルトは、いちばんメモリを持っているプロセス (init のほか) を SIGKILL で終わらせて
  空け、困ったスレッドは少し待って同じ命令からやりなおす (oom::on_fault。Linux の pagefault_out_of_memory)。
  init は殺さない。空きが足りているのに取れなかったとき、わざと取れなくした (`fail ... page`) なら、いままでどおり
  困ったものだけを殺し、ほかが返したあとなら、だれも殺さずにやりなおす。
- 終わったプロセスのアドレス空間は、終わったときに捨てる (Linux の exit_mm)。前は親が wait するまでゾンビが
  持っていたので、殺したものが終わっても親が片付けるまでメモリが戻らず、そのすきに 2 つめ (親) まで殺していた。
  ゾンビの /proc/PID/stat と status の大きさは 0 (Linux と同じ)。
test/bigmap.c は RAM の 1.5 倍のファイルを MAP_SHARED と MAP_PRIVATE で写して、ページごとの印を 2 回ずつ確かめる。
test/oomfault.c は RAM とスワップより大きい無名のメモリに書く子が SIGKILL で終わり、そのあいだ書きつづける親が
生きのこるのを見る (どちらも時間がかかるので ctests には入れない)。

つぎに長く持っていた read と write を分けるため、/proc/bkl の「hold の長いもの」で、1 つめの引数が fd のシステムコール
(read、write、readv、pread64、ioctl、sendmsg、recvmsg など。syscall::FD_SYS) を、その fd の開いたものの種類
(file、proc、pipe、unix、inet、eventfd、tty、dev、timerfd、other: file::CLASSES) ごとに「read pipe」のように出すようにした
(Linux にはないもの)。Firefox では read pipe が 2961 回 163 µs で、ロックなしの道からはずれたわけはほとんど「空」だった。
O_NONBLOCK で空のパイプを読むもの (イベントループは起こしの印のパイプを EAGAIN まで読む) は、Linux の pipe_read と同じく
何も変えずに EAGAIN を返すだけなので、ロックなしの道で答えるようにした (書き手がいなければ 0)。ただ Firefox のは、ほとんどが
中身が来るまで眠る read だった。眠るにはロックが要る。その道を prof で見ると、proc:wakeup が 12969 回、1 回 50 µs だった。
眠っているものを起こすのに、生きている Proc をみな見ていた (Firefox はスレッドが多い)。スケジューラが次を選ぶ pick も、
タイマの割り込みのたびの wake_expired も同じだった (pick を含む切りかえが 1 回 49 µs、13440 回)。Linux のように並びを持つ
ようにした: chan のハッシュごとの、眠っているものの並び (wait queue。256 こ)、期限つきで眠っているものの並び、走れるものの
並び (runqueue)。Proc の添字でつなぐので、眠るとき・起きるときに heap を使わない。眠るときに自分を入れ、起きて走りだしたとき
に自分で出る (起こし方が wakeup、シグナル、期限、kill といくつもあるので、起こす側は出さない。並びに残った起こされたものは
state でとばす)。Runnable にするところ (5 か所) は make_runnable 1 つにした。終わったスレッドは pick が見つけて片づけていた
ので、スケジューラが、そのスレッドから切りかわってページ表を外したところで片づける。起こしたものにゆずらせる相手は、CPU
ごとの、いま走らせているもの (ON_CPU) から選ぶ。Firefox で wakeup は 50 → 23 µs (残りはほかの CPU を起こす IPI。TCG では
重い)、切りかえは 49 → 32 µs、大きなロックを待った時間は 62.8% → 55.0%。net の往復 (4 CPU、3 回): pipe_rr は 0.85〜0.91
倍の時間、tcp_rr_epoll 0.86〜0.96 倍、unix_rr 0.96〜0.98 倍、futex_rr は 0.97〜1.14 倍 (ゆれの中)。

renameat を見る前に fsbench をくらべなおすと、10/21 の記録 (ebc0798) より stat (作ったばかりのファイルを 1 回ずつ) が
15.5 → 37 µs、deep-stat が 7.6 → 15 µs と遅くなっていた。st1 (1000 のファイルを作って 2 回ずつ stat) で 1 つずつコミットを
さかのぼると、2 つのわけがあった。(1) statc の表 (61e3060) は 1024 こで、1 つの場所に 1 つだけ: 1000 のファイルを順に引くと、
同じ場所になったものが追い出しあって、2 回目も 4 割しか当たらない (当たらないと、ふつうの道で引いて書きなおすので、ふつうの
道より遅い)。深いパス (12 段より多い) は表に入らず、毎回引いて外れていた。(2) 大きなロックなしの create (8f3f33e) で作った
ファイルは、パスの覚え (PATHS) に入らない (パスの覚えは大きなロックの中のもの)。そのうえ ext4 の名前のキャッシュは、
ディレクトリのブロックを書きかえるたびに、そのディレクトリの分をみな捨てていたので、はじめの stat は索引をなめなおしていた。
直したもの: statc の表を 4096 こ・4 つずつの組 (4-way) にし、通ったディレクトリは 22 段まで。表の版を、ディレクトリごとから
(ディレクトリ, 名前) ごと (65536 の箱) にした (Linux の dentry ごとの d_seq): ディレクトリに名前を足しても、ほかの名前の答えは
古くならない (ディレクトリの chmod と chown は全体の版を進める。まれなので)。大きなロックなしの create は、作ったファイルを
statc に書く (learn_new。Linux の d_instantiate): 表にある親の答えに、親で名前を引いたことを 1 つ足す。作る前の (親, 名前) の
箱の版を読んでおき、作ったあとにちょうど 1 つだけ進んでいれば (進めたのが自分だけなら) 書く。stat と inode の版は、inode を
書いてから名前を足す前 (まだだれも引けず書けないあいだ) に取るので、ext4 のロックをひとりで取らない (取っていたときは、4 つの
CPU の create-unlink が 1.55 倍の時間になった)。表に書く人は、場所ごとの seq を CAS で取る (取れなければ書かない: 覚えなので)。
ext4 の名前のキャッシュは、消した名前と指すものが変わった名前だけを捨て、探しているあいだの版は借りているあいだにくらべる。
足した名前は、はじめは入れなかった (stat は statc が答える。あとで大きなロックなしの create の分だけ入れた: 下の open-close)。meta の覚えも、
inode を書いたら捨てずに書いたものに入れかえる (Linux のメモリの inode と同じ)。st1 で stat 35.4 → 17.0 µs (Linux 7.3 は
17.3)、2 回目 13.7 → 8.2、create と unlink は HEAD と同じ (171 と 128 µs)、fsbench で deep-stat 15.4 → 5.5。smpbench
(4 CPU) で create-unlink-x4 は 0.74 倍の時間、stat-x4 0.80 倍。test/statc.c は 0 failed。

それから renameat (Firefox はファイルを保存するたびに、書いた写しを上へ rename する: 1 回 0.75〜1.1 ms)。sysfile の renameat は、
動かすものと上書きされるものを 1 度引いたあと、砂場 (landlock) のしらべで 2 度、上書きされたものを見るところで 2 度、同じ
名前を引きなおしていた (ext4 の lookup は 1 回 20 µs ほど)。Linux の do_renameat2 は 1 度引いた dentry をそのまま使う。引いた
ものを使うようにした。ext4 の上書きの rename は、先の名前を消して (unlink_node)、足しなおし (すき間をさがす)、元の名前を消す
と、ディレクトリのブロックを 3 度書いていた。Linux の ext4_rename は、先の項目の inode をその場で書きかえ (ext4_setent: 名前も
ハッシュも変わらない)、元の項目を消してから、上書きされたもののリンクを減らす。同じにした (unlink_node を、しらべる victim と
リンクを減らす drop_victim に分けた)。その場で書きかえる set_entry も、ディレクトリの項目をみな名前の文字列にして並べてから
探していたので、索引つきなら葉を 1 つだけ、なければ見つけたところまでなめる (entry_loc)。st3 (300 のファイル、6 回のいちばん
速い回、3 度): rename 325〜388 → 216〜239 µs、上書きの rename 302〜315 → 255〜310 µs。fsbench の rename 335 → 215 µs。

次は open-close (ちがうファイルを次々に開いて閉じる。fsbench の open-close と同じ形)。st6 (1000 のファイルを作り、stat を 2 度、
開いて閉じるのを 3 度) で、作ったばかりのものをはじめて開くのが 45〜49 µs、2 度目からも 29〜31 µs (O_NONBLOCK をつけて棚を
使わないふつうの道は 16 µs、棚 (4c3a50b) の前は 13.6 µs) と遅くなっていた。prof に一時の区間を足して分けると、棚にないときに、
むだな仕事が 2 つあった。(1) 大きなロックなしの open (file::fast_open) は statc の表で答えを確かめてから棚を見るが (7 µs ほど:
パスを写す 1.6、畳む 1.7、確かめる 3.4)、棚になければふつうの道へ行き、ふつうの道の openat が同じ答えを statc にもう一度書いて
いた (6.7〜8.9 µs)。(2) 閉じるとき棚がいっぱいなら、いちばん古いものを捨てる (shelf_prune) が、そのたびに棚の Vec を 3 つ
作りなおし、棚の場所も手放していた。そのうえ、ロックなしで作ったファイルはパスの覚えに入らないので、はじめて開くときは
パスをたどり、ext4 の名前のキャッシュにもないので、ディレクトリの索引をなめていた (1 回 23 µs)。直したもの: fast_open が
確かめてからふつうの道へ渡したもの (CPU ごとに、スレッドとパスのアドレス) は、ふつうの道で書きなおさない (ちがうものが
残っていても、覚えるか覚えないかだけ: 答えは変わらない)。shelf_prune は棚の Vec をその場で使う。大きなロックなしの create は、
作った名前を ext4 の名前のキャッシュに入れる (Linux の d_instantiate。1 回 3.3 µs: TCG)。st6 で、はじめて開くのが
45〜49 → 33 µs、2 度目から 29〜31 → 23 µs。st2 (300 を作って消す) は ab で 8 回ずつ、はっきりしたちがいなし。

それから、索引つき (htree) のディレクトリの create と unlink。大きなロックなしの create と unlink (fastdir) は、索引つきの
ディレクトリをみな断っていた: ディレクトリが 1 ブロックをこえると (fsbench の 1000 のファイルなら 340 こめから) ふつうの道
だった。Linux の ext4_dx_add_entry は、ハッシュの入る葉にすき間があれば、葉を 1 つ書きかえるだけ (分けるときだけ、索引と
新しいブロック)。消すのも葉から消すだけ。索引のないディレクトリのすき間に入れるのと同じなので、ロックなしの道でもできる。
dx_new_slot が索引を 1 度たどり、もうないか (同じハッシュが続く葉も) を見て、入る葉のすき間を返す (なければ None: 分けるのは
ふつうの道の dx_add_entry)。entry_at は索引つきなら葉を 1 つだけ見て (dx_entry_at)、前の項目といっしょに返すので、
unlink_node も fast_unlink も、見つけた場所をそのまま消す (前の unlink_node は名前で引いてから dx_remove でもう 1 度
たどっていた)。根だけの索引の最後の葉で見つからなければ、ない (前は「決められない」で全部をなめていた: Linux の
ext4_htree_next_block も根で終わる)。st8 (4000 のファイル、名前の長さはまちまち、作る・消す・名前を変える・上書きの rename
を混ぜて、毎回 stat と readdir で答えを確かめ、終わってから外から e2fsck): ロックなしで作ったもの 216 → 13671、
create 216〜228 → 110〜189 µs、混ぜたもの 398〜462 → 333〜371、unlink 84〜92 → 45〜86、空にしてから作りなおす
260〜286 → 114〜126。答えはみな合い、e2fsck もエラーなし。

次に Firefox (headless でページを 1 つ) をはかりなおすと、/proc/bkl のいちばん上が write tty (1365 回、773 ms) だった。
Firefox は tty に書いていない: aish の vm の run を bg で動かすと、外の道具がようすを見るために cat・wc・tail・head を
シリアルの端末で何度も動かしていて、その出力だった (1 回 566 µs: QEMU の PL011 に 1 文字ずつ)。前で動かすと
14.7 → 8.2 秒、大きなロックを待った割合も 61.5 → 13.3% になる (bg ではかった数は、はかる道具の分ふくらんでいる)。
そのとき、trace の名前の絞り (`trace on NAME`) が、ロックなしのシステムコールの中から代表のスレッドを探して、プロセスの
表を大きなロックなしでなめていた (`bkl: proc.rs:646 touched without the big lock`。スレッドの多い Firefox で出た)。
絞りに合うかをスレッドごとに覚え (Proc::trace_mark)、絞りを変えたときと名前が変わったとき (exec、PR_SET_NAME) に版を
進める。表をなめるのは大きなロックの中だけで、ロックなしでまだ覚えていないスレッドは自分の名前でくらべる (作られた
ときに名前を受けつぐ)。

前で動かした Firefox で大きなロックを持っていたものには、mremap が 26637 回あった (1 回 4.3 µs)。数えてみると、ほとんどみな
`mremap(addr, 4096, 8192, 0)` (1 ページの領域を、動かさずに 2 ページにできるか) で、答えはみな ENOMEM だった。伸ばせないことは
領域の表を読むだけで分かるので、大きなロックなしで答える (vm.rs の fast_mremap_fail。fast_fault と同じく、表を変える人が
いないときだけ読む: fast_users を増やしてから mutators が 0 か見る)。古い場所に領域がなければ EFAULT、領域の終わりでないか
その先に領域があれば ENOMEM。伸ばせるもの、縮める・動かすもの、知らない形はふつうの道へ。ついでに sys_mremap の順を
Linux 6.18 に合わせた: 大きさ 0 の古い場所は共有でなければ EINVAL (前は EFAULT)、同じ大きさと縮めるのは古い場所が領域を
こえていても答える (縮めるなら、こえたところも外す。前は EFAULT)。test/mremap.c (20、Linux でも aios でも同じ。見張りの
PROT_NONE のページで、Linux がとなりの領域をまとめても答えが変わらないように。3 つのスレッドがたずねつづけるあいだに、
となりを mmap / munmap する) を ctests に。Firefox の /proc/bkl から mremap がなくなり、大きなロックを待った割合は
13.3 → 10〜11% (時間は 8.6〜8.8 秒で、TCG のゆれの中)。

手本が Linux 7.3 になったとき (ext4 300 × 30 と 300 × 80、tmpfs 300 × 30 でどれもちがわない) は、手本のまちがい 3 つが
7.3 にもまだあるかを確かめた (`sysdiff -r` は Linux の側でもただしをしないので、-r ありとなしの答えをくらべれば、そのまちがいが
出る並びかが分かる。zero-range-eof はいまの並びではめったに出ず、ブロックにそろった ZERO_RANGE の小さな試しで見た)。

プロセスとシグナルを覚えさせたとき (Linux 7.3 と、ext4 300 と 1000 × 30、300 × 80、tmpfs 300 × 30 と 300 × 80 でどれも
ちがわない): はじめは 300 の case のうち 139 がちがった。いちばん多かったのは、aios が終わってまだ回収されていない子
(ゾンビ) を /proc に出さず、kill も ESRCH にしていたこと (Linux は回収されるまでいる: /proc/PID の stat は Z、kill は 0、
getpgid / getsid / setpgid も見つける)。ほかに、setpgid のしらべる順 (負の pgid は先に EINVAL、ちがうセッションの子は EPERM、
exec したあとの子は EACCES、同じセッションにないグループへは EPERM)、wait4 / waitid の知らない options は EINVAL (waitid の
負の P_PGID も)、WSTOPPED / WCONTINUED だけで待つときはゾンビを待つ相手にしない (ほかにいなければ ECHILD)、kill はまず相手を
さがし (いなければ ESRCH)、それからシグナルの番号 (EINVAL)、tkill / tgkill の 0 以下の番号は EINVAL、待てる子が何人もいれば
古い子から、孤児のプロセスグループ (setsid した子のように、グループの外の同じセッションに親がいない) には SIGTSTP / SIGTTIN /
SIGTTOU の止める既定の動作をしない (SIGSTOP は止める)。長い並びでは、ほかのところのちがいも 3 つ出た: いくつもの入れ物の
NOWAIT の読みで読めなかったときに、aios は最初の入れ物の分しか読んでおかなかった (Linux の先読みは頼まれた全部)、未初期化の
extent や穴も NOWAIT ではキャッシュになければ EAGAIN (Linux のページキャッシュと同じ。読んでおいた 0 のページは fadvise
DONTNEED で外れる)、pipe(2) のパイプは書いても時刻が変わらない (Linux 6.7 から。名前つきの FIFO は変わる)、tmpfs の
ディレクトリの大きさは Linux と同じ 40 + 名前ごとに 20。test/procwait.c が、プロセスの決まり (ゾンビ、知らせの順、止まって
動いた知らせ、SIGCHLD の扱い、孤児のグループ、setpgid、kill の順) をじかに確かめる (Linux 7.3 でも同じ答え)。

ロック (flock と fcntl のレコードロック) を覚えさせたとき (ext4 300 × 30 と 200 × 80、tmpfs 300 × 30 でどれもちがわない): aios の
レコードロックはそれまで仮のもの (かけるのはいつも成功、聞かれたら「だれもかけていない」) だったので、本物にした
(kernel/src/locks.rs。Linux の fs/locks.c と同じ決まり): POSIX のロックの持ち主はプロセス (ファイルの表: スレッドは同じ)、
OFD のロックの持ち主は開いたファイル (dup と fork は同じ持ち主)。同じ持ち主どうしはぶつからず、重なるか隣りあう同じ種類は
1 つにまとめ、種類がちがえば切り分ける。POSIX と OFD は持ち主がちがうので、同じプロセスの中でもぶつかる (F_SETLK は EAGAIN、
F_GETLK はぶつかるロックの種類と場所と pid (OFD は -1) を答える)。そのファイルの fd をプロセスがどれか 1 つ閉じると
(dup2 で上書きしても) POSIX のロックはみな外れ、OFD と flock は最後の参照が閉じたら外れる。F_SETLKW と LOCK_NB なしの
flock は、ほかの持ち主が外すまで眠り、POSIX どうしの行きどまりは EDEADLK (たどる持ち主を使う人がみな待っているときだけ:
aios がえらんだちがい lock-deadlock と lock-clone-files)。しらべる順も Linux と同じ (F_GETLK は種類が
F_RDLCK / F_WRLCK でなければ先に EINVAL、F_OFD_GETLK は範囲のあとで種類 (F_UNLCK も聞ける) と l_pid、F_SETLK は範囲、
口 (読めない fd に F_RDLCK は EBADF)、OFD の l_pid。flock はだめな op の EINVAL が fd の EBADF より先、O_PATH の fd は
EBADF)。flock はパイプやソケットにもかけられる (パイプは両方の口で 1 つ)。test/rlock.c が、同じプロセスの中と、fork した
子との取り合い (待つ、EDEADLK、子の終わりで外れる) を ext4 と tmpfs でじかに確かめる (Linux でも同じ答え)。/proc/ai/fs の
locks に、かかっているロックと待っている人の数が出る。長い並びで出たもう 1 つのちがいは NOWAIT の読みの先読み:
aios は NOWAIT で読めなかったとき 1 ページしか読んでおかず、ディスクでつながっていない次のページが 2 回めにも読めなかった
(Linux の先読みは読もうとした範囲をみな読む)。読もうとした範囲 (128 KiB まで) のページをみな読んでおくようにした。
ロボットの側も、Linux の 2 回めの読みは先読みのディスクが終わるまで (EAGAIN のあいだ 1 秒まで) 待つようにした
(RWF_DONTCACHE のときは、終わるまで EAGAIN のまま)。

ソケット (AF_UNIX) を覚えさせたとき (Linux 7.3 と、ext4 1500 × 30 と 400 × 80、tmpfs 500 × 30 でどれもちがわない): はじめは
300 の case のうち 259 がちがった (61 種類)。aios の AF_UNIX は SOCK_STREAM だけで、つながるとパイプ 2 本にしていたので、作り
なおした (kernel/src/unix.rs。Linux の net/unix/af_unix.c と同じ考え): どのソケットも受ける行列 (Linux の skb の並び) を持ち、
SOCK_DGRAM (SOCK_RAW もこれ) と SOCK_SEQPACKET はメッセージの区切りを、SOCK_STREAM は MSG_OOB の 1 バイトと、ちがう人の
資格情報をつなげない決まりを保つ。送った大きさは Linux と同じ skb の truesize (中身と kmalloc の箱とページの分。Linux 7.3 で
測った) で送った側に数え、sndbuf をこえたら EAGAIN、4 分の 1 をこえたら POLLOUT なし。dgram は相手の行列が max_dgram_qlen (10)
をこえたら待つ。名前は、パスなら bind でソケットのファイルを作り (許可はソケットの許可 (fchmod で変わる) から umask を引いたもの)、
つなぐ相手はその inode で見つける。抽象名前空間は型ごと (Linux の unix_abstract_hash は型をまぜる)。connect はつながる前の口
(embryo) を listen しているものの行列に入れ、accept の名前はつないできたほう。閉じたあとは Linux と同じ (読まれていないものが
あれば相手に ECONNRESET、listen しているものが accept せずに閉じれば、つないだほうにも)。SCM_RIGHTS と SCM_CREDENTIALS
(自分の pid と uid / gid のどれかだけ。SO_PASSCRED のない送り手の資格情報は pid 0 と overflowuid) は Linux の __scm_send と
scm_recv の順と長さで (MSG_CTRUNC も)、MSG_PEEK と SO_PEEK_OFF、MSG_TRUNC、MSG_WAITALL、SO_RCVLOWAT、SO_RCVTIMEO /
SO_SNDTIMEO、SO_LINGER、SO_PEERCRED (listen と connect と socketpair のときのプロセス)、SIOCINQ / SIOCOUTQ / SIOCATMARK も。
read / readv / write / writev は 1 回の sendmsg / recvmsg (dgram の 1 つのメッセージ)、0 バイトの read は何もせずに 0。
poll / select / epoll は、ソケットとパイプとふつうのファイルについて Linux の f_op->poll と同じビットを見る (unix_poll と
unix_dgram_poll、パイプの pipe_poll: 書く口は読み手がいなければ POLLERR だけ。aios は POLLHUP も出していた)。ほかにも直した
もの: ソケットのシステムコールは O_PATH の fd を EBADF に (ioctl も)、パイプの書く口の FIONREAD、ふつうのファイルの FIONREAD は
終わりより先なら負、getdents のソケットの型 (DT_SOCK)、ソケットの fd への utimensat (pipefs と同じく、ns のしらべと持ち主)、
ソケットからパイプへの splice / sendfile (Linux の sock_splice_read: stream はメッセージごとにパイプの箱を分ける)。
送られている途中のソケットの輪 (自分の fd を自分の行列に入れたものや、たがいの fd を持ちあうもの) は、どの fd の表からもたどれ
なければ片づける (Linux の unix_gc と同じ考え)。aios は、ソケットの fd を閉じたシステムコールの終わりにすぐ見る (Linux は
ほかのソケットが閉じたときに、うしろで)。Linux とちがうところがもう 1 つ: MSG_OOB の 1 バイトを読みとばしたとき
(SO_OOBINLINE なし)、FIONREAD の数からも引く (Linux 7.3 の manage_oob は引かず、FIONREAD が 1 多いままになる)。
test/unixsock.c が、ロボットの見ないプロセスをまたぐところ (待つ read / accept / poll / epoll、SO_RCVTIMEO、MSG_WAITALL、
1 MiB の stream、fd を渡す、SO_PEERCRED、閉じたあと、SEQPACKET の区切り、dgram のいっぱいの行列と POLLOUT、gc) をじかに
確かめる (Linux 7.3 でも同じ答え)。速さは前 (パイプ 2 本) と同じか速い (VM の中で、1 バイトの往復と fd を渡す往復は
同じ、poll しながらの往復は 2 割、4 KiB と 64 KiB の書きこみの流しこみは 3 割速い): 読まれたときに送り手を起こすのは、入れ物が
いっぱいで待っていたときだけ (Linux の sk_write_space)、1 回の読み書きでヒープを使うのは中身の分だけ。手本の Linux の設定 (test/linux.config) には NET と UNIX (AF_UNIX_OOB も) と INET を足した
(設定が変われば test/linux-vm.sh が作りなおす)。

ソケット (AF_INET) を覚えさせたとき (Linux 7.3 と、ext4 1000 × 30、400 × 80、600 × 80、tmpfs 500 × 80 でどれもちがわない):
はじめは 300 の case のうち 90 がちがった。aios の TCP と UDP は smoltcp (外とつなぐ小さな TCP/IP) のソケットで、ループバックも
パケットにして smoltcp に通していたので、作りなおした (kernel/src/inet.rs。Linux の net/ipv4/ の tcp*.c、udp.c、
inet_connection_sock.c と同じ考え)。Linux とちがうところが大事なところ: ループバック (127/8、自分のアドレス、0.0.0.0) は
パケットを作らない。つなぐ (SYN、SYN-ACK、ACK)、送る、FIN、RST は、相手のソケットをじかに呼ぶ (送ったものは相手の受ける
行列にそのまま入る)。だから Linux の遅らせた ACK や Nagle で待つことはなく、loopback の往復は関数を呼ぶだけ。smoltcp は外
(eth0) の相手にだけ使う。表も端から探さない: ポートの表 (ポートごとに bind した順の番号で)、listen しているものだけの表、
時刻の表 (SYN のやりなおしと TIME_WAIT の終わりを時刻の順に。tick は時刻の来たものだけを見る)、fd のないものの表。だから
TIME_WAIT やつながりがいくつあっても、socket、connect、accept、close の手間は変わらない。見えるふるまいは Linux に合わせた: ポートの表と bind の決まり (SO_REUSEADDR / SO_REUSEPORT、
Linux の inet_bind_conflict と udp_lib_lport_inuse)、空いたポート 32768〜60999 (TCP は bind(0) と listen が奇数、connect が
偶数を先に: 閉じたばかりのポートへの connect が自分につながらない。test/portparity.c)、1024 より下は root だけ、TIME_WAIT と
閉じたあとの FIN_WAIT2 は 60 秒 (/proc/net/tcp にも出る。行は Linux の get_timewait4_sock と同じく、タイマは 3 と
のこりの時間 (USER_HZ の tick)、数は 3。ソケットの番地の欄は Linux 7.4 と同じく root でも 0、rto と ssthresh も Linux の
はじめの値 (listen とつなぎかけは 1 秒、つながれば 200 ms、slow start のまま -1)。/proc/net/sockstat では Linux と同じく
tw に数え、閉じて終わっていないものは orphan)。listen の行列があふれたら SYN を落とし (syncookies なし)、
つなぐほうは SYN_SENT のまま 1、2、4 ... 秒でやりなおす (TCP_SYNCNT の 6 回で ETIMEDOUT)。自分につなぐ、urgent (MSG_OOB と
SIOCATMARK と SO_OOBINLINE)、FIN と RST の状態の移りかた (閉じた相手に送ると RST、shutdown(SHUT_RD) のあとに来たデータでも
RST: RFC 1122)、SO_LINGER 0 の RST、MSG_MORE と TCP_CORK、入れ物の大きさ (Linux 7.3 で測った: つながると SO_SNDBUF は
2626560、TCP_MAXSEG はつないだほうが 32741 で相手から ACK が来ると 32768、SYN を送ったときは 524、IP_MTU は 65535)、accept した
口の IP_MULTICAST_TTL は相手の TTL。UDP は Linux の点数での相手さがし、ICMP の port unreachable (つないだ相手か IP_RECVERR
なら ECONNREFUSED、エラーの行列と MSG_ERRQUEUE)、MSG_MORE、送った大きさの truesize (SO_RCVBUF をこえたら落とす)、
SO_PEEK_OFF、IP_PKTINFO / IP_RECVTOS / IP_RECVTTL の付帯データ。ほかに直したもの: TCP のソケットの mmap (Linux の tcp_mmap:
書く・実行するは EPERM、ページはなく SIGBUS。写しはソケットを持つので、fd を閉じても写しがあるあいだは閉じない)、写したところの
msync(MS_SYNC) は fsync のないもの (ソケット、/dev/fb0、音) なら EINVAL、ソケットからパイプへの sendfile、O_PATH の fd の
poll は POLLNVAL で select は EBADF、AF_UNIX の SO_REUSEPORT。ping のソケット (SOCK_DGRAM の ICMP) は、だれでも使える
(Linux は ping_group_range で決める。aios は gid を見ない): ロボットはこれを使わない。test/inetsock.c が、ロボットの見ない
プロセスをまたぐところ (待つ accept / read / poll / epoll、SO_RCVTIMEO、4 MiB の stream、listen の行列があふれたときの 1 秒後の
やりなおし、ECONNREFUSED、RST、SIGPIPE、TIME_WAIT とポート、/proc/net/tcp、fd を渡した TCP、UDP の待つ recvfrom) をじかに
確かめる (Linux 7.3 でも同じ答え)。手本の Linux の VM は lo を上げる (test/linux-init.c)。

スレッドと futex を覚えさせたとき (Linux 7.3 と、ext4 300 × 30、400 × 40、600 × 60、600 × 80、tmpfs 400 × 60 でどれも
ちがわない): ロボットは case
の中でスレッドを作り (fthread: FUTEX_WAIT、WAIT_BITSET、LOCK_PI、futex_waitv のどれかで待たせる)、case のスレッドから
futex の op (WAKE、WAKE_BITSET、REQUEUE、CMP_REQUEUE、WAKE_OP、WAIT と WAIT_BITSET の時間切れ、LOCK_PI、TRYLOCK_PI、
UNLOCK_PI、語に書く store、まちがった op) をかけ、そのたびに終わったスレッドの答えと 4 つの語の値 (スレッドの番号は me や
tN、PI の印は |WAITERS) を出す (スレッドが眠るか終わるまで待ってから)。はじめは 300 の case のうち 40 がちがった。aios の
futex は、起こすときは数えずに全員起こし (起きすぎても待つ側が確かめなおす)、bitset を見ず、REQUEUE も全員起こし、WAKE_OP
と PI と futex_waitv はなかった (ENOSYS)。作りなおした (kernel/src/futex.rs。Linux の kernel/futex/ と同じ決まり): 待ち
合わせの場所 (key) ごとに来た順の行列を持ち、起こす数はそのとおり (0 や負でも 1 つ)、bitset の重なるものだけ。key は Linux と
同じく 3 つで、PRIVATE はアドレス空間とアドレス、共有の op は自分だけの領域ならアドレス空間とアドレス (PRIVATE のものとは
会わない)、MAP_SHARED の領域ならページの物理アドレス (プロセスをまたぐ)。REQUEUE / CMP_REQUEUE は nr_wake まで起こして
のこりを移し (うしろに並ぶ)、答えは起こした数と移した数の合計 (負の数は EINVAL)。WAKE_OP は語を原子的に変えて (SET ADD OR
ANDN XOR と OPARG_SHIFT)、前の値をくらべた答えで 2 つめの語も起こす。PI のロックは、語が 0 なら自分の番号を入れて取り、自分の
ものなら EDEADLK、ほかのものなら WAITERS の印を立てて持ち主につながり (持ち主がいなければ ESRCH)、UNLOCK_PI は待っている
いちばん前のものにゆずる (語は WAITERS | その番号)。TRYLOCK と時間切れでも印はのこる (Linux と同じ)。futex_waitv はいくつもの
語でまとめて待ち、起こされたものの番号を返す。スレッドが終わるときの CLONE_CHILD_CLEARTID の起こしは共有の op (Linux の
mm_release) で、持っていた PI のロックは待っているものにゆずる。CLOCK_REALTIME の印は WAIT_BITSET と LOCK_PI2 だけ
(Linux 7.3 は FUTEX_WAIT にも ENOSYS)。シグナルで割り込まれたら、時間のない WAIT は SA_RESTART でやり直し、時間のある WAIT
はハンドラが動けば EINTR (動かなければはじめの期限のまま: stop-eintr)、LOCK_PI はいつもやり直す (Linux の ERESTARTSYS、
ERESTART_RESTARTBLOCK、ERESTARTNOINTR)。起こす
側は、行列から出したスレッドだけを起こす (いまはスレッドごとの場所で眠る: 上の「futex の待ちの行列」)。ロックなしの速い道 (PRIVATE の WAKE で待つもの
がいない、WAIT で値がちがう) はそのまま (時間、そろっていないアドレス、bitset 0 のときは答えがちがうので、ふつうの道へ)。
長い並びで出たほかのちがいは 2 つ: listen する前に shutdown(SHUT_WR) した口から生まれた子は、印を受けついでつながったところで
FIN を送る (Linux の sk_clone_lock と TCP_SYN_RECV)。もう 1 つは AF_UNIX の、自分の fd を自分の行列に送って閉じたソケット:
aios は閉じたときに片づけ (相手はすぐ EOF)、Linux 7.3 はほかの AF_UNIX のソケットが閉じるまで片づけない (相手はつながった
まま)。aios のほうを、えらんだちがい unix-gc-now にした (下の表)。ロボットの側では、自分もいるプロセスグループに止めるシグナルを送ると case が
止まったまま (アラームも効かない) になるので、送らないようにした。test/futex.c が、ロボットの見ないところ (来た順、PRIVATE と
共有の key、fork をまたぐ MAP_SHARED の futex、相対と時刻の時間切れ、シグナルとやり直し、PI のゆずりあい、REQUEUE で移った
ものを起こす、futex_waitv、pthread_join) をじかに確かめる (Linux 7.3 でも同じ答え)。

0 differ になったものが、いつの間にかくずれないように、CI (.github/workflows/unix.yml の VM test) でも push のたびに答えあわせ
をする (test/sysdiff-ci.sh)。Linux の答えはアーキテクチャによらないので、CI で Linux を起こさず、手本の Linux で動かした
答えを test/sysdiff/ に置いておく (`test/sysdiff-ci.sh golden 7.3` が test/linux-vm.sh の Linux で作る。ふだん確かめている
大きさの ext4 300 × 30 op、ext4 200 × 80 op、tmpfs 300 × 30 op の 800 case で 310 KB)。CI は同じ case を aios の VM で動かし
(2 分ほど)、case ごとに最初にちがう行を Linux と aios で並べて出す。答えは、作ったときの test/sysdiff.c の sha256 と
いっしょに置くので、sysdiff.c を変えて答えを作りなおし忘れると、CI はくらべる前に止まる。CI の gcc (glibc) で作ったもの
と aish の zig (musl) で作ったものの Linux の答えは、同じだった。

CI でときどき tmpfs 30 op の case 9 だけがちがった (op 18 の bind が Linux は 0、aios は EADDRINUSE: op 0 の UDP のソケットが
もらった乱数の口へ、TCP のソケットを bind する。TCP と UDP は表が別なので、ふつうは 0)。その口を TCP の TIME_WAIT (60 秒)
が使っていると EADDRINUSE になるのは Linux も同じ (TIME_WAIT を 14000 こ作ってから case 9 を 20 回: aios は 11 回、
Linux 7.4 は 7 回)。ちがいは環境で、手本の Linux は組ごとに新しい VM で作るが、CI の aios は 3 つの組を 1 つの VM で
つづけてまわすので、前の組の TIME_WAIT がのこっていた。組のあいだで、TIME_WAIT が消えるのを待つ (70 秒まで)。

#### aios がえらんだちがい

Linux に合わせるのは最初の手本で、Linux よりよい道があれば、そちらをえらぶ。えらんだところは test/sysdiff.c の `chosen` に
名前とわけを書き (`sysdiff -l` で一覧)、Linux で動かすときは、そこだけ aios のふるまいをまねて答えにする (手本は、Linux の
答えに aios がえらんだものを足したもの)。だから aios がえらんだとおりに動かなければ、ふつうのちがいとして見つかる。それを
通った op の行の終わりには `[chosen 名前]` がつき、aish の `sysdiff` は `chosen` に、いくつの case で使ったかを、まちがいの
ちがい (`differ`) とは分けて出す。新しいちがいが見つかったら、まちがいか、もっとよい道かを決めて、よい道ならここに足す。
test/chosen.c は、表のものを 1 つずつじかに確かめる: aios の中では aios がえらんだとおりか (vm-ctests.sh で、CI でも)、
Linux の中では Linux がまだちがうか (`test/linux-vm.sh exec latest` で最新の Linux の中で動かす。Linux が aios と同じに
なったら `SAME` と出すので、表を見なおす)。

| 名前 | aios | Linux | わけ |
|---|---|---|---|
| pwrite-append | O_APPEND で開いた fd でも、pwrite64 と pwritev / pwritev2 は off に書く (pwritev2 に RWF_APPEND があれば終わりに、RWF_NOAPPEND なら Linux も off に) | off を見ずに、いつも終わりに書く | POSIX は O_APPEND が pwrite の書く場所を変えないと決めていて、Linux の pwrite(2) も BUGS にそれとちがうと書いている。終わりに足すなら write でよい |
| seek-unwritten | fallocate (場所をとる、ZERO_RANGE) でとって、まだ書いていないところ (ext4 の未初期化の extent) は、SEEK_DATA / SEEK_HOLE でいつも穴 | ext4 は、そこのページがキャッシュにあれば (一度読むと) データ、追い出されると穴 (tmpfs はいつも穴) | 答えが、読んだかどうかやメモリのぐあいで変わらない。中身はどちらも 0 なので、データとしても cp や tar が 0 を写すだけ。ロボットは Linux で、見る前に posix_fadvise(DONTNEED) でキャッシュから追い出してまねる |
| utimensat-omit | utimensat の時刻がどちらも UTIME_OMIT でも、フラグと fd とパスはほかのときと同じにしらべる (ないファイルは ENOENT、閉じた fd は EBADF)。たどれたら、何も変えずに 0 (変えないので、許可や読むだけのマウントは見ない) | パスも fd も見ずに、いつも 0 (ないファイルでも。fs/utimes.c に「パスも見ない」とある) | POSIX は、たどれないパスをエラーにすると決めている。何もしない呼び出しでも、あるはずのファイルがないことを 0 で隠さない。ロボットは Linux で、同じたどりかたの fstatat (fd なら fcntl) でまねる |
| copy-append | O_APPEND で開いたファイルへも copy_file_range と sendfile で写せる。書く位置をわたせばそこへ (pwrite-append と同じ)、わたさなければ write と同じく終わりに足し、位置は終わり + 写した分 | copy_file_range は EBADF、sendfile は EINVAL | `>>` で開いたファイルへも、read と write にもどらずにカーネルの中で写せる (cat や cp がやりなおさなくてよい)。O_APPEND は位置のない書きこみを終わりにする決まりで、写すのを止めるわけはない。splice(2) ももとから同じ (ロボットはまだ splice を見ていない)。ロボットは Linux で、O_APPEND をはずして終わりの位置で写してまねる |
| zero-range-tmpfs | tmpfs でも fallocate の ZERO_RANGE ができる (0 にして、KEEP_SIZE でなければ大きくする。ext4 と同じ) | tmpfs (shmem) は KEEP_SIZE と PUNCH_HOLE だけで、ZERO_RANGE は EOPNOTSUPP | 使えるかがファイルシステムで変わらない。/tmp でも、穴あけと場所とりの 2 回に分けなくてよい。memfd の封は、書く封 (F_SEAL_WRITE) と大きくする封 (F_SEAL_GROW) を先に両方見る (半分だけ 0 にならない)。ロボットは Linux で、穴をあけてから場所をとってまねる |
| sendfile-self | 同じファイルの中の sendfile は copy_file_range と同じ決まり: 読みはじめたときの終わりまでを写し、読むところと書くところが重なれば EINVAL | 重なっても写す。読むのがページキャッシュのページそのもの (写しをとらない) なので、同じ回に書いたものが読みにまざり、答えが内側のくぎり (16 ページ) やページのまとまり (folio) の大きさで変わる | 答えがきちんと決まる (同じことをする copy_file_range と同じ決まり)。ロボットは Linux で、長さ 0 の sendfile でほかのしらべをしてから、長さを終わりまでに縮め、重なりを見てまねる |
| splice-snapshot | ファイルからパイプへの splice / sendfile は、そのときの中身をパイプの箱に写す。あとでファイルを書いたり切りつめたりしても、パイプの中身は変わらない | ページキャッシュのページそのものを箱に入れる (写さない)。読む前にファイルが変われば、パイプからもそれが読める。切りつめると、端のページの残りが 0 で読める | パイプに入れたものは、入れたときのもの (cat や cp が、書きかえ中のファイルのまぜこぜを送らない)。aios はもとから写しているので、そのぶん速くもならない。ロボットは Linux で、そのときの中身の写し (名前のないファイル) から入れてまねる |
| vmsplice-snapshot | vmsplice でパイプに入れるものは、そのときの手もとのメモリの写し。あとでそのメモリを書きかえても、パイプの中身は変わらない | ユーザーのページそのものを箱に入れる (写さない)。読む前に書きかえれば、パイプからもそれが読める (SPLICE_F_GIFT のページは読み手に移せる) | パイプに入れたものは、入れたときのもの (splice-snapshot と同じ)。aios のパイプの箱はいつもカーネルのページで、ユーザーのページを持たない。箱の数え方 (入れ物の 1 ページの中のかけらごとに 1 つ) は Linux と同じ |
| pipe-fault | パイプの readv / writev で途中の入れ物にさわれないとき、さわれる分をみな読み書きしてその数を返す (なにもできなければ EFAULT) | パイプの箱 (4 KiB) ごとに写し、途中でさわれなくなった箱は捨てる (7 バイトの writev は EFAULT、12000 バイトは 4096。readv は写した分も数えず箱に残す) | どこまでできたかがそのまま分かる。ふつうのファイルでは Linux もバイトごとなので、パイプだけ箱ごとなのは中の作りが見えているだけ |
| pipe-nowait | パイプの preadv2 / pwritev2 の RWF_NOWAIT は、そのパイプを splice や tee に使ったあとも効く | splice に使った (しくじっても) パイプの FMODE_NOWAIT を消すので、それからは EOPNOTSUPP | aios のパイプは splice でも写しを入れる (splice-snapshot) ので、読むときに待つことがない。フラグが黙って効かなくなるのは分かりにくい |
| unix-gc-now | 送られている途中の AF_UNIX のソケットの輪 (自分の fd を自分の行列に入れて閉じた、たがいの fd を持ちあって閉じた) は、fd を閉じたそのシステムコールの終わりに片づける (相手からはすぐ EOF や ECONNRESET) | ほかの AF_UNIX のソケットが閉じたとき (か、送られている途中のものが多すぎるとき) に、うしろ (kworker) で片づける。それまで輪の中のソケットは生きていて、相手からはつながったまま (読めば EAGAIN、待てばいつまでも) | 答えが、ほかのソケットが閉じたかや、うしろの仕事がいつ走ったかで変わらない。もうだれも使えないソケットに相手が待ちつづけない。ロボットは Linux で、ほかの AF_UNIX のソケットを作って閉じて片づけを起こし、終わるのを待ってまねる |
| select-ebadf | select と pselect6 で、nfds までに開いていない fd のビットがあれば、どの番号でも EBADF | fd の表の大きさ (はじめは 64、開いた数で増える) より先のビットは見ずにすてる (fd 40 は EBADF、fd 1000 は 0) | POSIX は、開いていない fd があれば EBADF と決めている。答えが fd の表の大きさ (いままでに開いた数) で変わらない。select(2) の BUGS にある。ロボットは select を使わないので test/chosen.c が確かめる |
| lock-deadlock | fcntl のレコードロック (POSIX どうし) の行きどまりを、輪の長さによらず EDEADLK にする (待っているものの数だけたどる) | 11 たどるとやめる (MAX_DEADLK_ITERATIONS)。13 より多い持ち主の輪は見のがし、みないつまでも待つ | 行きどまりを見つけるのに、長さの決まりはいらない (待っているものは 1 つずつしか待たないので、数だけたどれば止まる)。fcntl(2) の BUGS にある。aios は前は 10 までで、Linux より 1 つ短かった。test/chosen.c が 13 のプロセスの輪で確かめる |
| recvmmsg-timeout | recvmmsg の timeout は呼び出しの締め切り: 受けとりで眠るのはそこまで (ソケットの SO_RCVTIMEO と早いほう)。時間切れで、受けたものがあればその数、なければ EAGAIN。待つのは Linux と同じく 1 つずつ (MSG_WAITFORONE なら 2 つ目から待たない)、残りの時間を timeout に書きもどすのも同じ | datagram を受けたあとにしか timeout を見ない。vlen より少なければシグナルが来るまで待つ (timeout 0.3 秒で 1 つも来なくても) | timeout を渡すのは、そこまでで返ってほしいから。recvmmsg(2) の BUGS にある。前の aios は timeout を見ず、2 つ目からいつも待たなかった (Linux とちがう)。test/chosen.c が 3 つのうち 2 つで確かめる |
| send-notconn | 一度もつないでいない TCP (listen しているもの、connect にしくじったもの、AF_UNSPEC で切ったものも) へ send / write すると ENOTCONN (SIGPIPE はなし)。つないだあとで閉じられたものは Linux と同じ EPIPE と SIGPIPE | どちらも EPIPE と SIGPIPE (sk_stream_wait_connect) | POSIX は、つながっていないソケットは ENOTCONN、もうつながっていないものは EPIPE と分けている。Linux でも AF_UNIX の stream は ENOTCONN で、TCP だけがちがう (send(2) の BUGS)。FreeBSD も ENOTCONN。つないでいないソケットに書くまちがいで、プロセスが SIGPIPE で落ちない。ロボットは Linux で、EPIPE のとき TCP_INFO の送った segment の数 (tcpi_segs_out。AF_UNSPEC で切ると 0 にもどる) が 0 なら ENOTCONN にしてまねる。ノンブロッキングの connect が RST でしくじり、そのエラーをあとの send や recv が受けとったものは tcp_disconnect を通らず segs_out が 0 にもどらないので、CLOSE で受けた segment が 1 つまで (RST だけ) のものも (2026-11-23。aios は「一度つながったか」をソケットの印で見る: ESTABLISHED になったら立て、AF_UNSPEC の connect で下ろす。前は相手のポートで見ていたので、つながったあと RST で閉じて bind しなおしたもの (相手のポートが 0 にもどる) も ENOTCONN だった)。書く前からソケットにエラーが残っていた (POLLERR) ものはまねない: つながっていたものが RST を受けて CLOSE になったあと AF_UNSPEC で切っても、エラー (CLOSE_WAIT で受けた RST の EPIPE など) は残り、Linux も aios もまずそれを返す。inetpair と accept で作ったもの (一度
つないだもの。AF_UNSPEC の connect で外す) もまねない: accept した側は何も送らずにつながるので、RST で閉じたあとも
segs_out が 0 のまま (2026-11-23、種 10151)。test/chosen.c も確かめる |
| apparmor-inet | AppArmor の network_v9 の af_inet を名のり、`network inet stream ip=127.0.0.1 port=8080,` や `peer=(ip=... port=...)` の番地の決まりを効かせる (読みかたは apparmor_parser の決まりの形と Ubuntu のカーネルの af_inet.c と同じ。特権の port、deny の決まり、自分の番地の条件のない peer の決まりの 3 つは、Ubuntu の読みかたのまちがいをなおした: 上の「AF_INET」) | af_inet を名のらないので、apparmor_parser が ip= と port= を落として (inet, type) の決まりにする (allow は広く許し、deny は広く止める)。af_inet.c は番地を記録に書くだけ | 書いた決まりのとおりに効く (書いたよりも多く許さない、多く止めない)。パーサも Ubuntu のカーネルもこの決まりを持っていて、Linux の本体にまだ入っていないだけ。ロボットは AppArmor を見ないので、test/apparmor.c が両方でたしかめる (aios は番地の答え、Linux は広がった決まりの答えと、features に af_inet がないこと) |
| audit-field-value | audit のルールの値の決まりを見て EINVAL: LOGINUID_SET は 0 か 1、PERM は 15 まで、FILETYPE は S_IFMT のビットだけ、FIELD_COMPARE は AUDIT_MAX_FIELD_COMPARE まで、SADDR_FAM は AF_MAX より下 | 値をたしかめるところ (audit_field_valid) が、値を入れる前の f->val (0) を見るので、どれも通る。FIELD_COMPARE の知らない番号は、そのルールを合わせるたびに WARN (カーネルのスタックを kmsg に) | Linux のコードが書いてあるとおりのふるまい (値をたしかめるつもりのコードが効いていない)。root がまちがって足したルールが黙って何にも合わない (FILETYPE、PERM) か、カーネルの WARN を出しつづける (FIELD_COMPARE) のを、足すときに知らせる。test/auditrules.c が Linux ではこれをまねてくらべる |
| timerfd-cputime | timerfd_create で CPU の時計 (CLOCK_PROCESS_CPUTIME_ID、CLOCK_THREAD_CPUTIME_ID: 作ったプロセスかスレッドのもの) もとれる。その CPU 時間が期限をこえたら読める (tick ごとに見る。期限とのこりはその時計の ns) | EINVAL (timerfd_create(2) の BUGS: timer_create では CPU の時計のタイマを作れるのに) | CPU を使いすぎたことを、シグナルなしで epoll などといっしょに待てる (シグナルのハンドラはライブラリの中で使いにくい)。同じ時計を timer_create と timerfd で分ける理由がない |
| recvmmsg-error | recvmmsg が 1 つ目より後でしくじったら (読めない入れ物の EFAULT など)、受けた数を返し、そのエラーはソケットのエラーとは別にとっておく: 次の受けとり (recv、recvmsg、recvmmsg、read) か SO_ERROR でかならず返して消す (それまで POLLERR)。EAGAIN はとっておかない | sk_err に書く: 次の send が持っていき (送らずにそのエラー)、ICMP のエラーが上書きし、SO_ERROR でも消えるので、受けとる側に返らないことがある (recvmmsg(2) の BUGS) | 受けとりのエラーは受けとる側に。送るほうが関係のないエラーでしくじらないように |
| stop-eintr | 待つシステムコールをハンドラなしで止めて (SIGSTOP、Ctrl-Z、strace -p) SIGCONT でつづけたら、はじめの期限のままつづける: nanosleep、clock_nanosleep (CPU の時計も)、futex、ppoll / pselect6 (poll と select)、epoll_pwait / epoll_pwait2、semop / semtimedop、rt_sigtimedwait、msgrcv / msgsnd、flock と F_SETLKW、SO_RCVTIMEO / SO_SNDTIMEO のソケット (proc::timeout_at が期限をのこし、signal.rs がやりなおす。test/stopeintr.c を ldiff で 26 の待ちをくらべる)。ハンドラが動いたときは Linux と同じ | nanosleep と futex と poll は期限をのこすが、select と ppoll と pselect6 は止まっていたぶんだけおそく、epoll_wait、semop、sigtimedwait、SO_RCVTIMEO / SO_SNDTIMEO のソケットの accept・recv・connect・send は EINTR でもどる (signal(7)、ptrace(2) の BUGS) | POSIX は止めてつづけただけで EINTR になるのをみとめていない。aish の Ctrl-Z と fg や strace -p で、EINTR を思っていないプログラムがしくじったり、待つ時間がのびたりしない |
| rlimit-cpu-raise | RLIMIT_CPU のソフトの上限をこえたら、CPU を 1 秒使うごとに SIGXCPU (SI_KERNEL)、ハードの上限で SIGKILL。上限は変えず、次に送る CPU 時間をおぼえる (posix_timers::rlimit_cpu。上限を変えたらそのソフトから) | SIGXCPU を送るたびにソフトの上限を 1 秒上げる (ハードまで)。getrlimit と /proc/PID/limits にその値が見える (getrlimit(2) の BUGS: POSIX にあわないだろう) | 上限はプログラムや aish の ulimit -t が決めた値のまま。ほかの実装もこう |
| getcwd-unreachable | chroot の外にいる (chdir せずに chroot した、failfs の根) ときの getcwd は ENOENT (sysfile::getcwd) | 本当のルートからのパスの前に "(unreachable)" をつけて返す (/ ではじまらない。getcwd(3)) | glibc と musl はそれを ENOENT にするが、システムコールをじかに呼ぶものはパスと思って使ってしまう (CVE-2018-1000001 は glibc の realpath のバッファの前を書いた)。ロボットのプログラムがパスでないものを使わない |
| nanosleep-remain | シグナルで起こされた nanosleep と clock_nanosleep (相対。CPU の時計も) の rem は、はじめに決めた期限までの差 (syscall::sys_nanosleep。渡した長さをこえない) | 期限に timer slack (ふつう 50 us、prctl PR_SET_TIMERSLACK) を足したところまでの差を返す。早く起こされると渡したより長く、シグナルがつづくと rem でやりなおすたびにのびる (nanosleep(2) の BUGS) | `while (nanosleep(&req, &req) == -1 && errno == EINTR);` のくりかえしが、シグナルが多くてもかならず終わる |
| flock-convert | flock で共有と排他を LOCK_NB で切りかえて取れなければ、もとのロックを持ったまま EWOULDBLOCK (locks::flock)。待つ切りかえは Linux と同じく外してから待つ (共有を持つふたりが同時に上げると行きどまるので) | 外してから取りなおすので、LOCK_NB で取れなければ EWOULDBLOCK で、もとのロックもなくなっている (そのすきにほかのものが取れる。flock(2)) | しくじった切りかえで、持っていたロックまでなくならない (BSD のころからのふるまいで、POSIX の決まりはない) |
| open-async | open (openat、openat2) に渡した O_ASYNC も、F_SETFL で立てたのと同じく効く: fasync のあるもの (FIFO、端末、/dev/random ...) は知らせの表に入り、F_SETOWN で持ち主をつければ SIGIO が来る (sysfile::open_async が fasync::toggle を呼ぶ) | f_flags に O_ASYNC を置くだけで f_op->fasync を呼ばない。F_GETFL には見えるが知らせは来ず、F_SETFL で O_ASYNC を立てても変わらないので、外してから立てなおすしかない (open(2) の BUGS) | open で渡したフラグが、F_GETFL に見えるのに黙って効かないのは分かりにくい |
| setfl-sync | F_SETFL で O_DSYNC と O_SYNC も変えられる: F_GETFL に出て、そのあとの write / pwrite / writev はディスクまで書いてから戻る (sysfile の F_SETFL と write_sync)。O_SYNC は O_DSYNC のビットもふくむので、F_SETFL に O_SYNC をふくめないと外れる (POSIX のとおり) | SETFL_MASK に O_DSYNC と O_SYNC がなく、黙って無視する (F_GETFL にも出ない: fcntl(2)) | POSIX では O_DSYNC と O_SYNC はファイルの状態のフラグで、F_SETFL で変えられる。黙って効かないと、同期したつもりの書きこみが同期しない |
| memcg-exact-charge | memory.current (と親の数、memory.max と memory.high のくらべ) は、使っているページの数そのもの: 触ったページを 1 枚ずつ charge し、返すと外す (memcg::charge。ページ表と tmpfs のページも)。test/memcg.c は Linux とおおまかな幅でくらべる | CPU ごとに 64 ページ (MEMCG_CHARGE_BATCH) まとめて charge して先にとっておく (per-CPU の stock) ので、memory.current は使っているより CPU ごとに 64 ページまで多く見え、とっておいたぶんで触るあいだは増えない (memory.max に近づくとまとめない) | memory.current と memory.peak が、中のプロセスが使っているページどおりになる (cgroup どうしをくらべたり、小さな memory.max を決めたりしやすい)。aios の charge はロックなしの数の足し引きなので、まとめなくても速い |
| getrusage-fields | getrusage と wait4 の ru_msgsnd と ru_msgrcv は、ソケットで送ったメッセージ (send、sendto、sendmsg と、ソケットへの write の 1 回ずつ。sendmmsg は送った数) と受けたメッセージ (1 バイト以上受けたもの。recvmmsg は受けた数)、ru_nsignals はハンドラに渡したシグナルの数 (socket::count_msgs、signal::setup_frame。スレッドごとに数え、ほかの欄と同じく終わったスレッドと回収した子の分も) | どれもいつも 0 (getrusage(2) が unmaintained とする欄。struct rusage にはある) | BSD (FreeBSD の sosend、soreceive、postsig) と同じく、プロセスがしたことが分かる。0 のままの欄は、数えていないのか、なかったのか分からない |
| sendmmsg-error | sendmmsg が 1 つ目より後でしくじったら (読めない中身の EFAULT など)、送った数を返し、そのエラーはとっておく: SO_ERROR か次の送り (send、sendto、sendmsg、sendmmsg、ソケットへの write) でかならず返して消す (それまで POLLERR。file の send_err)。EAGAIN (いっぱい) と EINTR (シグナル) はとっておかない | 送った数を返し、エラーはなくす (次の send はふつうに送れ、SO_ERROR も 0: sendmmsg(2) の BUGS) | 送れなかったわけが分かる (やりなおしで同じエラーになるとはかぎらない)。recvmmsg-error と同じ考え |
| pdeathsig-thread | PR_SET_PDEATHSIG のシグナルは、親のプロセス (スレッドのみな) が終わり、みなし子をわたすときに送る (proc::reparent_kids。子は親の代表スレッドのもの)。親のほかのスレッドが終わっても送らない | 子を作った親のスレッドが終わったときに送る (親のほかのスレッドがまだ動いていて、getppid も変わらないのに: PR_SET_PDEATHSIG(2const)) | 「親が終わったら」のつもりで使われる。作ったスレッドが先に終わるだけで子が殺されない (Go の exec は、そのために LockOSThread している)。test/chosen.c が、スレッドが fork した子で確かめる |
| mmap-eof-zero | 写しでファイルの終わりの先 (終わりのページの中) に書いたものは、書き出すとき (msync、munmap、プロセスの終わり、sync: vm::write_back) と、新しく写すとき (mmap: vm::zero_eof_tail。写しの表にそのページがあれば) に 0 にする。ファイルには書かれない (Linux と同じ) | 終わりの先に書いたものがページキャッシュに残り、閉じて munmap したあとも、あとの写し (ほかのプロセスのものも) に見える (mmap(2) の BUGS) | POSIX は、終わりのページの残りはいつも 0 で写し、終わりの先への書きこみはファイルに残らないと決めている。ほかのプロセスがいつ写しても、前の人のごみが見えない。test/chosen.c が ext4 と tmpfs で、写しているあいだのほかのプロセスの写しと munmap のあとの写しを確かめる |
| lock-clone-files | fcntl のレコードロック (POSIX) の行きどまりは、たどる持ち主 (ファイルの表) ごとに、それを使うプロセスとスレッドがみなロックを待っているときだけ (locks::deadlock と proc::files_users)。CLONE_FILES やスレッドで表を分けあう人のうち、待っていない人がいれば、その人がロックを外せるので待つ | 持ち主 (files_struct) だけたどるので、表を分けあうほかの人が動いていても、輪に見えれば EDEADLK (fcntl(2) の BUGS) | まちがった EDEADLK は、待てば取れたロックをしくじりにする。test/chosen.c が、表を分けあう 2 つのプロセスと別のプロセスで確かめる |
| fanotify-read-error | fanotify の read で、2 つめから先のできごとの fd を開けない (RLIMIT_NOFILE の EMFILE ほか) ときは、そのできごとをためたまま (先頭に戻す) で、写せた分の長さを返す (fanotify::read)。次の read はそのできごとから写し、またしくじればそのエラーを返す (1 つめでしくじったときは Linux と同じ: エラーを返してできごとは捨てる)。Linux は写せた分を返し、しくじったできごとはなくなって、エラーも分からない (fanotify(7) の BUGS。Linux 7.4-rc5 で、2 つめの read が EAGAIN になるのを見た)。test/chosen.c が確かめる |
| fanotify-fd-perm | fanotify のできごとの fd は、読む人 (read を呼んだプロセスの fsuid、組、capability) がそのファイルを event_f_flags の口 (読む、書く、読み書き) で開けるときだけ渡す (fanotify::reader_may_open)。開けなければ FAN_NOFD (FAN_REPORT_FD_ERROR なら -EACCES)。許しを待つできごと (FAN_OPEN_PERM ほか) は答える fd がいるので、開けなければ fd を開けなかったときと同じ: そのできごとは FAN_DENY で答え (開こうとしたものは EPERM)、read は EACCES。Linux は読む人の許しを見ずに開いて渡すので、CAP_SYS_ADMIN のまま euid を変えたプログラムに、読めないファイル (root の 0600) の fd が渡り、読める (fanotify(7) の BUGS。Linux 7.4-rc5 で見た)。test/chosen.c が確かめる |

#### 手本の Linux のまちがい

手本の Linux にまちがい (書いてあるとおりに動かないところ) があれば、aios はそれに合わせない。test/sysdiff.c の
`linux_bugs` に名前とわけを書き (`sysdiff -l` の `linuxbug` の行)、Linux で動かすときはそのあとでただして答えにする
(`[linuxbug 名前]` がつき、aish の `sysdiff` は `linux_bugs` に数える)。Linux が直ったら消す (新しい版で `sysdiff -r` (ただしを
しない) とふつうの答えが同じになれば、そのまちがいはもうない)。test/kernel-json.py が、この表と
そろっているかを見る。

| 名前 | Linux のまちがい | ロボットは Linux で |
|---|---|---|
| unix-oob-inq | AF_UNIX の stream で、MSG_OOB の 1 バイトを SO_OOBINLINE なしに読みとばす (ふつうの read や recv が、印のところの OOB の skb を読まずに捨てる) と、FIONREAD (SIOCINQ) の数がそのぶん多いままになる (manage_oob が skb を外して捨てるが、unix_inq_len が使う inq_len を減らさない) | 7.3 と 7.4 | 読めないバイトを数えるのはまちがい (aios は減らす)。読む op の前に印 (SIOCATMARK) にいて、あとで印でなくなったら読みとばした数をソケットごとに覚え、FIONREAD の数から引く (印は両方で) |
| udp-cork-dst | つないだ UDP で、ほかのあて先へ MSG_MORE でためはじめる (sendto や sendmsg であて先をつけて) と、それを出したあとも、あて先なしの送り (write、send) がつないだ相手でなく、そのためたときのあて先へ行く (udp_sendmsg のつないだものの近道は、経路の覚え (sk_dst_check) があると inet->cork.fl をそのまま使い、cork.fl はためはじめたときのあて先のまま。つなぎなおすまで続く) | 7.4-rc4 | あて先なしの送りは、つないだ相手へ行くのが正しい (connect(2))。UDP のソケットごとに、ためているかと、ためはじめたときのあて先を覚え (両方で)、ためていないときにあて先なしで送る op の前に、あて先がつないだ相手とちがえば、Linux ではつなぎなおして cork.fl を相手にもどす (つなぎなおしは cork.fl を書きかえるだけ) |
| tmpfs-extend | tmpfs で、写し (mmap) でファイルの終わりの先 (同じページの中) に書いたものが、ファイルを伸ばすと (ftruncate、fallocate、終わりより先への write) そのまま中身になる (shmem_setattr と shmem_write_end はページの終わりの先を 0 にしない。ext4 は pagecache_isize_extended で 0 にする) | 7.2.11 と 7.3 | POSIX は伸ばしたところは 0 と読めると決めている (ftruncate(2)、write(2))。伸ばした op のあとで、前の終わりからそのページの終わり (op が書いたところの手前) までに 0 を書く (aios は ext4 でも tmpfs でも 0) |

直って外したもの (7.4-rc5 で、2026-12-01。下の「Linux 7.4-rc5 に合わせる」):

- zero-range-eof: ext4 の fallocate ZERO_RANGE で、範囲がファイルの終わりをこえ、終わりのブロックがもうディスクにあると、
  そのブロックの中 (ファイルの終わりまで) が 0 にならなかった (7.2.11、7.3、7.4-rc4: ext4_alloc_file_blocks の
  ext4_block_zero_eof が、落としたばかりのページを読みもどす)。7.4-rc5 の f0872c44e "ext4: skip eof zeroing when the zero
  range covers the eof block" で直った
- efault-extend: ファイルの終わりより先への write / pwrite / pwritev2 がさわれない入れ物で EFAULT になっても、ファイルが
  その位置まで伸びた (ext4 も tmpfs も。6.18、7.2.11、7.3、7.4-rc4: generic_perform_write が write_begin のあとに写し、
  0 バイトでも write_end が i_size を pos にする)。7.4-rc5 で、ext4 は e5db68ec4 "ext4: do not advance i_size on a buffered
  write that copied nothing"、tmpfs もふくめて mm/filemap.c の generic_perform_write が、終わりより先への書きこみで入れ物が
  まったく読めなければ write_begin の前に EFAULT にするようになった (ext4 だけ直ると思っていたが、tmpfs も直った)

`test/fsbugs.c` (`test/ldiff.sh fsbugs @home /tmp`、vm-ctests にも) は、ファイルのもの (zero-range-eof、efault-extend、
tmpfs-extend) を小さく起こす。新しい版の Linux で直ったかを、sysdiff の長い並びを待たずに見るため (2026-11-25: 7.4-rc4 は
みな出る。2026-12-01: 7.4-rc5 は tmpfs-extend だけ。aios はみな ok)。

#### Linux よりよくする候補 (doc/better.json)

えらんだちがいの手前の候補は、`doc/better.json` (移行リスト。1 行 1 つ: id、area、status、since、
linux (Linux のふるまい)、aios (いまの aios)、better (aios がとる道)、why、src (手がかり)) に置く。どの AI のセッションも
同じものを見て、1 つずつ移していく:

- `idea`: 候補。手がかり (下) から Linux のふるまいを書いたもの。aios はまだ見ていない
- `seen`: 小さなプログラムで、手本の Linux (test/linux-vm.sh exec か ldiff) と aios の両方で動かして、ちがいをたしかめた
- `doing`: 移しているところ
- 移しおわったら: 上の表と test/sysdiff.c の `chosen` に足し、カーネルのソースに「aios がえらんだちがい (名前)」の印、
  test/chosen.c (か ldiff のテスト) でたしかめて、doc/better.json の行を消す (同じ id をのこすと test/kernel-json.py が落ちる)
- `wait`: Linux の次の版に入るのを待って合わせるもの
- `keep`: Linux のままにすると決めたもの (why にわけ: そのふるまいに頼るプログラムがある、ABI)。あとで同じ候補を
  考えなおさないように残す

よい道のさがしかた: Linux 自身が「書いてあるとおりに動かない」とまとめているところを読む。man-pages の BUGS の節
(2026-12-01 の git で、man2 と man2const と man7 の 102 のページ。多くは古い版のことで、もう直っている)、signal(7) の
「stop signals で EINTR」のような節、カーネルのソースの TODO と FIXME、AppArmor のように Linux の本体の外 (Ubuntu の
カーネル、apparmor-next) にあるもの、aios を作っていて見つけた実装のちがい (memcg の charge のまとめかたなど)。
2026-11-01 に Linux 7.3.1 でたしかめたものと、2026-12-03 に man-pages から足したものが入っている。

## カーネルの中を見る (/proc/ai)

止まった・遅いプログラムを調べるための、カーネルの中の様子。AI が読むので、どれも 1 行 1 つの JSON。
読み書きできるのは root と wheel の人だけ (aibox の中でも。`aibox --root` の中は不可)。pid はいつも本当の番号。

| ファイル | 中身 |
|---|---|
| `/proc/ai/threads` | すべてのスレッド: 状態、最後のシステムコール、走った回数。眠っていれば `slept_s` (眠りつづけている秒) と `wait`: futex (アドレス、待つ値、いまの値) / poll (見張っている fd) / chan |
| `/proc/ai/fd/PID` | そのプロセスの fd: 何か、読める・書ける・閉じた、読まれずに残っているもの (`pending`) |
| `/proc/ai/stack/TID` | スレッドのレジスタ、スタック (sp から 64 KiB まで)、ファイルを写している地図。aish-sys の `stack` がファイルの `.eh_frame` で呼び出しの並びをたどる |
| `/proc/ai/bkl` | 大きなロックの統計 (`/proc/bkl` と同じもの): CPU ごとの待ち・持ち、長く持ったシステムコール、デバイスとスケジューラを待った時間、ページフォルトの種類 |
| `/proc/ai/kernel` | カーネルの地図 (kernel/kernel.json そのもの。だれでも読める) |
| `/proc/ai/mem` | メモリの中 (aish の `mem`): RAM の全部と空き (`min_free` を切ると取りもどす。`blocks` は空きの 2^k ページのかたまりの k ごとの数、`hot` はまだまとめていない 1 枚ずつのもの)、カーネルのヒープ (使っている、いちばん多かった、空きのかたまり、取れなかった回数) とスタック、ページキャッシュ (ページの数と上限、読みそこねた数とその時間、捨てた数、ファイルごとのページの数と名前 (パスの覚えにあれば)、多い順)、MAP_SHARED のページ (書いたもの)、tmpfs、スワップ、ページフォルト、メモリを多く使っているプロセス (rss、vsize)。数はページ (4 KiB) かバイト |
| `/proc/ai/fail` | わざとしくじらせる決まり (フォルト注入。aish の `fail`): `ctl` に `fail pid N\|name NAME sys NR\|all ERRNO [TIMES]` で、そのプロセスのシステムコール (番号か名前か、みな) を動かさずに -ERRNO に、`fail ... heap [TIMES]` でカーネルのヒープの alloc を、`fail ... page [TIMES]` で物理ページを取れないことに (TIMES 回。既定 1)。`fail off` でやめる。読むと決まりと、あと何回か (`left`)、効いた数 (`hits`)。プログラムが ENOMEM や EIO にどう耐えるか (musl の起こりの mmap を ENOMEM にすると落ちる、など) と、カーネルの中の「取れなかった」道を確かめる: page は Option で返るので、そのプロセスが out of memory で殺されてカーネルは続く。heap は耐えるところ (read の入れ物など) で: そのシステムコールが ENOMEM。`fail ... oom [TIMES]` は耐えないところで: 予備から渡り、次のシステムコールで oom がいちばん大きなプロセスを殺す (`-snapshot` の VM で。上の「ヒープが足りないとき」) |
| `/proc/ai/parts` | 切れるところ (kernel.json の `off` のあるもの) のいまの様子: `off` (切ってあるか)、`runtime` (動かしたまま変えられるか)。だれでも読める。`ctl` の `part NAME off\|on` で、使うたびに見るもの (システムコールと quirk) は動かしたまま切る・入れる (aish の `part`)。起動のときに起こす装置と aiproc は `aios.off=` だけ |
| `/proc/ai/trace` | カーネルの中の出来事の記録 (aish の `trace`): `ctl` に `trace on [NAME]` で始め (NAME があれば、その名前で始まるプロセスのシステムコールとフォルトだけ。切りかえ・眠り・起こし・割り込み・ディスクはみな)、`trace off` で止め、`trace clear` で空にする。8192 こまでの輪 (古いものから消える)。はじめの行が様子 (`on`、`filter`、`events`、`dropped`、`names`: tid → 名前)、あとは 1 行 1 つ: `t` (起動からの ns)、`c` (CPU)、`p` (tid)、`k`: `sys` (入り。`n` 名前、`a` 1 つめの引数) / `ret` (出。`r` 答え) / `switch` (その CPU が選んだ。`from` 前のもの) / `sleep` (`chan`) / `wake` (`chan`、`by` 起こしたもの) / `irq` / `blk` (`op`、`sector`、`n` セクタ) / `blkdone` (`ns`) / `fault` (`va`、`w`) / `exec` / `exit` (`code`)。読みはじめで 1 度作り、続きはそれを切って返す |
| `/proc/ai/why` | しくじったわけ (kernel/src/why.rs (core) が書き、whylog.rs (extra) がためて見せる。aios だけのもの): システムコールが errno を返したとき、Linux と同じ errno のほかに、なぜそうなったかを残す (errno もふるまいも変えない)。パスのどこで止まったか (`missing`: そこまではあって、その名前がない。`not_dir`、`loop`、`name_too_long`、パスの覚えにあった「ない」は `missing_cached`)、どの許しが足りなかったか (`perm`: ほしかった r/w/x、そのものの mode と持ち主、呼んだ人の uid と gid、答えを決めた組 (持ち主・グループ・ほか))、seccomp、landlock (足りなかった権利の名前)、`fail` でわざと、切ったところ、aios にないシステムコール、readlink したものがリンクでない (`not_link`)、開いていない fd (`bad_fd`)、EINVAL はどれも断ったカーネルのソースの場所 (`where`: `src` にファイルと行。EINVAL は Linux でもわけがいくつもあるので、その行と上に書いたわけを見られるように)。わけを書いたところがパスを知らなければ (open の最後のファイルの許しなど)、プログラムがたのんだパス (`asked`)。1 行 1 つで新しい順: `pid`、`comm`、`syscall`、`errno`、`code`、`path`、`name`、`why` (人と AI が読む 1 文)。ほんとうのしくじりと、さがしもの (`probe`: stat のなかまの ENOENT と ENOTDIR、ioctl の ENOTTY、readlink の EINVAL、fcntl と close の EBADF、getxattr の ENODATA。シェルの PATH さがし、aish の色づけ、locale のファイル) は別の輪 (256 こずつ) に。EAGAIN、EINTR、ETIMEDOUT は入れない。だれでも読めるが、root と wheel でない人には自分のものだけ。aish は対話でコマンドが 0 でなく終わると (シグナルのときはのぞく)、そのジョブのわけを 1 行出し (コマンドに書いたパスにかかわるものを先に)、`why` でみな (`why -a` は残っているものみな) |
| `/proc/ai/fs` | ファイルシステムの中 (aish の `fs`): マウントごと (ext4: ブロックキャッシュの数と上限、まだ書いていないメタデータと中身、当たり・外れ・まとめ読み・捨てた数、書き出した回数と書いたブロック、ジャーナルの大きさと次のトランザクション、inode と名前の覚え、使っている inode、片づけ待ち、空き。tmpfs: ページ)、パスの覚え (数、ないもの、上限、当たり・外れ、捨てた回数、変わったディレクトリの数)、開いているファイルの数、区画ごとのディスクの読み書き (回数、セクタ、ms) |
| `/proc/ai/prof` | カーネルの中の区間 (`part:what`。part は kernel.json の名前) ごとの回数と時間 (ctl に `prof on` から `prof off` まで): まず part ごとの `self_us` (中の区間をのぞいた、そこだけの時間) と割合 (`pct`。いちばん多いものがボトルネック)、つぎに区間ごとの `count` `total_us` `self_us` `avg_us`。いまはファイルまわり (sysfile、vfs、extfs、vm、block、jbd2) |
| `/proc/ai/ctl` | 書くスイッチ (root:wheel の 0664): `kick PID` (futex で眠っているスレッドをみな起こす。起こしが消えたのか、だれも起こしていないのかを見分ける)、`raw TID` (レジスタとスタックを kmsg に)、`pcmiss on\|off`、`strace NAME`、`bkl reset`、`heap trace on\|off`、`heap check` (ヒープの決まりを確かめて kmsg に)、`heap hog N`、`page cycle` (空きの物理ページをみな取って返す)、`page check` (物理ページの空きの決まりを確かめて kmsg に)、`prof on\|off`、`lockbench` (ロックなどの 1 回の時間を kmsg に) |

Claude は aish-sys の `threads` (絞りこみと fd の中身つき)、`hang` (なぜ止まっているかの見立て: 長く眠っているスレッドと待っているもの、
残っているデータ、kick して眠りなおすか。pid がなければ、みなを起こさずに見てあやしいものだけ)、`stack` (呼び出しの並び) で使う。`stack` は `.eh_frame` (DWARF の CFI) でたどり、
CFI のないところ (musl の libc) はスタックから戻り先 (前の命令が bl / blr の値) を探して、CFI で 3 段つながる sp を当てる
(`how`: pc / cfi / lr / scan、つながらなければ guess)。名前は `.symtab` か `.dynsym`、名前のないもの (strip した libxul など) は
その関数のあたりで使っている文字列 (`strings_near`。adrp + add が指すもの) を手がかりに出す。

## カーネルの見張り (aiwatch)

`aiwatch.service` (root) が 5 秒ごとに `/proc/ai` を見て、カーネルのまちがいや詰まりを見つける。

| kind | 見つけるもの |
|---|---|
| `lost_wakeup_poll` | ppoll / select で 10 秒より眠っているのに、待っているもの (読める、書ける、閉じた) がもう来ている (epoll は、エッジトリガーではふつうのことなので見ない) |
| `lost_wakeup_futex` | futex で 10 秒より眠っているのに、値がもう待つ値でない (変えた人が起こしそこねた) |
| `wake_storm` | 待つシステムコールで、眠っては起きるのを 1 秒に 300 回より (関係ないものに起こされているか、本当に仕事が多いか) |
| `bkl_busy` | 大きなロックが 90% より使われている |

起こしが消えたものは続けて 2 回見えたら、起こしすぎと混雑はそれが 2 回続けて見えたら知らせる (起動のときなど、しばらく
本当に忙しいだけのものをのぞく)。記録は `/var/log/aiwatch.service.log` (1 行 1 つの JSON、直ったら `resolved`)、
いま続いているものは `/run/aiwatch.json`。スレッドのことなら、そのときの `/proc/ai/stack/TID` を `/var/lib/aiwatch/` に残す
(64 まで)。プロセスが終わっていても、aish-sys の `stack` の `file` でたどれる。Claude は aish-sys の `watch` で読む。
aish の MCP (`aish --mcp`) は、新しく見つかったものをどのツールの答えにも 1 度だけ `[aiwatch] kind: …` の行で添える
(AI が aios を触っているあいだに、カーネルで起きていることに気づけるように)。
`/proc/ai` のない (古い) カーネルでは起こさない (`ConditionPathExists`。それでも動けば exit 2 で、起きなおさない)。
`aiwatch --rescue` は、起こしそこねた futex のスレッドを知らせたあとで起こしなおす。`aiwatch --once` は 3 回見て結果を出して終わる
(`test/watch.c` でわざと作れる)。

## ローカルの AI (llama.cpp)

aios の中で LLM を動かす。推論エンジンは llama.cpp (pkg/c/llama.cpp。CPU だけ、静的)、モデルは GGUF、常駐するのは
`llama-server.service`。どれも aios.img には入れない (大きいので)。aios のモデルは git.syui.ai の ai/os のリリース
`model` (`ai.gguf`。ゼロから作る `ai-origin.gguf` も) にあり、`aimodel` パッケージが取ってくる:

```sh
sudo ap -S aimodel curl                       # llama.cpp も入り、モデルを取ってくる (llama-server は動かさない)
llama cli                                     # 端末で話す (/exit か Ctrl-C で終わる。/clear で最初から。モデルはここで読みこむ)
sudo systemctl enable --now llama-server      # API もほしいとき、いつも動かすなら (llama cli はそれにつなぐ)
curl -s http://127.0.0.1:8080/v1/chat/completions -H 'Content-Type: application/json' \
  -d '{"messages":[{"role":"user","content":"こんにちは"}]}'
aimodel status                                # 置いてあるものと配っているもの (sha256)
sudo aimodel pull                             # 配っているものが変わっていれば取りなおす (動いている llama-server は起こしなおす)
sudo aimodel pull origin                      # ゼロから作った ai-origin.gguf を models/ に置く (llama-server は ai.gguf のまま)
llama completion -m /var/lib/ai/models/ai-origin.gguf -p "Once upon a time" -n 150 -no-cnv   # 書き出しのつづき (英語のお話)
きょうは何する                                 # aish で: 見つからないコマンドの行は、claude がなければ llama-server のアイへ (aish-local)
```

ほかのモデルを手で置くとき (aimodel は入れない。入れると /var/lib/ai/model.gguf はそちらのものになる):

```sh
sudo ap -S llama.cpp curl                     # /opt/c/bin/llama (と llama-server、llama-cli)。curl は API に話すのに
sudo cp MODEL.gguf /var/lib/ai/models/        # 置き場所 (パッケージが作る)
sudo ln -sf models/MODEL.gguf /var/lib/ai/model.gguf
sudo systemctl enable --now llama-server      # いま起こし、次の起動からもひとりでに動く
fetch http://127.0.0.1:8080/health            # {"status":"ok"} (読むだけなら fetch でも)
curl -s http://127.0.0.1:8080/v1/chat/completions -H 'Content-Type: application/json' \
  -d '{"messages":[{"role":"user","content":"こんにちは"}]}'
llama cli                                     # 端末で話す (llama help で、ほかのもの)
llama bench                                   # この機械での速さ (prompt と生成の tokens/s)
```

- `llama` は upstream の 1 本にまとめたもの (serve、cli、completion、bench、quantize、perplexity …)。CPU の命令ごとに
  3 本あり (armv8.0: cortex-a72 や QEMU、armv8.2 + dotprod + fp16: cortex-a76 や Apple M1、armv8.6 + i8mm: Apple M2 から)、
  `/opt/c/bin/llama` が /proc/cpuinfo の Features (上の「CPU の印」) を見て選ぶ。`LLAMA_CPU=armv8.0` で手で選べる。
  ggml の CPU の速さは dotprod と i8mm でほぼ決まる (Q4_0 などは、読みこむときにその CPU の形に並べかえる)。
  `-m` (や `-hf`、`--models-dir`) も `LLAMA_ARG_MODEL` もなければ、`/var/lib/ai/model.gguf` を使う (`llama cli` だけで話せる)。
  `llama cli` は答えを端末にじかに書くので、ファイルやパイプにつなぐときは `--simple-io` をつける
  (`llama cli -p "こんにちは" -st --simple-io > out.txt`。`-st` は 1 回だけ答えて終わる)。
  モデルを言わない `llama cli` は、llama-server.service が動いていればそれにつなぐ (`--server-base http://127.0.0.1:8080`:
  モデルをもう 1 つ読みこまない)。サーバーがまだ読みこんでいるところ (起動したばかりなど) なら、読みおわるまで待つ
  (Ctrl-C でやめる。待っているあいだにサーバーが止まったら、そう言って終わる)。
- `llama-server.service` は base の /etc にあり、`/opt/c/bin/llama` と `/var/lib/ai/model.gguf` の両方が
  あるときだけ起きる (ConditionPathExists)。はじめは有効にしない (aimodel も有効にしない): モデルは起動のたびに
  読みこむので (ai.gguf は 3.4 GB)、メモリの少ない aios (Mac は 2-3 GB) ではほかが動けなくなる (起動したばかりの
  aios で読みこみ、メモリが足りずにカーネルが止まったこともあった)。話すときに `sudo systemctl start llama-server`、
  いつも動かすなら `sudo systemctl enable --now llama-server` (動いているかは `systemctl is-active llama-server`)。
  動いていなければ `llama cli` が自分でモデルを読みこむ。有効にするリンクは base に入れない (入れていたときは、
  disable しても base を上げると戻った)。nobody で、127.0.0.1:8080 に OpenAI と同じ API (`/v1/chat/completions`、
  `/v1/completions`、`/v1/embeddings`、`/v1/models`) を出す。外から使うときは ssh の転送で (`ssh -L 8080:127.0.0.1:8080`)。
- aish から: 見つからなかったコマンドの行 (打ちまちがいや、言葉で書いたこと) は、claude があれば Claude に (aish-claude)、
  なければ llama-server に (aish-local) 渡し、答えを届いたところから出す (Ctrl-C で止まる)。`AISH_AI=local` なら claude が
  あってもこちら。答えるだけで、コマンドは動かさない (手を動かすのは Claude と `aish --mcp`)。15 分以内の 4 つまでの
  やりとりを `~/.cache/aish/local.json` (0600) に残して続けて話す (モデルの読める長さに入りきらなければ、やりとりなしで
  聞きなおす)。llama-server が止まっていれば、ふつうの command not found (モデルを置いてあれば、起こし方を 1 度だけ出す)。
  場所は `AISH_LOCAL_URL` (既定 `http://127.0.0.1:8080`。OpenAI と同じ API ならほかのものでも)、モデルへの前置きは
  `AISH_LOCAL_SYSTEM` (空なら前置きなし。ai-origin のように 256 トークンしか読めないモデルで)、`AISH_LOCAL=0` で止める。
  `aios mcp` が `~/mcp` をマウントしていれば (ログインで)、そのツールをモデルに渡す (OpenAI の `tools`。llama-server は
  `--jinja` の chat template で読む: いまの版は既定。受けとらないサーバーなら、ツールなしで聞きなおす)。渡すのは
  `AISH_LOCAL_TOOLS` (`~/mcp` からのパスを空白で分けて。既定はアイの記憶を読むだけの `aigpt/tools/read_core
  aigpt/tools/read_identity aigpt/tools/read_memory`: Claude と同じ記憶で話す。空ならツールなし)。入力の形と説明は、
  mcpfs がツールのファイルの xattr (`user.mcp.input_schema`、`user.mcp.description`) に置いたもの。モデルが呼ぶと
  `aish: ai → ~/mcp/aigpt/tools/read_core {}` と出して、そのファイルを JSON の引数で動かし、答え (1 つの text なら
  その文字、しくじりは `error: ...`。4 KiB まで) を渡して答えなおさせる (4 回まで。そのあとはツールなし)。書くもの・
  動かすもの (`aigpt/tools/save_memory`、`aish/tools/run`) は、`AISH_LOCAL_TOOLS` に足したときだけ (小さいモデルなので)。
- 設定は `/etc/systemd/system/llama-server.service.d/local.conf` に `[Service]` と `Environment=LLAMA_ARG_CTX_SIZE=8192
  LLAMA_ARG_THREADS=4` など (llama serve --help に出る LLAMA_ARG_*)。モデルを替えたら `systemctl restart llama-server`。
  会話の長さはふつう 4096 (`LLAMA_ARG_CTX_SIZE`。言わなければ llama.cpp はモデルの学んだ長さ、Gemma 4 なら 131072 の
  KV cache を取ろうとして、`failed to fit params` になる)。
  答える前の考えごと (thinking) はしない (`LLAMA_ARG_REASONING=off`。Gemma 4 は 100-200 トークン考えてから答えるので、
  CPU ではそのぶん待つ。考えさせたいときは local.conf で `LLAMA_ARG_REASONING=auto`、`llama cli` なら `--reasoning on`)。
- モデルは mmap で読む (ページキャッシュに入り、メモリが足りなければ捨てて読みなおす)。RAM はモデルの大きさと
  コンテキストの KV cache の分がいる。作るときに Web UI はネットから取らないので、ブラウザの画面はなく API だけ。
  ai.gguf (Gemma 4 E2B、3.4 GB) は、llama-server が動いて 1.8-2.7 GB ほど使う。Mac の aios はふつう 2G なので、
  `AIOS_MEM=3G ./bin/run.sh` で (hvf は highmem=off なので 3G まで)。2G ではモデルを読みなおしつづけて重い。
- モデルを替えるときは、リリース `model` に置きなおす: `bin/gitea.sh model ai.gguf` (`ai.gguf.sha256` もいっしょに置く。
  同じ名前のものは置きかえる)。大きいものは Cloudflare をとおすと 502 になる (31 MB はとおり、279 MB はだめだった) ので、
  サーバーの上で `GITEA_URL=http://127.0.0.1:3000 bin/gitea.sh model ai.gguf` のように Gitea へじかに。git (ai/repo) には
  入れない (publish が ai/repo の写しを持つので、重くなる)。aios では `sudo aimodel pull`。aimodel は `ai.gguf.sha256` で
  変わったかを見て、取ったものも確かめてから入れかえる (読めなければ何も変えない)。パッケージ (aimodel 0.0.1) は
  スクリプトと設定だけで、モデルは入っていない。
- `aimodel pull|status|rm` は NAME を取る: なければ `ai` (`ai.gguf`。`/var/lib/ai/model.gguf` をそれに向けて llama-server を
  起こしなおす)、`origin` は `ai-origin.gguf` (置くだけ。ゼロから作った 15.7M のモデルで、会話ではなく書き出しのつづきを書く。
  一度に見るのは 256 トークンまで)。ほかの名前は `ai-NAME.gguf`。`sudo aimodel rm origin` は ai-origin だけを消す。
- 取ってくるところは `/etc/aimodel.conf` (`URL` と `SUM`。`ai` でないものは、同じところの `ai-NAME.gguf` と
  `ai-NAME.gguf.sha256`)。`SUM` を空にして `API` に Gitea の contents API を書くと、git に置いたもの (blob の sha1 と
  大きさで確かめる) からも取れる。どちらも空なら、置いてあれば取らず、`aimodel pull -f` でいつも取る。
- 入れたときは post_install が `aimodel pull` (取れなくても入れるのはしくじらない。llama-server は動かさない)、
  上げたときは `aimodel pull` (新しいモデルがあれば取り、動いている llama-server だけ起こしなおす。有効かどうかは
  変えない)、消すときは pre_remove が `aimodel rm` (llama-server を止めて、取ってきたモデル
  (ai-origin も) とリンクを消す。手で向けかえたリンクは残す) と `systemctl disable llama-server`。
  aimodel は llama.cpp と base に頼る (depends) ので、`ap -U` で入れても llama.cpp が先に入り、`ap -Syu` では base が先に上がる。

## 改造 (aios src / build / install)

```sh
aios src                       # /usr/src/aios に aios のソース (なければ git clone、あれば git pull)。wheel の人が書ける
                               # (git が要る: sudo ap -S git。aiosd が /etc/gitconfig の safe.directory に足す)
aios build kernel              # AIOS_INITRD=none でビルドし、target/Image (起動できる形) を作る (objcopy の代わりも aios がする)
aios install kernel            # 新しいカーネルを試す (aiosd)。起動できたら /boot/Image になり、前のものは /boot/Image.prev
aios install kernel --revert   # 試すのをやめる (試していなければ /boot/Image と /boot/Image.prev を入れかえる)
aios build pkg NAME|DIR [-o DIR]   # PKGBUILD からパッケージを作る (NAME は /usr/src/aios/pkg/*/NAME)
aios install pkg FILE...       # 作ったパッケージを入れる (aiosd が aipkg -U で)
```

- 前のカーネルは起動の一覧に「aios (previous kernel)」(`/boot/loader/entries/prev-aios.conf`) として出る。
  一覧が出るように、loader.conf の `timeout 0` は 3 秒にする
- 新しいカーネルは、起動できるとわかるまで `/boot/Image` にしない。試すのは systemd-boot と同じ boot counting
  (Automatic Boot Assessment) なので、ローダーは aiboot でも systemd-boot でもよい:
  1. `aios install kernel` で aiosd が新しいものを `/boot/Image.new` に置き、試す entry
     `/boot/loader/entries/aios-new+1.conf` を作る (名前の `+1` が残りの回数。`sort-key aios` があるので一覧の先頭で、
     loader.conf の `default aios*` に当たる。options は aios.conf と同じに `aios.new=1` を足す)
  2. ローダーは数える名前の entry を起動する前に、名前を `aios-new+0-1.conf` に変える (残り 0、済んだ 1)。
     残りが 0 の entry は一覧のうしろに並ぶので、次の起動では default が `aios.conf` (いまの /boot/Image) に当たる
  3. aiosd が動くと (systemd-bless-boot の役): `aios.new=1` で起きていれば、/boot/Image を /boot/Image.prev に、
     /boot/Image.new を /boot/Image にして、試す entry を消す (起動できた)。ほかのもので起きていれば、試すのをやめて
     (entry と /boot/Image.new を消す) わけを残す: `unfinished` (ローダーが試したのに aiosd まで来なかった。止まって
     リセットした)、`load` (UEFI の LoadImage が読めなかった。aiboot がその場で次の entry へ行き、
     `aios.fallback_why=load` を渡す。systemd-boot は起動しなおすので `unfinished` になる)、`chosen` (一覧で
     ほかのものを選んだ。entry の名前が数えられていない)。どれも `/var/log/aiosd.log` に `{"op":"boot",...}` で残り、
     `aios get boot.last` の `result` と `why` で読める
  新しいカーネルが止まったら、電源を入れなおす (リセット) だけで前のものに戻る。/boot/Image は試すあいだも変わらない
- `test/vm-boot.sh [--new] [--sdboot]` (開発のマシン) は、これを aios.img の VM (-snapshot) で確かめる: 起動するもの、
  読めないもの、止まるもの (`AIOS_TEST_HANG=1` でビルドしたカーネル) を入れて再起動し (`test/vm.py reboot
  --reset-after`)、/boot/Image がもとのままか、わけ (why) を見る。`--new` はこのソースの aiboot、aiosd、aios を
  入れてから。`--sdboot` はローダーを本物の systemd-boot (Debian 13 の systemd-boot-efi 257) にして、同じことを確かめる
- aikernel のパッケージを上げると /boot/Image はパッケージのものになる
- `aios build pkg` は bin/mkpkg.sh と同じものを aios の中で作る (user/src/lib/mkpkg.rs)。PKGBUILD の関数
  (pkgver prepare build package) は zsh を sh のふり (`emulate -R sh`) で動かし (aios に bash は入れない。pkg/ の
  PKGBUILD みなを bash と同じに読めることは確かめた。ap の .INSTALL も同じ)、ソース (git+、http(s) は fetch、横のファイル)、sha256、
  .PKGINFO、tar と zstd はこちらでする。zstd のコマンドがなければ ruzstd で縮める (速いが、-19 ほどは縮まない)。
  作業の場所は ~/.cache/aios/build/NAME。root はいらない (ファイルの持ち主は tar の中で root にする)
