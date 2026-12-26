# aios の中で動かす、image の守りのたしかめ (aibox --image: docker/compose.yml と同じ守り。doc/image.md)。外の registry は使わない:
# aish と coreutils だけの image を、手で作って動かす。aiosd (上限を作る) が動いていること。
#   sh image-guard.sh          AIBOX で、ためす aibox を (既定は aibox)。ネットワークのたしかめは、test/netgate.c のプログラムを
#                              NETGATE か、test/ を見せている VM の http から
# 1 行に ok NAME か FAIL NAME。おしまいに image-guard: N, N failed (0 でなければ失敗のステータス)
A=${AIBOX:-aibox}
D=$(mktemp -d /tmp/ig.XXXXXX)
cd "$D" || exit 2
fail=0
n=0
t() {
  n=$((n + 1))
  if [ "$2" = "$3" ]; then echo "ok $1"; else
    echo "FAIL $1"
    echo "  want: $3"
    echo "  got:  $2"
    fail=$((fail + 1))
  fi
}

# OCI のアーカイブ: 1 つの層 (bin/ と、だれでも使える /data)、config、manifest、index
mkdir -p r/bin r/data r/etc l/blobs/sha256
cp /usr/bin/aish /usr/bin/coreutils r/bin/
ln -s aish r/bin/sh
NG=${NETGATE:-}
kills() { sed 's/.*"oom_kills":\([0-9]*\),.*/\1/' /proc/ai/heap; }
kills0=$(kills)
[ -n "$NG" ] || { fetch http://10.0.2.2:8000/bin/netgate -o netgate > /dev/null 2>&1 && NG=$D/netgate; }
[ -n "$NG" ] && cp "$NG" r/bin/netgate && chmod 755 r/bin/netgate
for c in cat cut dd df echo head id ls rm sleep stat tail touch wc chroot hostname printf true cp chmod tr test; do ln -s coreutils r/bin/$c; done
echo 'app:x:1000:1000::/home/app:/bin/sh' > r/etc/passwd
mkdir -p r/home/app
tar -C r -cf layer.tar bin data etc home
blob() {
  h=$(sha256sum < "$1" | cut -c1-64)
  s=$(stat -c %s "$1")
  mv "$1" l/blobs/sha256/$h
}
case $(uname -m) in x86_64) cpu=amd64 ;; *) cpu=arm64 ;; esac
blob layer.tar
printf '{"architecture":"%s","os":"linux","config":{"User":"1000:1000","Env":["PATH=/bin"],"Cmd":["sh"]},"rootfs":{"type":"layers","diff_ids":["sha256:%s"]}}' $cpu $h > c
lh=$h ls=$s
blob c
printf '{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","config":{"mediaType":"application/vnd.oci.image.config.v1+json","digest":"sha256:%s","size":%s},"layers":[{"mediaType":"application/vnd.oci.image.layer.v1.tar","digest":"sha256:%s","size":%s}]}' $h $s $lh $ls > m
blob m
printf '{"schemaVersion":2,"manifests":[{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"sha256:%s","size":%s,"platform":{"architecture":"%s","os":"linux"},"annotations":{"org.opencontainers.image.ref.name":"localhost/image-guard:1"}}]}' $h $s $cpu > l/index.json
printf '{"imageLayoutVersion":"1.0.0"}' > l/oci-layout
run() { $A "$@" 2>&1; }
I="--image $D/l"

# はじめの 1 つで層をひろげる。そのあとは、いっしょに動かす
t runs "$(run $I sh -c 'echo hi; id -u' | tail -2)" "$(printf 'hi\n1000')"
p() { name=$1; shift; "$@" > "$name.out" 2>&1; echo "rc $?" >> "$name.out"; }
# p を、出力に $1 (grep の式) が出るまで (20 秒まで): サーバーの起きる早さは、機械とその混みぐあいによる
pw() {
  re=$1
  shift
  for _ in $(seq 40); do
    p "$@"
    grep -q "$re" "$1.out" && return
    sleep 0.5
  done
}

