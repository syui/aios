# ailang

ailang は、aios の部品を証明つきで書くための言語。Anthropic の Rattle (anthropics/rattle 3237c1496) の fork で、
ソースは git.syui.ai の ai/lang。本家はメンテされないので、自分たちで育てる。パッケージは doc/pkg.md の lang。

## 芯

- aios に要るものだけを書く。新しい証明の理論は作らない。あるものを使う。
- 構文は変えない。Rust に近いままにして、契約を消せばそのまま Rust になる形を保つ。
- 自分の言語になる点は 4 つ: 証明の段 (下)、相手が aios、`ailang` と `ap` だけで作れる (Bazel なし)、`lib/`。
- Rust のカーネルは動かしたまま、正本を 1 つずつ ailang に移す。全部の書き直しは最終目標で、いまの仕事ではない。
- Rattle の定理は「カーネルが Linux のように動く」を前提にする。aios ではそのカーネルも自分たちのものなので、
  aikernel を Linux と比べる試し (`test/ldiff.sh`) も ailang の保証の一部。

## 証明の段

| 段 | 言えること | 作り方 | 必ずここまで |
|---|---|---|---|
| L0 | 何も (安全なコードでもメモリを壊しうる) | `ailang build --unproved` | 試すときだけ。配らない |
| L1 安全 | 未定義の動きがない | verdict が通る | 配るもの全部 |
| L2 落ちない | panic しない。計算だけの関数は必ず返る | `#[never_panics]`、`#[total]` | カーネルの部品、外から来たバイトを読む関数、`lib/` |
| L3 仕様どおり | `specs/` の式と同じ答え | `ensures` | 外に仕様があるもの (RFC、FIPS、ディスクの形) |

- 段は関数ごとにちがってよい。根のファイルの頭のコメントに書く。
- 配る実行ファイルは verdict が作ったものにする。
- Rust 版や Linux のコマンドがあるものは、段に関わらず答えと速さを比べる。仕様のほうがまちがうこともある。
- 契約を弱めて通さない。通らないなら段を下げて、そう書く。

## 決めたこと

| こと | 選んだもの | わけ |
|---|---|---|
| カーネルへの入り方 | ailang を正本にして、契約を消した Rust を書き出し、カーネルはそれを使う。機械語は rustc | 写しと答え合わせでは 2 つがずれる。コンパイラを変えずに aarch64 も x86_64 も同じにできる |
| 機械に触る所 | `asm!`、volatile、`static mut`、`GlobalAlloc` は足さない。`kernel/src/arch/` (全体の 7%) を Rust の床に残す。装置の読み書きは trait にして床が実装する | 言語に特権の命令が要らない。ドライバは「機械が何を返しても落ちない」を証明できる |
| 計算だけの速い所 | 証明つきの `asm fn` | もうある。機械語が参照と同じ答えになることを証明する |
| OS なしの機械語 | 段 5 で、x86_64 だけ。aarch64 の機械語は作らない | うしろの段は x86_64 だけで 40 万行。ARM のモデルもない |
| ライブラリ | ai/lang の `lib/NAME/`。2 つめの使い手ができたら移す。L2 以上。補題もライブラリ | 証明を安くするのは、使い回せる補題 |
| 元の標準ライブラリ | `rattle/library` は、まちがいを直すときとシステムコールを足すときだけ変える | 1 行変えると、ライブラリの証明が全部やり直しになる |
| 大きい crate | 移さない (rustls、smoltcp は Rust のまま) | 終わらない |
| パッケージ | `ailang` 1 つにコンパイラ、`rattle/library`、`lib/` (版は 1 つ)。ツールは 1 つずつ別のパッケージ | 版を分けると、古い証明が正しいと出る穴に近づく |
| クレート | フォルダの形で決める (`src/main.rt` ならプログラム、`src/lib.rt` ならライブラリ)。`BUILD.bazel` は書かない | `tool/prove.sh` で足りる |
| Rust・C の橋 (`extern`) | つなぎにだけ。使ったら「橋つき」と書き、L0 と同じに扱う | 相手の契約は公理になり、実行ファイルに定理がつかない |
| エラー | 起こりうる失敗は `Result`。ツールの `main` は `u8` (0 よし、1 失敗、2 使い方)。証明した関数に `unwrap` と `panic!` を書かない。カーネルの部品は再帰なし、ヒープは `try_` だけ | panic は巻き戻らず SIGILL で終わり、AVX2 のない CPU と見分けがつかない |
| AnTT を移す | 核 (`antt/kernels/judge`、2.3 万行) だけを ailang で書き直す。字を読む係 (`antt-elab`、65 万行) は Rust のまま | 係がまちがえても、核が正しければまちがった証明は通らない |

## 順番

