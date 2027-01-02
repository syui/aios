# パッケージの手入れ (aish-pkg)

pkg/ のパッケージを最新に保つ aish-pkg (shell/pkg のプラグインと `aish-pkg` のコマンド) と、ほかのものが前提にする
ライブラリと道具のパッケージ。ふつうは pkg_check → pkg_edit → pkg_build → pkg_test (vm) → pkg_push、重いもの
(pkg/ci.json) は CI が作って pkg_fetch、まとめては pkg_update。

## ツール

- `pkg_check`: 配布元の最新といまの pkgver をくらべる。どこを見るか (`pkg/upstream.json`) は PKGBUILD の git と Arch の
  `.nvchecker.toml` から作る (`refresh` で作りなおす)。`#commit=` のものは HEAD と、`_latest_url` と `_latest_regex` が
  あればそのページと、download.gnome.org のものは cache.json と。どれも 30 秒で切り、しくじれば tarball のディレクトリの
  一覧 (ftp.gnu.org/gnu/NAME/ など) から (`via_listing`)。タグはあっても tarball がまだないもの (404、410) は `not out yet`
  (`not_out`。new に入れない)。作りなおすもの (`rebuild`) と直っていない CVE (`vulns`) も出す。`all` で全部の一覧、
  `daily` は下の「毎日の見はり」
  - PKGBUILD に `_npm=NAME` のもの (claude と pnpm) は版が npm の NAME の版で、`_latest_url` の dist-tags と (post_install
    がその版を入れるので、ap -Syu で新しい claude-code が来る)。PKGBUILD なしに npm で入れるもの (`.aios.json` の
    pkg.linux.npm に人が書く。いまはない) も dist-tags の latest と (`pkg_edit` は `.aios.json` の版を書きかえる)
  - `_uname=linux` のもの (glibc を静的につないだ公式のバイナリ: protoc) は、`pkg_test` の VM で uname を linux の形にして
    動かす (doc/tools.md の「カーネルの値 (/proc/sys と sysctl)」の `kernel.uname`)
- `pkg_edit`: PKGBUILD の pkgver (最新か ver)・pkgrel (1)・sha256sums と、`.aios.json` の版と updated を書きかえる。source
  が 404 か 410 ならすぐしくじる。`rebuild: true` なら pkgrel を 1 つ上げるだけ
- `pkg_build`: bin/mkpkg.sh で `repo/aarch64/KIND/` に作り、古い版を外して aios.db を作りなおす (repo/aarch64 がなければ
  ai/repo からそろえる)。前の版にあったライブラリ (SONAME と *.so*) がなくなれば、それを NEEDED に書いたものを `soname` に、
  これを中に入れているものを `rebuild` に出す。いくつもいっしょに作っても aios.db と .aios.json は錠で守る
- `pkg_fetch`: 重いもの (`pkg/ci.json`: firefox、llvm、uv、ffmpeg、blender) は CI `.github/workflows/pkg.yml` が作って
  リリース pkg-NAME に置く。それを取って SHA256SUMS を確かめ、build と同じく置き、CI が版を上げていれば PKGBUILD もリリースの
  ものに (同じ版なら、あとで直した手元のものをのこす。x86_64 のものはリリース pkg-NAME-x86_64 で、`CARCH=x86_64 bin/cipkg.sh NAME`。
  下の「x86_64」)
- `pkg_test`: 作ったものを確かめる (通ったものだけ送れる)。版が PKGBUILD と同じか、ELF がみな aarch64 か、copies (PIC で
  ないプログラムが COPY で写したライブラリのデータを、別のものなのに 1 つの場所にまとめていないか。古い Zig の libc.so の
  見本でリンクしたものは stdin・stdout・stderr が 1 つになる)、needs (NEEDED がパッケージと depends と musl にあるか)。
  bin/ を qemu-aarch64 か aarch64 で --version (なければ -version、-V、version、--help)。0 でなくても、版を出したもの (musl
  の ldd) と使い方を出して 1 か 2 で終わるもの (vulkaninfo) は動いたとみる。シグナルで落ちたものと 127 はしくじり。PATH と
  XDG_DATA_DIRS は広げたところだけ。`vm: true` なら aios の VM (`-snapshot` で repo/ を出したもの。なければ起こし、終わって
  も止めない。ちがうものが動いていれば使わない) にも `ap -S` で入れて、aiwm と同じ XDG_DATA_DIRS で動かす (このマシンで
  動いたのに aios で動かなければしくじり)。blender は ARMv8.2-A (LSE の不可分の命令、dotprod、fp16) で作るので、既定の
  TCG の CPU (cortex-a72) では SIGILL (132): 先に `AIOS_CPU=max test/vm.py start --snapshot --www repo` で起こしておく
