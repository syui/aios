#!/bin/sh
# ainotify を確かめる: aios の中で sh test/ainotify.sh [AINOTIFY [PLUGINS]]。自分だけの置き場で動かし、画面はなくてよい (カードの窓は出せない)
#   PLUGINS (aish-notify のあるディレクトリ) があれば、aish --mcp のツール notify も ($AISH、なければ aish で)
# 見ること:
#   - 動いていなければ、そう言う。バーのアイコンは、ベル、まだ見ていないものがあれば金色の鳴るベル、出さないときは灰色の消したベル
#   - カードは 3 つまで、新しいものが上。同じ ID は同じ場所に上書き (一覧には両方)。--keep でなければ設定の show 秒で消える
#   - 録画中と配信中 (aivideo のようす) は、--live のものだけ。そのあいだ時間では消えず、3 つをこえたら古いものから押し出される。
#     終わったら show 秒で消える。出さない (quiet) はカードを空にして、設定に残る
#   - listen に知らせと消えたものが来る。描けない字は空白に、長いものは切る。入口は自分だけ。砂場の中からは send だけ
#   - --by が atproto の handle (頭の @ はあってもよい) なら handle として、アバターも出す (ailog avatar に聞く)。名前と、砂場の中からの
#     ものは、handle としては出さない。初めての人のカードは、ailog が答えるまで (4 秒まで) 出さない
#   - 自分は ailog でログインしているアカウント。atproto の通知 (ailog notify listen) が知らせになり、atproto off で止まる
#   - follow は ailog watch の行を、人ごとのカードにする。follow を止めれば ailog watch も止まる
#   - 種類 (--kind) と進みぐあい (--progress)。途中のものは一覧に 1 つだけで、ベルを鳴らさず、時刻ははじめのもの。カードに出なければ、わけを言う
#   - run: コマンドのあいだは作業中、終わったら結果。終了コードはコマンドのもの。受け口がなくても動き、殺されたらカードが片づく
#   - wait: 次の知らせまで待つ。もう来ていれば、すぐ。来なければ 1。follow --bg は、頼んだものがいなくなっても、off まで
#   - aish のツール notify: 出す (by、id、keep、live)、ようす、list、clear
# atproto のことは、みな試しの ailog ($D/bin/ailog) が答える (ネットにも、ほんとうのログインにも行かない)
N=${1:-ainotify}
P=${2:-}
D=$(mktemp -d); export XDG_RUNTIME_DIR=$D/run XDG_CONFIG_HOME=$D/config XDG_CACHE_HOME=$D/cache
C=$XDG_CONFIG_HOME/ai.syui.os/notify/config
mkdir -p "$XDG_RUNTIME_DIR" "${C%/*}" "$D/bin"
unset WAYLAND_DISPLAY
# 4x4 の赤い PNG (アバター)
printf '\211\120\116\107\015\012\032\012\000\000\000\015\111\110\104\122\000\000\000\004\000\000\000\004\010\002\000\000\000\046\223\011\051\000\000\000\020\111\104\101\124\170\332\143\170\240\240\000\107\014\304\161\000\340\103\022\001\046\265\110\171\000\000\000\000\111\105\116\104\256\102\140\202' > "$D/face.png"
cat > "$D/bin/ailog" << FAKE
#!/bin/sh
echo "\$*" >> '$D/ailog.args'
case "\$1 \$2" in
  'pds session') [ -f '$D/me' ] || { echo 'not logged in' >&2; exit 1; }; printf '{\\n  "did": "did:plc:me",\\n  "handle": "%s"\\n}\\n' "\$(cat '$D/me')" ;;
  'notify listen') echo \$\$ > '$D/listen.pid'; cat '$D/notes'; exec sleep 600 ;;
  'avatar slow.test') sleep 1; printf '{"cid":"c","did":"did:plc:x","handle":"%s","mime":"image/png","path":"$D/face.png"}\\n' "\$2" ;;
  'avatar never.test') exec sleep 30 ;;
  avatar*) printf '{"cid":"c","did":"did:plc:x","handle":"%s","mime":"image/png","path":"$D/face.png"}\\n' "\$2" ;;
  'watch stay.test') echo \$\$ > '$D/watch.pid'; printf '{"handle":"stay.test","text":"見ている"}\\n'; exec sleep 600 ;;
  watch*) printf '{"handle":"%s","text":"見ている人の %s"}\\n' "\$2" 1 "\$2" 2 ;;
  *) exit 1 ;;
