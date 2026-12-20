#!/bin/sh
# ainotify を確かめる: aios の中で sh test/ainotify.sh [AINOTIFY]。自分だけの置き場で動かし、画面はなくてよい (カードの窓は出せない)
# 見ること:
#   - 動いていなければ、そう言う。バーのアイコンは、ベル、まだ見ていないものがあれば金色の鳴るベル、出さないときは灰色の消したベル
#   - カードは 3 つまで、新しいものが上。同じ ID は同じ場所に上書き (一覧には両方)。--keep でなければ設定の show 秒で消える
#   - 録画中と配信中 (aivideo のようす) は、--live のものだけ。出さない (quiet) はカードを空にして、設定に残る
#   - listen に知らせと消えたものが来る。描けない字は空白に、長いものは切る。入口は自分だけ。砂場の中からは send だけ
#   - --by が atproto の handle (頭の @ はあってもよい) なら handle として、アバターも出す (覚えたものを置いておき、ネットには
#     行かない)。名前と、砂場の中からのものは、handle としては出さない
N=${1:-ainotify}
D=$(mktemp -d); export XDG_RUNTIME_DIR=$D/run XDG_CONFIG_HOME=$D/config XDG_CACHE_HOME=$D/cache
C=$XDG_CONFIG_HOME/ai.syui.os/notify/config
mkdir -p "$XDG_RUNTIME_DIR" "${C%/*}"
unset WAYLAND_DISPLAY
BELL=$(printf '\363\260\202\232') RING=$(printf '\363\260\202\236') OFF=$(printf '\363\260\202\233')
bad=0
ok() { if [ "$2" = "$3" ]; then echo "ok $1"; else echo "FAIL $1: '$2', not '$3'"; bad=$((bad + 1)); fi; }
has() { case "$2" in *"$3"*) echo "ok $1" ;; *) echo "FAIL $1: no '$3' in '$2'"; bad=$((bad + 1)) ;; esac; }
hasnt() { case "$2" in *"$3"*) echo "FAIL $1: '$3' in '$2'"; bad=$((bad + 1)) ;; *) echo "ok $1" ;; esac; }
till() { n=0; until eval "$1"; do n=$((n + 1)); [ $n -gt 100 ] && return 1; sleep 0.05; done; }
# カードに出ている字 (上から)
card() { "$N" | grep -o '"text":"[^"]*"' | sed 's/"text":"//; s/"$//' | tr '\n' ' '; }

has "not running: it says so" "$("$N" send x 2>&1; echo " $?")" "not running"
echo "show 1" > "$C"
"$N" bar > "$D/icons" 2> "$D/err" &
till '[ -S "$XDG_RUNTIME_DIR/ainotify/door" ]'
till '[ -s "$D/icons" ]'
ok "the icon: a bell" "$(tail -1 "$D/icons")" "$BELL"
"$N" listen > "$D/ev" &
till '"$N" | grep -q "\"listeners\":1"'

"$N" send --keep 一つ目
ok "send: on the card" "$(card)" "一つ目 "
till '[ "$(tail -1 "$D/icons")" = "#f5c518 $RING" ]'
ok "  the icon rings until it is seen" "$(tail -1 "$D/icons")" "#f5c518 $RING"
"$N" send --keep --id c --by syui 二つ目
"$N" send --keep 三つ目
"$N" send --keep --id c --by syui 上書き
ok "the same ID: the same place" "$(card)" "三つ目 上書き 一つ目 "
ok "  and both are in the list" "$("$N" list | grep -c '"id":"c"')" 2
"$N" send --keep 四つ目
ok "three cards at most, the newest on top" "$(card)" "四つ目 三つ目 上書き "
ok "  the list has all" "$("$N" list | wc -l | tr -d ' ')" 5
"$N" clear c
ok "clear ID" "$(card)" "四つ目 三つ目 "
"$N" clear
ok "clear" "$(card)" ""
ok "  the list stays" "$("$N" list 2)" "$("$N" list | tail -2)"

"$N" send すぐ消える
"$N" send --keep 残る
ok "not kept: on the card a while" "$(card)" "残る すぐ消える "
sleep 1.3
ok "  then gone (show 1)" "$(card)" "残る "
"$N" clear

