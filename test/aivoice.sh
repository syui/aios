#!/bin/sh
# aivoice を確かめる: aios の中で sh test/aivoice.sh [AIVOICE]。自分だけの置き場で動かし、音は出さない (鳴らすかわりにファイルへ)
# 見ること:
#   - 3 つの声の形が同じ音になる。できごとは queued、start、sound、end の順で、字の時刻と音の大きさが付く
#   - 頼まれた順に 1 つずつ。stop は、鳴っているものも待っているものもとめて、すぐ次が話せる
#   - 声の元: つないだもの (2 つの文を、順番を入れかえて返しても合う。途中でいなくなったら、待たせない)、設定のコマンド、なし (できごとだけ)
#   - プログラムが新しくなったら、話しおわってから、だれも切らずに、同じプロセスのまま新しいものになる
#   - 音量。鳴らすものがしくじったら、そう言う。砂場の中からは say とようすだけ。入口は自分だけ (0700 と 0600)
V=${1:-aivoice}
D=$(mktemp -d); export XDG_RUNTIME_DIR=$D/run XDG_CONFIG_HOME=$D/config
C=$XDG_CONFIG_HOME/ai.syui.os/voice/config
mkdir -p "$XDG_RUNTIME_DIR" "${C%/*}"
bad=0
ok() { if [ "$2" = "$3" ]; then echo "ok $1"; else echo "FAIL $1: '$2', not '$3'"; bad=$((bad + 1)); fi; }
has() { case "$2" in *"$3"*) echo "ok $1" ;; *) echo "FAIL $1: no '$3' in '$2'"; bad=$((bad + 1)) ;; esac; }
sum() { md5sum < "$1" | cut -d' ' -f1; }
# 待つ: コマンドが本当になるまで (5 秒)
till() { t=0; until eval "$1"; do t=$((t + 1)); [ $t -gt ${2:-100} ] && return 1; sleep 0.05; done; }
# 入れかえて見るので、写しを使う
mkdir "$D/bin"; cp "$(command -v "$V")" "$D/bin/aivoice"; V=$D/bin/aivoice
echo "player cat > $D/out" > "$C"

# 0.5 秒の音 (48000 バイト) を 3 つの形で。はじめのバイトは { (生の音を JSON とまちがえないか)
{ printf '{\377'; head -c 47998 /dev/urandom; } > "$D/a"
{ printf 'RIFF\0\0\0\0WAVEfmt \020\0\0\0\001\0\001\0\200\273\0\0\0\167\001\0\002\0\020\0data\0\0\0\0'; cat "$D/a"; } > "$D/a.wav"
for i in 0 1 2 3; do
  printf '{"audio_base64":"%s","alignment":{"characters":["%s"],"character_start_times_seconds":[0.%s],"character_end_times_seconds":[0.%s5]},"normalized_alignment":null}\n' \
    "$(dd if="$D/a" bs=12000 skip=$i count=1 2>/dev/null | base64 | tr -d '\n')" $i $i $i
done > "$D/a.jsonl"
"$V" listen > "$D/ev" &
till '"$V" | grep -q "\"listeners\":1"'
mkfifo "$D/pipe"; "$V" listen > "$D/pipe" & left=$!
{ till '"$V" | grep -q "\"listeners\":2"'; } < "$D/pipe"
till '"$V" | grep -q "\"listeners\":1"'; ok "a listener whose reader went away ends, with no event" $? 0
kill $left 2> /dev/null
for f in a a.wav a.jsonl; do
  "$V" play --by me --text "音 $f" < "$D/$f" > "$D/says" 2>&1; ok "play $f" "$? $(sum "$D/out")" "0 $(sum "$D/a")"
