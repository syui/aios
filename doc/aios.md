# aios を把握・設定・操作・改造する仕組み (doc の入口)

人も Claude も、aios ぜんたいを **1 つの形** で扱う。読むところ (/proc や /etc)、変える道具 (systemctl、ap、useradd …)、
ソースとビルドがばらばらにならないように、ひとつの木 (状態) と、ひとつの設定ファイル (望む状態) にまとめる。
ここは入口: aios をつかむしくみと、doc の目次 (下の「目次」)。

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
   (読むのはだれでも、変えるのは root と wheel)。したことは `/var/log/aiosd.log` に残す。
   パッケージは ap が自分でも記録し (`/var/log/aipkg.log`)、`ap undo` (`aios do pkg undo`) で 1 回ぶんを前の版に戻せる
3. **設定 (apply)** ✅: `/etc/aios.json` (望む状態) と状態の木をくらべて (`aios diff`)、ちがうところだけ直す (`aios apply`)。
   apply のたびに前の設定とパッケージの版を `/var/lib/aios/history/` に残し、`aios rollback` で戻せる
4. **改造 (src / build)** ✅: aios のソースを `/usr/src/aios` に置き、カーネルやパッケージをビルドして入れる。
   カーネルは前のものを ESP に残し、起動しなかったら前のもので起動しなおせるようにする

使いかたは doc/tools.md (状態の木、操作、設定ファイル、改造)。

## AI が把握して、直しつづけるしくみ

AI (Claude の aish、アイ) が aios をつかみ、自分で次の仕事を見つけて直しつづけるための 3 つ。どれも「まずここを見る」口:

- **いま (aios health)**: 動いている aios の見たて。サービスのしくじり、ディスクとメモリ、BKL の取りわすれ、カーネルのヒープと
  oom、固まったスレッド、温度とファン、試している新しいカーネル、ファイアウォールの確かめ待ち、apply のしくじり、落ちたプログラム (`aios crash`: なぜ、どの行で)、しくじったサービス (`aios why`: うまく動いていたときから何が変わったか。いつ何が起きたかの 1 本は `aios log`)、新しい版のあるパッケージを
  1 つずつ ok / info / warn / crit と、次に使う道具 (hint) で。aish-sys の `health`、`aios health` (終わりの番号 0 / 1 / 2)、
  `aios get health` (状態の木)。`aish --mcp` は、つながったときに warn と crit を AI に知らせる (doc/aish.md)
- **毎日 (改善の種の報告)**: CI (.github/workflows/pkg.yml の report、毎日と手で) の `aish-pkg report` が、パッケージ (新しい版、
  タグだけで tarball のまだないもの、直っていない CVE、見られなかった配布元)、Linux (kernel.org の安定版と mainline が手本の
  test/sysdiff/linux.sum より新しければ: 答えあわせのしなおし)、CI (main の unix がしくじっていれば)、課題 (doc/todo.json の open と
  doing) を、GitHub のリリース pkg-updates の updates.json と Atom の feed (updates.atom) に置く。entry の id は中身で決まるので、
  aigpt の feed (`aios-pkg`) の `fetch_feed` は新しく出たものだけを見せる。`pkg_check` の `daily: true` は報告をすぐ読む (いつから
  遅れているか (since) も)。パッケージは `pkg_update` (daily で) でまとめて上げる (doc/pkg.md)
- **課題の一覧 (doc/todo.json)**: 機械が読める課題の一覧 (1 行 1 つ: id、area、status (open / doing)、
  since、what、why、verify)。doc や記憶にばらばらに書いていた「のこり」をここへ。どの AI のセッションも同じものを見て続ける。
  とりかかったら doing、終わったら (verify のとおりに確かめてから) 行を消してコミットする (コミットのメッセージに id)。
  一部が終わったら what をのこりだけに書きなおす。新しく見つけたものは足す (test/aios-json.py などのたしかめが CI で見る)
