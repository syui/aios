# container image (ap image と aibox --image)

aios のパッケージから distroless のような小さな container image を作る `ap image` と、それを docker も root もなしに
aios の上で動かす `aibox --image`。見本の docker/ (serve、gitea、atproto、ai の chat と courier) と CI も。

## ap image

Google の distroless と同じ考えで、動かすものとそれが使うものだけの image を作る。ちがいは Debian の .deb からではなく
aios のパッケージから切り出すこと (user/src/lib/oci.rs)。なので OS と同じ版・同じ CVE の見はりのまま (`ap -Syu` で新しく
なったものが、次の image に入る)。

```sh
ap image [--conf FILE] [-o OUT] DEF.json   # OUT が .tar なら OCI のアーカイブ (docker load、skopeo)、ほかはそのディレクトリ
```

- DEF (image/*.json): `name`、`packages` (依存もたどる)、`files` (要るもの。ディレクトリならその下ぜんぶ)、`config` (OCI の
  config: Entrypoint、User、Env など)、`version` (タグ。なければ packages の 1 つめの版から pkgrel と epoch をのぞいたもの)。
  `add` は自分でビルドしたもの (`[{"from": "target/release/serve", "to": "/usr/local/bin/serve"}]`。from は DEF から。
  `owner` と `mode` も) をいちばん上の層に入れ、ELF なら要るライブラリを packages からたどる。`dirs` は持ち主と mode を
  決めた空のディレクトリ (名前つきボリュームははじめにこれを写すので、nonroot のサービスがそのまま書ける)。`install` は
  下の「builder と docker/」。`exclude` は `files` のディレクトリの中の入れないもの。`x86_64` (か `aarch64`) は、その CPU の
  ときに置きかえるキー: x86_64 の node と PostgreSQL は Arch のパッケージ (glibc) なので、ファイルの場所がちがう
- ELF は PT_INTERP と DT_NEEDED を RPATH・RUNPATH ($ORIGIN)、/etc/ld-musl-aarch64.path、/lib:/usr/local/lib:/usr/lib の順に
  さがして入れる (シンボリックリンクはたどった先と両方。見つからなければ止まる)
- 層: base (/etc/passwd と group の root・nobody・nonroot (65532)、os-release の ID=aios、/tmp 1777、/home/nonroot と
  /root 700、/lib → usr/lib)、つぎにパッケージごとに 1 層 (依存が先。ライセンスも)。層は image のあいだで同じものになる。
  setuid と setgid は落とす
- 同じものから同じ digest: 時刻はパッケージの BUILDDATE の新しいもの (`SOURCE_DATE_EPOCH` があればそれ)、持ち主は 0
  (nonroot の家だけ 65532)、名前の順、gzip の時刻は 0。x86_64 の Linux で作っても aios の中で作っても 1 バイトもちがわない
- 注: manifest に `ai.syui.os.pkg` (入れたパッケージと版)、層に `ai.syui.os.pkg`、config に
  org.opencontainers.image.* (source は github.com/syui/aios)
- パッケージは `$XDG_CACHE_HOME/ai.syui.os/pkg` (なければ ~/.cache/ai.syui.os/pkg) に取る (/var/cache/aipkg に同じ sha256 があればそれ)

| image | 中身 | 大きさ (gzip) |
|---|---|---|
| aios-static | base と CA 証明書。静的なバイナリに | 116 KB |
| aios-cc | + musl (ld-musl と libc.so)、libgcc_s。musl で動的にリンクしたものに | 597 KB |
| aios-node | + node 26 (Entrypoint) と libstdc++ (gcc-libs)。npm もシェルもない | 51.5 MB |
| aios | builder: base をまるごと (aish、ap、coreutils、zsh、sudo など)。`/bin/sh` は aish | 36.7 MB |
| aios-gitea | + gitea、git (http も)、フックが使う sh (aish)・env・cat・basename・dirname・test | 51.2 MB |
| aios-postgres | + PostgreSQL 19 と docker-entrypoint.sh。65532 で起きる | |
| aios-redis | + redis-server と redis-cli。65532 で起きる | |

リポジトリの中の `ghcr.io/...:TAG@sha256:...` を新しいものにそろえるのは aish-pkg の `pkg_image` (doc/pkg.md の「ツール」)。

image/ のものは、aarch64 でも x86_64 でも作れる (x86_64 の大きさは node 48 MB、postgres 55 MB。PostgreSQL は 18 で、JIT と
PL/Perl、PL/Python、PL/Tcl はない)。ghcr.io にあるのは aarch64 のもの。

## builder と docker/

builder (image/aios.json の `"install": true`) はパッケージをまるごと入れ、aipkg と同じ入れた記録 (`/var/lib/aipkg/local`)
をその層に書く。なので中の `ap -Q` は入っているものを知っていて、`ap -Sy NAME` は足すだけ。docker build の FROM にする。
見本は docker/ (Dockerfile、compose.yml、.dockerignore と、std だけの小さな HTTP サーバー serve):

```bash
docker compose -f docker/compose.yml up -d --build
```

- Dockerfile: builder で `ap -Sy cargo` (はじめに -y)、要るものだけ COPY、`. /etc/profile.d/cargo.sh && cargo build
  --release --locked` (RUN はログインしないシェルなので、リンカの設定を読む。base-devel がなければ rust-lld で静的)。
  aios-static に COPY --from して `USER 65532:65532`、`ENTRYPOINT` は絶対パス。FROM は tag と digest で固める。
  .dockerignore は入れるものだけを書く (`*` のあとに `!Cargo.toml` など)
- compose.yml: `read_only` と /tmp の tmpfs (noexec、nosuid、nodev)、`cap_drop: ALL`、`no-new-privileges`、
  `user: 65532:65532`、`init: true`、`ipc: private`、pids・mem・cpus・nofile・core の上限、`127.0.0.1` だけの ports、
  `serve --check` の healthcheck (curl も sh もない)、NET の sysctls (redirect と source route を受けない、ip_forward など)
- serve: 読み書きは 5 秒で切る、頭は 8 KiB まで、同時に 64 まで (ほかは 503)、GET と HEAD のほかは 405、nosniff と no-store

docker なしで aios の上だけで作るなら docker/serve.json (add。静的なら 223 KB の image。base-devel の cc で動的にリンク
したら musl の libc.so と libgcc_s も入る):

```bash
cd docker && cargo build --release && ap image -o serve.tar serve.json && aibox -p 127.0.0.1:8080:8080 --image ./serve.tar
```

## CI (image.yml)

.github/workflows/image.yml (arm64 の Ubuntu。1 日 1 回と、image/・docker/・ap image を変えた push と、手で) が、
image/*.json をみな 2 回作って 1 バイトもちがわないかを見て、docker run でためす (node の版・nonroot・https、シェルがない
こと、static と cc に hello、builder の `ap -Q`)。docker/ は compose の守りのまま起こして、healthy、curl、405、
`docker inspect` (65532、読むだけ、cap なし、no-new-privileges) を見る。gitea、redis、postgres、docker/bluesky-social も
(下)。main なら `ghcr.io/syui/NAME` に版と latest で置く (skopeo で digest を変えずに。同じ digest があれば置かない)。
ai/repo のパッケージが新しくなれば image も新しくなる。arm64 だけ (x86 では `--platform linux/arm64` と qemu)。

```sh
docker run --rm ghcr.io/syui/aios-node:26.15.0 -e 'console.log(process.version)'
```

## gitea (image/gitea.json)

Entrypoint は `gitea`、Cmd は `web`、データはみな /var/lib/gitea (65532 の 0750、HOME も中の git/)。gitea web は
`GITEA__` の環境変数を読まないので、はじめに 1 度 `gitea config edit-ini --apply-env` で app.ini に入れる。フックは
シェルの台本なので sh と env・cat などだけ入れ、はじめの app.ini (`SCRIPT_TYPE = sh`) を置いておく。

```bash
docker volume create gitea
docker run --rm -v gitea:/var/lib/gitea -e GITEA__security__INSTALL_LOCK=true -e GITEA__database__DB_TYPE=sqlite3 \
  ghcr.io/syui/aios-gitea --config /var/lib/gitea/custom/conf/app.ini config edit-ini --apply-env --in-place
docker run -d -p 127.0.0.1:3000:3000 -v gitea:/var/lib/gitea --read-only --tmpfs /tmp --cap-drop ALL \
  --security-opt no-new-privileges ghcr.io/syui/aios-gitea
```

aios の上では `aibox -b ~/gitea:/var/lib/gitea --image ghcr.io/syui/aios-gitea` (bind は image の中身をかくすので、
~/gitea/custom/conf は先に作る)。aios の VM で web、sqlite、HTTP の push (フックは image の中の aish)、clone まで通る。
CI は名前つきボリュームと --read-only、cap なしで起こして、git push とフック、API の commits まで見る。

## atproto (docker/bluesky-social)

公式の GitHub の名前にそろえた NAME/Dockerfile (atproto、did-method-plc、indigo、jetstream、ozone、social-app) と
compose.yml。ai/at の Dockerfile と compose.yml が土台で、ビルドは builder、動かすのは aios-node と aios-static。

- node のものは `ENTRYPOINT []` と CMD の node (ai/at の `command: node ...` がそのまま使える)。node 26 と pnpm にそろえる
  (ozone と relay の admin UI は `pnpm import` してから。lockfile の版は固めたまま)。ozone は `nodeLinker: hoisted` を
  pnpm-workspace.yaml に (yarn と同じならべ方が要る)
- Go のもの (relay、jetstream、bskyweb) は CGO_ENABLED=0 の静的なもの (relay の sqlite は使えない。ai/at の本番は Postgres)。
  social-app は devEngines の Node 24 を取ってこないよう、ビルドのときだけ onFail を warn に
- pds の better-sqlite3 は builder の node-gyp と zig の c++ でビルドする (make の既定の CXX は g++、base-devel の cc / c++ は
  node-gyp の -Wl,--exclude-libs を外す)
- database と redis は aios-postgres と aios-redis (digest で固める)。はじめから 65532 で cap もいらない (公式の alpine の
  ものは root で起きて chown してから下りる)。そのかわり data/postgres と data/redis は 65532 のものに
- compose.yml の IPv6 の sysctl はコメントにしてある (IPv4 だけのネットワークにつないだ eth0 は Docker 26.0.2 から IPv6
  なし)。ネットワークに IPv6 を入れるときに外す
- envs/、configs/、data/、repos/ は ai/at と同じ置き場 (repos/NAME を context に)

```bash
cd docker/bluesky-social
git clone https://github.com/bluesky-social/atproto repos/atproto   # ほかも同じ (did-method-plc は did-method-plc/did-method-plc)
mkdir -p data/postgres data/redis
sudo chown -R 65532:65532 data/postgres data/redis                 # database と redis は 65532 で動く
docker compose build && docker compose up -d                      # envs/ と configs/ は ai/at のもの
```

たしかめ:

- image.yml: compose.yml そのもので database と redis を起こし、init.sql の DB、TCP の scram、redis の BGSAVE、65532・
  読むだけの根・cap なしを見る。did-method-plc を Postgres といっしょに起こし (eth0 に IPv6 がないことも)、DID を作る
- bluesky.yml: upstream の固めた commit で 6 つをみな作り、better-sqlite3 (pds) と sharp (bsky) とバイナリが動くかを見る。
  大きさ (2026-11-13): pds 324 MB、bsky 318 MB、ozone (web) 605 MB、plc 202 MB、relay 40 MB など
- aios の上 (test/at-aios.sh。VM は AIOS_MEM=6G): database、redis、plc、PDS (aios の上で pnpm でビルドしたもの) を
  aibox --image で起こし、アカウントを作る (PDS が plc に DID を作り、Postgres に入る)、投稿、getRecord、listRecords、
  repo の CAR まで通る

のこりは doc/todo.json の `image` (bsky などのこりのサービスを aios の上で、ai/at に入れるか、x86_64。いまは arm64 だけ)。

## ai の chat と courier (docker/ai)

ai/chat と ai/courier (ai/at の compose.yml の chat と courier) は docker/ai/NAME/Dockerfile。builder で
`ap -Sy cargo base-devel openssl` (courier は protobuf も) と `OPENSSL_STATIC=1 cargo build --release --locked`、動かすのは
aios-cc (upstream の gcr.io/distroless/cc-debian13 と同じところ)。aios の cargo は musl に動的にリンクするのが決まりで
(rust-lld では proc-macro の共有ライブラリをつなげない)、OpenSSL (doc/pkg.md の「ほかのものが前提にするライブラリと道具」)
と sqlite (rusqlite の bundled) は中に入る。CI (ai.yml) は、使うライブラリが libc.so と libgcc_s.so.1 だけか、守りのまま
起こして /xrpc/_health、courier は Postgres といっしょに起こして表ができたかを見る。aios-chat は 14 MB。

chat は docker なしで aios の上だけでも作れる (docker/ai/chat/image.json。x86_64 では静的にリンクするので、層は CA 証明書と
バイナリだけの 5.8 MB)。from は DEF からの場所なので、image.json を ai/chat のソースのとなりに置く:

```sh
sudo ap -Sy cargo base-devel openssl-static
. /etc/profile.d/cargo.sh && OPENSSL_STATIC=1 OPENSSL_DIR=/opt/c cargo build --release --locked
ap image -o chat.tar image.json && aibox -b $PWD/data:/data --image ./chat.tar
```

`docker load -i chat.tar` で `at-chat:latest` になる (NAME:VER。index.json の io.containerd.image.name と、docker save と同じ
manifest.json。containerd の置き場でも、前からの置き場でも)。

## aios の上で動かす (aibox --image)

docker も root もいらない (user/src/bin/aibox.rs、user/src/lib/ocistore.rs。aibox は doc/tools.md の「砂場 (aibox)」)。
IMAGE のあとはみな image へ (docker run と同じ)。

```sh
aibox --image ghcr.io/syui/aios-node:26.15.0 -e 'console.log(process.version)'   # なければ ap image pull で取る
aibox -b ~/app:/app:ro -e NODE_ENV=production --image ghcr.io/syui/aios-node:26.15.0 /app/main.js
aibox --image public.ecr.aws/docker/library/alpine:3.22 sh                         # よその image も (この機械の CPU のもの)
aibox --image ./node.tar                                                          # ap image -o で作ったもの
ap image pull NAME... / ap image ls / ap image rm NAME...                         # 置き場 (~/.cache/ai.syui.os/images)
```

- 置き場は OCI の image layout。`ap image pull` は registry の API で名前のない人として (401 なら Bearer の token)。index
  なら linux/arm64 のもの。blob は sha256 をたしかめてから置き、ほかのホストへのリダイレクト (CDN) には Authorization を
  見せない (http.rs)。アーカイブ (パスが / ./ ../ で始まるか .tar で終わる) は `localhost/TITLE:VER` の名前に。`rm` は使わ
  なくなった blob とひろげた根も消す
- 根: 層を `~/.cache/ai.syui.os/rootfs/HEX` (manifest の sha256) に一度だけひろげる (whiteout も。setuid、デバイス、FIFO は入れ
  ない)
- uname は linux の形 (sysname Linux、release `7.4.0-aios-...`。glibc を静的につないだものは release の版を見る)。
  `--uname aios` で aios の形のまま
- 動かしかた: ユーザーの namespace で外の自分を image の User に、マウントの namespace で根を読むだけに bind して chroot。
  /tmp は空の tmpfs、/dev は空の tmpfs に null zero full random urandom tty、/etc/hosts と /etc/resolv.conf は外のもの、
  家が空なら tmpfs、`-b HOST:PATH[:ro][,size=N]`。PID、UTS (ホスト名は image の名前)、IPC、NET も分ける (下の「ネットワーク」)。
  書けるのは /tmp、/dev、家、`-b` だけ (landlock。根は EROFS)。seccomp はいつもの DEFAULT_DENY に
  Docker の既定が止めるものも (下の「守り」)。環境は image の Env と PATH・HOME・HOSTNAME・TERM、`-e K[=V]`。
  `-u USER[:GROUP]`、`--entrypoint CMD` (docker と同じで、image の Cmd も消す)、`--workdir`、`--hostname`、`--stop-signal`。
  終わりの番号とシグナルは中のものと同じ (SIGTERM なら 143)。aibox への SIGTERM は、image の StopSignal にして渡す。外の
  aibox が開いていた口は、中へは渡らない
- 使うカーネルのもの (ユーザーの namespace の中の chroot、ファイルの bind マウント、tmpfs の持ち主、chroot の中の
  unshare(CLONE_NEWUSER) は EPERM、書く口の open の errno の順、landlock の中の chroot): `test/ldiff.sh container` が
  Linux 7.4 と 54 行まるごと同じ。動かしているあいだも、外のプロセスの大きなロックなしの open と作る・消すはそのまま
  (test/cwdrace.c、test/createrace.c の otherns)
- はかったもの (2026-11-12、aios の VM): aios-node を pull して (54 MB) 動かすまで 10〜25 秒、2 回めからは `node -e 0` まで
  0.6〜0.8 秒、Alpine の `true` は 0.01 秒。x86_64 の実機 (2026-12-25、2 コア): Alpine の `true` は起きて終わるまで
  14 ミリ秒 (`--net host` でも 13)、`sleep` を `-p` つきで 50 いっしょに動かして、1 つ 300 KiB
- のこり: overlay がないので根は読むだけ (書くのは /tmp、家、-b、--tmpfs)

### ネットワーク

image ごとに NET を分け、頼んだ口だけをあける (user/src/lib/netgate.rs と kernel/src/gate.rs)。中継のプロセスも veth も NAT もなく、
中のソケットがそのまま外とつながるので、速さは分けないときと同じ。

```sh
aibox -p 8080:3000 --image IMAGE                  # 外の 8080 を中の 3000 へ (docker の -p と同じ。0.0.0.0 に)
aibox -p 127.0.0.1:5432:5432 --image POSTGRES     # この機械の中からだけ
aibox -p 53:53 -p 53:53/udp --image DNS           # UDP も (LAN の人には、聞かれた分だけ答えられる)
aibox --link 5432:5432 --image APP                # 中の 127.0.0.1:5432 が、この機械の 127.0.0.1:5432 (上の Postgres) に
aibox --allow 192.168.1.20:9000 --image APP       # LAN の 1 つへ (IP[/N][:PORT])
aibox --net none --image APP                      # どこへも出ない (--no-net も同じ。-p、--link、--allow は効く)
aibox --net host --image APP                      # 分けない
```

- 言わなければ (`--net out`)、出られるのはインターネットの番地と、/etc/resolv.conf のネームサーバーの 53 番だけ。この機械の番地と
  127.0.0.1、つながっている LAN、内向きの番地 (10/8、172.16/12、192.168/16、100.64/10、169.254/16 など) へは道がない
  (ENETUNREACH)。中のものが乗っとられても、となりのサービスやルーター、クラウドの 169.254.169.254 にはとどかない
- `-p` の口は、image を起こす人が bind する (1024 より下は root だけ。使われていれば 125 で終わる)。image が終われば閉じる
- 決めるのは起こすときの 1 度だけで、中からは広げられない
- 中では、cap がなくても 1024 より下のポートを listen できる (docker と同じ)
- 出るものも入るものも、この機械のファイアウォール (nftables) を通る
- つながった相手には、127.0.0.1 からでなく 172.17.0.2 (外からのものは 172.17.0.1) から来たように見える: 「この機械の中からなら
  パスワードを聞かない」もの (redis の protected-mode、PostgreSQL の `127.0.0.1 trust`) が、image を本人とまちがえない
- まだ: IPv6 (todo の image-net-rest)。`ss` には、`-p` の口が出ない

### compose.yml (aibox compose)

docker の compose.yml を、書きなおさずに動かす。docker も root もいらない (user/src/lib/compose.rs、composeup.rs、yaml.rs)。

```sh
aibox compose up                    # いまのところの compose.yml (と compose.override.yml)。Ctrl-C で止まる
aibox compose up -d                 # うしろで。みな起きたら (depends_on の condition も見て) もどる
                                    # 動いているあいだにもう一度すると、変わったサービスだけ起こしなおす
aibox compose -f deploy.yml -f hardening.yml -p at up -d
aibox compose ps                    # 動いているか、healthcheck、起こしなおした回数、口
aibox compose logs -f -n 100 web    # 出力
aibox compose exec database psql -U app             # 動いているサービスの中で (-T なら端末なし: | や > に)
aibox compose restart web           # 1 つを起こしなおす
aibox compose config                # 読めるかを見て、サービスごとの aibox のコマンドを出す (環境は名前だけ)
aibox compose down
```

- 見はり役のプロセスが 1 つ (実メモリ 1.6 MB)。サービスは 1 つずつが `aibox --image` で、下の「守り」がみなつく。
  PostgreSQL と redis と node の束 (x86_64 の実機、2026-12-25): `up -d` が healthcheck まで待って 1.1 秒、`down` が 0.16 秒
- サービスどうしは、同じ `networks` にいれば名前 (サービスの名前、`hostname`、`container_name`、`aliases`) でつながる。
  NET はサービスごとに分かれ、中継もブリッジもなく、カーネルの口でじかに (doc/net.md の「分けた NET の口」)。
  127.0.0.1 だけで listen しているものにはとどかない。名前は中の /etc/hosts にある。
  外からは `ports` だけ。LAN や、この機械のほかのサービスへは `x-aios: {allow: ["192.168.1.20:9000"], link: ["5432:5432"]}`
- 起こす順は `depends_on` (service_started、service_healthy、service_completed_successfully)、止める順はその逆。止めるのは image の
  StopSignal (`stop_signal`) で、`stop_grace_period` (10 秒) をすぎたら SIGKILL
- もう一度の `up -d` は、いまのファイルと環境で読みなおし、新しいサービスを足し、変わったもの (image を取りなおしたものも) を止めて
  起こし、止まっていたものを起こす。ほかは動いたまま。`restart`、`depends_on`、`stop_grace_period`、`logging` だけの変わりなら、
  起こしなおさずに入れかわる。読めない、image がないなどなら、何も変えずに断る。ファイルからなくなったものは、そのまま動く
  (`--remove-orphans` で止める)。動いたままのものは、あとから足したサービスへは、起こしなおすまでとどかない (出てよいところは、
  起こすときに決まり、あとで広げられない): どれがそうかを言う。はじめの `up` のあとは、1 つがしくじっても、ほかは止めない
- `restart` は docker と同じ (0.1 秒から倍に、60 秒まで。10 秒より長く動けばはじめから)。`healthcheck` は書いてなければ image のもの。
  サービスはいつも小さな 1 番 (`--init` と同じもの) の下で動き、healthcheck と `exec` のコマンドは、その 1 番が、サービスと同じ守り
  (cap なし、seccomp、landlock、上限) の中で動かす。`init: false` と書けば、コマンドが 1 番になる (exec はできない)
- 出力は `~/.local/share/ai.syui.os/compose/PROJECT/NAME.log` (`logging` の max-size と max-file で回す。言わなければ 10 MB を 2 つ)。
  名前のついた `volumes` も、そこの volumes/ に (作るときに、image のそのパスの中身を写す。`nocopy` なら写さない)。
  `driver_opts: {size: 10g}` で、ディスクの上限も
- `environment` と `env_file` (docker compose と同じ読みかた) は、memfd で渡す: コマンドの引数は、だれにでも見えるので
- できないことは、だまって飛ばさずに断る: `privileged`、`devices`、`cap_add`、`network_mode: service:X`、知らないキー。
  image は作らない (`build` のあるものは、置き場になければ断る。registry の同じ名前のものを、まちがえて動かさないように)
- docker とちがうところ: 根は `read_only` と書かなくても読むだけ。中の人は 1 人だけ (root で起きてから chown や gosu で
  変わる image は、`user:` で言う: 公式の postgres なら `user: "70:70"`)
- 起動のときに動かすなら、service の unit の ExecStart に (`User=ai`、`ExecStart=/usr/bin/aibox compose -f /home/ai/web/compose.yml up`)

### 守り

docker/compose.yml に書いてある守りが、`aibox --image` では何も言わなくてもつく。

| compose.yml | aibox --image | 言わなければ |
|---|---|---|
| `read_only: true` | いつも | 根は読むだけ |
| `cap_drop: [ALL]` | いつも | cap は 5 つの組ともみな空 (prctl の CAPBSET_DROP も) |
| `no-new-privileges:true` | いつも | |
| `ipc: private`、PID、UTS、マウント | いつも | 分ける |
| Docker が /proc と /sys でかくすもの (masked paths) | いつも | /proc は中のプロセスだけで、aios だけのもの (/proc/ai など) とカーネルの記録、音の装置は見えない。/sys は自分の cgroup だけ |
| 既定の seccomp | いつも | Docker の既定 (moby/profiles の default.json) が止めるもののうち、aikernel にあるものをみな止める |
| `tmpfs: /tmp:size=…,mode=…,noexec` | `--tmpfs PATH[:size=,mode=,exec]` | /tmp、/dev、家は空の tmpfs で、置いたファイルは動かせない |
| `mem_limit`、`memswap_limit` | `-m 256m` | RAM の 3/4。スワップは使わない |
| `pids_limit` | `--pids-limit 128` | 2048 |
| `cpus` | `--cpus 1.0` | 限りなし |
| `blkio_config` の `device_write_bps`、`device_read_bps`、`device_write_iops`、`device_read_iops` | `--device-write-bps PATH:10m` など | 限りなし。PATH はディスク (`/dev/sda`) か、そのディスクにあるファイルやディレクトリ (`/` でもよい)。ふつうの write も数える (書き出すのがカーネルでも、書いた箱のもの) |
| `volumes: {data: {driver_opts: {size: 10g}}}` | `-b HOST:PATH:size=10g` | 本体のディスクのさいごの分は、どの箱も使えない (下の「volume のディスクの上限」) |
| `ulimits` | `--ulimit nofile=1024[:HARD]` | core だけ 0 |
| `init: true` | `--init` | なし (CMD が中の 1 番: 中からは KILL でも止められない。TERM や Ctrl-C を受けると言っていない CMD は、aibox がかわりにすぐ止める。docker は 10 秒待つ) |
| `ports` | `-p [IP:]HOST:PORT` | 外からは入れない |
| `networks` | `--link`、`--allow`、`--net` (compose なら名前で) | 分ける。インターネットへは出られ、この機械のサービスと LAN にはとどかない |
| `healthcheck`、`restart`、`depends_on` | `aibox compose` (上) | |

- メモリとプロセスと CPU の上限は、aiosd (root のサービス) が cgroup v2 の入れもの `/sys/fs/cgroup/box-UID-N` で
  つける (user/src/lib/cage.rs)。頼めるのはだれでも、自分のプロセスを、しぼるほうにだけ。aibox が終われば (`kill -9` でも)
  aiosd とのつながりが切れ、中のものをみな止めて、入れものを消す。1 人 64 個、みなで 512 個まで
- 頼んだ上限がつけられなければ、動かさずに 125 で終わる。言わないとき (既定の上限) は、知らせて動かす
- 中からは `/sys/fs/cgroup` に自分の入れものだけが、読むだけで見える。node や JVM は、ここを読んでヒープの大きさを決める
- こえたとき: メモリは入れものの中のものが止まり (137)、fork は EAGAIN、tmpfs は `size=` で ENOSPC (カーネルの tmpfs は
  マウントごとに数える。test/tmpfssize.c が Linux と同じかを見る)
- たしかめ: `test/image-guard.sh` (aios の中で。上の表を 1 つずつ。CI の VM test でも) と `test/image-seccomp.py` (止める
  システムコールが Docker の既定より広くないか。カーネルに新しいものを足したら、どちらにするか決めるまで落ちる)

### volume のディスクの上限

`-b ~/db:/var/lib/db:size=10g` (compose なら、Docker の local の volume と同じ `driver_opts: {size: 10g}`) で、そのディレクトリの中
ぜんぶで使えるディスクを決める。こえる書きこみは EDQUOT (`Quota exceeded`)、中の `df` は上限と残りを見せる。空のファイルで本体の
inode を使いきれないように、ファイルの数も size / 4 KiB (少なくとも 1024) まで。

- aiosd がつける (user/src/lib/volume.rs、カーネルは kernel/src/quota.rs: doc/fs.md の「ディレクトリの木ごとの上限」)。頼めるのは、
  そのディレクトリの持ち主だけ。つけられなければ (ext4 でないなど) 動かさない
- 前からあった中身も数える。起動のあとのはじめてのときに、1 度だけ木をたどる (3000 こで 0.02 秒ほど)
- 2 度めに違う size を言えば、変わる (もう使っている量より小さくてもよい: 消すまで書けない)。`size=0` で、なくなる
- 言わなくても、どの箱も、本体のディスクのさいごの分は使えない (doc/fs.md の「さいごの空き」): 上限のない箱が暴れても、本体の人は
  書ける。箱と箱のあいだは守らないので、大事な箱があるなら、ほかの箱に size を書く
