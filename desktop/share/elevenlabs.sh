#!/bin/sh
# aivoice の声の元: 標準入力の文を ElevenLabs で声にして、標準出力に (stream/with-timestamps の形のまま。届いたそばから)
#   ~/.config/ai.syui.os/voice/config に  source exec sh /usr/share/aivoice/elevenlabs.sh
#   鍵などは環境変数か、~/.config/ai.syui.os/voice/elevenlabs (自分だけが読めるように。1 行に NAME=値)
#     ELEVENLABS_API_KEY と ELEVENLABS_VOICE_ID。なくてよいもの: ELEVENLABS_MODEL_ID、ELEVENLABS_LANGUAGE (ja など)、
#     ELEVENLABS_SETTINGS (voice_settings の JSON)
f=${XDG_CONFIG_HOME:-$HOME/.config}/ai.syui.os/voice/elevenlabs
[ -r "$f" ] && . "$f"
[ -n "$ELEVENLABS_API_KEY" ] && [ -n "$ELEVENLABS_VOICE_ID" ] || { echo "ELEVENLABS_API_KEY and ELEVENLABS_VOICE_ID are not set" >&2; exit 1; }
text=$(tr '\n\r\t' '   ' | tr -d '\000-\037' | sed 's/\\/\\\\/g; s/"/\\"/g')
body="{\"text\":\"$text\",\"model_id\":\"${ELEVENLABS_MODEL_ID:-eleven_v4_turbo}\""
[ -n "$ELEVENLABS_LANGUAGE" ] && body="$body,\"language_code\":\"$ELEVENLABS_LANGUAGE\""
[ -n "$ELEVENLABS_SETTINGS" ] && body="$body,\"voice_settings\":$ELEVENLABS_SETTINGS"
# 鍵は curl の引数にしない (ほかのユーザーから見えるので)
printf 'xi-api-key: %s\n' "$ELEVENLABS_API_KEY" |
  curl -sSfN --max-time 120 -H @- -H 'Content-Type: application/json' --data-raw "$body}" \
    "https://api.elevenlabs.io/v1/text-to-speech/$ELEVENLABS_VOICE_ID/stream/with-timestamps?output_format=pcm_48000"
