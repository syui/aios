#!/bin/sh
# aios crash: 落ちたプログラムが、なぜ、どの関数のどの行で落ちたかを、aiosd が残して読めるか (aios の中で。sudo が要る)
#   sh crash.sh CRASHME    CRASHME は test/crashme.c を -g で作ったもの、crashme.c は隣に (行の番号を見る)
#   sh crash.sh            CI の VM で: 両方を http://10.0.2.2:8000/ から (test/vm-ctests.sh build が作る)
# しくじった数を終了コードで返す
me=$1
if [ -z "$me" ]; then
  me=/tmp/crashme
  fetch http://10.0.2.2:8000/bin/crashme -o $me > /dev/null 2>&1 && fetch http://10.0.2.2:8000/crashme.c -o $me.c > /dev/null 2>&1 && chmod +x $me || { echo "FAIL cannot fetch crashme"; exit 1; }
fi
src=${me%/*}/crashme.c
bad=0
say() { [ "$1" = 0 ] && echo "ok   $2" || { echo "FAIL $2: $3"; bad=$((bad + 1)); }; }
# has NAME TEXT WANT...: みな TEXT にあるか
has() {
  name=$1 text=$2 miss=
  shift 2
  for w; do case $text in *"$w"*) ;; *) miss="$miss [$w]" ;; esac; done
  [ -z "$miss" ]
  say $? "$name" "no$miss in: $text"
}
# カーネルが残すのは 5 秒に 10 まで (kernel/src/signal.rs の report_allowed) なので、こえないように 1 つずつ間をあける
# aiosd が残すまで (15 秒まで) 待って、見せる
kept() {
  sleep 0.5
  i=0
  while [ $i -lt 150 ]; do
    f=$(grep -l "\"cmd\":\"$1\"" /var/log/crash/*.json 2> /dev/null | tail -1)
    [ -n "$f" ] && break
    sleep 0.1
    i=$((i + 1))
  done
  f=${f##*/}
  [ -n "$f" ] && aios crash "${f%.json}"
}
div=
[ "$(uname -m)" = x86_64 ] && div='div:integer division by zero'
for how in ${div:+"$div"} null:'a null pointer: write at 0x10' call0:'a call through a null function pointer' deep:'the stack overflowed' abort:'abort()' \
  ro:'no right to write' gone:'memory that was already unmapped' bus:'a mapped file that got shorter' ill:'an illegal instruction'; do
  h=${how%%:*}
  "$me" "$h" 2> /dev/null
  lines=$(grep -n "/\* $h \*/" "$src" | cut -d: -f1)
  # (ill は CPU ごとに 1 行ずつ。x86_64 が先)
  case $(uname -m) in x86_64) line=${lines%%[!0-9]*} ;; *) line=${lines##*[!0-9]} ;; esac
  # (deep は、覚えるスタックが deep だけでいっぱいになる)
  [ "$h" = deep ] && up="more)" || up="main+"
  has "$h" "$(kept "$me $h")" "${how#*:}" "crashme.c:$line)" "$([ "$h" = deep ] || echo middle+)" "$up"
done
"$me" thread 2> /dev/null
has thread "$(kept "$me thread")" "a null pointer" inner+ "(it had 2)"
# 秘密を持てるプログラム (setuid) は、スタックを残さない
sudo -n install -m 4755 "$me" /usr/bin/crashsuid && crashsuid null 2> /dev/null
out=$(kept "crashsuid null")
has "setuid" "$out" "a null pointer" "the stack is not kept"
case $out in *middle+*) say 1 "setuid keeps no callers" "$out" ;; esac
sudo -n rm -f /usr/bin/crashsuid
# サービス: 名前がつき、health は warn、くりかえしは 1 つにまとまる
sudo -n install -m 755 "$me" /usr/bin/crashsvc
printf '[Unit]\nDescription=falls\n[Service]\nExecStart=/usr/bin/crashsvc null\nRestart=always\nRestartSec=1\n' | sudo -n tee /etc/systemd/system/crashsvc.service > /dev/null
sudo -n systemctl daemon-reload
sudo -n systemctl start crashsvc
i=0
until aios crash crashsvc 2> /dev/null | grep -q 'times the same' || [ $i -gt 100 ]; do sleep 0.2; i=$((i + 1)); done
sudo -n systemctl stop crashsvc
has "a service that keeps falling" "$(aios crash crashsvc)" "service crashsvc" "times the same" "inner+"
[ "$(grep -l '"name":"crashsvc"' /var/log/crash/*.json | wc -l)" = 1 ]
say $? "one record for them all" "$(ls /var/log/crash)"
has "health warns" "$(aios health)" "warn  crash" "the last service: crashsvc"
# サービスのしくじりのわけ (aios why) は、落ちたところまで言う
has "aios why says where" "$(aios why crashsvc)" "killed by SIGSEGV" "inner+" "[aios crash "
sudo -n rm -f /etc/systemd/system/crashsvc.service /usr/bin/crashsvc
sudo -n systemctl daemon-reload
# ほかの人には見えない
sudo -n useradd -m crashother
has "root and wheel only" "$(sudo -n su crashother -c 'aios crash; cat /var/log/crash/*.json' 2>&1)" "no crash that you may see" "ermission denied"
sudo -n userdel -r crashother
# AI のシェル (aish --mcp) は、その場でわけを言う
has "aish --mcp says why" "$( (printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}' "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"run\",\"arguments\":{\"cmd\":\"$me null\"}}}"; sleep 4) | aish --mcp 2> /dev/null | tail -1)" "crash: a null pointer: write at 0x10, in inner+"
# aiosd は、次に落ちるものを POLLPRI だけで待って眠る。aiwatch が、それを「起こしが消えた」と見まちがえない (前は見まちがえて、
# health に出し、/var/lib/aiwatch に書いていた。CI の fullroot は、そのあいだの空きブロックの数でしくじった)
seen=$(sudo -n grep '"name":"aiosd"' /var/log/aiwatch.service.log 2> /dev/null | tail -1)
[ -z "$seen" ]
say $? "aiwatch does not blame aiosd" "$seen"
echo "crash.sh: $bad failed"
exit $bad
