# aish のプラグイン

aish の本体は、POSIX のシェルと行の編集の土台と履歴だけ。補完、グレーの候補、キーに結ぶ機能、プロンプトなどは
**プラグイン**が出す。プラグインは aish とは別のプログラムで、aish はそれを起こして標準入力と標準出力を
パイプでつなぎっぱなしにし、**1 行 1 つの JSON** で話す。

```sh
plugin aish-complete          # 読む (~/.aishrc か ~/.config/ai.syui.os/sh/config に書く)。$AISH_PLUGIN_PATH (なければ
                              # ~/.local/lib/aish/plugins:/usr/lib/aish/plugins) と PATH から探す
plugin                        # つないでいるものの一覧
bindkey C-g pick:dir          # キーとプラグインの機能を結ぶ (PLUGIN:WIDGET)
bindkey -r C-g                # 外す
bindkey                       # 一覧
```

base に入っているのは、打つための基本のものだけ。ほかは組ごとのパッケージで、入れるだけで使える (`sudo ap -S aish-code`)。
パッケージはプラグインを `/usr/lib/aish/plugins` に、それを読む行を `/etc/aishrc.d/名前.rc` に置き、`/etc/aishrc` がそこを読む。
対話の aish は次に起きたときから、動いている `aish --mcp` は次に呼ばれたときから使う。

| パッケージ | プラグイン | 何のため |
|---|---|---|
| `base` | complete suggest highlight time near pick powerline | 打つ |
| `aish-code` | edit map fix git wait fetch | コードを読んで、直して、ビルドして、送る (claude のパッケージがつれてくる) |
| `aish-vim` | vim | 画面の vim を AI が使う。直すところを、声とわくで話しながら見せる |
| `aish-term` | term | 画面の aiterm を AI が使う |
| `aish-desk` | desk | 画面の窓とマウスとキーを AI が使う |
| `aish-voice` | voice | 声で話す |
| `aish-notify` | notify | 画面の右上に知らせを出す |
| `aish-video` | video | 画面の録画に章をはさむ、切りぬく (x86_64) |
| `aish-sys` | sys pkg | aios の様子と、パッケージの手入れ |
| `aish-ai` | claude local | コマンドでない行を AI に渡す |

新しい組を作るときは `pkg/rust/aish-plugin.sh` を読む PKGBUILD に `_plugins=(...)` を書き、`名前.rc` を置く。

