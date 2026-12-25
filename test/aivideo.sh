#!/bin/sh
# aivideo の章と、切りぬきと、1 コマを確かめる: sh test/aivideo.sh [AIVIDEO [PLUGINS]]。画面も GPU もなくてよい (Linux でも aios の中でも)
#   録る側 (aivideo-enc) は、かわりに PATH の ffmpeg が、だんだん明るくなる絵と音を作る。libx264 のある ffmpeg がないか、aivideo の使う ffmpeg が
#   古ければ、ほんものの動画のところは飛ばす。aivideo の使う ffmpeg は $AIVIDEO_FFMPEG (実機のもの ffmpeg-static をためすとき。なければ PATH のもの)
#   PLUGINS (aish-video のあるディレクトリ) があれば、aish --mcp のツール video も ($AISH、なければ aish で)
# 見ること:
#   - status --json: 録っていない、録画中 (秒)、終わったあと。配信先の鍵は出ない
#   - chapter: 録っていなければことわる。できた動画に章が入り (0:00 からすきまなく。題の =;# もそのまま)、一覧が .txt に残る。
#     絵の枚数と時刻は、章のないときと同じ
#   - clip: 録画中の「さいごの 3 秒」、できたものの --last と --from --to。長さと、中の絵 (明るさ) が、そのときのもの。もとの動画は変わらない
#   - frame: その時刻の絵。大きさの上限。録画中も
#   - ツール video: ようす、録る (人がはじめたものは止めない)、章、切りぬき、絵を見る。配信は、はじめない
# KEEP=ファイル: 録った動画をそこに残す
V=${1:-aivideo}
P=${2:-}
D=$(mktemp -d); export XDG_RUNTIME_DIR=$D/run XDG_CONFIG_HOME=$D/config HOME=$D/home LANG=C AIVIDEO_LIB=$D/lib
mkdir -p "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME/ai.syui.os/video" "$HOME" "$D/lib" "$D/bin" "$D/tmp"
printf 'tmp %s\nfps 30\n' "$D/tmp" > "$XDG_CONFIG_HOME/ai.syui.os/video/config"
case $V in */*) V=$(cd "${V%/*}" && pwd)/${V##*/} ;; esac
[ -z "$P" ] || P=$(cd "$P" && pwd)
F=${AIVIDEO_FFMPEG:-ffmpeg}
real=
ffmpeg -hide_banner -encoders 2>/dev/null | grep -q libx264 && real=1
# aivideo は setts の prescale のある ffmpeg を使う (6.1 にはなく、ffmpeg-static 9.1 にはある)
[ -z "$real" ] || "$F" -hide_banner -h bsf=setts 2>/dev/null | grep -q prescale || real=
[ -n "$real" ] || echo "no ffmpeg new enough (or no libx264): the parts with a real video are skipped"
# 明るさは 1 秒に 8 ずつ (16 から)。2 秒ごとにキーフレーム
cat > "$D/lib/aivideo-enc" << SH
#!/bin/sh
echo "\$*" > '$D/enc.args'
if [ -z '$real' ]; then
  trap 'echo "recorded" >&2; exit 0' TERM
  echo "recording 1x1" >&2
  while :; do echo data; sleep 0.1; done
fi
secs=600
while [ \$# -gt 0 ]; do [ "\$1" = --seconds ] && secs=\$2; shift; done
echo "recording 320x180" >&2
ffmpeg -hide_banner -loglevel error -re -f lavfi -i "color=black:s=320x180:r=30,format=yuv420p,geq=lum='16+8*T':cb=128:cr=128" -re -f lavfi -i "sine=r=48000" \\
  -t \$secs -c:v libx264 -preset ultrafast -tune zerolatency -g 60 -keyint_min 60 -sc_threshold 0 -c:a pcm_s16le -f matroska pipe:1 &
trap "kill -TERM \$!; wait \$!; echo recorded >&2; exit 0" TERM
wait \$!
echo recorded >&2
SH
if [ -z "$real" ]; then
  printf '#!/bin/sh\nfor last; do :; done\ncat > "$last"\n' > "$D/bin/ffmpeg"
  chmod 755 "$D/bin/ffmpeg"
  export AIVIDEO_FFMPEG=$D/bin/ffmpeg
fi
chmod 755 "$D/lib/aivideo-enc"
fail=0
t() { if [ "$2" = "$3" ]; then echo "ok $1"; else echo "FAIL $1: [$2], want [$3]"; fail=$((fail + 1)); fi; }
like() { case "$2" in $3) echo "ok $1" ;; *) echo "FAIL $1: [$2], want [$3]"; fail=$((fail + 1)) ;; esac; }
near() { if [ -n "$2" ] && awk "BEGIN { d = $2 - ($3); exit !(d <= $4 && d >= -($4)) }"; then echo "ok $1 ($2)"; else echo "FAIL $1: $2, want $3 +- $4"; fail=$((fail + 1)); fi; }
# 絵の明るさから、何秒目か (ファイル、-ss などの引数)
when() { f=$1; shift; "$F" -loglevel error "$@" -i "$f" -frames:v 1 -vf format=gray,crop=2:2:0:0 -f rawvideo - | od -An -N1 -tu1 | awk '{ printf "%.1f", ($1 * 219 / 255) / 8 }'; }
len() { "$F" -hide_banner -i "$1" 2>&1 | awk -F'[:,]' '/Duration:/ { print $2 * 3600 + $3 * 60 + $4 }'; }
frames() { "$F" -loglevel error -i "$1" -map 0:v -c copy -f framecrc - | grep -vc '^#'; }