esac
FAKE
chmod 755 "$D/bin/ailog"
case $N in */*) ln -s "$(cd "${N%/*}" && pwd)/${N##*/}" "$D/bin/ainotify" ;; esac
export PATH="$D/bin:$PATH"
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
bar=$!
till '[ -S "$XDG_RUNTIME_DIR/ainotify/door" ]'
till '[ -s "$D/icons" ]'
ok "the icon: a bell" "$(tail -1 "$D/icons")" "$BELL"
"$N" listen > "$D/ev" &
ears=$!
till '"$N" | grep -q "\"listeners\":1"'
mkfifo "$D/pipe"; "$N" listen > "$D/pipe" & left=$!
{ till '"$N" | grep -q "\"listeners\":2"'; } < "$D/pipe"
till '"$N" | grep -q "\"listeners\":1"'; ok "a listener whose reader went away ends, with no note" $? 0
kill $left 2> /dev/null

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
"$N" send --id w --kind busy 取り下げる
"$N" clear w
ok "clear an ongoing one by its ID: gone from the list too" "$(card)$("$N" list | grep -c '"id":"w"')" 0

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

printf 'mode live\npid %s\nsince 0\nfile \nnote \n' $$ > "$XDG_RUNTIME_DIR/aivideo.state"
"$N" send --live 配信1
"$N" send --live 配信2
sleep 1.3
ok "on air: --live cards stay past show seconds" "$(card)" "配信2 配信1 "
"$N" send 見せない
"$N" send --live 配信3
ok "  one not for the stream pushes none out" "$(card)" "配信3 配信2 配信1 "
"$N" send --live 配信4
ok "  over three, the oldest is pushed out" "$(card)" "配信4 配信3 配信2 "
printf 'mode idle\npid 0\n' > "$XDG_RUNTIME_DIR/aivideo.state"
till '[ -z "$(card)" ]'
ok "  after it, gone in show seconds" "$(card)" ""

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

"$N" clear
sleep 0.2
ok "listen: notes and clears" "$(grep -c '"event":"note"' "$D/ev") $(grep -c '"event":"clear"' "$D/ev")" "18 16"
has "  with who and what" "$(grep "\"event\":\"note\"" "$D/ev" | grep "\"id\":\"c\"" | tail -1)" '"by":"syui"'
ok "the door is only mine" "$(stat -c %a "$XDG_RUNTIME_DIR/ainotify" "$XDG_RUNTIME_DIR/ainotify/door" | tr '\n' ' ')" "700 600 "
has "a second one does not start" "$("$N" bar 2>&1)" "already running"

# 種類と進みぐあい
kindof() { "$N" list 1 | grep -o '"kind":"[a-z]*"\|"progress":[0-9]*' | tr '\n' ' '; }
"$N" send --kind ok できた
ok "--kind" "$(kindof)" '"kind":"ok" '
has "  one that is not" "$("$N" send --kind good x 2>&1)" "ok, error, warn or busy"
n0=$("$N" list 100 | wc -l)
"$N" panel 2> /dev/null; "$N" | grep -o '"unread":[0-9]*' > "$D/unread"
"$N" send --id job --kind busy --progress 3/10 はじめ
at=$("$N" list 1 | grep -o '"at":[0-9]*')
sleep 1.3
ok "work going on: on the card until it ends" "$(card)" "はじめ "
"$N" send --id job --kind busy --progress 70% もうすこし
ok "  once in the list" "$("$N" list 100 | wc -l) $(kindof)" "$((n0 + 1)) \"kind\":\"busy\" \"progress\":70 "
ok "  since when it began" "$("$N" list 1 | grep -o '"at":[0-9]*')" "$at"
ok "  the bell does not ring for it" "$("$N" | grep -o '"unread":[0-9]*')" "$(cat "$D/unread")"
"$N" send --id job --kind error だめだった
ok "  the result takes its place" "$("$N" list 100 | wc -l) $(kindof)" "$((n0 + 1)) \"kind\":\"error\" "
has "  a number that is not" "$("$N" send --progress x y 2>&1)" "0..100"
printf 'mode live\npid %s\nsince 0\nfile \nnote \n' $$ > "$XDG_RUNTIME_DIR/aivideo.state"
has "no card on air: it says so" "$("$N" send --json 見せない)" '"shown":false,"why":"on air"'
has "  in words" "$(LANG=C LC_ALL=C "$N" send 見せない 2>&1)" "it is in the list"
has "  a --live one is shown" "$("$N" send --json --live 見せる)" '"shown":true'
printf 'mode idle\npid 0\n' > "$XDG_RUNTIME_DIR/aivideo.state"
"$N" clear