| プラグイン | パッケージ | すること |
|---|---|---|
| `aish-complete` | base | Tab の補完 (コマンド、ファイル、`$変数`) |
| `aish-suggest` | base | 打っている行に続く履歴をグレーで出す。x86_64 で AVX2 があれば、ailang で書いて証明した同じものを `ap -S aish-suggest` で入れて、それに替えられる (次に起きた aish から) |
| `aish-highlight` | base | 打っている行の色 (zsh-syntax-highlighting の既定の色): あるコマンド (組み込み、alias、関数、PATH) は緑、ないものは太い赤、sudo などの前置きは緑の下線、予約語と文字列は黄、`"..."` の中の `$変数` はシアン、あるファイルは下線、`* ?` は青、コメントは灰 |
| `aish-time` | base | 長くかかったコマンドの時間と、しくじったときの終了コードを、終わったあとに 1 行で (`-- 12.3s, exit 1`。zsh の REPORTTIME)。`plugin aish-time 秒` で時間を出すしきい値 (既定 3 秒) |
| `aish-near` | base | 見つからないコマンドが打ちまちがいなら、PATH の中のいちばん近い名前を 1 行で出す (`gti status` に `-- git?`)。出すだけで、動かさない。そのあとは、いつもどおり aish-claude と aish-local へ。近さは、あわせ語の文 (ai/lang の awase) で決める。`AISH_NEAR=0` で止める |
| `aish-pick` | base | C-r 履歴 / C-f ファイル / C-g rg で探して開く / C-o よく使うパス / C-j 最近のディレクトリ / C-k `cd ..` / C-p C-p コピー。ツール `history` `dirs` `paths` |
| `aish-edit` | aish-code | `aish --mcp` の `run` が変えたファイルを見て、`undo` で戻せるようにする (下の「run が変えたファイル」)。ほかはツールだけ: `read` (`paths: ["a.rs", "b.rs:10-40"]` でいくつもまとめて。ディレクトリなら中の名前の一覧) `edit` (ぴったり置きかえ。長いところは、`old` に頭と終わりの行だけ書いて、あいだは `...` だけの行に (`new` にも同じ行があれば、あいだはもとのまま)。字下げがどの行も同じだけずれているなら、`new` もそれだけずらす。どちらも `note` に。なければ、いちばん似たところの行を番号つきで。`edits` でいくつも、ぜんぶかなにもしないか。`edits` の中の `path` でいくつものファイルを 1 回で、`undo` 1 回でみな戻る。答えに変えた行とまわり 2 行を番号つきで) `write` `grep` (ripgrep があればそれで。よく使うファイルが先で、見つけた行に番号 `n`。文字として何もなく、`a|b` や `\.` `\(` のような正規表現の形なら、正規表現として探しなおして `as_regex` に書く) `hit` (n 番のまわり) `each` (見つけた行だけ置きかえる) `sed` (`each` と `sed` は `subs` で何組も。`grep` `sed` `each` は `word: true` で単語ぴったり) `lines` (行の番号で) `undo`。`aish --mcp` で読む |
| `aish-map` | aish-code | 探さなくていいように: ツール `where` (名前から定義の場所。ぴったり → 前が同じ → 含む、よく使うファイルが先。`body: true` でいちばん上の定義の中身も) `outline` (ファイルの中の定義)。M-. で選んで `$EDITOR +行 ファイル`。rg が要る |
| `aish-fix` | aish-code | vim の quickfix: ツール `build` (うしろでビルドして、エラーを番号 `n` つきで `n path:line: error[E..]: ...`。cargo には `--message-format=json` を足して rustc の診断をそのまま読み (`cargo test` / `run` / `bench` は、`.cargo/config.toml` の `[build] target` がこのマシンで動かせない CPU で runner もなければ、このマシンの `--target` も足す。aish のワークスペースは aios の aarch64 musl が既定なので、x86_64 で test すると exec format error になっていた)、cc や zig は `path:line:col: error:` の行を拾う。`cargo test` で落ちたテストも `test failed: NAME: assert の説明` の 1 行に (場所は panicked at から。fix の全文のスタックトレースは自分のコードの段だけ)、まとめの `test result:` は `tests` に。`wait_ms` を過ぎたら `running`) `errors` (待って同じ形で。`kill` で止める) `fix` (n 番の全文とまわりのソース。rustc の直し方があれば `suggestions` に番号 k つきで出し、`apply: k` でファイルにあてる。穴あき (HasPlaceholders) のものと、ビルドのあとで変えたファイルにはあてない。`all: true` ならすべての診断の確かな (MachineApplicable) 直し方をまとめて。cargo clippy --fix のように)。M-e でビルドして選んで `$EDITOR +行 ファイル` |
| `aish-voice` | aish-voice | ツールだけ: `voice` (`text` を声にして、この機械のスピーカーから。頼んだ順に 1 つずつ鳴る。`wait` で鳴り終わるまで待つ、`stop` でとめる、`volume`、`caption` で画面に字幕も)。鳴らすのと、声の元を選ぶのは aivoice (doc/hw.md の「声」) |
| `aish-notify` | aish-notify | ツールだけ: `notify` (`text` を画面の右上のカードに。`by` が atproto の handle ならアバターも、`id` で同じ場所に上書き、`keep` で時間では消さない、`live` で録画中・配信中にも、`kind` (ok error warn busy) でアイコンと色、`progress` で進みぐあいの棒、`clear` で消す (`all` でみな)、`list` でさいごの知らせ、`size` でカードの大きさ、`follow` でその人たちの投稿を出しつづけ、`wait_ms` で次の知らせ (コメントなど) を待つ。カードに出なければ `shown: false` と `why`)。出すのは ainotify (doc/hw.md の「知らせ」)。`voice` と `desk` とこれは、部屋を選んでいても外のプラグインで動く (声と知らせは外の机に出る) |
| `aish-video` | aish-video | ツールだけ: `video` (画面の録画を、あとで編集しやすく残す。何も渡さなければ、いまのようす。`record: true` ではじめ (`seconds` で自分で終わる。既定 600)、`stop: true` でとめる。とめるのは、ここではじめたものだけ。`chapter` でいまのところから章、`last` (さいごの何秒) か `from` と `to` で切りぬき、`look: true` で 1 コマの絵 (`at` でその時刻)、`file` でどの動画か)。配信をはじめる・とめるのは、いつも人。するのは aivideo (doc/hw.md の「録画と配信」) |
| `aish-desk` | aish-desk | ツールだけ: `desk` (画面を見て、窓とマウスとキーボードを使う。何も渡さなければ窓の一覧。`do` は sway の書き方の操作 (`exec firefox`、`move container to workspace number 2`)、`win` はどの窓か (id か、app か題の一部)、`move` `click` `drag` `scroll` はマウス、`text` `keys` は作業中の窓に、`say` は画面の下のことば (`voice: true` なら声でも。言った字から色がつく)、`mark` は「ここ」と見せる光るわく、`shot` は画面の絵。`read` は画面の字を絵なしで読む (窓ごとに `[x, y, 幅, 高さ, 字]` と、端末の字)。`find` は見えている字で場所を言い、そこをかこむ (`find: "fn main() {"`。`click: []` なら押す。窓の字、バーのアイコンの名前 (`find: "aivol"`)、端末 (aiterm) の字。端末なら何行でもよく、字下げと vim の行番号のちがいは気にしない)。`until` はその字が出るまで待つ。`peek` は変わったところだけの小さな絵。1 度に、この順で)。使ったあとは、画面が静かになるのを待って、変わったところ `changed` (空なら効いていない)、出た字 `new_words` と消えた字 `gone_words`、新しい窓 `new_windows` と閉じた窓 `closed_windows`、固まっている窓 `not_answering` が答えに入るので、絵を撮らなくても効いたかがわかる。場所はみな、さいごに見せた絵 (peek のほか) の画素で言い、答えもそれで来る。字が読めるのは、描いた字を aiwm に伝える窓だけで、ほかの窓は `silent` に出る (絵で見る)。絵は MCP の image として渡るので、AI がそのまま見られる。ポインタはすべって動き、字は 1 字ずつ入る (配信で、何をしているか分かるように)。人がマウスかキーボードを使ったら、そこで止まる。使うのは aiwm の口 (doc/hw.md の「画面を外から使う」) |
| `aish-sys` | aish-sys | aios の様子: ツール `health` (いまの見たて: `aios health --json`。1 つずつ ok / info / warn / crit と、次に使う道具) `net` (つながるか、だめならどこで止まっているか: `aios net --json`) `events` (いつ、何が起きたか: `aios log`。`why` でサービスのしくじりのわけ: `aios why`) `sys` (まとめ) `procs` (CPU / メモリの順) `kmsg` (カーネルのメッセージ、/proc/kmsg) `log` (サービスのログ) `bkl` (コマンドを動かして大きなロックを測る) `strace` (コマンドを動かしてシステムコールを kmsg から) `threads` (/proc/ai/threads: 眠っているスレッドが何をどれだけ待っているか) `hang` (プロセスがなぜ止まっているかの見立て。pid も name もなければ、みなからあやしいものを探す) `stack` (呼び出しの並び。.eh_frame でたどり、名前のないところは近くの文字列) `watch` (aiwatch が見つけたもの: 起こしが消えた、起こしすぎ、大きなロックの混雑) `fw` (ファイアウォール: /proc/ai/fw の基の鎖と決まりごとの当たった数と式 (nft --debug=netlink の形)、落としたもの (どのパケットをどのフックのどの決まりが)、conntrack。`trace` でパケットを流さずにいまの決まりの道を試す (`in eth0 tcp 10.0.2.2:40000 10.0.2.15:22 syn`)、`nft: true` で nft -a list ruleset も)。M-s でまとめを出す |
| `aish-pkg` | aish-sys | パッケージを最新に: ツール `pkg_check` `pkg_edit` `pkg_build` `pkg_fetch` `pkg_test` `pkg_scan` `pkg_rebuild` `pkg_update` `pkg_deps` `pkg_push` `pkg_info` (パッケージの身の上: source、作り方、作った記録、ai/repo の版を 1 つの JSON に) `pkg_image` (docker/ などの `ghcr.io/…:TAG@sha256:…` を ghcr.io のいちばん新しいタグと digest とくらべ、`update` で書きかえる)、M-p で check、`aish-pkg` のコマンドでも。くわしくは doc/pkg.md |
| `aish-claude` | aish-ai | 見つからなかったコマンドの行を `claude -p` に渡し、答えを端末に出す (claude があれば。人が打つときだけ。`AISH_CLAUDE=0` で止める。`AISH_AI=local` なら aish-local にゆずる)。aios の Claude Code は `/etc/claude-code/managed-mcp.json` で `aish --mcp` を使う |
| `aish-local` | aish-ai | aish-claude のうしろで、claude が答えなかったとき (ない、`AISH_CLAUDE=0`、`AISH_AI=local`) に、見つからなかったコマンドの行を llama-server (このマシンの AI。`AISH_LOCAL_URL`、既定 `http://127.0.0.1:8080`) の `/v1/chat/completions` に渡し、答えを届いたところから端末に出す (Ctrl-C で止まる)。答えるだけでコマンドは動かさない。15 分以内の 4 つまでのやりとりを `~/.cache/ai.syui.os/sh/local.json` に残して続けて話す。動いていなければふつうの command not found (`/var/lib/ai/model.gguf` があれば起こし方を 1 度だけ)。前置きは `AISH_LOCAL_SYSTEM` (空なら前置きなし)、`AISH_LOCAL=0` で止める。`aios mcp` が `~/mcp` をマウントしていれば、そのツール (`AISH_LOCAL_TOOLS`: `~/mcp` からのパス。既定はアイの記憶を読むだけの aigpt の `read_core`・`read_identity`・`read_memory`) を OpenAI の tools で渡し、モデルが呼べば動かして答えを返す (4 回まで) |
| `aish-wait` | aish-code | ツールだけ: `wait` (プロセスが終わる、ファイルに文字が出る、ポートが開く、まで)。`aish --mcp` で読む |
| `aish-fetch` | aish-code | ツールだけ: `fetch` (url か file を curl で。JSON なら `path` (`.a.b[0].c`、`.items[].name`、`.a[-1]`) で取り出し、`fields` (`["name","head.msg"]`) で配列の 1 つずつを `name=x  head.msg=y` の 1 行に。`method` `body` `headers` も)。`curl \| python3 -c json` のかわり。`aish --mcp` で読む |
| `aish-git` | aish-code | ツールだけ: `git` (ブランチと HEAD、変えたファイル、remote と `git config aish.mirror` のミラーごとの進み・おくれ (`ls-remote` なので fetch しない)、push していないコミットの署名 (`gpg` / `ssh` / `none` と鍵) とコミットした人。設定 (`user.email`、`user.signingkey`、`gpg.format`) とちがう署名や人、remote のほうが進んでいるものは `problems` に。push の前に) `ci` (push したコミットの GitHub Actions の run を終わるまで待つ。結果とかかった時間、落ちたものはどの job のどの step か。1 回に 50 秒までで、まだなら `running: true`。API は 15 秒に 1 度。`workflow: "unix"` でその run だけを待つ) `ship` (たしかめ → push (いまのブランチと `git config aish.ship.push` の refspec) → `aish.ship.after` のコマンド (ミラーなど) → 最後の release から `aish.ship.paths` の下が変わっていれば `aish.ship.publish` をうしろで (状態は ~/.cache/ai.syui.os/sh/ship/。aish が入れかわっても続きを見る)、でなければ CI を待つ。`check: true` で送らずにたしかめだけ。publish の元に変えたままのファイルがあれば送らない。publish が CI を待っているあいだは、いまの step と前に通った run のその長さ (bin/publish.sh が 1 分に 1 度書く) を見せ、ずっと長ければ止まっているかもと知らせる。もう送ってある (origin が HEAD で、publish するものもない) なら送りなおさず、CI の様子を 1 度見せて終わる) `review` (変えたところを、まっさらな目の Claude に見てもらう。下の「変えたところを見てもらう」)。`aish --mcp` で読む |
| `aish-vim` | aish-vim | ツールだけ: `vim` (画面で動いている vim を使う。`file` を開く (vim がなければ、窓 `vim` を開いて起こす: `opened`)、`old` をぴったり `new` に (`...` の行と字下げのちがいは、`edit` と同じ: `shell/plugin/src/fit.rs`。`pace: 10` なら 1 文字 10 ms で打って見せる。`keys` も、`pace` があれば 1 つずつ)、`edits` でいくつも (`file` `old` `new`。いくつものファイルを 1 回で、ぜんぶかなにもしないか。答えは変えたところの行だけ)、`run` で保存してコマンドを動かし、エラーを quickfix に。保存すると (`ex: "w"`、人の `:w` でも)、うしろで確かめて `check` (`ok`、`2 errors`、まだなら `running`) と `errors` (場所と、rustc の絵)、画面ではその行に赤い字で (Rust は `cargo check`、C は `cc -fsyntax-only -Wall` と上のディレクトリの `compile_flags.txt`、go は `go vet`、py と sh は書き方だけ。`let g:aish_vim_check = 'make check'` ならそのコマンドで、`0` ならしない)、`ex` コマンド (出たものは `out`)、`keys` (`<Esc>` `:!awk -f %<CR>`)。見ている人には、直した行が少しのあいだ光り、右上のすみに「書いている」「確かめている」「まちがい: 2」と出る。人がビジュアルモードで選んだところは、つぎの答えの `selected` に (選んで「ここを見て」と言える)。`room` で aibox の部屋の中の vim (なければ、ツール `room` で言った部屋か、`aibox use` で選んだ部屋)。答えはいつも、ファイル、モード、カーソル、見えている行 (待つだけのときと、`ex` が何か出したときは、行はなし。いるなら `lines`)。1 回ごとに `u` で戻せる。外で変わったファイルは読みなおし、書きかけとぶつかるときだけ知らせる)、`demo` (実演: 下の「見せながら直す」)。パッケージが、名前なしで起きた vim にも名前をつけるので、どの vim にも届く (`shell/vim/plugin/aish.vim`。ほかの関数は `shell/vim/src/aish.vim` にあって、呼ぶたびに送る) |
| `aish-term` | aish-term | ツールだけ: `term` (画面に開いている aiterm の窓を使う。`open: "名前"` で開く (`size: "120x36"`、`room: "部屋"` なら aibox のその部屋の中で)、`cmd` でコマンドを打って (`window` を言わなければ、その部屋のプロンプトの出ている窓で。なければ窓 `run` を開く。vim の出ている窓には打たない)、終わるまで待ち、その出力と終了コードだけを受けとる (`{status, ms, out}`。`timeout_ms` を過ぎたら `running: true` で、また `timeout_ms` だけで呼べば続きを待つ。全画面のプログラムなら画面)、`keys` (`ls<CR>` `<C-c>` `<Up>`。`pace: 30` なら 1 文字 30 ms で)、`wait` の字が新しく出るまで待つ (打った行そのものには当たらない。コマンドがしくじって終われば、待たずに `status` を)、`window` は 1 度言えば、つぎからなくてもよい、`back` で画面の前の行も。keys の答えは、いまの画面の字、`font: 28` で字の大きさを画素で、0 で元に。配信で小さく見えるときに)。`cmd` は、シェルがコマンドの前後に出す印 (OSC 133。doc/hw.md) を見るので、プロンプトの形によらない。aiterm の入口 (`$XDG_RUNTIME_DIR/aiterm.名前`) と話すので、前に出ていない窓にも届く。砂場 (aibox) の中からは断られるので、`aish --mcp` を外で動かす (`ssh HOST aish --mcp` など) |
| `aish-vm` | (開発のマシン) | ツールだけ。aios を作るマシン (Linux) で、QEMU の VM を相手にする (`bin/aish-mcp.sh` の aish が読む): `vm` (start: カーネルを選んで起こす。パス / `.` で作業中のソースから / git のコミット。stop status run (`bg: true` で中でうしろで動かしてすぐ答え、`job` (`id`、`wait_ms`、`kill`) で様子と、前に見せたところから先の出力。50 秒より長い ap -S firefox なども。中では /tmp/.vmjob/ID.sh をサブシェルで . で読み、出力・終わりの番号・pid をとっておく。止めるときはグループごと) put get (中のファイルを外へ: gzip と base64 を 1 行にしてシリアルで。sha256 を確かめる。中で撮った png を Read で見るなど) shot keys (`@alt-b` などと文字) log (grep) mon。`test/vm.py` を呼ぶ。中のカーネルが panic していれば、run と job の時間切れと status の答えに `panic` (わけと、関数の名前にした backtrace)) `try` (C / C++ を `zig cc` で aarch64 の静的なプログラムにして、VM の中で動かして出力と終了コード) `ab` (2 つのカーネルで同じコマンドを n 回ずつ: 時間のまんなか・範囲と大きなロックの割合、範囲が重ならなければ clear) `bisect` (good と bad のあいだを git bisect: コミットごとにカーネルを作って VM で test。0 good、125 skip、ほか bad) `box` (カーネルの砂場: kernel.json の off のあるもの (extra、quirk と core の ns・vdso) を起動の引数 `aios.off=` で切って起こし、test (既定は CI と同じ vm-check と vm-ctests) を動かして、何も切らないときと FAIL の行をくらべる。`each` で 1 つずつ全部。`vm` の start にも `off`) `bench` (ファイルまわりの速さ: test/fsbench.c を n 回、op ごとの µs のまんなかと、prof をつけた 1 回の /proc/ai/prof の part ごとの割合。`against` で 2 つのカーネルをくらべる。答えは短く (op ごとの数 1 つ、ちがいがはっきりしたくらべだけ、CPU の時間の多い part と区間の上のほう)、`full: true` でみな。結果は build/aish-vm/bench/ にも) `ldiff` (出すだけのテスト test/NAME.c をいくつでも、手本の Linux と VM の aios で動かしてくらべる (test/ldiff.sh)。テストごとに same / differ (diff の頭) / error だけ。`linux_only` で Linux の出力だけ、`aios_only` で aios の出力だけ (aios だけのテスト。Linux が何も出さなかったものも aios の出力を)) `ctests` (カーネルの C のテスト test/vm-ctests.sh を名前を選んで VM で: 古い test/bin/NAME だけ作り、test/ を出している VM (なければ `kernel` か作業中のソースで起こす) で動かして、ok の数と FAIL したもの (終わりの番号と出力の終わり) だけ。時間切れなら `last_ok` と中のカーネルの panic)。ab・bisect・box の test はサブシェルで (exit で中のシェルごと終わらないように)。start・ab・bisect・box・bench・sysdiff・ldiff・ctests はうしろで動き、もういちど呼ぶと様子 (途中の行を短く: `statc: differ (15.3s)`、わかれば `progress`: ldiff は `2 of 5 (1 same, 1 differ)`、ctests は中でテストが終わるたびに `40 of 150 (1 failed)`) か結果 (pid は build/aish-vm/KEY.pid。aish が入れかわっても引きつぐ)。ab・bisect・box・bench は動いている VM を止めて `-snapshot` で起こしなおす。カーネルは `build/aish-vm/` に作ってとっておく |
| `aish-powerline` | base | powerline のプロンプト (`~/.config/ai.syui.os/sh/config` の `plugin aish-powerline` で読む。アイコンと区切りは aifont か Nerd Font の文字) |