| 段 | 作るもの | 終わりの目じるし | いま |
|---|---|---|---|
| 0 | パッケージ `ailang` と、種の保存 | まっさらな aios で `ap -Sy ailang` のあと、ツールを作れて証明も通せる | ほぼできた |
| 1 | aisum と `lib/` のはじめ | `lib/` に 2 つのツールが使うクレートがある。配る 2 つは verdict のもの | できた |
| 2 | Rust への書き出しと、tlsf の正本の引っこし | aikernel が書き出した `class_of` を使い、両方の CPU で起動する | できた |
| 3 | カーネルの計算を広げる。ユーザー側は JSON | chacha20 と ext4 の名前のハッシュが正本。aish のプラグインが 1 つ ailang | できた |
| 4 | `prove.sh` のすることを、コンパイラの段に | `ailang` の 1 つの段で、フォルダを作って証明できる。作り直しまで通る | |
| 5 | 機械語でカーネルに入る (x86_64 だけ) | ailang の機械語の関数が 1 つ、aikernel の中で動く | |
| 6 | AnTT の核を ailang に | Rust なしで証明を調べ直せる | |
| 先 | aios の全部 | 決めない | |

### 段 0

- [x] 見える名前とコマンドを `ailang` に
- [x] コンパイラを作り直す (前のコンパイラから 28 分。段 4 と 5 が同じ。`b91ec6c1ab4ce184`)。
  ai/lang の `tool/rebuild.sh` は段 1〜3 をとばして、いまの ailang から 1 度で作る (4 コア、15 GiB で 21 分、2 回め 8 分半。
  変えないソースからは、同じバイトのものができる)。SHA の命令を足した main (2026-12-20) からは 10 分で `d65066a74976338f`。
  それに自分を作らせても同じバイト
- [x] パッケージ `ailang` (35 MB)。まっさらな aios で `ap -Sy ailang` から作って動いた (0.1.0-1)。
  0.1.0-2 は SHA の命令の入ったもの。版はほかの ai のものにそろえて 1:0.0.1 に (中身は 0.1.0-2 と同じ)。中身だけで aihex と aisum を作って動かし、`prove.sh` の base から verdict まで通した
- [x] 証明の土台は別の場所に移しても使える。3.0 GB (縮めて約 450 MB) あるので配らず、証明する機械で 1 度作る
  (`prove.sh base` と `library` で 4 分半。コンパイラの版が変わると作り直し)
- [ ] `prove.sh` と論理のソースをパッケージに入れ、aios の上だけで証明も通せるようにする
- [ ] 種を残す: コンパイラ、AnTT が使うクレートの写し (33 個、4 MB)、Rust の `nightly-2026-08-15`。置き場は未定

### 段 1

- [x] `tool/aisum` (sha256sum と同じ形)。1 ブロックの計算と詰めものは L3、読み書きは L1。`sha256sum` と答え合わせ
- [x] `lib/hex` (aihex と aisum が使う)。`prove.sh` は、クレートの `uses` に 1 行 1 つ書いた `lib/` を読む
- [x] `lib/bytes` (ならびに 1 つずつ書いていくくり返しの補題。aisum、chacha、dirhash が使う)
- [x] パッケージ `aisum` 0.0.1-1。verdict が作ったもの (`PROVED=フォルダ` で渡し、PKGBUILD のハッシュと比べる)
- [x] `aihex` 1:0.0.1-2 も、verdict が作ったもので
- [x] aisum の速さ (下の「速さ」)。SHA-NI の `asm fn` と、その証明 (ai/lang の main)

### 段 2

- [x] `kernel/chacha` の証明 (theorem と typing。カーネルの Rust と 3000 とおり同じ)
- [x] `kernel/tlsf` の `class_of` と `class_for` の証明 (カーネルの Rust と 344303 とおり同じ)
- [x] 契約を消して Rust を書き出すツール (ai/lang の `tool/rust.py`)。知らない形 (`asm fn` など) はエラーで止まる
- [x] `kernel/src/tlsf.rs` の 2 つの関数と、クラスの数を、書き出したもの (`kernel/src/tlsf_class.rs`) に替えた (2026-12-24)。
  直すときは ai/lang の `kernel/tlsf` を直して、証明を通して、`python3 tool/rust.py kernel/tlsf > .../kernel/src/tlsf_class.rs`。
  証明されているのは ailang のほうで、書き出したものは rustc を信じる。`requires` (need は 16 の倍数) は、`Tlsf::alloc` を呼ぶ `heap.rs` が守る
- [x] `kernel/src/crypto.rs` の chacha の 2 つの関数も、書き出したもの (`kernel/src/chacha.rs`) に替えた (2026-12-26)。
  まぜる場所は呼ぶ側が渡し、使いおわったら `wipe32` で消す (volatile は ailang にないので、消すのは Rust の床)