ok "size: 100%" "$("$N" size)" "100%"
"$N" size 160%
ok "  larger, and kept" "$("$N" size) $(grep size "$C")" "160% size 160"
has "  not too large" "$("$N" size 900 2>&1)" "300%"
"$N" size 100

# run: 作業中、結果、終了コード
"$N" run --live sh -c 'sleep 0.6; echo said --live; exit 3' > "$D/ran" 2>&1 &
rp=$!
till '[ "$(kindof)" = "\"kind\":\"busy\" " ]'
has "run: a card while it works" "$("$N")" '"kind":"busy","live":true'
wait $rp
ok "  the status and output are the command's" "$? $(cat "$D/ran")" "3 said --live"
ok "  then how it ended" "$(kindof)" '"kind":"error" '
has "  what, and how long" "$("$N" list 1 | grep -o '"text":.*')" 'exit 3\n'
"$N" run --text ビルド true
ok "  that went well" "$? $(kindof) $("$N" list 1 | grep -o 'ビルド.*0:00')" '0 "kind":"ok"  ビルド\n0:00'
"$N" run no-such-command 2> /dev/null
ok "  no such command: no card" "$? $("$N" list 1 | grep -c no-such)" "127 0"
"$N" run sleep 60 &
rp=$!
till '[ "$(kindof)" = "\"kind\":\"busy\" " ]'
kill -9 $rp 2> /dev/null
till '[ "$(kindof)" = "\"kind\":\"warn\" " ]'
ok "  killed: not at work for ever" "$(kindof)" '"kind":"warn" '
ok "  the command runs without a door too" "$(XDG_RUNTIME_DIR=$D "$N" run sh -c 'echo ran; exit 4' 2> /dev/null; echo $?)" "ran
4"
"$N" clear

