#!/usr/bin/env python3
# aivideo (録画と配信) を、バーのアイコンと、押すと出る窓と、コマンドで動かして確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aivideo.py [--kernel .|FILE|COMMIT]
# ここには NVIDIA の GPU がないので、録る側 (aivideo-enc) と ffmpeg は、かわりのシェルスクリプト。見ること:
#   - アイコンを押して、窓で「録画をはじめる」を押すとはじまり、アイコンが赤くなる。窓は先に消える。もう 1 度でとまる
#   - とめると、~/Videos にファイルができる。録っているあいだの置き場 (/tmp) には残らない
#   - start、stop、toggle。2 つはじめない。録る側がことわったら、その理由を言って、何も残さない
#   - live: 配信先がなければはじめない。鍵は、どのプログラムの引数にも、記録にも、ようすにも出ない。鍵のファイルは本人だけのものに
#   - 見ているもの (aivideo run) がとつぜん死んでも、アイコンはもどる
import importlib.util, os, re, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('fl', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall, check, vm = fl.wall, fl.check, fl.vm
RED = (0xff, 0x5f, 0x57)
KEY = 'abcd-1234-secret'
FAKE = r'''
mkdir -p /tmp/lib
cat > /tmp/lib/aivideo-enc <<'SH'
#!/bin/sh
echo "$*" > /tmp/enc.args
if [ -e /tmp/enc.fail ]; then echo "aivideo-enc: no GPU here" >&2; exit 1; fi
trap 'echo "recorded 1 s" >&2; exit 0' TERM
echo "recording 1x1" >&2
while :; do echo data; sleep 0.1; done
SH
cat > /tmp/lib/ffmpeg <<'SH'
#!/bin/sh
echo "$*" > /tmp/ff.args
while [ $# -gt 0 ]; do
  [ "$1" = -/rtmp_playpath ] && cat "$2" > /tmp/ff.key
  last=$1
  shift
done
case $last in /*) cat > "$last" ;; *) cat > /dev/null ;; esac
SH
chmod 755 /tmp/lib/*
sudo cp /tmp/aivideo /usr/bin/aivideo
'''


def sh(cmd, secs=40):
    return vm('run', 'export XDG_RUNTIME_DIR=/tmp/run AIVIDEO_LIB=/tmp/lib AIVIDEO_FFMPEG=/tmp/lib/ffmpeg; ' + cmd, '-t', str(secs)).strip()


def red():
    b = fl.box(RED)
    return b if b and b[1] < 40 else None


def steps(q):
    o = sh('aivideo; aivideo start; aivideo; aivideo start; echo rc $?')
    check('start, by command', re.search(r'^not recording\nrecording 0:0\d: /tmp/aios-\d{4}-\d\d-\d\d-\d{6}\.mp4\nrecording 0:', o) and 'rc 1' in o, o)
    time.sleep(0.7)
    icon = red()
    check('  the icon in the bar is red', icon, icon)
    o = sh('sleep 1; aivideo stop; basename ~/Videos/*; cat ~/Videos/*.mp4 | wc -c; ls /tmp/*.mp4 2>&1; cat /tmp/enc.args /tmp/ff.args; stat -c %a /tmp/run/aivideo.log')
    f = re.search(r'not recording: \S+/Videos/(aios-\S+\.mp4)\n\1\n(\d+)\n', o)
    check('stop: the file is in ~/Videos, nothing is left in /tmp', f and int(f[2]) > 20 and 'No such file' in o, o)
    check('  what the two programs were told', '--fps 60 --rate 24' in o and 'setts=ts=N*1000:duration=1000:prescale=1:time_base=1/60000' in o and o.endswith('600'), o)
    time.sleep(0.7)
    check('  the icon is white again', not red(), red())
    if not icon:
        return

    q.move(-3000, -3000)
    q.move(icon[0] + icon[2] // 2, icon[1] + icon[3] // 2)
    q.click()
    time.sleep(1.2)
    b = fl.box(RED)
    check('the icon opens the window', b and b[1] > 40, b)
    wall.vm('shot', wall.OUT + '/panel.ppm')
    q.move(0, b[1] + 13 - icon[1] - icon[3] // 2 if b else 60)
    q.click()
    time.sleep(1.5)
    o = sh('aivideo; cat /tmp/aiwm.log | tail -2')
    check('its first row starts recording, and the window is gone', re.match(r'recording 0:0', o) and red() and (fl.box(RED) or (0, 0, 0, 0))[3] < 30, (o, fl.box(RED)))
    q.move(0, -(b[1] + 13 - icon[1] - icon[3] // 2 if b else 60))
    q.click()
    time.sleep(1.2)
    wall.vm('shot', wall.OUT + '/panel-rec.ppm')
    q.tap('ret')
    time.sleep(1.5)
    o = sh('aivideo; echo ~/Videos/*.mp4 | wc -w')
    check('  and then Enter stops it', re.match(r'not recording: \S+Videos\S+\n2$', o) and not red(), o)

    o = sh('sleep 1; aivideo toggle --seconds 5 --fps 30; cat /tmp/enc.args; grep -c 1/30000 /tmp/ff.args; aivideo toggle')
    check('toggle, with options', re.search(r'^recording.*\n.*--seconds 5 --fps 30\n1\nnot recording', o), o)
    o = sh('touch /tmp/enc.fail; aivideo start; echo rc $?; aivideo; rm /tmp/enc.fail; ls /tmp/*.mp4; pidof aivideo-enc ffmpeg; echo ~/Videos/*.mp4 | wc -w')
    check('the recorder refuses: its reason, and nothing is left', 'aivideo: no GPU here\nrc 1' in o and 'No such file' in o and o.endswith('\n3'), o)

    o = sh('aivideo live; echo rc $?')
    check('live: not without a place to send to', '.config/ai.syui.os/video/live' in o and 'rc 1' in o, o)
    sh('mkdir -p ~/.config/ai.syui.os/video; (umask 077; printf "rtmps://example.invalid/live2/\\n%s\\n" > ~/.config/ai.syui.os/video/live)' % KEY)
    o = sh('aivideo live; sleep 0.5; stat -c %a ~/.config/ai.syui.os/video/live; cat /tmp/ff.key; echo; cat /tmp/enc.args; cat /tmp/ff.args; '
           'cat /proc/[0-9]*/cmdline /proc/[0-9]*/environ 2>/dev/null | tr "\\0" "\\n" | grep -c "[s]ecret"; cat /tmp/run/aivideo.* | grep -c "[s]ecret"; aivideo chapter 一つ目; aivideo stop; cat ~/Videos/aios-live-*.txt')
    check('live: the key goes only to ffmpeg, by a file', re.search(r'^live 0:0\d: rtmps://example.invalid/live2\n600\n%s\n' % KEY, o) and KEY not in o.split(KEY, 1)[-1] and '-tls_verify 1' in o and '--max 12' in o, o)
    check('  no argument has it', '\n0\n0\n0:0' in o, o)
    check('  its chapters, to paste in the description of the video', re.search(r'\n0:0\d 一つ目\nnot recording.*\n0:00 一つ目$', o, re.S), o)

    o = sh('aivideo start; pkill -9 -f "aivideo run"; sleep 3; aivideo; aivideo start && aivideo stop')
    check('killed: it says so, and can start again', 'ended abruptly' in o and o.count('not recording') == 2, o)
    time.sleep(0.5)
    check('  the icon is white', not red(), red())


if __name__ == '__main__':
    wall.BINS, wall.PREP = wall.BINS + ['aivideo'], FAKE
    wall.ENV = 'AIVIDEO_LIB=/tmp/lib AIVIDEO_FFMPEG=/tmp/lib/ffmpeg'
    wall.CONF, wall.steps = fl.CONF + '# wallpaper\n', steps
    wall.main()