p caps run $I cat /proc/self/status &
p root run $I sh -c 'touch /x; touch /bin/x; (: > /data/x)' &
p noexec run $I sh -c 'cp /bin/coreutils /tmp/true; chmod 755 /tmp/true; /tmp/true; echo $?; cp /bin/coreutils $HOME/true; $HOME/true; echo $?' &
p core run $I cat /proc/self/limits &
p ulimit run --ulimit nofile=64 --ulimit nproc=4000:5000 $I cat /proc/self/limits &
p limits run -m 64m --pids-limit 20 --cpus 0.5 --device-write-bps /:5m --device-read-iops /:900 $I sh -c 'cd /sys/fs/cgroup; cat memory.max memory.swap.max pids.max cpu.max; cut -d " " -f 2- io.max; (echo max > memory.max); ls -d box-*' &
# ディスク (家) の外のディレクトリに 12 MiB を、fsync なしで: 書き出すのがカーネルでも、1 秒に 5 MiB
mkdir -p "$HOME/.ig.$$"
p disk run --device-write-bps "$HOME:5m" -b "$HOME/.ig.$$:/out" $I sh -c 'cut -d . -f 1 /proc/uptime; dd if=/dev/zero of=/out/f bs=65536 count=192 2>/dev/null; cut -d . -f 1 /proc/uptime' &
# 上限のある volume (前からの 512 KiB も数える)、もう 1 度 (size を大きく)、人のもの、上限のないものはそのまま
mkdir -p "$HOME/.igv.$$/a/in" "$HOME/.igv.$$/b"
head -c 524288 /dev/zero > "$HOME/.igv.$$/a/in/old"
(
  p volume run -b "$HOME/.igv.$$/a:/data:size=2m" $I sh -c 'dd if=/dev/zero of=/data/f bs=65536 count=64 2>/dev/null; echo $?; df -k /data | tail -1 | tr -s " " | cut -d " " -f 2-4; rm /data/f; dd if=/dev/zero of=/data/in/g bs=65536 count=20 2>/dev/null; echo $?'
  p volume-more run -b "$HOME/.igv.$$/a:/data:size=8m" $I sh -c 'dd if=/dev/zero of=/data/f bs=65536 count=64 2>/dev/null; echo $?; df -k /data | tail -1 | tr -s " " | cut -d " " -f 2'
) &
p volume-none run -b "$HOME/.igv.$$/b:/data" $I sh -c 'dd if=/dev/zero of=/data/f bs=65536 count=64 2>/dev/null; echo $?' &
p volume-other run -b "/usr:/data:size=2m" $I true &
p disk-no run --device-write-bps /proc:5m $I true &
p default run $I sh -c 'cd /sys/fs/cgroup; cat pids.max; [ "$(cat memory.max)" != max ] && echo limited' &
p tmpfs run --tmpfs /data:size=1m,mode=700 $I sh -c 'stat -c %a /data; dd if=/dev/zero of=/data/f bs=65536 count=64 2>/dev/null; echo $?; stat -c %s /data/f; df -k /data | tail -1 | tr -s " " | cut -d " " -f 2-4' &
p tmpdef run --tmpfs /data $I sh -c 'cp /bin/coreutils /data/true; chmod 755 /data/true; /data/true; echo $?' &
p tmpexec run --tmpfs /data:exec $I sh -c 'cp /bin/coreutils /data/true; chmod 755 /data/true; /data/true; echo $?' &
p forks run --pids-limit 8 $I sh -c 'for i in 1 2 3 4 5 6 7 8 9 10 11 12; do sleep 2 & done; wait; echo end' &
p memory run -m 24m $I sh -c 'x=$(head -c 100000000 /dev/zero | tr "\0" a); echo survived' &
p shmem run -m 24m $I sh -c 'exec head -c 60000000 /dev/zero > /tmp/f' &
p init run --init $I sh -c '(sleep 0.2 &); sleep 0.6; for f in /proc/[0-9]*/stat; do cat $f; done; exit 7' &
p chroot run $I chroot / true &
p hostname run $I hostname elsewhere &
p kernel run $I sh -c 'cd /proc; ls ai 2>/dev/null; cat bkl kmsg strace sysstat threads 2>/dev/null; stat -c %a /sys; (echo x > ai/ctl) 2>/dev/null && echo written; echo end' &
p nested run $I sh -c 'ls /run/aiosd.sock' &
p small run -m 1m $I true &
p bad run -m 5x $I true &
p order run --ulimit nofile=9:3 $I true &
(
  # 受けると言っていない 1 番も、外からの TERM ですぐ止まる
  $A $I sleep 96 &
  a=$!
  sleep 2
  kill -TERM $a
  wait $a
  echo "rc $?" > term1.out
) &
(
  $A --init $I sleep 97 &
  a=$!
  sleep 2
  kill -TERM $a
  wait $a
  echo "rc $?" > term.out
) &
(
  $A $I sleep 98 &
  a=$!
  sleep 2
  kill -9 $a
  sleep 1
  # 中のものも残らない
  for f in /proc/[0-9]*/cmdline; do tr '\0' ' ' < $f 2>/dev/null; echo; done | grep -c '^sleep 98' > orphan.out
) &
if [ -n "$NG" ]; then
  # -p の口、ほかの image への --link、頼んでいないところ (外のサービス、この機械の番地、LAN)
  r/bin/netgate serve 7101 outside &
  srv=$!
  $A -p 7100:80 $I netgate serve 80 published > pub.out 2>&1 &
  box=$!
  $A -p 127.0.0.1:7102:80 $I netgate serve 80 second > pub2.out 2>&1 &
  box2=$!
  pw '^rc 0' published r/bin/netgate say 127.0.0.1 7100
  pw '^rc 0' second r/bin/netgate say 127.0.0.1 7102
  grep -c ':1BBC 00000000:0000 0A' /proc/net/tcp > shown.out
  p inner r/bin/netgate say 127.0.0.1 80
  p taken run -p 7100:81 $I true
  p one run $I netgate kill1
  p nolink run $I sh -c 'netgate say 127.0.0.1 7101; netgate say 127.0.0.1 7102; netgate say 10.1.2.3 80; netgate say 169.254.169.254 80'
  p link run --link 7101:7101 --link 7102:5432 $I sh -c 'netgate say 127.0.0.1 7101; netgate say 127.0.0.1 5432'
  p host run --net host $I netgate say 127.0.0.1 7101
  p none run --net none $I netgate say 1.1.1.1 80
  p noport run -p 80 $I true
  kill $box $box2 $srv
  wait $box $box2 $srv 2>/dev/null

  # aibox compose: 名前でつながる、待つ順、healthcheck、起こしなおし、env_file、ログ、止める順
  mkdir c
  printf 'SECRET=s3 cret # said\nWHO="$NAME-x"\n' > c/secret.env
  echo "NAME=me" > c/.env
  cat > c/compose.yml <<EOF