- `pkg_scan`: repo/aarch64 のパッケージみな (か names) を、動かさずに copies と needs で。重なったもの (`affected`) と
  depends にない NEEDED (`unresolved`。それのあるパッケージも)。Zig を上げたときなどに (1 分ほど)
- `pkg_rebuild`: 順に pkgrel+1 → build → test。names がなければ pkg_check の `rebuild` のもの (`unrecorded: true` なら Zig を
  書きとめる前に作ったものも)。c_deps で使うものを先に。pkgrel はいまの版がもう ai/repo にあるときだけ上げ、もう作りなおした
  もの (確かめてあって、古いライブラリもちがう Zig もない) と CI が作るものは飛ばす (もういちど動かしても 2 つ上がらない)。
  しくじったものは飛ばして続け (`fail_fast` で止める)、さいごにまとめる。`push: true` でみな通ったら push、`vm: true`、
  `dry: true` で順だけ。進みぐあいは rebuild.log、くわしくは build-NAME.log / test-NAME.log
- `pkg_deps` (`aish-pkg deps [REPO...] [--update]`、Mac では `bin/deps.sh`): 自分のツール (aios のとなりのリポジトリ。log、me、clip など)
  の crate と npm のものを見る。同じ系列の新しい版 (minor)、出て 3 日たっていないので待つもの、系列のちがう新しい版 (major。
  決めるのは人)、あぶないもの (RustSec と npm audit)、手入れの止まったもの、古い ai/kit の rev。`update` なら minor と ai/kit を
  上げてテストし、通らなければもどす。コミットと push は呼んだ人が。決まりは ai/kit の .aikit.json の update
- `pkg_update`: 新しい版の出たものをまとめて上げる。names がなければ pkg_check の new (`daily: true` なら毎日の報告の new
  を、いま見なおして)。tarball がまだないものと見られなかったものは飛ばす。npm のものは `.aios.json` の版だけ、CI が作る
  ものは PKGBUILD だけ上げ (main に push すると pkg.yml が作る。そのあと pkg_fetch)、ほかは pkg_edit で上げて、それを中に
  入れているものといっしょに pkg_rebuild と同じく作って確かめる。`push`、`dry` も。さいごに、コミットして main に push する
  ファイル (`files`) と次にすること (`next`)
- `pkg_push`: ai/repo (git.syui.ai) に bin/gitea.sh repo で送る (署名つきの 1 コミットと、aios.db の署名)。写し `build/airepo` とくらべて
  変わったもの (new / 上がる) だけ。先に、ほかで送ったもの (ai/repo にあって手元にないものと、ai/repo のほうが新しいもの。
  bin/publish.sh の aikernel や base、CI の firefox など) を repo/aarch64 に取りこみ、aios.db を作りなおす (`adopted`。
  ここで作って確かめたものを置きかえたときはそう書く: 送れば下がるので、送りたければ pkg_edit rebuild で作りなおす)。
  pkg_test を通っていないものがあれば止まる。`force` なら取りこまず、repo/aarch64 のまま送る (消す・下げるとき)。
  同じ名前で作りなおしたものは pkg_test を通しなおすまで送らない。bin/publish.sh とも錠で 1 つずつ
- `pkg_image`: リポジトリの中の `ghcr.io/OWNER/NAME:TAG@sha256:DIGEST` (docker/、image/、.github/workflows/) を ghcr.io の
  いちばん新しいもの (latest と同じ digest のタグ) とくらべる: ok、old (タグが古い)、moved (同じタグで digest がちがう)、
  unpinned (digest がない)。`update` で old と moved を書きかえ (`pin` で unpinned にも)、コミットして push。image を出し
  なおしたあとに (shell/pkg/src/image.rs。image は doc/image.md)
- `pkg_info`: パッケージの身の上を 1 つの JSON に (下の「作った記録と身の上」)。ネットは見ないので、すぐ答える

pkg_image、pkg_info と pkg_check の daily のほかはうしろで動く (配布元をみな見ると 1 分ほどで、ツールの 60 秒をこえる)。`wait_ms`
(既定 30000、50000 まで) だけ待ち、終わっていなければ running とログの終わり。もういちど呼ぶと様子か結果 (`stop: true` で
孫の make や zig まで止める)。pid は `build/aish-pkg/KEY.pid` にも書くので、aish やプラグインが入れかわっても引きつぐ。

