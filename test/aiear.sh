#!/bin/sh
# aiear を確かめる: aios の中で sh test/aiear.sh [AIEAR [AIVOICE]]。自分だけの置き場で動かし、マイクも、音も、画面も使わない
# 見ること:
#   - スイッチは 1 つで、起きたときは off。耳には on と off が届き、off のあいだに来た文は捨てる
#   - 名前を呼ばれた文だけが頭に届き、そのあとは呼ばなくてもよく、stay 秒で閉じる。呼ばれていない文は、できごとにも出さない
#   - 話しているあいだ: 自分の声とうなずきは捨てる。とめて で声と頭がとまる。ほかの話なら、声をとめて渡す
#   - 話しかけた文は、答えおわるまでカード (ainotify) に。録画中と配信中は出さず、返事の字幕もつけない。show live なら出す
#   - プログラムが新しくなったら、だれも切らずに、同じプロセスのまま新しいものになる。スイッチとモードはそのまま
#   - とめられた文は、声の元にも伝わる。バーのアイコン。砂場の中からは、ようすだけ。入口は自分だけ (0700 と 0600)
E=${1:-aiear}; V=${2:-aivoice}
D=$(mktemp -d); export XDG_RUNTIME_DIR=$D/run XDG_CONFIG_HOME=$D/config PATH=$D/bin:$PATH
mkdir -p "$D/run" "$D/bin" "$D/config/ai.syui.os/ear" "$D/config/ai.syui.os/voice"
case $V in */*) ln -s "$(cd "${V%/*}" && pwd)/${V##*/}" "$D/bin/aivoice"; V=aivoice ;; esac
bad=0
ok() { if [ "$2" = "$3" ]; then echo "ok $1"; else echo "FAIL $1: '$2', not '$3'"; bad=$((bad + 1)); fi; }
has() { case "$2" in *"$3"*) echo "ok $1" ;; *) echo "FAIL $1: no '$3' in '$2'"; bad=$((bad + 1)) ;; esac; }
till() { t=0; until eval "$1"; do t=$((t + 1)); [ $t -gt ${2:-100} ] && return 1; sleep 0.05; done; }
state() { "$E" | grep -q "\"$1\":$2"; }
hear() { printf '{"text":"%s","from":%s,"to":%s}\n' "$1" "${2:-50}" "${3:-0}" >&3; }
last() { sed -n '$p' "$1"; }
printf 'stay 2\nstop とめて やめて\n' > "$D/config/ai.syui.os/ear/config"
printf '#!/bin/sh\necho "$*" >> "%s/cards"\n' "$D" > "$D/bin/ainotify"; chmod +x "$D/bin/ainotify"; : > "$D/cards"
echo "player exec sleep 30" > "$D/config/ai.syui.os/voice/config"
# 入れかえて見るので、写しを使う
cp "$(command -v "$E")" "$D/bin/aiear"; E=$D/bin/aiear