done
sleep 0.1
ok "events in order" "$(sed 's/.*"event":"\([a-z]*\)".*/\1/' "$D/ev" | uniq | tr '\n' ' ')" "queued start sound end queued start sound end queued start sound end "
has "start says who, what and when" "$(grep '"start"' "$D/ev" | tail -1)" '"by":"me","event":"start"'
has "  " "$(grep '"start"' "$D/ev" | tail -1)" '"text":"音 a.jsonl"'
ok "characters and their times" "$(grep -o '\["[0-3]",[0-9]*,[0-9]*\]' "$D/ev" | tr '\n' ' ')" '["0",0,50] ["1",100,150] ["2",200,250] ["3",300,350] '
ok "a loudness 60 times a second" "$(grep '"id":'"$(grep '"a.jsonl\|音 a.jsonl' "$D/ev" | tail -1 | sed 's/.*"id":\([0-9]*\).*/\1/')"',' "$D/ev" | grep -o '"levels":\[[^]]*\]' | grep -o '0\.[0-9]*' | wc -l | tr -d ' ')" 30
printf 'RIFF\0\0\0\0WAVEfmt \020\0\0\0\001\0\002\0\200\273\0\0\0\167\001\0\002\0\020\0data\0\0\0\0' | "$V" play > "$D/says" 2>&1
has "a wav of another shape is refused" "$(cat "$D/says")" "only 16 bit"

"$V" play --with '{"act":"wave"}' < "$D/a" > /dev/null 2>&1
has "what goes with it" "$(grep '"start"' "$D/ev" | tail -1)" '"with":{"act":"wave"}'
"$V" listen --ahead 130 > "$D/ev3" & early=$!
till '"$V" | grep -q "\"listeners\":2"'
"$V" play < "$D/a" > /dev/null 2>&1
has "a listener that wants to know earlier" "$(grep '"start"' "$D/ev")" '"in_ms":130'
ok "  makes the voice wait" "$(head -c 9600 "$D/out" | tr -d '\0' | wc -c | tr -d ' ') $(tail -c +9601 "$D/out" | md5sum | cut -d' ' -f1)" "0 $(sum "$D/a")"
kill $early
"$V" volume 50; ok "volume" "$("$V" volume)" 50
printf '\020\0\360\377' | "$V" play > /dev/null 2>&1
ok "  half" "$(od -An -td2 "$D/out" | tr -s ' ')" " 8 -8"
"$V" volume 100

ok "captions: off, until asked" "$("$V" caption; "$V" caption on; "$V" caption)" "off
on"
has "  only on or off" "$("$V" caption maybe 2>&1)" "on or off"
"$V" play --text "画面がなくても鳴る" < "$D/a" > /dev/null 2>&1; ok "  no screen: the voice is heard all the same" "$? $(sum "$D/out")" "0 $(sum "$D/a")"
"$V" caption off

# 1 つずつ、頼まれた順に
echo "player cat >> $D/all; sleep 0.3; echo . >> $D/all" > "$C"
for i in 1 2 3; do echo "$i$i" | "$V" play > /dev/null 2>&1 & sleep 0.1; done
till '[ "$(wc -l < "$D/all")" = 6 ]'
ok "one at a time, in order" "$(tr -d '\n' < "$D/all")" "11.22.33."

# とめる
echo "player exec sleep 30" > "$C"
"$V" play --text long < "$D/a" > /dev/null 2>&1 & one=$!
till '"$V" | grep -q "\"text\":\"long\""'
"$V" play --text next < "$D/a" > /dev/null 2>&1 & two=$!
till '"$V" | grep -q "\"waiting\":1"'
ok "stop" "$("$V" stop)" '{"stopped":2}'
wait $one; ok "  ends the one that is heard" $? 0
wait $two; ok "  and the one that waits" $? 0
echo "player cat > $D/out" > "$C"
"$V" play < "$D/a" > /dev/null 2>&1; ok "  and the next one is heard" "$(sum "$D/out")" "$(sum "$D/a")"
echo "player echo no card here >&2; exit 3" > "$C"
has "a player that fails" "$("$V" play < "$D/a" 2>&1)" "no card here"