x-all: &all
  image: $D/l
  cap_drop: [ALL]
  security_opt: [no-new-privileges:true]
  init: true
services:
  db:
    <<: *all
    command: sh -c 'touch /tmp/up; exec netgate serve 5432 rows'
    healthcheck: {test: "test -e /tmp/up", interval: 300ms, retries: 20}
    volumes: [./data:/data, kept:/kept]
  web:
    <<: *all
    environment: [GREETING=hello]
    env_file: ./secret.env
    command: ["sh", "-c", "netgate say db 5432; netgate say other 5432; echo \$\$GREETING \$\$SECRET \$\$WHO; hostname; echo x > /data/y; ls /proc/1/fd /proc/self/fd | wc -w; exec netgate serve 80 page"]
    volumes: [./data:/data]
    ports: ["127.0.0.1:7103:80"]
    depends_on: {db: {condition: service_healthy}}
  flaky:
    <<: *all
    restart: on-failure:2
    command: sh -c 'exit 3'
  other:
    <<: *all
    networks: [away]
    command: netgate serve 5432 private
networks: {away: }
volumes: {kept: {driver_opts: {size: 4m}}}
EOF
  C="$A compose -p guard -f c/compose.yml"
  p c-up $C up -d
  pw '^rc 0' c-page r/bin/netgate say 127.0.0.1 7103
  pw '^flaky  *exited' c-ps $C ps
  p c-again $C up -d
  echo ping | $C exec -T db sh -c 'cat; id -u; hostname; test -e /tmp/up; exit 9' > c-exec.out 2>&1; echo "rc $?" >> c-exec.out
  p c-noexec $C exec flaky true
  p c-size $C exec -T db sh -c 'df -k /kept | tail -1 | tr -s " " | cut -d " " -f 2'
  p c-args $C exec -T web sh -c 'tr "\0" "\n" < /proc/1/cmdline | head -1'
  $C exec web sleep 96 &
  x=$!
  sleep 0.5
  kill $x
  wait $x 2>/dev/null
  $C restart web
  pw '^rc 0' c-page2 r/bin/netgate say 127.0.0.1 7103
  for f in /proc/[0-9]*/cmdline; do tr '\0' ' ' < $f 2>/dev/null; echo; done | grep -c '^sleep 96' > c-left.out
  # もう一度の up -d: web は変わり、extra は新しく (volume に image の /bin の中身)、flaky はなくなり、db は動いたまま
  $C exec -T db touch /tmp/same
  p c-same $C up -d
  sed -e 's/exec netgate serve 80 page/netgate say extra 5433; exec netgate serve 80 new/' -e '/^  flaky:/,/^    command:/d' \
    -e 's/^    depends_on: .*/    depends_on: {db: {condition: service_healthy}, extra: {condition: service_started}}/' c/compose.yml > c/next.yml
  cat > c/more.yml <<EOF