has "the settings: mine over the others" "$("$E" config | tr '\n' ' ')" 'stay 2 stop とめて やめて '
has "off at first" "$("$E")" '"on":false'
has "  everything" "$("$E")" '"mode":"free"'
has "a mode there is not" "$("$E" mode root 2>&1)" 'no mode root: free ask look talk'
has "a mode, chosen" "$("$E" mode ask)" '"mode":"ask"'
ok "  the list" "$("$E" mode | sed -n 's/^\* \([a-z]*\) .*/\1/p')" ask
"$E" mode free > /dev/null
mkfifo "$D/ear" "$D/mind"
"$E" source < "$D/ear" > "$D/to-ear" & exec 3> "$D/ear"
"$E" mind < "$D/mind" > "$D/to-mind" & exec 4> "$D/mind"
"$E" listen > "$D/ev" &
"$E" bar > "$D/bar" &
till 'state ear true && state mind true && [ -s "$D/bar" ]'
mkfifo "$D/pipe"; "$E" listen > "$D/pipe" & left=$!
{ till 'tr "\0" " " < /proc/$left/cmdline | grep -q "listen $"'; read -r first; } < "$D/pipe"
has "a listener hears how it is" "$first" '"event":"state"'
till '! grep -q . /proc/$left/cmdline 2> /dev/null'; ok "  and ends when its reader went away, with no event" $? 0
hear 'アイ、やあ'; till 'grep -q "\"off\"" "$D/ev"'; ok "off: nothing is heard" "$? $(cat "$D/to-mind")" "0 "
has "on" "$("$E" toggle)" '"on":true'
till '[ "$(wc -l < "$D/to-ear")" = 2 ]'; ok "  the ear is told" "$(tr -d '\n' < "$D/to-ear")" '{"name":"アイ","on":false}{"name":"アイ","on":true}'
hear 'ないしょの話'; till 'grep -q "not called" "$D/ev"'; ok "not called: not for me" "$? $(cat "$D/to-mind")" "0 "
ok "  and told to nobody" "$(grep -c 'ないしょ' "$D/ev")" 0
hear 'アイ、窓を開いて'; till '[ -s "$D/to-mind" ]'; ok "called" "$(cat "$D/to-mind")" '{"caption":true,"text":"アイ、窓を開いて"}'
till '[ -s "$D/cards" ]'; ok "  the words are on a card" "$(cat "$D/cards")" 'send --id aiear --kind busy -- アイ、窓を開いて'
echo '{"busy":true}' >&4; till 'state busy true'; ok "  the mind is busy" $? 0
sleep 2.5; ok "  the card stays until the answer" "$(grep -c clear "$D/cards")" 0
echo '{"ask":"run: rm x"}' >&4; till 'grep -q aiear-ask "$D/cards"'; ok "it asks: what, on a card" "$? $(last "$D/cards")" '0 send --id aiear-ask --kind warn --keep -- run: rm x'
hear 'はい'; till '[ "$(wc -l < "$D/to-mind")" = 2 ]'; has "  the answer" "$(last "$D/to-mind")" '"text":"はい"'
echo '{"ask":""}' >&4; till 'grep -q "clear aiear-ask" "$D/cards"'; ok "  and the card goes" $? 0
echo '{"busy":false}' >&4; till 'state busy false'
hear 'それから閉じて'; till '[ "$(wc -l < "$D/to-mind")" = 3 ]'; has "  and no name after that" "$(last "$D/to-mind")" 'それから閉じて'
till 'state talking false'; hear 'もうひとつ'; till '[ "$(grep -c "not called" "$D/ev")" = 2 ]'; ok "  for a while" "$? $(wc -l < "$D/to-mind" | tr -d ' ')" "0 3"

# 話しているあいだ
if command -v "$V" > /dev/null; then
  till '"$V" | grep -q "\"listeners\":1"'
  mkfifo "$D/made"; "$V" source < "$D/made" > "$D/jobs" & exec 5> "$D/made"
  till '"$V" | grep -q connected'
  talk() { "$V" say "$1" > /dev/null; till 'grep -q "$1" "$D/jobs"'; id=$(last "$D/jobs" | sed 's/.*"id":\([0-9]*\).*/\1/'); printf '{"id":%s,"audio_base64":"%s"}\n' "$id" "$(head -c 24000 /dev/zero | base64 | tr -d '\n')" >&5; till 'state speaking true'; sleep 0.1; }
  talk 'きょうは、いい天気だね'
  hear '今日はいい天気だね'; till 'grep -q echo "$D/ev"'; ok "its own voice is not heard" $? 0
  hear 'うんうん'; till 'grep -q nod "$D/ev"'; ok "  nor a nod" $? 0
  printf '{"part":"とめて"}\n' >&3; till 'state speaking false'; ok "stop: the voice" $? 0
  has "  the mind" "$(last "$D/to-mind")" '"stop":true'
  till 'grep -q cancel "$D/jobs"'; has "  and what makes the voice" "$(last "$D/jobs")" "\"cancel\":$id"
  hear 'とめて' 400; till 'grep -q "\"stopped\"" "$D/ev"'; ok "  once" "$? $(grep -c stop "$D/to-mind")" "0 1"
  sleep 1; talk 'むかしむかし'
  hear '窓を閉じてほしいな'; till 'state speaking false'; has "another word is heard instead" "$? $(last "$D/to-mind")" '0 {"caption":true,"text":"窓を閉じてほしいな"}'
  exec 5>&-