## 中に入れたライブラリと Zig (作りなおしの見はり)

- 静的リンクで中に入れたライブラリ (zig.sh の `c_deps`) は、入れた版を `.PKGINFO` の `makedepend = NAME=VER-REL` に残す
  (mkpkg.sh)。それより新しいライブラリがあれば `pkg_check` が `rebuild` に、ライブラリの行には入れているもの (`embedded in`)
- `c_deps` は依存 (`.PKGINFO` の `depend`) もたどって sysroot に広げる (Alpine の -dev と同じ。`.pc` の `Requires.private`
  の依存がないと pkg-config は `--cflags` でもことわる)。`makedepend` に残すのは名前をあげたものだけ
- 作った Zig も `makedepend = zig=ZIG_VERSION-ZIG_REL` に残し (zig.sh の `zig_env`。`ZIG_REL` は zig_fix_libc の直しの回)、
  いまの zig.sh とちがうもので作ったものも `rebuild` に。書きとめる前に作ったものは、作った日の zig.sh の版ごとの数を
  `unrecorded` に

## 作った記録と身の上 (pkg_info)

bin/mkpkg.sh は、作ったパッケージの `.PKGINFO` に作った記録を書く。pacman の `xdata = key=value` (知らないキーは pacman も
ap も読みとばす):

| xdata | 中身 |
|---|---|
| `aios=COMMIT` | 作ったときの aios の commit。パッケージのディレクトリ (PKGBUILD はのぞく: 中身は `pkgbuild=` で決まる)、`pkg/*/*.sh`、mkpkg.sh を書きかえたまま (commit 前) なら `COMMIT+dirty` |
| `pkgbuild=BLOB` | PKGBUILD の git の blob。`git log --find-object=BLOB` で、それを入れた commit がわかる (dirty で作ったものも、あとで commit すれば) |
| `built=WHERE` | `local` か、GitHub Actions の run の URL (pkg.yml で作ったもの。pkg_fetch で取ってきたもの) |
| `source=SRC sha256=HEX` | 取ってきた tarball と、横のファイル (patch など) の中身。git のものは `source=git+URL#FRAG commit=HEX` |

`pkg_info` (`aish-pkg info`) は、これと PKGBUILD (bash で CPU ごとに読む。x86_64 で名前が変わるもの (curl-static など) も)、
`pkg/upstream.json`、`pkg/ci.json`、`build/aish-pkg/pkg.json` (pkg_check が見た最新)、`repo/ARCH` の `.PKGINFO`、
`build/airepo/ARCH` (ai/repo に送ったものの写し)、git の PKGBUILD の履歴を 1 つの JSON にまとめる (shell/pkg/src/info.rs):

- `source`、`make` (zig、c_deps、static か dynamic)、`upstream`、`ci`、`pkgbuild` (いまの PKGBUILD の blob とそれを入れた commit)
- `built.aarch64` / `built.x86_64`: 版、作った日、中に入れた版 (`made`)、ai/repo の版 (`published`)、記録 (`record`。`current`
  はいまの PKGBUILD と同じ blob で作ったか)
- `notes`: `old` (古い PKGBUILD で作った。記録がなければ版でくらべる)、`changed` (作ったあとで patch が変わった)、`dirty`、
  `missing` (arch に書いた CPU で作っていない。any は aarch64 だけ見る)、`unpushed` (ai/repo の版より新しいか、ai/repo にない)、`behind` (ai/repo のほうが新しい: ほかで作って送った)、`rebuild`
  (中のライブラリが新しい。embed.rs)、`norecord` (記録を書く前に作ったもの。作りなおせばつく)
- names があればそれをくわしく。なければみなを `build/aish-pkg/info.json` (リポジトリに入れない。1 行に 1 つ) に書いて、
  種類ごとの名前だけ (`all` で 1 つ 1 行も)。CVE と新しい版は pkg_check

## 直っていない CVE (vulns)

shell/pkg/src/vuln.rs。くらべるものはどれも `build/aish-pkg/secdb/` に 1 日に 1 回取る (取れなければ前のものを使ってそう
書く。取りなおすのは 1 時間に 1 回まで)。