- **リポジトリの JSON の役目**: 1 つのことは 1 か所 (本物) に書き、ほかはそこから作るか、たしかめるだけにする
  | ファイル | なにか | だれが書く | たしかめ |
  |---|---|---|---|
  | `kernel/kernel.json` | カーネルの部品の地図 (core / extra / driver / quirk) | 人 | test/kernel-json.py |
  | `.aios.json` | OS の見取り図 (パッケージの版と組、片方の CPU だけのもの、プラグイン、ドライバとどこで確かめたか、など)。`aigpt import os` で PDS の ai.syui.gpt.os に。OS の中の `/etc/aios.json` (のぞむ設定) とは別のもの | 人と `aish-pkg sync` (pkg は PKGBUILD から、kernel は kernel.json から作る) | test/aios-json.py、test/kernel-json.py |
  | `pkg/upstream.json` | 配布元のどこを見るか | pkg_check (PKGBUILD と Arch の .nvchecker.toml から) | |
  | `pkg/ci.json` | CI で作る重いパッケージ | 人 | pkg.yml |
  | `doc/todo.json` | のこりの課題 (open と doing だけ) | 人 | aish-pkg report |
  | `doc/better.json` | Linux よりよくする候補 (移行リスト: idea / seen / doing / wait / keep。移したものは doc/linux.md の「aios がえらんだちがい」へ) | 人 | test/kernel-json.py |
  | `doc/bench/` | 速さの記録 (KIND.jsonl に 1 行 1 回、KIND.md は表) | aish の `bench` (record) | |
  パッケージの一覧 (name type src now latest) は `build/aish-pkg/pkg.json` に作り、リポジトリには入れない (PKGBUILD から
  作れて、配布元の最新は CI の毎日の報告にある)

回り方: feed (や pkg_check daily) で新しい種を受けとる → `aios health` といまの様子で確かめる → なおす (doc/todo.json の verify で
確かめ、Linux とくらべるものは test/linux-vm.sh の手本と) → doc/todo.json の行を消し doc を書きかえてコミット → 次の日の報告が消える。

## doc の書きかた

- doc には **いまどうなっているか** だけを書く: しくみ、使いかた、コードの場所、たしかめかた (テストと、Linux とくらべた
  いちばん新しい結果を短く)、Linux とのちがい。経過 (いつ、どう見つけて、どう直したか、途中の数) は git の歴史に
- 1 つのことは 1 か所に。話ごとに下の目次のファイルへ書き、ほかのファイルからは「doc/NAME.md の「見出し」」で指す
- のこりの課題は doc/todo.json に (doc には id だけ)。速さの記録は doc/bench/ に (doc にはいちばん新しい数だけ)

## 目次

| ファイル | なにが書いてあるか |
|---|---|
| doc/aios.md | ここ (入口): 段階、AI が把握して直しつづけるしくみ、JSON の役目、doc の書きかた |
| doc/tools.md | aios コマンド (状態の木、操作、設定ファイル /etc/aios.json)、自分のファイルの場所と名前の決まり、ssh、カーネルの値 (sysctl と aios tune)、砂場 (aibox) と MCP (~/mcp)、ローカルの AI、日本語入力 (aime と aiwm の入力メソッド)、改造 |
| doc/pkg.md | パッケージの手入れ (aish-pkg): ツール、作りなおしの見はり、CVE、毎日の見はり、ほかのものが前提にするライブラリ |
| doc/arch-packages.md | x86_64 で Arch Linux から取るパッケージの一覧 (数、大きさ、何のためか) と、取るのにかかる時間 |
| doc/usb.md | x86_64 の PC で起動する USB の作りかた (bin/mkusb.py) |
| doc/image.md | container image (ap image)、docker/、gitea、atproto (bluesky-social)、chat と courier、aibox --image |
| doc/kernel.md | カーネルの地図 (kernel/kernel.json)、だれが守るか (cell.rs)、カーネルの砂場 (aios.off=)、ヒープ、カーネルのスタックのガード、cgroup v2 |
| doc/syscall.md | システムコールとプロセス: シグナル、/proc、メモリ、時計、IPC、名前空間、ptrace、perf |
| doc/fs.md | ファイルとファイルシステムの口: xattr、マウントの API、chroot、リース、dnotify、fanotify、FUSE、tmpfs など |
| doc/security.md | 守り: AppArmor、監査 (audit)、capability、seccomp、Landlock |
| doc/net.md | ネットワーク: ファイアウォール (nftables)、道の表、IPv6、分けた NET |
| doc/hw.md | ハードウェア: CPU の印、UEFI、ACPI、CPU のぜい弱性、GPU (DRM と virtio-gpu) |
| doc/linux.md | Linux との答えあわせ: 手本の Linux、ldiff、sysdiff、aios がえらんだちがい、手本の Linux のまちがい、よくする候補 |
| doc/perf.md | 速さ: 測りかた (bench と /proc/ai/prof)、大きなロックの外へ出した道、本物のしごとでくらべる |
| doc/debug.md | 調べる道具: /proc/ai、aiwatch、メモリこわれを調べる道具 |
| doc/todo.json、doc/better.json、doc/bench/ | のこりの課題、Linux よりよくする候補、速さの記録 |