fi
till '[ "$(last "$D/cards")" = "clear aiear" ]'; ok "the card goes after the answer" $? 0
printf 'mode live\npid %s\n' $$ > "$D/run/aivideo.state"; : > "$D/cards"
hear 'アイ、ひみつ'; till 'grep -q "ひみつ" "$D/to-mind"'; ok "on air: no caption" "$? $(last "$D/to-mind")" '0 {"caption":false,"text":"アイ、ひみつ"}'
sleep 0.3; ok "  and no card" "$(cat "$D/cards")" ''
printf 'show live\nme syui.ai\n' >> "$D/config/ai.syui.os/ear/config"
hear 'アイ、見せて'; till '[ -s "$D/cards" ]'; ok "  show live: with my name" "$(cat "$D/cards") $(last "$D/to-mind")" 'send --id aiear --kind busy --by syui.ai --live -- アイ、見せて {"caption":true,"text":"アイ、見せて"}'
rm "$D/run/aivideo.state"
echo '{"error":"no microphone"}' >&3; till '"$E" | grep -q "no microphone"'; ok "an ear that fails" $? 0
pid=$(for p in /proc/[0-9]*; do [ "$(readlink $p/exe)" = "$E" ] && grep -qz '^run$' $p/cmdline && echo "${p#/proc/}"; done)
"$E" mode ask > /dev/null; n=$(wc -l < "$D/to-ear")
cp "$E" "$D/bin/new"; mv "$D/bin/new" "$E"; has "a newer program: this one is old" "$(readlink "/proc/$pid/exe")" '(deleted)'
till '[ "$(readlink "/proc/$pid/exe")" = "$E" ]' 600; ok "  it becomes the new one" $? 0
has "  still on, in its mode, with all" "$("$E")" '"ear":true,"error":"no microphone","mind":true,"mode":"ask","on":true'
hear 'アイ、まだいる'; till 'grep -q "まだいる" "$D/to-mind" && grep -q "heard.*まだいる" "$D/ev"'; ok "  nobody was cut" "$? $(wc -l < "$D/to-ear")" "0 $n"
command -v "$V" > /dev/null && { till '"$V" | grep -q "\"listeners\":1"'; ok "  and one listens to the voice" $? 0; }
"$E" off > /dev/null; till '[ "$(last "$D/to-ear")" = "{\"name\":\"アイ\",\"on\":false}" ]'; ok "off" $? 0
command -v "$V" > /dev/null && { till '"$V" | grep -q "\"listeners\":0"'; ok "  and nobody listens to the voice" $? 0; }
ok "the icon: off, nobody there or on, talking" "$(sed 's/ .*//; s/^[^#].*/on/' "$D/bar" | awk '!s[$0]++' | sort | tr '\n' ' ')" "#5fd7ff #7a7f8c #f6e717 #ff8787 on "
ok "the door is only mine" "$(stat -c %a "$D/run/aiear" "$D/run/aiear/door" | tr '\n' ' ')" "700 600 "
if command -v aibox > /dev/null; then
  box() { aibox -w "$D/run" -w "$D" -- "$E" "$@" 2>&1; }
  has "from a sandbox: the state" "$(box)" '"on":false'
  has "  not the switch" "$(box on)" "refused"
  has "  nor the mode" "$(box mode talk)" "refused"
  has "  nor the ear" "$(box source < /dev/null)" "refused"
  has "  nor the mind" "$(box mind < /dev/null)" "refused"
fi
exec 3>&- 4>&-
for p in /proc/[0-9]*; do grep -qz "XDG_RUNTIME_DIR=$D/run" $p/environ 2> /dev/null && tr '\0' ' ' < $p/cmdline | grep -qE '(aiear|aivoice) (run|listen|bar) $' && kill "${p#/proc/}"; done
rm -rf "$D"
echo "aiear: $bad failed"
[ $bad = 0 ]