# wait
seq=$("$N" | grep -o '"seq":[0-9]*$\|"seq":[0-9]*' | tail -1 | tr -dc 0-9)
t0=$(date +%s)
"$N" wait 1 > "$D/w"
ok "wait: nothing comes" "$? $(cat "$D/w") $(($(date +%s) - t0 < 4))" "1  1"
"$N" wait 20 > "$D/w" &
wp=$!
till '"$N" | grep -q "\"listeners\":2"'
"$N" send --kind busy --id b 途中
"$N" send --by syui 来た
wait $wp
ok "  the next one, not work going on" "$? $(grep -o '"text":"[^"]*"' "$D/w")" '0 "text":"来た"'
"$N" send もうひとつ
ok "  those after a number, at once" "$("$N" wait --after "$seq" 20 | grep -o '"text":"[^"]*"' | tr '\n' ' ')" '"text":"来た" "text":"もうひとつ" '
ok "  a number from before a restart" "$("$N" wait --after 999999 20 | tail -1 | grep -o '"text":"[^"]*"')" '"text":"もうひとつ"'
"$N" clear

"$N" send --keep --id h1 --by ai.test ハンドル
"$N" send --keep --id h2 --by テスト 名前
"$N" send --keep --id h3 --by @ai.test アットつき
till '"$N" | grep -q "\"id\":\"h3\""'
has "a handle: a handle, with its avatar" "$("$N")" '"by":"ai.test","handle":true,"id":"h1"'
has "  a name: not" "$("$N")" '"by":"テスト","handle":false,"id":"h2"'
has "  @ in front: the same handle" "$("$N")" '"by":"ai.test","handle":true,"id":"h3"'
till '"$N" list 1 | grep -q "\"face\""'
has "  the avatar is the file ailog answered" "$("$N" list 1)" "\"face\":\"$D/face.png\""
ok "  asked once" "$(grep -c '^avatar ai.test$' "$D/ailog.args")" 1
"$N" clear
"$N" send --keep --by slow.test 初めての人
ok "someone new: no card until ailog answers" "$(card)" ""
till '[ "$(card)" = "初めての人 " ]'
has "  then the card, with the avatar" "$("$N" list 1)" "\"face\":\"$D/face.png\""
"$N" send --keep --by never.test 答えのない人
sleep 3
ok "  no answer: not yet after 3 s" "$(card)" "初めての人 "
till '[ "$(card)" = "答えのない人 初めての人 " ]'
ok "  shown without it by 4 s" "$(card)" "答えのない人 初めての人 "
"$N" clear

has "not logged in: no me" "$("$N")" '"me":null'
ok "atproto: on by default" "$("$N" atproto)" on
hasnt "  but not listening without a login" "$(cat "$D/ailog.args")" "notify listen"
printf '%s\n' '{"reason":"mention","author":{"did":"did:plc:a","handle":"ai.test"},"text":"メンション"}' \
  '{"reason":"like","author":{"did":"did:plc:a","handle":"ai.test"},"text":""}' \
  '{"reason":"mention","author":{"did":"did:plc:b","handle":"not a handle"},"text":"x"}' > "$D/notes"
echo me.test > "$D/me"
n0=$("$N" list 100 | wc -l)
"$N" atproto off
ok "atproto off: in the settings" "$("$N" atproto) $(grep atproto "$C")" "off atproto off"
"$N" atproto on
till '"$N" | grep -q "\"handle\":\"me.test\""'
till '"$N" | grep -q "\"face\":\"$D/face.png\",\"handle\":\"me.test\""'
has "on again: logged in, me with my avatar" "$("$N")" "\"me\":{\"face\":\"$D/face.png\",\"handle\":\"me.test\"}"
till '[ "$("$N" list 100 | wc -l)" -ge $((n0 + 2)) ]'
has "  notifications become notes" "$("$N" list 2 | head -1)" '"text":"メンション"'
has "  with the avatar" "$("$N" list 2 | head -1)" '"by":"ai.test","face"'
ok "  only handles" "$("$N" list | grep -c 'not a handle')" 0
has "  only mention, reply and quote" "$(grep 'notify listen' "$D/ailog.args")" "notify listen -r mention -r reply -r quote"
"$N" atproto off
till '! kill -0 "$(cat "$D/listen.pid")" 2> /dev/null'
ok "  off: ailog notify listen stops" "$(kill -0 "$(cat "$D/listen.pid")" 2> /dev/null && echo running)" ""
"$N" clear

has "follow: from ailog watch" "$("$N" follow syui.test ai.test.chat 2>&1)" "ailog watch ended"
has "  watch, with the collection" "$(grep '^watch' "$D/ailog.args")" "watch syui.test -c ai.test.chat -i 3"
ok "  one card per person, the newest" "$(card)" "見ている人の 2 "
has "  as the handle" "$("$N")" '"by":"syui.test","handle":true,"id":"follow:syui.test","keep":true,"live":true'
"$N" clear
"$N" follow stay.test > /dev/null 2>&1 &
fp=$!
till '[ -s "$D/watch.pid" ] && "$N" | grep -q 見ている'
kill $fp
till '! kill -0 "$(cat "$D/watch.pid")" 2> /dev/null'
ok "  follow stopped: ailog watch stops too" "$(kill -0 "$(cat "$D/watch.pid")" 2> /dev/null && echo running)" ""
"$N" clear

rm -f "$D/watch.pid"
"$N" follow --bg stay.test ai.test.chat
till '[ -s "$D/watch.pid" ] && "$N" | grep -q 見ている'
ok "follow --bg: nobody has to stay" "$(card)" "見ている "
has "  it says whom" "$("$N" follow)" '"collection":"ai.test.chat","every":3,"names":"stay.test"'
has "  only handles" "$("$N" follow --bg -- -x 2>&1)" "handles"
"$N" follow off
till '! kill -0 "$(cat "$D/watch.pid")" 2> /dev/null'
ok "  off: ailog watch stops" "$("$N" follow) $(kill -0 "$(cat "$D/watch.pid")" 2> /dev/null && echo running)" "null "
"$N" follow --bg gone.test
till '"$N" follow | grep -q error'
has "  ailog watch ended: it says why" "$("$N" follow)" '"error":"'
"$N" follow off
"$N" clear

if [ -n "$P" ] && [ -x "$P/aish-notify" ]; then
  mkdir -p "$D/plug" && cp "$P/aish-notify" "$D/plug/" && echo 'plugin aish-notify' > "$D/n.rc"
  # aish --mcp に JSON-RPC の行を渡して、答えの行 (1 行に 1 つ)
  mcp() {
    { printf '%s\n' '{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}'
      i=1; for a; do printf '{"jsonrpc":"2.0","id":%s,"method":"tools/call","params":{"name":"notify","arguments":%s}}\n' $i "$a"; i=$((i + 1)); done
    } | AISH_PLUGIN_PATH="$D/plug" HOME="$D" "${AISH:-aish}" --mcp "$D/n.rc" 2> "$D/mcp.err"
  }
  out=$(mcp '{"text":"ツールから","by":"ai.test","id":"t1","keep":true}' '{"text":"-n も字","keep":true,"live":true}' '{}' '{"list":2}')
  till '[ "$(card)" = "-n も字 ツールから " ]'
  ok "aish notify: send, the text as it is" "$(card)" "-n も字 ツールから "
  has "  by a handle" "$("$N")" '"by":"ai.test","handle":true,"id":"t1","keep":true'
  has "  live" "$("$N")" '"keep":true,"live":true'
  has "  with nothing: the state" "$(echo "$out" | grep '"id":3,')" '\"on_air\":false'
  has "  list" "$(echo "$out" | grep '"id":4,')" '\"notes\":[{'
  mcp '{"clear":"t1"}' > /dev/null
  ok "  clear ID" "$(card)" "-n も字 "
  mcp '{"clear":"all"}' > /dev/null
  ok "  clear all" "$(card)" ""
  ok "  no errors" "$(echo "$out" | grep -c '"isError":true')" 0
  # 1 つのつながりで: 途中と結果、出なかったわけ、ほかの人の知らせを待つ
  { sleep 1; "$N" send --by syui みてるよ; } &
  out=$(mcp '{"text":"つくっている","id":"j","kind":"busy","progress":40}' '{"text":"できた","id":"j","kind":"ok"}' '{"wait_ms":20000}' '{"wait_ms":100}' '{}')
  has "  how far" "$(echo "$out" | grep '"id":1,')" '\"shown\":true'
  has "  wait: what others said, not its own" "$(echo "$out" | grep '"id":3,')" 'みてるよ'
  hasnt "    " "$(echo "$out" | grep '"id":3,')" 'できた'
  has "    once" "$(echo "$out" | grep '"id":4,')" '\"notes\":[]'
  printf 'mode live\npid %s\nsince 0\nfile \nnote \n' $$ > "$XDG_RUNTIME_DIR/aivideo.state"
  has "  not shown: it says so" "$(mcp '{"text":"見せない"}' | grep '"id":1,')" '\"why\":\"on air\"'
  printf 'mode idle\npid 0\n' > "$XDG_RUNTIME_DIR/aivideo.state"
  out=$(mcp '{"follow":"syui.test","collection":"ai.test.chat","wait_ms":20000}' '{"follow":"off"}')
  has "  follow and wait: what they wrote" "$(echo "$out" | grep '"id":1,')" '見ている人の'
  has "    and stop" "$(echo "$out" | grep '"id":2,')" '\"follow\":null'
  "$N" clear
fi

if command -v aibox > /dev/null; then
  box() { aibox -w "$XDG_RUNTIME_DIR" -- "$N" "$@" 2>&1; }
  ok "from a sandbox: send" "$(box send --keep --by ai.test 箱から; card)" "箱から "
  has "  not as a handle" "$("$N")" '"by":"ai.test","handle":false'
  has "  not the state" "$(box)" "refused"
  has "  not the list" "$(box list)" "refused"
  has "  not listen" "$(box listen)" "refused"
  has "  not clear" "$(box clear)" "refused"
  has "  not quiet" "$(box quiet on)" "refused"
  has "  not atproto" "$(box atproto on)" "refused"
  has "  not follow" "$(box follow --bg syui.ai)" "refused"
fi
kill $ears $bar 2> /dev/null
sleep 0.2
# gone.test の見張りは、終わったことを言う
hasnt "no errors but the missing screen" "$(grep -v 'Wayland\|ailog watch ended' "$D/err")" "ainotify"
rm -rf "$D"
echo "ainotify: $bad failed"
[ $bad = 0 ]