services:
  extra:
    image: $D/l
    command: sh -c 'netgate echo 5433 & exec netgate serve 5433 more'
    volumes: ["bin:/bin:ro"]
    ports: ["127.0.0.1:7104:5433/udp"]
EOF
  O=$C
  C="$A compose -p guard -f c/next.yml -f c/more.yml"
  p c-change $C up -d
  pw '^rc 0' c-page3 r/bin/netgate say 127.0.0.1 7103
  p c-kept $C exec -T db ls /tmp/same
  pw '^rc 0' c-udp $C exec -T web netgate ask extra 5433
  pw '^rc 0' c-udp2 r/bin/netgate ask 127.0.0.1 7104
  p c-orphans $C up -d --remove-orphans
  p c-ps2 $C ps
  printf 'services: {extra: {image: %s/none}}\n' $D > c/more.yml
  p c-wrong $C up -d
  p c-page4 r/bin/netgate say 127.0.0.1 7103
  grep -l 's3 cret' /proc/[0-9]*/cmdline > c-leak.out 2>/dev/null
  p c-down $O down
  p c-logs $O logs web
  p c-flaky $O logs flaky
  p c-gone $C ps
  p c-closed r/bin/netgate say 127.0.0.1 7103
  printf 'services: {a: {image: x, privileged: true}}\n' > c/bad.yml
  p c-bad $A compose -f c/bad.yml config
  C="$A compose -p guard2 -f c/once.yml"
  printf 'services:\n  a: {image: %s, command: sh -c "exit 4"}\n  b: {image: %s, command: "true", depends_on: {a: {condition: service_completed_successfully}}}\n' $D/l $D/l > c/once.yml
  p c-once $C up
  p closed r/bin/netgate say 127.0.0.1 7100
fi
wait