# 声の元: なし、コマンド、つないだもの
echo "player cat > $D/out" > "$C"
has "no source: no sound, but events" "$("$V" say -w あ 2>&1)" "silent: no voice source"
has "  for the subtitles" "$(tail -2 "$D/ev" | head -1)" '"silent":true'
printf 'player cat > %s/out\nsource cat > %s/said; cat %s/a.jsonl\n' "$D" "$D" "$D" > "$C"
"$V" say -w こんにちは; ok "a command as the source" "$? $(cat "$D/said") $(sum "$D/out")" "0 こんにちは $(sum "$D/a")"
printf '%s\n' 'あ' '{"text":"い \"う\"","by":"me","with":{"act":"hop"}}' | "$V" say -w; ok "  lines from the input" "$? $(cat "$D/said")" '0 い "う"'
has "    with who and what" "$(grep '"start"' "$D/ev" | tail -1)" '"by":"me"'
printf 'player cat > %s/out\nsource echo no key here >&2; exit 4\n' "$D" > "$C"
has "  that fails" "$("$V" say -w あ 2>&1)" "the source failed: no key here"
mkfifo "$D/jobs" "$D/made"
"$V" source < "$D/made" > "$D/jobs" & src=$!
exec 3> "$D/made" 4< "$D/jobs"
till '"$V" | grep -q "\"source\":\"connected\""'
echo "player cat >> $D/two" > "$C"
"$V" say -w ひとつ & one=$!
read -r j1 <&4
"$V" say -w ふたつ & two=$!
read -r j2 <&4
has "a connected source is asked" "$j1 $j2" '"text":"ひとつ"'
id() { echo "$1" | sed 's/.*"id":\([0-9]*\).*/\1/'; }
printf '{"id":%s,"audio_base64":"MjIyCg=="}\n{"id":%s,"done":true}\n{"id":%s,"audio_base64":"MTE="}\n{"id":%s,"audio_base64":"MQo="}\n{"id":%s,"done":true}\n' "$(id "$j2")" "$(id "$j2")" "$(id "$j1")" "$(id "$j1")" "$(id "$j1")" >&3
wait $one; a=$?; wait $two; ok "  and may answer in another order" "$a $? $(od -An -c "$D/two" | tr -s ' ')" "0 0 $(printf '111\n222\n' | od -An -c | tr -s ' ')"
pid=$(for p in /proc/[0-9]*; do [ "$(readlink $p/exe)" = "$V" ] && grep -qz '^run$' $p/cmdline && echo "${p#/proc/}"; done)
echo "player cat > /dev/null; sleep 11" > "$C"
"$V" say -w ながい & one=$!
read -r j1 <&4; printf '{"id":%s,"audio_base64":"MTE="}\n{"id":%s,"done":true}\n' "$(id "$j1")" "$(id "$j1")" >&3
cp "$V" "$D/bin/new"; mv "$D/bin/new" "$V"
wait $one; has "a newer program: not while it speaks" "$? $(readlink "/proc/$pid/exe")" "0 $V (deleted)"
till '[ "$(readlink "/proc/$pid/exe")" = "$V" ]' 600; ok "  then it becomes the new one" $? 0
has "  nobody was cut" "$("$V")" '"listeners":1,"source":"connected"'
echo "player cat > $D/out" > "$C"
"$V" say -w あたらしい & one=$!
read -r j2 <&4; printf '{"id":%s,"audio_base64":"MTE="}\n{"id":%s,"done":true}\n' "$(id "$j2")" "$(id "$j2")" >&3
wait $one; ok "  the same source is asked" "$? $(cat "$D/out")" "0 11"
[ "$(id "$j2")" -gt "$(id "$j1")" ]; ok "  the numbers go on" $? 0
till 'grep -q "\"end\".*\"id\":$(id "$j2")[,}]" "$D/ev"'; ok "  and the same listener hears it" $? 0
"$V" say -w みっつ > /dev/null 2> "$D/says" & one=$!
read -r j3 <&4
exec 3>&-; kill $src 2> /dev/null
wait $one; has "  and may go away" "$(cat "$D/says")" "went away"
ok "the door is only mine" "$(stat -c %a "$XDG_RUNTIME_DIR/aivoice" "$XDG_RUNTIME_DIR/aivoice/door" | tr '\n' ' ')" "700 600 "

if command -v aibox > /dev/null; then
  box() { aibox -w "$XDG_RUNTIME_DIR" -w "$D" -- "$V" "$@" 2>&1; }
  has "from a sandbox: the state" "$(box)" '"waiting":0'
  has "  and say" "$(box say -w あ)" "silent"
  has "  not stop" "$(box stop)" "refused"
  has "  not listen" "$(box listen)" "refused"
  has "  not play" "$(box play < "$D/a")" "refused"
  has "  nor be the source" "$(box source < /dev/null)" "refused"
fi
kill %1 2> /dev/null
pid=$(for p in /proc/[0-9]*; do tr '\0' ' ' < $p/cmdline 2> /dev/null | grep -q 'aivoice run $' && grep -qz "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" $p/environ 2> /dev/null && echo "${p#/proc/}"; done)
[ -n "$pid" ] && kill $pid
rm -rf "$D"
echo "aivoice: $bad failed"
[ $bad = 0 ]