- Alpine の secdb (edge の main と community) と pkg/c のもの (と sudo-rs): 直した版が新しければ `fixed in VER` (pkg_edit)、
  同じ版にパッチで直したもの (`VER-r1` から) は `patched by Alpine` (aports のパッチを足す)。PKGBUILD かとなりのファイルに
  CVE の番号を書いたもの (直したもの、あてはまらないもの) は出さない。名前のちがうものは ALIAS (glib2 は glib など)、
  pkg/rust の coreutils (uutils) は見ない。どこも書いていないもの (mesa など) は見られない
- firefox: Mozilla の advisories (foundation-security-advisories の mfsa の fixed_in。ことしと去年だけ)。Android だけのもの
  は見ない。CVE が多いものは 4 つと残りの数
- Rust の crate (`crate`): aios の Cargo.lock (カーネルと user・shell・desktop・boot) と pkg/rust の配布元の Cargo.lock を、
  cargo audit と同じ RustSec の advisory-db と。fixed in VER なら、pkg/rust は build() に `cargo_update CRATE@VER`
  (pkg/rust/cross.sh: 同じ semver の中で `cargo update --precise`) を足して pkg_edit rebuild、aios は `cargo update -p
  CRATE`。informational と withdrawn、Linux や aarch64 にあてはまらないものは出さない。直った版がないものと
  dev-dependencies は、RUSTSEC の番号とわけを PKGBUILD (aios は、となりの Cargo.toml など) に書く
- npm (`range`): `_npm` のものと pkg.linux.npm の版を、npm audit と同じ advisories と
- uv で入れる Python (`.aios.json` の pkg.linux.uv): Alpine の python3 の secfixes と (`uv python install VER` で上げる)

## 一覧と .aios.json

- 一覧は `build/aish-pkg/pkg.json` (リポジトリに入れない。1 行に 1 つ name type src now latest)。latest は見たときの最新か、
  PKGBUILD のほうが新しければその版
- `.aios.json` の pkg は、check・edit・build のたびに pkg/ の PKGBUILD から作りなおす (名前の順で 1 行に 1 つ。npm と uv は人が
  書いたものを残す)。手で PKGBUILD や kernel/kernel.json を書きかえたら `aish-pkg sync` (kernel のところも作る)。リポジトリでは
  shell/ で `cargo run -q -p aish-pkg -- sync` (Mac では `--target aarch64-apple-darwin` をつけて)
- `.aios.json` の pkg.only は、片方の CPU だけのもの。PKGBUILD の arch から同じときに作る: `any` と、両方書いてあるものは出ない。
  PKGBUILD に x86_64 を足せば、`only.aarch64` から消える。x86_64 では、ここにあるものも Arch のパッケージで入ることがある
  (下の「x86_64」)。`any` は、中身がどの CPU でも同じものだけ (aarch64 のバイナリを取ってくるもの、aarch64 向けに
  コンパイルするものは `aarch64`)
- aish では M-p で check

## 毎日の見はり

- `aish-pkg report DIR [PREV]` が check をまるごと回して DIR に書く。`updates.json` は、まだ上げていない新しい版、tarball が
  まだないもの、直っていない CVE、見られなかったものと、改善の種 (手本の test/sysdiff/linux.sum より新しい Linux、main の
  unix の CI のしくじり、doc/todo.json の open と doing)。はじめて見た日 `since` は PREV (前の日のもの) からうけつぐ。
  `updates.atom` はそのやること (新しい版と CVE) の feed (id はパッケージと版か CVE の番号で、次の日も同じ)
- CI (`.github/workflows/pkg.yml` の report、毎日と手で) がリリース `pkg-updates` に置く。CI は作るのも送るのもしない
  (送るのは手元の ai の鍵で)