o() { cat "$1.out"; }
t caps "$(grep -E '^(CapPrm|CapEff|CapBnd|CapAmb|NoNewPrivs|Seccomp):' caps.out | tr -d '\t ')" "$(printf 'CapPrm:0000000000000000\nCapEff:0000000000000000\nCapBnd:0000000000000000\nCapAmb:0000000000000000\nNoNewPrivs:1\nSeccomp:2')"
t read-only-root "$(grep -c 'Read-only file system' root.out)" 3
t noexec "$(grep -c '^126$' noexec.out)" 2
lim() { grep "^Max $2" $1.out | tr -s ' ' | sed 's/^Max [a-z ]*//' | cut -d ' ' -f 1,2; }
t core "$(lim core 'core file')" "0 0"
t ulimit "$(lim ulimit processes; lim ulimit 'open files')" "$(printf '4000 5000\n64 64')"
t limits "$(head -5 limits.out)" "$(printf '67108864\n0\n20\n50000 100000\nrbps=max wbps=5242880 riops=900 wiops=max')"
s=$(tail -2 disk.out | head -1) s0=$(head -1 disk.out)
t limits-disk "$(stat -c %s "$HOME/.ig.$$/f") $([ $((s - s0)) -ge 1 ] && [ $((s - s0)) -le 15 ] && echo slow)" "12582912 slow"
t limits-disk-none "$(o disk-no)" "$(printf 'aibox: --device-write-bps /proc:5m: /proc: not on a disk\nrc 2')"
rm -r "$HOME/.ig.$$"
t volume-size "$(o volume)" "$(printf '1\n2048 2048 0\n0\nrc 0')"
t volume-size-more "$(o volume-more)" "$(printf '0\n8192\nrc 0')"
t volume-size-none "$(o volume-none)" "$(printf '0\nrc 0')"
t volume-size-other "$(o volume-other)" "$(printf 'aibox: -b size: /usr: not your directory\nrc 125')"
rm -r "$HOME/.igv.$$"
t limits-ro "$(sed 1,5d limits.out | grep -c 'Read-only file system\|Permission denied')$(grep -c '^box-' limits.out)" 10
t limits-default "$(o default)" "$(printf '2048\nlimited\nrc 0')"
t tmpfs-size "$(o tmpfs)" "$(printf '700\n1\n1048576\n1024 1024 0\nrc 0')"
t tmpfs-noexec "$(grep -c '^126$' tmpdef.out)" 1
t tmpfs-exec "$(grep -c '^0$' tmpexec.out)" 1
t pids-limit "$(grep -c "fork" forks.out | grep -c '^[1-9]')" 1
t memory-limit "$(tail -1 memory.out)$(grep -c survived memory.out)" "rc 1370"
t memory-limit-own "$(kills)" "$kills0"
t memory-limit-tmpfs "$(tail -1 shmem.out)" "rc 137"
t init "$(grep -c ') Z ' init.out)$(tail -1 init.out)" "0rc 7"
t no-chroot "$(grep -c 'Operation not permitted' chroot.out)" 1
t no-hostname "$(grep -c 'Operation not permitted' hostname.out)" 1
t no-kernel-tools "$(o kernel)" "$(printf '755\nend\nrc 0')"
t no-aiosd "$(tail -1 nested.out)" "rc 2"
t too-small "$(tail -1 small.out)" "rc 125"
t bad-size "$(tail -1 bad.out)" "rc 2"
t bad-ulimit "$(tail -1 order.out)" "rc 2"
t term "$(o term)" "rc 143"
t term-no-init "$(o term1)" "rc 143"
t orphan "$(o orphan)" 0
if [ -n "$NG" ]; then
  t publish "$(o published)" "$(printf 'published\nrc 0')"
  t publish-shown "$(o shown)" 1
  t publish-only "$(o inner)" "$(printf 'refused\nrc 1')"
  t first-is-safe "$(o one)" "$(printf 'alive 2\nalive 1\nrc 0')"
  t publish-taken "$(tail -1 taken.out)" "rc 125"
  t net-closed "$(head -4 nolink.out)" "$(printf 'refused\nrefused\nunreachable\nunreachable')"
  t link "$(o link)" "$(printf 'outside\nsecond\nrc 0')"
  t net-host "$(o host)" "$(printf 'outside\nrc 0')"
  t net-none "$(o none)" "$(printf 'unreachable\nrc 1')"
  t bad-publish "$(tail -1 noport.out)" "rc 2"
  t publish-ends "$(o closed)" "$(printf 'refused\nrc 1')"
  t compose-up "$(o c-up)$(o c-page)" "$(printf 'rc 0page\nrc 0')"
  t compose-names "$(cut -d '|' -f 2- c-logs.out | head -4)" "$(printf ' rows\n unknown host\n hello s3 cret me-x\n web')"
  t compose-no-fds "$(cut -d '|' -f 2- c-logs.out | sed -n 5p | tr -d " ")" 10
  t compose-ps "$(tr -s ' ' < c-ps.out | grep -E '^(db|web|flaky) ' | cut -d ' ' -f 1-3 | sed 's/ [0-9]*s$//')" "$(printf 'db running (healthy)\nflaky exited (3)\nweb running')"
  t compose-restart "$(sed -n 's/.*exited with code //p' c-flaky.out | head -3)" "$(printf '3, starting again in 100ms\n3, starting again in 200ms\n3')"
  t compose-same "$(grep -v 'flaky: was not running' c-again.out)$(grep -v flaky c-same.out)" "rc 0rc 0"
  # (flaky は、しくじって起きなおすところなら、つなげる先の知らせも出る)
  t compose-change "$(o c-change | grep -v 'flaky: cannot reach')" "$(printf 'aibox compose: extra: new\naibox compose: web: changed\naibox compose: flaky: not in the file any more, and left as it is (--remove-orphans stops it)\naibox compose: db: cannot reach extra until it starts again (aibox compose restart db)\nrc 0')"
  t compose-changed "$(o c-page3)$(o c-kept)" "$(printf 'new\nrc 0/tmp/same\nrc 0')"
  t compose-udp "$(o c-udp)$(o c-udp2)" "$(printf '172.18.0.5\nrc 0172.17.0.1\nrc 0')"
  t compose-orphans "$(tail -1 c-orphans.out)$(grep -c flaky c-ps2.out)$(grep -c running c-ps2.out)" "rc 004"
  t compose-wrong "$(tail -1 c-wrong.out)$(o c-page4)" "$(printf 'rc 1new\nrc 0')"
  t compose-no-secret-in-args "$(o c-leak)" ""
  t compose-volumes "$(cat c/data/y)" x
  t compose-volume-size "$(o c-size)" "$(printf '4096\nrc 0')"
  t compose-down "$(o c-down)$(tail -1 c-gone.out)$(tail -1 c-closed.out)" "rc 0rc 1rc 1"
  t compose-stops "$(grep -c 'exited with code 143' c-logs.out)" 3
  t compose-exec "$(o c-exec)" "$(printf 'ping\n1000\ndb\nrc 9')"
  t compose-no-args "$(o c-args)" "$(printf 'aibox-init\nrc 0')"
  t compose-exec-stopped "$(tail -1 c-noexec.out)" "rc 125"
  t compose-exec-ends "$(o c-left)" 0
  t compose-restart-one "$(o c-page2)" "$(printf 'page\nrc 0')"
  t compose-refuses "$(o c-bad)" "$(printf 'aibox compose: services.a.privileged: aibox gives no capabilities\nrc 1')"
  t compose-failed "$(grep -c 'b: a exited with code 4; stopping' c-once.out)$(tail -1 c-once.out)" "1rc 1"
else
  echo "skip the network (no netgate)"
fi
# 上限の入れものが残っていない
for i in 1 2 3 4 5 6 7 8 9 10; do
  left=$(ls -d /sys/fs/cgroup/box-* 2>/dev/null | wc -l | tr -d ' ')
  [ "$left" = 0 ] && break
  sleep 0.5
done
t nothing-left "$left" 0

ap image rm localhost/image-guard:1 >/dev/null 2>&1
rm -rf "${XDG_DATA_HOME:-$HOME/.local/share}"/ai.syui.os/compose/guard "${XDG_DATA_HOME:-$HOME/.local/share}"/ai.syui.os/compose/guard2
cd / && rm -rf "$D"
echo "image-guard: $n, $fail failed"
[ "$fail" = 0 ]