t 'nothing yet' "$("$V" status --json)" '{"can_live":false,"mode":"idle"}'
like 'a chapter without a recording' "$("$V" chapter x 2>&1; echo $?)" '*not recording*1'
like 'a clip without a recording' "$("$V" clip --last 5 2>&1; echo $?)" '*no recording yet*1'
printf 'rtmps://example.invalid/live2\nabcd-secret\n' > "$XDG_CONFIG_HOME/ai.syui.os/video/live"
t 'there is a place to stream to, and no word of its key' "$("$V" status --json)" '{"can_live":true,"mode":"idle"}'

"$V" start > /dev/null
like 'a chapter' "$("$V" chapter ' はじめ=;# の
 章 ')" '0:0[01] はじめ=;# の 章'
sleep 3
like 'the next one' "$("$V" chapter 二つ目)" '0:0[34] 二つ目'
like 'recording: the seconds, and the chapters' "$("$V" status --json)" '{"can_live":true,"chapters":?{"at":"0:00","title":"はじめ=;# の 章"},{"at":"0:0[34]","title":"二つ目"}?,"file":"*.mp4","mode":"record","time":[34]}'
sleep 3
if [ -n "$real" ]; then
  o=$("$V" clip --last 3)
  c1=${o%% (*}
  like 'the last 3 seconds, while it records' "$o" "$HOME/Videos/aios-*-clip1.mp4 (0:0[3-6])"
  near '  it ends about now' "$(when "$c1" -sseof -0.2)" 7 2
  "$V" frame --max 64 "$D/now.png" > /dev/null
  near 'the newest picture, while it records' "$(when "$D/now.png")" 7 2.5
  t '  not wider than asked' "$("$F" -hide_banner -i "$D/now.png" 2>&1 | grep -o '64x36')" 64x36
fi
"$V" stop > "$D/stop"
f=$(sed -n 's/^not recording: //p' "$D/stop")
like 'it is saved' "$f" "$HOME/Videos/aios-*.mp4"
t '  nothing is left where it was recorded' "$(ls "$D/tmp"; ls "$HOME/Videos" | grep -c part)" 0
like 'the chapters, to paste in the description of the video' "$(cat "${f%.mp4}.txt")" '0:00 はじめ=;# の 章
0:0[34] 二つ目'
like 'after it: the file, and its chapters' "$("$V" status --json)" '{"can_live":true,"chapters":*二つ目*"file":"'"$f"'","mode":"idle"}'
if [ -n "$real" ]; then
  m=$("$F" -loglevel error -i "$f" -f ffmetadata -)
  [ -z "$KEEP" ] || cp "$f" "$KEEP"
  t '  they are in the video too' "$(echo "$m" | grep -c '^\[CHAPTER\]') $(echo "$m" | sed -n 's/^title=//p' | tr '\n' ' ')" '2 はじめ\=\;\# の 章 二つ目 '
  l=$(len "$f")
  near '  the last one ends with the video' "$(echo "$m" | awk -F'[=/]' '/^TIMEBASE/ { b = $3 } /^END=/ { e = $2 / b } END { print e }')" "$l" 0.7
  near '  no picture is lost (30 in a second)' "$(frames "$f")" "$l * 30" 3
  t '  pictures are 1/30 s apart' "$("$F" -loglevel error -i "$f" -map 0:v -c copy -f framecrc - | awk -F, '!/^#/ { print $4 + 0 }' | sort | uniq -c | wc -l)" 1
  s=$(cksum < "$f")
  o=$("$V" clip --from 0:02 --to 4.5); c=${o%% (*}
  like 'from 2 to 4.5 s' "$o" "*-clip2.mp4 (0:0[34])"
  near '  its first picture' "$(when "$c")" 2 0.4
  near '  its last' "$(when "$c" -sseof -0.1)" 4.5 0.6
  near '  its length' "$(len "$c")" 2.5 0.3
  t '  no chapter of the whole in it' "$("$F" -loglevel error -i "$c" -f ffmetadata - | grep -c CHAPTER)" 0
  near '  it has the sound too' "$("$F" -loglevel error -i "$c" -map 0:a -f s16le -ac 1 -ar 48000 - | wc -c | awk '{ print $1 / 96000 }')" 2.5 0.4
  o=$("$V" clip --last 2 "$f"); near 'the last 2 seconds of a file' "$(when "${o%% (*}" -sseof -0.1)" "$l" 0.6
  "$V" frame --at 3 "$f" "$D/at3.png" > /dev/null
  near 'the picture at 3 s' "$(when "$D/at3.png")" 3 0.3
  t '  the whole width' "$("$F" -hide_banner -i "$D/at3.png" 2>&1 | grep -o '320x180')" 320x180
  t 'the video itself did not change' "$(cksum < "$f")" "$s"
  like 'after the end there is nothing' "$("$V" clip --from 100 --to 120 2>&1; echo $?)" '*there is nothing there*1'
  like 'not a video' "$("$V" clip --last 3 "$D/stop" 2>&1; echo $?)" '*not a video*1'
fi
like 'an unknown option' "$("$V" clip --lats 3 2>&1; echo $?)" '*no such option*1'
like 'no time' "$("$V" clip --last x 2>&1; echo $?)" '*not a time*1'

"$V" start > /dev/null; sleep 1
t 'the next recording has no chapters of the last' "$("$V" status --json | grep -c chapters)" 0
"$V" stop > "$D/stop"; f=$(sed -n 's/^not recording: //p' "$D/stop")
t '  and no list' "$(ls "${f%.mp4}.txt" 2>/dev/null)" ''

if [ -n "$P" ] && [ -x "$P/aish-video" ]; then
  mkdir -p "$D/plug" && cp "$P/aish-video" "$D/plug/" && echo 'plugin aish-video' > "$D/v.rc"
  ln -s "$V" "$D/bin/aivideo"
  # aish --mcp に JSON-RPC の行を渡して、答えの行 (1 行に 1 つ)。引数の「sleep 秒」は、そのあいだ待つ
  mcp() {
    { printf '%s\n' '{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}'
      i=1; for a; do case $a in sleep*) $a; continue ;; esac; printf '{"jsonrpc":"2.0","id":%s,"method":"tools/call","params":{"name":"video","arguments":%s}}\n' $i "$a"; i=$((i + 1)); done
    } | PATH="$D/bin:$PATH" AISH_PLUGIN_PATH="$D/plug" "${AISH:-aish}" --mcp "$D/v.rc" 2> "$D/mcp.err"
  }
  # いくつ目かの答え (中の JSON の \ なしで)
  nth() { echo "$out" | grep "\"id\":$1," | tr -d '\\'; }
  look='{}' part='{}'
  [ -z "$real" ] || { look='{"look":true}'; part='{"last":2}'; }
  out=$(mcp '{}' '{"stop":true}' '{"record":true,"seconds":30,"chapter":"一"}' '{"record":true}' 'sleep 4' '{"chapter":"二"}' "$look" "$part" '{"stop":true}' '{}')
  like 'aish video: how it is' "$(nth 1)" '*"mode":"idle"*'
  like '  nothing to stop' "$(nth 2)" '*not recording*'
  like '  record, and its first chapter' "$(nth 3)" '*"chapter":"0:0[01] 一"*"mode":"record"*"stops_after":30*'
  like '    ends by itself' "$(cat "$D/enc.args")" '*--seconds 30*'
  like '  not twice' "$(nth 4)" '*already on: record*'
  like '  the next chapter' "$(nth 5)" '*"chapter":"0:0[345] 二"*'
  if [ -n "$real" ]; then
    like '  look: a picture' "$(nth 6)" '*"mimeType":"image/png"*'
    like '  a clip while it records' "$(nth 7)" '*"clip":{"file":"*-clip1.mp4","length":"0:0[2-5]"*'
  fi
  like '  stop: the file and the chapters' "$(nth 8)" '*"chapters":*一*二*"file":"'"$HOME"'/Videos/*.mp4"*"mode":"idle"*'
  # 人がはじめたものは、とめない
  "$V" start > /dev/null
  out=$(mcp '{"stop":true}' '{"record":true}' '{"chapter":"人の録画に"}')
  like '  what a person started is not stopped' "$(nth 1)" '*a person started this recording*'
  like '    nor started again' "$(nth 2)" '*already on: record*'
  like '    a chapter may be put in it' "$(nth 3)" '*人の録画に*'
  like '    it is still on' "$("$V" status --json)" '*"mode":"record"*'
  "$V" stop > /dev/null
  # 配信のように見せる (名前が aivideo の、ただ待つもの)
  mkdir "$D/live"; printf '#!/bin/sh\nsleep 5\n' > "$D/live/aivideo"; chmod 755 "$D/live/aivideo"
  "$D/live/aivideo" & sleep 0.2
  printf 'mode live\npid %s\nsince 0\nfile x\nnote \n' $! > "$XDG_RUNTIME_DIR/aivideo.state"
  out=$(mcp '{"stop":true}' '{"record":true}')
  like '  it does not stop a stream' "$(nth 1)" '*only a person stops it*'
  like '    nor record then' "$(nth 2)" '*already on: live*'
  printf 'mode idle\npid 0\n' > "$XDG_RUNTIME_DIR/aivideo.state"
fi

echo "aivideo: $fail failed"
rm -rf "$D"
[ "$fail" = 0 ]