- [x] 書き出したものが正本と同じ字かを見る: `python3 tool/rust.py kernel/tlsf --check .../kernel/src/tlsf_class.rs`

### 段 3 から先

- 段 3: ext4 の名前のハッシュは、書き出したもの (`kernel/src/dirhash.rs`) にした (2026-12-26。Linux の `debugfs` の dx_hash と
  3000 の名前で同じ)。外から来たバイトを読む関数 (`dtb.rs`、`initrd.rs`) は L2。
  ユーザー側は、`lib/json` (読む、書く。書いて読むと元の値) と、aish のプラグイン `suggest` (`tool/suggest`。L3)。
  Rust のものと 2 万行で同じ答え。パッケージ `aish-suggest` (x86_64) を入れると、`/etc/aishrc` がそちらを読む。base の Rust のものはのこす
- 段 4: コンパイラの段を足す (`rattle/compiler/cli/src/steps.rt`)。うしろの段の証明には触らない。プロセスの起動と
  `mmap` を足すのは、このあと
- 段 5: カーネル用の入口の橋 (r14 と r15 を用意する)、panic の行き先、新しいターゲットの名前。新しい部分は別のクレートに
- 段 6: AnTT の核を、答え合わせの束 (`antt/docs/kernel/wire.md` と核のテスト) で今の核と比べながら書き直す

## 速さ

いまの数字 (2026-12-19、x86_64):

| もの | ailang | くらべる相手 |
|---|---|---|
| chacha20 のブロック関数 | 1.15 倍の時間 | aikernel の Rust |
| aihex (40 MB) | 0.11 秒 | `xxd -p` 0.53 秒 |
| aisum (40 MB) | 0.028 秒 (SHA-NI) | `sha256sum` 0.031 秒 (SHA-NI を使う) |

aisum の 64 バイトのブロックは、`asm fn absorb_with` の SHA-NI の機械語でまぜる (2026-12-19)。
`asm fn` の機械に SHA の 3 つの命令を足し (`logic/assembly`)、それが x86 のモデルと同じに動く証明
(`compiler/backend/refinement/assembly`) と、機械語が FIPS 180-4 のとおりに動く証明 (`tool/aisum/proofs/Ni.antt`、`Absorb.antt`) がある。
機械語は `--processor x86-64-v4+vbmi2+vnni+vpopcntdq` (AVX-512 と SHA のある CPU) のときだけ動き、
そのほかでは本体 (0.13 秒) が動く。たしかめ方: `PROCESSOR=x86-64-v4+vbmi2+vnni+vpopcntdq tool/prove.sh verdict aisum`。

## 決まり

- 証明つきの部分 (`rattle/compiler/backend` の生成器と最適化) は変えない。足すものは、となりの新しいクレートに。
  変えたファイルは、頭の「Modified by」でたどれるようにする。
- 証明の中の名前 (`Rattle.core` など)、`.rt`、`extern "Rattle"` は、同じ時にまとめて変える。それまで変えない。
- 一番上に LICENSE は置かない。`NOTICE`、`rattle/LICENSE`、`antt/LICENSE` は残し、ツールのパッケージにも入れる。
- `ap` がパッケージを確かめる本番の所は Rust のまま (監査されていない言語だから)。
- 証明が 2 日進まないときは、段を 1 つ下げて、そう書いて、次へ。

## やめどき・見なおしどき

| いつ | 見るもの | だめなら |
|---|---|---|
| 段 2 の終わり | 書き出した Rust を入れて、手間が増えたか減ったか | 写しと答え合わせに戻す。ailang はツールと仕様の言語に |
| 段 5 の前 | 証明が、テストで見つからなかったまちがいを 1 つでも見つけたか。コンパイラの変更が 2 回、作り直しまで通ったか | 段 5 に入らず、段 3 を続ける |
| いつでも | 作れる機械も種もなくなった。AnTT の穴でうその証明が通った | 止めて、そこから直す |

やめても残るもの: Rust のカーネルは動いたまま。書き出した Rust はふつうの Rust。ツールは静的な実行ファイル。

## syui に聞くこと

おすすめのまま進めるもの (ちがえば言ってもらう): 配るのは verdict のものだけ。aarch64 の機械語は作らない (段 5 のあとで
考え直す)。AnTT は核だけを移す。

先に聞いてからするもの:

1. 書き出した Rust をカーネルに入れてよいか (段 2。正本が ai/lang に移る)
2. `antt/mathlib` (約 390 MB) を fork から外すか (要らないと確かめてから)
3. 種の置き場と、2 台めの機械 (コンパイラを作れたのは airse と、クラウドの x86_64)