## 変えたところを見てもらう (review)

書いた人は、自分の思いこみのままテストを書くので、ロックの順、眠っているあいだに変わるもの、しくじって帰る道のようなバグは、テストでは
見つかりにくい。`review` (aish-git。shell/git/src/review.rs) は、書いた人とは別の、まっさらな Claude に見てもらう。aios を作る AI が、
commit や push の前に自分で呼ぶ道具で、人も `tool review` で呼べる。

    review                              commit していない変更 (新しいファイルも)。なければ HEAD
    review commit=05cc7ef               その commit。A..B なら、そのあいだ
    review note="fork と同時のとき"      とくに見てほしいこと。paths で、差分をその下だけに
    review stop=true

1. 差分と、変更のあとのソースの写しを作る (リポジトリには何も書かない。写しに git の歴史はない)。
2. 見かた (流れ、ロック、害) ごとに `claude -p` を 1 つ、いっしょに動かす。写しを読むだけ (Read、Grep、Glob) で、書けない、動かせない、
   写しの外は読めない。
3. もう 1 つの `claude -p` が、候補を 1 つずつソースで確かめ、まちがいを落とし、同じものをまとめ、重さを決める。

答えは重いものから番号つきで、`1 [High] path:line: 題`、how (どうすると起きるか)、then (何が起きるか)、fix (直しかた)。落とした候補も、
わけを 1 行で。だれかがとちゅうでしくじったら、そう言う (`ok: false`。何も出なくても、バグがないとは言わない)。数分かかるので 1 回に
50 秒まで待ち、まだなら `running: true`。そのあいだに書きかえていてもよい (見るのは、はじめたときの写し)。同じ変更と同じ紙なら、2 度目は
とってある答え (30 日。~/.cache/ai.syui.os/sh/review/)。