printf 'mode live\npid %s\nsince 0\nfile \nnote \n' $$ > "$XDG_RUNTIME_DIR/aivideo.state"
"$N" send --keep 見せない
"$N" send --keep --live 配信の
ok "on air: only --live" "$(card)" "配信の "
has "  and it says so" "$("$N")" '"on_air":true'
sleep 0.2
printf 'mode idle\npid 0\n' > "$XDG_RUNTIME_DIR/aivideo.state"
ok "off air: both" "$(card)" "配信の 見せない "
"$N" clear

"$N" quiet on
ok "quiet: on" "$("$N" quiet) $(cat "$C" | grep quiet)" "on quiet on"
"$N" send --keep 静か
ok "  nothing on the card" "$(card)" ""
has "  but in the list" "$("$N" list 1)" '"text":"静か"'
till '[ "$(tail -1 "$D/icons")" = "#8a93a8 $OFF" ]'
ok "  the icon: a grey bell, off" "$(tail -1 "$D/icons")" "#8a93a8 $OFF"
"$N" quiet off
ok "quiet: off" "$("$N" quiet)" off

printf 'a\033[31mb\001c\n2 行目' | "$N" send --keep
has "control characters become spaces, a line break stays" "$("$N" list 1)" '"text":"a [31mb c\n2 行目"'
"$N" clear
"$N" send --keep "$(head -c 3000 /dev/zero | tr '\0' 'x')"
ok "long text is cut" "$("$N" list 1 | grep -o 'x\{2,\}' | wc -c | tr -d ' ')" 501
has "nothing to send" "$(printf ' \n' | "$N" send 2>&1)" "nothing to send"

sleep 0.2
ok "listen: notes and clears" "$(grep -c '"event":"note"' "$D/ev") $(grep -c '"event":"clear"' "$D/ev")" "12 8"
has "  with who and what" "$(grep "\"event\":\"note\"" "$D/ev" | grep "\"id\":\"c\"" | tail -1)" '"by":"syui"'
ok "the door is only mine" "$(stat -c %a "$XDG_RUNTIME_DIR/ainotify" "$XDG_RUNTIME_DIR/ainotify/door" | tr '\n' ' ')" "700 600 "
has "a second one does not start" "$("$N" bar 2>&1)" "already running"

F=$XDG_CACHE_HOME/ai.syui.os/notify/avatar
mkdir -p "$F"
{ printf 'P6\n64 64\n255\n'; head -c 12288 /dev/zero; } > "$F/ai.test.ppm"
"$N" send --keep --id h1 --by ai.test ハンドル
"$N" send --keep --id h2 --by テスト 名前
"$N" send --keep --id h3 --by @ai.test アットつき
has "a handle: a handle, with its avatar" "$("$N")" '"by":"ai.test","handle":true,"id":"h1"'
has "  a name: not" "$("$N")" '"by":"テスト","handle":false,"id":"h2"'
has "  @ in front: the same handle" "$("$N")" '"by":"ai.test","handle":true,"id":"h3"'
ok "  from what it remembered" "$(wc -c < "$F/ai.test.ppm" | tr -d ' ')" 12301
"$N" clear

if command -v aibox > /dev/null; then
  box() { aibox -w "$XDG_RUNTIME_DIR" -- "$N" "$@" 2>&1; }
  ok "from a sandbox: send" "$(box send --keep --by ai.test 箱から; card)" "箱から "
  has "  not as a handle" "$("$N")" '"by":"ai.test","handle":false'
  has "  not the state" "$(box)" "refused"
  has "  not the list" "$(box list)" "refused"
  has "  not listen" "$(box listen)" "refused"
  has "  not clear" "$(box clear)" "refused"
  has "  not quiet" "$(box quiet on)" "refused"
fi
kill %2 %1 2> /dev/null
sleep 0.2
hasnt "no errors but the missing screen" "$(grep -v 'Wayland' "$D/err")" "ainotify"
rm -rf "$D"
echo "ainotify: $bad failed"
[ $bad = 0 ]