- AI は aigpt の feed `aios-pkg` (https://github.com/syui/aios/releases/download/pkg-updates/updates.atom) を `fetch_feed`
  で見て、`pkg_check` の `daily: true` で報告をすぐ読む

## コマンド

```sh
aish-pkg check [NAME...] [--all] [--refresh]   # --json は CI が読む 1 行の JSON
aish-pkg edit NAME [VER] [--rebuild]
aish-pkg build NAME / fetch NAME / test NAME [--vm] / push [--force]
aish-pkg scan [NAME...]
aish-pkg info [NAME...] [--all] [--json]       # なければみなを build/aish-pkg/info.json に
aish-pkg rebuild [NAME...] [--unrecorded] [--force] [--fail-fast] [--push] [--vm] [--dry]
aish-pkg update [NAME...] [--daily] [--fail-fast] [--push] [--vm] [--dry]
aish-pkg report DIR [PREV]
```

## 作った機械のパス

パッケージに、作った機械のパス (ホーム、~/.cargo、リポジトリの場所) は残さない。bin/mkpkg.sh が rustc に --remap-path-prefix を、
pkg/c/zig.sh が zig に -ffile-prefix-map を渡して `/usr/src/...` に書きかえ、package() のあとで探して、あれば止まる。PKGBUILD で
`CARGO_TARGET_*_RUSTFLAGS` を決めるときは、前のものに足す (aime)。configure の答えを覚えるもの (ffmpeg、curl-config) は、そこも直す

## 中に入れた crate の license

静的なバイナリには crate がみな入っているので、その license の文もいっしょに配る。pkg/rust/cross.sh の `crate_licenses` が、
`cargo tree` (そのビルドと同じ `--features`) から名前と版と license と文を `crates.txt` にまとめ、package() で
`/usr/share/licenses/NAME/crates.txt` に入れる。MIT かほかかを選べるものは MIT の文だけ、同じ文は 1 つに。いまは ailog と aigpt

## 入れる・上げる・外す (ap)

user/src/bin/aipkg.rs。形は pacman と同じ (`ap --help`)。版のくらべかたも pacman の vercmp と同じ (1.0rc1 は 1.0 より古い)。
`vercmp 1.0-1 1.0-2` (-1、0、1 のどれか) も同じプログラムで、Arch のパッケージの .INSTALL が、前の版を見て設定を移すときに使う。

- 書きかえるあいだは `/var/lib/aipkg/lock` に錠をかける。ほかの ap が動いていれば、待たずに止まる (.INSTALL の中の ap も)
- 設定ファイル (`backup`) を手で変えてあれば、上げるときはそのまま使い、新しいものは `.pacnew` に。外すときと、新しい版が
  もう持っていないときは、`.pacsave` にして残す
- 上げるときは、新しい版の印 (`/var/lib/aipkg/local/NAME-VER/desc`) を書いてから、古い版だけのファイルと印を消す。途中で電源が
  切れても、入っていないことにはならない
- パッケージのファイルは root のものになる。setuid と setgid のものだけは、パッケージの言う持ち主に (setgid tty の `write` など)
- パッケージの hook (pacman の `/usr/share/libalpm/hooks/*.hook` と `/etc/pacman.d/hooks/`) を、1 回の変化の終わりに 1 度だけ動かす
  (user/src/lib/hooks.rs。外すときの PreTransaction は、hook ごと消える前に)。Arch の GTK の設定、画像の種類、アイコンの一覧は
  これで作られる。ないと、GTK のプログラムはファイルを選ぶ窓を出したところで落ちる。Exec のプログラムがなければ、とばす。しくじっても、
  入れたものはそのまま。同じ名前を `/etc/pacman.d/hooks/` で `/dev/null` へのリンクにすると止まる。確かめかた: `test/apundo.py`
- `-Sy` や `-Syu` で取ってこられないデータベースがあれば、ほかのことはして、終わりの番号を 1 にする

## aios.db の署名

`ap` は、取ってきた `aios.db` を、そのとなりの `aios.db.sig` で確かめてから使う (user/src/lib/dbsig.rs)。db の中にパッケージ
ごとの sha256 があるので、db が正しければ、入るものはぜんぶ決まる。

- 署名は GnuPG の、離した署名 (Ed25519)。ai の鍵 (指紋は dbsig.rs の `KEYS`、公開鍵は bin/aios-db.gpg) のものだけを受ける
- どのリポジトリのものかも署名に入っている (notation `aios-db@syui.ai` が `aarch64/rust` など)。ほかのところの db は、正しい署名でも
  受けない
- いまあるものより古い署名の db は入れない (直した穴のある古いパッケージに、もどされないように)
- `/etc/aipkg.conf` の `SigKey = HEX` で、ほかの人の鍵 (ed25519 の公開鍵) にする。`SigLevel = Never` で見ない。`DbSha256` で中身を
  決めた db と、file:// だけのところは、署名を見ない
- つけるのは bin/gitea.sh repo (`bin/dbsig.sh sign DB ARCH/KIND KEY`)。db が前と同じなら、署名もそのまま。送る前に、置いてある
  パッケージが db の言うものとちょうど同じかを見て (`bin/dbsig.sh files DIR`)、ちがえば何も送らずに止まる。bin/mkrootfs.sh、
  bin/fetchpkg.sh、`ap image` も同じように確かめる
- たしかめ: `python3 test/dbsig.py` (ほかの鍵、ほかのところ、書きかえ、古いもの、署名なし)

## x86_64

**いつもは `sh bin/publish.sh` だけでよい** (クラウドからも)。CI が通ったコミットの base、aikernel、aiboot、aish-* を、ai/repo のものが古い
CPU の分だけ作って送る: aarch64 は aish-pkg で、x86_64 は `bin/mkpkg.sh` で作って `bin/gitea.sh pkg` で。`-n` なら、作るものを言うだけ。

ほかのものや、1 つだけのときは、手で:

```sh
CARCH=x86_64 bin/mkpkg.sh pkg/rust/aime                  # repo/x86_64/rust/ にできる
CARCH=x86_64 bin/gitea.sh pkg -n aime                    # 変わるものを見る (送らない)
CARCH=x86_64 bin/gitea.sh pkg aime                       # 送る。rust のほかは desktop/aikey のように
```

`gitea.sh pkg` は名ざしのものだけを入れかえるので、ほかのパッケージは手元になくてよい (一覧の aios.db だけを取り、署名を確かめ、書きかえて
署名しなおす)。ai/repo のもののほうが新しければ、送らずに止まる (0.0.1.rN.gHASH なら N で、ほかの版や同じ N なら作った時刻で)。
publish.sh も、CI を待ったり作ったりしているあいだに、ほかの箱がもっと新しいものを出していれば、それは送らない。鍵は、クラウドなら `bin/gitea.sh id` が決める ai の副鍵
(227C231D38916CED)。ap はこの鍵を主鍵と同じに信じる。前の rsa4096 の鍵は使わない (ap が信じない)。

`CARCH=x86_64 bin/gitea.sh repo` は、x86_64/ の rust、c、desktop、lang を手元の repo/x86_64 で**ぜんぶ**置きかえる (手元にないものは
消える)。パッケージを消すときのほかは要らない。使うなら先に `CARCH=x86_64 bin/fetchpkg.sh KIND --all` (KIND は rust c desktop lang) でそろえ、
`CARCH=x86_64 bin/mkrepo.sh` で aios.db を作る。

x86_64 でも作れるのは、PKGBUILD の arch にあるもの。土台 (base aikernel aiboot aiwm と、openssh curl-static less) は、aarch64 と同じ静的な
musl のもので、Arch Linux のものは 1 つもない。
lang は ailang (ai/lang) で書いたもので、/opt/lang/bin に置いて /usr/bin からリンクする (PATH には足さない)。ツールは、ai/lang の
`tool/prove.sh verdict NAME` が作った実行ファイルのフォルダを `PROVED=` で渡して包む (PKGBUILD のハッシュと合わなければ止まる)。
AVX2 のある CPU (x86-64-v3) が要り、ないと Illegal instruction で止まる。
重いもの (pkg/ci.json の arch に x86_64 があるもの: uv、ffmpeg) は CI (.github/workflows/pkg.yml) が ubuntu-24.04 で作ってリリース
pkg-NAME-x86_64 に置き、`CARCH=x86_64 bin/cipkg.sh NAME` で取ってくる (SHA256SUMS をたしかめて repo/x86_64/KIND に)。
たしかめは、rootfs を作って QEMU で起こし、ssh で入って道具を 1 つずつ動かす:

```sh
CARCH=x86_64 bin/mkrootfs.sh aikernel aiboot aiwm openssh curl-static less
AIOS_KERNEL=ELF python3 test/x86-base.py
```

aarch64 とちがうところ:

- **共有ライブラリのもの (NVIDIA のライブラリとゲーム) は、Arch Linux の glibc のパッケージ。** `nvidia` か `airse` を入れると来る。
  置き場は日付で止めた Arch Linux Archive で、`/etc/aipkg.conf` (pkg/rust/base/aipkg-x86_64.conf) の [core] と [extra] に、db の
  sha256 (`DbSha256`) といっしょに書いてある。db の中にパッケージごとの sha256 があるので、入るものはぜんぶ決まり、ap は署名を
  見なくてよい (取るものの一覧と大きさは doc/arch-packages.md)。パッケージは、近くて速い Arch のミラー (`PkgServer`) に先に聞いて、
  もうなければ日付の置き場から取る (どちらから来ても、中身は sha256 で確かめる)。新しくするときは、日付と 2 つの sha256 を書きかえた base を出す (nvidia-utils の版が変わるなら、下のものも)
- 同じ名前のものは先に書いた置き場が勝つ。sed、gawk、openssh のようなコマンドは aios のものでよいが、Arch のものが共有
  ライブラリを使うもの (curl、ncurses、zlib、xz、bzip2、zstd) まで隠すと、NVIDIA のほうが動かない。なので、それと mbedtls、
  openssl、libevent、fuse3 は x86_64 では `NAME-static` という名前にして、両方入れられるようにしてある (PKGBUILD の 1 行。c_deps と
  mkrootfs.sh と fetchpkg.sh は元の名前でも探す)。依存に書くときは `NAME-static` (Arch の共有ライブラリのほうが来ないように)
- x86_64 には musl のパッケージがない (共有ライブラリのものは glibc)。なので作るのは静的なものだけ: meson_cross と cmake_cross も
  musl を広げない (fuse3 は静的な libfuse3.a と fusermount3)。mesa、gtk3、vlc、postgresql のような共有ライブラリのものは作らず、
  Arch のものを使う。Arch の `ffmpeg` は zeromq の先で util-linux と shadow を連れてきて、base とぶつかるので、それを使うものだけは、
  glibc で作る (Arch の gcc や clang を入れた部屋で `CARCH=x86_64 bin/mkpkg.sh pkg/c/NAME`):
- **ffmpeg-libs** (x86_64 だけ): libav* の共有ライブラリ。so の名前と版は Arch の ffmpeg と同じで、かわりになる (provides)
- **kmod** (x86_64 だけ): libkmod の共有ライブラリだけ。Arch の qemu と pciutils (lspci) がリンクする。Arch の kmod は、コマンドが base と
  同じ名前のファイルなので入らない。Zig で作るので、部屋はいらない
- **firefox**: Arch の gtk3 と alsa-lib だけを使う。
  Arch の clang、rust、gtk3 を入れた部屋で `CARCH=x86_64 FIREFOX_JOBS=N bin/mkpkg.sh pkg/c/firefox` (10 個で 42 分)。
  H.264 と AAC は `ap -S ffmpeg-libs` で (VP9、AV1、Opus、MP3 は、なくても)
- **blender**: Wayland だけ。絵は Vulkan と OpenGL、Cycles は CPU (Embree)。Arch のものは 245 個 (4.6 GB) を連れてくるので、USD、
  OSL、Intel と AMD の計算のライブラリは使わない (入れるものと入れないものは PKGBUILD の頭に)。作る部屋は `aibox new --uname linux NAME` で、
  `/etc/aipkg.conf` の NoExtract から usr/include と usr/lib の行を外し (外さないと、ヘッダーも libgcc.a もない)、PKGBUILD の depends と
  makedepends、`acl` を入れ、Arch の libarchive から `usr/lib/libarchive.so*` だけを広げる (Arch の cmake が使う。aios の libarchive は静的)
- **Rust** (`ap -S cargo base-devel`): aarch64 と同じ公式の musl のもの (rustc cargo rustfmt clippy、カーネルと UEFI の rust-std、
  rust-src) を /opt/rust に入れ、/usr/bin にリンクする。動かすのは Arch の `musl` のローダーと、`libunwind-musl` (zig で作った
  musl 用の libgcc_s.so.1。Arch の `libunwind` は、gstreamer などが使う別のもの)。/usr/lib の libgcc_s.so.1 は glibc のものなので、`/etc/ld-musl-x86_64.path` で、musl のローダーは /opt/c/lib だけを
  探す。できるものは静的で、環境変数はいらない (`rustc a.rs`、`cargo build`)。版を上げたら `sh pkg/c/cargo/update.sh`
  (cargo.install の版と、両方の CPU の部品の sha256。前は PKGBUILD だけ上がって、入るのは古い Rust だった。いまは、ちがえば作れない)
- **C のソース** (`ap -S base-devel`): zig の cc と ld に、Arch の binutils。`aibox new --uname linux NAME` の部屋なら、ふつうの
  `./configure && make` がそのまま通る (hello、jq、xz で見た)。できるものは静的で、共有ライブラリにつなぐときだけ動的 (musl)
- **Claude Code** (`ap -S claude`): Arch の nodejs と npm (glibc) で、glibc のものを /usr/local に入れる。公式の Node の musl のものは、
  x64 では libstdc++.so.6 (musl) も要るので使わない
- 公式のバイナリを取ってくるもの (zig go protobuf gitea) は CPU で source がちがう。x86_64 の sha256 は `_sha256_x86_64`
  (zig は pkg/c/zig.sh の zig_sha256) で、pkg_edit は aarch64 のものしか書きかえないので、版を上げたら書きかえる
- 入れるものが、入っているものの名前を provides に持ち、conflicts にも書いていれば、`ap` は「かわりをするもの」と見て置きかえる
  (mesa → nvidia。pacman なら、外すか聞くところ)。それに依存しているものが足りなくなるなら (版つきの依存や .so)、入れる前に
  止めて言う。ほかの人も置きかえてしまう `replaces` とちがい、自分で入れる人だけ
- git も aarch64 と同じ静的なもの (`ap -S git`)。Arch の git は shadow をつれてきて、base と同じ名前のファイルがあるので入らない。
  clone と push は https (curl と mbedTLS) と ssh で
- Arch の filesystem、sh のかわりは base (provides)。kmod のかわりは、コマンドが base、ライブラリが上の kmod。Arch の util-linux、
  shadow は、base と同じ名前のファイルがあるので入らない。bash と iproute2 (ss) は aarch64 と同じ静的なもの (前は base が bash を
  provides していたので、bash に依存する mcpfs を入れても /bin/bash がなかった)
- `NoExtract` (man、ヘッダー、翻訳、NVIDIA の Wine と Xorg のもの) は pacman.conf と同じ。広げないので場所をとらない
- `nvidia`: ライブラリと GPU のファームウェアは Arch の nvidia-utils にある。aikernel の中の RM とまったく同じ版でないと
  動かないので、aikernel が `nvidia-rm=版` を持ち、nvidia がそれと `nvidia-utils=版` に依存する (合わなければ ap が知らせる)。
  Arch の mesa のかわりに、小さな libgbm.so.1 だけを持つ (doc/arch-packages.md)。
  版を上げるのは、kernel/nvidia/build.sh、aikernel、nvidia、aipkg-x86_64.conf の日付を、いっしょに
- `cef-shim`: airse の web の画面 (CEF) がリンクするだけで使わない 18 のライブラリ (glib2、nss、dbus など) のかわり。CEF の版が
  変わったら `test/cef-shim.py list` で一覧 (names) を作りなおす。知らない関数が呼ばれたら stderr に名前が出る

```sh
sudo ap -Syu aiwm nvidia     # 入れたら起こしなおす (GPU はカーネルが起動のときに起こす)
```

## ほかのものが前提にするライブラリと道具

どれも pkg/c にあり、aios の VM で動く。

- openssl (OpenSSL 4.1.1): -fPIC の静的な libssl.a と libcrypto.a、ヘッダー、pkg-config、静的な openssl を /opt/c に
  (OPENSSLDIR は /etc/ssl。TLS 1.3 の X25519MLKEM768)。Rust の openssl-sys (reqwest の既定) は builder で
  `ap -Sy cargo base-devel openssl` と `. /etc/profile.d/cargo.sh && OPENSSL_STATIC=1 cargo build` で中に入れる
  (OPENSSL_STATIC がないと libssl.so を探して止まる)。できたものは aios-cc で動く (doc/image.md の
  「ai の chat と courier (docker/ai)」)
- go (Go 1.27.4): 公式の linux-arm64 (静的) を /opt/c/go に。GOTOOLCHAIN=local。CGO_ENABLED=0 で作る
- protobuf (protoc 36.2): 公式の linux-aarch_64 の protoc (glibc を静的につないだもの。`_uname=linux`) とよく使う .proto
  を /opt/c に。ai/courier の prost-build が使う
- redis (Redis 8.12.1): Zig で静的に (MALLOC=libc、TLS は OpenSSL、モジュールなし)。ai/at は使っていない (bsky が
  depends_on するだけ) が、使えるように。起きるときに子の /proc/self/smaps を見る (smaps は doc/syscall.md)
- postgresql (PostgreSQL 19.0): 拡張を dlopen で読むので musl に動的に (zlib、zstd、OpenSSL。contrib も: bsky が pg_trgm を
  使う)。bison、flex、zic は作るマシンのもの。--export-dynamic は configure がクロスで落とすので make に LDFLAGS_EX_BE で
  わたす (なければ initdb が dict_snowball.so で palloc0: symbol not found)。使うカーネルのもの: signalfd (ラッチが
  SIGURG を待つ) と System V の共有メモリ (doc/syscall.md)
- gcc-libs (GCC 16.2.0): musl 用の libstdc++.so.6 だけ (GCC のクロスで libgcc と libstdc++-v3 まで。Alpine と同じく symvers
  なし)。libgcc_s.so.1 は libunwind (LLVM) のもの。npm の linuxmusl 用の C++ のモジュール (better-sqlite3、sharp) と musl の
  g++ の C++ (例外、スレッド、thread_local、random_device) が動く