差分とソースは、設定してある claude に送られ、その使用量がへる。1 回の上限は `usd` (API の値段で。`git config aish.review.usd`、既定 10)、
モデルは `model` (`aish.review.model`、既定は claude の既定)。

リポジトリの決まりは test/review/ の紙に (`git config aish.review.dir` で別のところに): `rules/*.md` (はじめの行の `paths:` か `symbols:` が当たる
ときだけ、みなが読む)、`look/*.md` (見かた。1 枚に 1 人。なければ、どのリポジトリにも使えるもの)、`judge.md` (確かめる人が読む)。aios の
ものと育てかたは test/review/about.md。
見かたを分けてから確かめるやりかたは、[sashiko](https://github.com/sashiko-dev/sashiko) (Linux のカーネルの、AI のコードレビュー) に学んだ。

## 書き方

Rust なら SDK (`plugin/`、クレート名 `aish-plugin`) を使うと、イベントに答える関数を 1 つ書くだけ:

```rust
use aish_plugin::{json, s, Spec};

fn main() {
    let spec = Spec { name: "hello", hooks: &["prompt"], keys: &[("C-x", "greet")], tools: &[] };
    aish_plugin::run(spec, |ev, v| match ev {
        "prompt" => json!({ "prompt": format!("{} > ", s(v, "pwd")) }),
        "key" => json!({ "insert": "hello" }),
        _ => json!({}),
    });
}
```

`shell/` に新しいクレートを足して `cargo build --release -p NAME` すると、
`target/aarch64-unknown-linux-musl/release/NAME` ができる。aios の `~/.local/lib/aish/plugins/` に置いて
`plugin NAME`。プラグインは JSON を流しこめば一人で試せる:

```sh
printf '%s\n' '{"ev":"hello","version":1}' '{"ev":"prompt","pwd":"/tmp"}' | aish-powerline
```

端末なしで呼べる機能 (ツール。`aish --mcp` で MCP のツールになる) は `tools` に。引数は `arg(名前, 型, 説明)` の
並びで書く (いるものは `.req()`)。型は `Str` `Int` `Num` `Bool` `Strs` (文字列の配列) `Ints` `Obj` (中を決めない
オブジェクト) `Objs(&[...])` (オブジェクトの配列。中の引数) `OneOf(&["a", "b"])`。hello で JSON Schema にして送る。
AI は説明を読んで引数を決めるので、どの引数にも説明を (test/aish-mcp.py が CI で見る)。呼ばれると ev が `tool`:

```rust
use aish_plugin::Ty::*;
use aish_plugin::{Arg, Spec, Tool, arg, error, json, s};

const GREET: &[Arg] = &[arg("who", Str, "だれに").req(), arg("times", Int, "何回 (既定 1)")];

fn main() {
    let spec = Spec { name: "hello", hooks: &[], keys: &[], tools: &[Tool { name: "greet", desc: "あいさつを返す。{text}", args: GREET, ro: true }] };
    aish_plugin::run(spec, |ev, v| match ev {
        "tool" if s(v, "name") == "greet" => json!({ "text": format!("hello, {}", s(&v["args"], "who")) }),
        "tool" => error("no such tool"),
        _ => json!({}),
    });
}
```

`ro` は、見るだけ (ファイルも aios の様子も変えない) で、すぐ答えるものに。MCP の `readOnlyHint` になり、Claude Code はそれを、
計画だけ立てるとき (plan mode) にも使い、いくつもいっしょに呼ぶ。aish は 1 つずつ答えるので、見るだけでも長く待つもの (`wait`、`ci`)
にはつけない (いっしょに呼ばれたものが、うしろで時間切れになる)。

ほかの言語でもよい (標準入力から 1 行読み、1 行の JSON を書いて flush するだけ)。

## 人はキーで、Claude は MCP で

プラグインの機能には顔が 2 つある。人は `keys` (端末で絞りこんで選ぶ)、Claude は `tools`
(端末なしで、JSON を渡して JSON が返る)。`aish --mcp` は aish を MCP のサーバーにして、
組み込みの `run` と、読んだプラグインの `tools` を MCP のツールとして見せる。

```sh
claude mcp add aish -- aish --mcp     # Claude Code から
```

このリポジトリの `.mcp.json` は `bin/aish-mcp.sh` を起こす: aios の中ならそこの aish を、開発の Linux なら
このリポジトリの aish とプラグインをそのマシン向けにビルドして (`shell/mcp.rc` を読む)。`aish --mcp RC...` で
設定を足せる。

ツールはシェルからも呼べる: `tool NAME KEY=VALUE...` (または `tool NAME '{JSON}'`。`tool` だけなら一覧)。
本文は標準出力、行の数などの残りは JSON の 1 行で標準エラーへ。パイプや `$(...)` の中でも動く
(そのときはプラグインを一度だけ別に起こす)。ビルドしなおしたあと、MCP の客がツールの新しい引数をまだ知らないときも
`run` から使える。

よその aios の aish につなぐこともできる (Mac から、画面のある aios を使うときなど)。`.env` に `AISH_HOST=HOST` (ssh の名前) と
書けば、Linux でないマシンの `bin/aish-mcp.sh` は `bin/aish-ssh.py HOST` を起こし、`ssh HOST aish --mcp` をそのまま通す。切れたら、
待っていた呼びだしにそう答えて (やりなおしはしない)、次の呼びだしでつなぎなおし、前にいた部屋とディレクトリに戻ってから動かす
(答えに `note`)。戻れないときと、`$` のあるもの (消えた変数を使うかもしれない: `rm -r "$d"/x`) は、動かさずにそう言う。
`AISH_HOST="HOST1 HOST2"` なら、前から順に、答えたほうに。HOST1 が落ちていて HOST2 につないだときは、はじめて使うときに、HOST1 を
もう 1 度だけためす。使いはじめたあとは、HOST1 が起きても移らない (Claude Code の `/mcp` でつなぎなおすと、またはじめから)。
前とちがうマシンになったら、つぎの呼びだしは動かさずに、どこになったかを答える。

- `room {name}` (aibox があるとき): これからのツールを、みなこの aibox の部屋の中で動かす。はじめに 1 度言えばよい (`outside` で外に
  戻る。名前がなければ、いまの部屋と部屋の一覧)。部屋の中にも aish を 1 つ起こして渡すので (`aibox shell NAME -- aish --mcp --json`)、
  cd も変数もジョブも部屋に残る。ツールは部屋に入っているもの (`not_there` に、ないもの)。部屋の中のときは、答えに `room`。
  `room` という引数を持つツール (vim、term: 画面の窓は部屋の外にしかない) は外の aish が動かし、そこで言った部屋に、ほかの
  ツールもついていく (user/src/bin/aish/room.rs)
- `run {cmd, bg: true}` はうしろで動かしてすぐ `{job, pid}` を答える (シェルを fork した子なので、`cd` などはその中だけ)。
  `job {id, wait_ms?, kill?}` で様子と出力 (`{done, status, out, err, ms}`。id がなければ一覧)。重いビルドのあいだも
  ほかのツールが使える。終わったら、job で読むまでどのツールの答えにも 1 度だけ `jobs_done` (`job 1 ended (status 0, 6m 45s): ...`)
  がつく (MCP の客は知らせでは起きないので、job を何度も呼ばなくても、ほかのことをしているあいだに気づける)。子はプロトコルとプラグインとの口を閉じる (持ったままだと、サーバーが終わってもつなぎ先は
  閉じたと気づかずに、どのツールも 60 秒待って時間切れになり、プラグインも残った)
- 答えの `content` の text は読みやすい形: `out` と `text` (read、hit) はエスケープせずにそのまま、`err` は `[err]` のあと、
  grep はファイルごとに、パスの行のあとに 1 行に 1 つ (`n line: text`)、read の `paths` と edit のいくつものファイル (`files`) は
  ファイルごとに、パスと残り (`{"lines":12}` や `{"error":...}`) の 1 行のあとに中身、ほかは終わりに 1 行の JSON (なにもなければ出さない)。`aish --mcp --json` なら、いままでどおり
  JSON の text と `structuredContent` (ほかのプログラムがつなぐとき。Claude Code は structuredContent があると
  そちらを見せるので、ふだんは付けない)
- 出力が長い (12000 バイトより) ときは、頭と終わりだけを行の切れ目で返し、まん中は `... (N lines, M bytes cut ...) ...` になる。
  答えの `out_id` を `out {id, grep?, regex?, from?, to?, err?}` に渡すと、もう一度動かさずに、切ったところを行の番号つきで
  探したり読んだりできる (メモリーに最近の 8 つだけ。ディスクには書かない)
- `run {cmd, timeout_ms?, stdin?}` → `{status, out, err, ms, pwd}`。いつも同じシェルで動くので、
  `cd` や変数、関数は次の `run` に残る。時間切れ (既定 50 秒。Claude Code はツールの答えを 60 秒しか待たないので、長いものは `bg` で) なら子と孫を止めて `status: 124, timeout: true`。
  `timeout_ms` も 50 秒より長くはできない (`AISH_MCP_MAX_MS` で変えられる。客があきらめたあとも run が続くと、あとの要求も
  みな待たされて時間切れになる)。`exit` と、スクリプトならシェルごと終わるまちがい (`${x:?}`、`set -u`、0 での割り算など) は、その `run` だけを終える。
  標準出力か標準エラーが 256 MiB (`AISH_MCP_MAX_KEEP` に MiB で) をこえたら止めて、`hint` で知らせる (出力はメモリーに置くので。
  `run` のあとに残った、うしろのものも)
- つながったときの instructions の終わりに、aios の中なら、いまの気になるところ (`aios health` の warn と crit。4 つまで) と、
  砂場 (aibox) の中なら書けるところを書く。AI が、何も呼ばないうちから知っているように。`aios health` が 2 秒で答えなければ書かない
- サーバーが終わるわけ (つなぎ先が閉じた、読めなかった) とパニックは `~/.cache/ai.syui.os/sh/mcp.log` に (パニックと読めなかったときは、
  もとの標準エラーにも。run のあいだは標準エラーが memfd なので、ふつうの知らせは見えない。release は panic = "abort")。
  UTF-8 でない行は parse error と答えて続ける
- aish かプラグインをビルドしなおすと、次にツールを使ったときに、aish が同じつながりのまま新しいビルドに入れかわる
  (自分を exec しなおし、`notifications/tools/list_changed` を送る。`/mcp` でつなぎなおさなくてよい)。いまのディレクトリは残り、
  シェルの変数は空に戻る (答えに `reloaded`)。ビルドの途中 (cargo が動いている)、うしろのジョブが動いているか、
  終わっても job で読んでいないときは待つ (入れかわるとその出力がなくなる)。設定にない、`run` の中の `plugin NAME` で読んだものも
  起こしなおす。`run` の中の `plugin NAME` でツールが変わったときも `notifications/tools/list_changed` を送る (すぐ使える)
- `check` はつながりの様子: aish の版と起きてからの時間、プラグインが生きているか (止まったわけ)、起きたあとに
  ビルドしなおしたもの (`/mcp` でつなぎなおすと新しくなる)。`AISH_SRC` (`bin/aish-mcp.sh` がリポジトリを入れる)
  があれば、ソースがバイナリより新しいもの (ビルドが要る) と、うしろで動いている cargo も。`problems` が空なら `ok`
- 設定は対話のときと同じ `/etc/aishrc` と `~/.config/ai.syui.os/sh/config` と `~/.aishrc`。`AISH_MCP=1` なので `[ -n "$AISH_MCP" ] && ...` で分けられる
- `paths` (aish-pick) は、コマンドの行とツールで使ったファイルとディレクトリを、使った回数 × 新しさ
  (zoxide と同じ) で並べる。覚えるのは `~/.cache/ai.syui.os/sh/paths` (1 行 1 つの JSON)
- ripgrep (`rg`) があれば、`grep` ツールは `rg --json` で探す (.gitignore を読み、`glob` `hidden` も使える。
  答えの `engine` が `rg`)。C-f は `rg --files`、C-g は打ちながら rg で探して `$EDITOR +行 ファイル` にする。
  SDK の `rg_json` / `rg_files` / `pick_live` でほかのプラグインからも使える
- 出力はメモリー (memfd) に受けて答えに入れるだけ、`aish-edit` の取り消しの写しもメモリーだけ。
  ディスクには何も残らないので、リポジトリやイメージにまざらない (`bin/mkdisk.sh` も、ホームの
  `.cache` と履歴、aipkg のキャッシュをイメージに入れない)

### run が変えたファイル (changed と undo)

`run` が git のリポジトリの中のファイルを変えると、答えに `changed` (`["M src/a.rs", "A new.txt", "D old.txt"]`: 変えた、作った、
消した。20 まで) と、コミットが動いていれば `head` (`前..後`) がつく。`undo` は、edit などと同じ順の中で、その run の前に戻す:
`git checkout -- .` や `git clean -f`、`rm` で、コミットしていない変更を消してしまったときも。shell/edit/src/ran.rs。

- run の前と後の `git status` をくらべる。前に出ていたもの (コミットしていないもの) は、中身をメモリーに写しておく。出ていなかった
  ものはコミットと同じなので、写さずに `git restore --worktree` で戻す。index とコミットは、変えも戻しもしない
- 見るのは、いまのディレクトリ (行が `cd DIR && ...` で始まれば DIR) のリポジトリだけ。見ないもの: `.gitignore` のもの、リポジトリの
  外、`bg` で動かしたもの (run のあいだに動いていれば、まざって見えるので `note` に書く)。4 MiB より大きい、コミットしていない
  ファイルは、出すだけで戻せない (そう書く)
- undo が残すもの (答えの `left` に、わけと): run のあとでまた変わったもの (`undo` に `path` を言えば戻す)、run が作ったのでは
  ないもの (外から mv した、`.gitignore` から外した。消すと、なくなるので)。作ったかどうかは、作られた時刻 (statx の btime) で見る
- かかる時間は `git status` 2 回ぶん。0.4 秒より遅いのが 2 度つづくか、コミットしていないファイルが 4000 より多いリポジトリでは
  見るのをやめて、そのとき 1 度だけ `note` に書く。`AISH_CHANGED=0` で止める (プラグインを読む行の前に export)

### 見せながら直す (demo)

配信などで、AI が vim で直していくところを、話しながら 1 つずつ見せる (`shell/vim/src/demo.rs`)。ふつうに直すだけなら `vim`。

```json
{"steps": [
  {"chapter": "あいさつを読む", "say": "ここが、あいさつをするところなの", "find": "for name in names {\nprintln!(\"こんにちは、{name}！\");"},
  {"chapter": "なかまをふやす", "say": "なかまを、もうひとりふやすよ", "old": "\"ドライ\"]", "new": "\"ドライ\", \"みんな\"]"},
  {"say": "うごかしてみるね", "run": "cargo run -q"},
  {"say": "みんなにも、あいさつできた！", "find": "こんにちは、みんな！", "output": true}
]}
```

- 1 つの中は、いつもこの順: 指す (`find` か、なければ `old` のところを光るわくで。窓の外なら、見えるように動かす) → 言う (`say`。声と、画面の下の
  字幕) → 言いおえたら、わくを消して `old` を `new` に (1 字ずつ打つ。`pace` は 1 字の ms) → `ex` → `run` → `keys` → `wait` 秒。
  ステップのあいだに AI の考える時間が入らないので、とぎれない
- はじめる前に、直すところと指すところがみな 1 つに決まるかを、中身の写しの上で順にためす。だめなら、何も見せずに、何番目がなぜかを言う
  (`ex` と `keys` で変えたあとのことだけは、そのときに見る。`w` と、ほかの窓を閉じる `only` は、変えるうちに入らない)
- `run` がしくじったら、そこで止まる。しくじるところを見せるなら `fails: true` (うまくいったら、止まる)
- `chapter` は、録画か配信をしているとき、そこからの章になる (`aivideo chapter`)。話のくぎりが、そのまま動画の目次と、切るところになる。
  していなければ、そう `note` に書いて、実演はつづく
- `live: true` の `run` は、ソースの右の、本物の端末の窓で動かす: 動く絵や、色のあるもの (ふつうの `run` は、出た行を下の窓に並べるだけ)。終わっても、
  つぎの `run` まで、そのまま見せておく。`talk` は、動いているあいだに言うこと (動く絵の説明)。すぐにしくじったら、言わない。`live` は、ツール `vim` の
  `run` にも使える (`out` は、窓に見えているもの)
- `find` は vim の中身から。`output: true` なら、動かしたものの出力 (下の窓) から
- 答えは `done` `of` と、動かしたものの `runs`。50 秒より長ければ `running: true` で返し、実演はつづく。何も渡さない `demo` で、つづきを待つ。
  そのあいだ `vim` は使えない。`stop: true` でやめる (打っているとちゅうなら、それが終わってから)
- 見せているあいだ、端末の字を大きくする: 窓に 96 桁と 26 行が入るところまで (`font` で画素を言えば、それに。0 なら変えない)。終わるか、
  しくじるか、やめたら、もとの大きさに戻す。大きい画面を配信で縮めても読めるように
- aivoice がないか、声がしくじれば、字幕だけで読む時間をおいて進む。aiwm がなければ (ssh の先の vim など)、わくと字幕なしで。どちらも `note` に
- テスト: `test/aish-vim.py` (本物の vim と、にせの画面と声)。下の台本も、はじめから終わりまで動かす

#### 書かれた質問にこたえる (asked)

`{"asked": "なんで落ちるの?", "by": "syui.ai", "say": "止まってるからだよ", "find": "let speed = 0.0;"}`: 話の相手や、見ている人の書いたことを
カード (ainotify。`by` が atproto の handle ならアバターも) に出して、声と字幕でこたえ、こたえたらカードを消す。

- 実演の途中なら、カードはすぐに。こたえるのは、いまのステップが終わったところで、そのあと、つづきへ (指すために動かしたカーソルも戻す)。
  `find` は、こたえるあいだ光らせるところ (なくてもよい)。呼んだほうは待たずに `{running, step, of, asks}` (これからこたえる数) を受けとる
- `steps` か `script` といっしょなら、こたえてから見せる: 質問から、実演をはじめるとき
- どちらもなければ、いまこたえる。vim は使わない
- `asked` は、その人の字のまま。だれかの名前で、書いていないことを出さない。配信中にも出るカード (`--live`) なので、見せてよいものだけを
- 答えの `answered` は、こたえた数。`stop` でやめたら、まだだったものを `note` に。ainotify がなければ、そう `note` に書いて、声だけで

#### 台本 (script)

`{"script": "planet"}` なら、`/usr/share/aish/demo/planet.json` (もとは `shell/vim/demo/`) を、そのまま見せる。端末からなら `plugin aish-vim` のあと `tool demo script=planet`
(aish-vim は、AI が使うときだけ読まれる。やめるのは `tool demo stop=true`)。

- 中は、上と同じ引数の JSON。何行もある `old` `new` `find` は、行の並びで書ける。`needs` は、いるコマンドと、それの入ったパッケージ
  (`{"rustc": "cargo"}`)。なければ、何も見せないうちに言う。`font` や `pace` を渡せば、台本のものより先
- 作るファイルは `~/demo/planet` に (もうあれば `planet-2`、`planet-3`)。前に作ったものには、さわらない。答えの `dir` が、その場所
- 自分の台本は、ファイルで: `script=./hoshi.json`。せりふだけ変えたいときも、写して直せばよい

| 台本 | 見せるもの |
| --- | --- |
| `planet` | 惑星が太陽をまわる。重力の式と、横に走る速さだけの Rust 1 つ。はじめは速さを 0 にして、太陽におとしてみせる。1 周は 88.3 日、224.7 日、365.3 日 (ほんものは 88.0、224.7、365.3) |
| `apple` | 物をどんどん小さくしていくと。りんごを半分に切りつづけて、29 回で原子、44 回で原子核、46 回で陽子。原子の中は、まず惑星のようにまわる電子 (電磁気の計算のとおりの近づきかたで、おちる。まわる数だけは、見せるために少なく)、つぎに、水素の原子の式 (1s) のとおりにさいころで決めた 4000 こぶんの電子の雲。遠さの平均は 0.08 ナノ (ほんものは 0.079) |

## プロトコル (版 2)

aish がイベント `{"ev": NAME, ...}` を 1 行で送り、プラグインは**かならず 1 行の JSON オブジェクト**で答える
(何もしないなら `{}`)。答えが 3 秒来ないか、JSON のオブジェクトでなければ、aish はそのプラグインを止めて外す
(`key` と `not_found` は人と話すかもしれないので待ちつづける)。ただし打っているあいだのもの (`highlight` と
`suggest`) は 0.1 秒、`prompt` は 1 秒、`run` は 2 秒、`ran` は 4 秒、知らせるだけのもの (`preexec` `precmd` `chpwd`) は 0.1 秒だけ待ち、
まにあわなければその答えは使わずに先へ進む (プラグインは止めない。遅れた答えは、次に送る前に読み捨てる。
`highlight` と `suggest` は、前の答えがまだ来ていなければ送らない)。マシンがいそがしくてプラグインがすぐ
答えられなくても、打つのは止まらない (前は 1 文字ごとに答えを 3 秒まで待ち、まにあわなければ止めていた)。
遅れた答えが 30 秒来なければ止める。プラグインの標準エラーは端末へ出る。
Ctrl-C (SIGINT) は無視するようにして起こされる。aish が終わると標準入力が閉じるので、そこで終わる。

### hello (最初に 1 回)

```json
{"ev":"hello","version":2,"shell":"aish","args":["plugin のあとの引数"],"home":"/home/ai","histfile":"/home/ai/.aish_history"}
```
答え:
```json
{"name":"pick","version":2,"hooks":["key","chpwd"],"keys":{"C-r":"history","C-p C-p":"copy"},
 "tools":[{"name":"history","description":"...","input":{"type":"object","properties":{"query":{"type":"string"}}}}]}
```
- `hooks`: 受けとるフック。このあと、ここにあるものだけが送られてくる
- `keys`: 既定のキー → 機能 (`widget`) の名前。`bindkey` であとから変えられる。キーは `C-r` `M-f` `Tab`
  `Enter` `Esc` `BS` で、`"C-p C-p"` のように空白で 2 つ続けたもの (1 つ目のあと 0.4 秒待つ) も書ける。
  aish の行の編集のキーより先に効く
- `tools` (版 2): 端末なしで呼べる機能。`name` (英数字と `_` `-`)、`description` (Claude が読む)、
  `input` (引数の JSON Schema)、見るだけのものは `ro: true`

### フック

| ev | 送るもの | 答え | いつ |
|---|---|---|---|
| `prompt` | `pwd home user host status root ssh jobs` | `{"prompt":"..."}` | プロンプトを出すとき。最初に答えたものを使う (なければ `$PS1`) |
| `suggest` | `line` | `{"suggest":"続き"}` | 1 文字打つたびに (カーソルが行の終わりのとき)。→ / End / C-e で決まる |
| `highlight` | `line cmds path pwd home` | `{"spans":[[始め,終わり,"SGR"],...]}` | 行が変わるたびに。文字の番号で、重ならない並び。SGR は `32` や `1;31` のような数字と `;` だけ |
| `complete` | `line pos cmds vars path home pwd` | `{"start":N,"cands":[{"text":"...","show":"...","dir":false}]}` | Tab。`start` から `pos` までを `text` と置きかえる (`pos` と `start` は文字の数)。1 つなら決め、たくさんなら aish が並べて選ばせる |
| `key` | `widget key line pos pwd home histfile` | 下の「キーの答え」 | `keys` / `bindkey` で結んだキー |
| `preexec` | `line pwd` | `{}` | 行を動かす前 (`aish --mcp` の `run` でも) |
| `precmd` | `status` | `{}` | プロンプトを出す前 (`aish --mcp` では `run` のあと) |
| `chpwd` | `pwd old` | `{}` | `cd` でディレクトリが変わったとき |
| `run` | `cmd pwd` | `{"watch":true}` なら、終わったあとに `ran` を送る | `aish --mcp` の `run` の前 (`bg` は送らない) |
| `ran` | `status pwd` | `{"changed":[...],"head":"...","note":"..."}`: `run` の答えに足すもの | その `run` のあと |
| `not_found` | `args line pwd status env` (いまの環境。export したものと `VAR=x cmd` の VAR) | `{"status":N}` (引き受けたとき) | コマンドが見つからなかったとき。`{}` なら aish が "command not found" を出す |
| `tool` | `name args pwd room home histfile` | JSON のオブジェクト。しくじったら `{"error":"..."}` | `aish --mcp` でツールが呼ばれたとき (hooks に書かなくても来る)。答えを待ちつづける |

`prompt` `suggest` `complete` `not_found` は、フックを持つプラグインに順に聞き、最初の空でない答えを使う。
ほかは持っているものみなに知らせる。

### キーの答え

| フィールド | すること |
|---|---|
| `line` (`pos`) | 行をこれにする (カーソルは `pos`、なければ行の終わり) |
| `insert` | カーソルのところに入れる |
| `run` (`silent`) | このコマンドを動かす (`silent` なら履歴に残さない) |
| `accept` | いまの行を決める (Enter と同じ) |

`key` が呼ばれているあいだは、端末はプラグインのもの。aish は打ちかけの行の下の行の頭にカーソルを置き、
端末を 1 文字ずつ・エコーなしにしてから呼ぶ。プラグインは `/dev/tty` を開いて描き・読み (SDK の `Tty`、
絞りこんで選ぶ `pick`)、**終わったらカーソルを始めの場所 (その行の頭) に戻し、出したものを消して**答える。
そのあと aish が行を描きなおす。
