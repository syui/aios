#!/usr/bin/env python3
# aiwm のバーの右のアイコンと、押すと出る小さな窓を、aivol (音量) で確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aiwm-items.py [--kernel .|FILE|COMMIT]      alsa-utils を ap で入れる (ネットが要る)
# カード 0 は virtio-sound (音量の control がない。aivol が softvol のものを作る)、カード 1 は HD Audio (Master がある)。
# ディスクにあるほかのアイコンのプログラムは、はじめに消す (書き残さない)。見ること:
#   - バーの左の ai のアイコンを押すと、このコンピュータについての窓。右の端はワークスペースの番号
#   - プログラムが入っていなければアイコンは出ず、入れると数秒で出る。/etc/aiwm/config に item と書かなくても
#   - 押すとアイコンの下に窓。つまみで音量が変わり、外を押すか、アイコンをもう一度押すか、Esc で消える。キーボードは前の窓へもどる
#   - 音量のキー、壁紙の窓の中でも (--inhibited と書いたキーも)。aivol の up、set、mute、output。ほかのプログラム (amixer) が変えたら、アイコンと覚えているものも
#   - aplay の音が、出口と音量のとおり (asoundrc)。aiwm を起こしなおすと、もとの音量
#   - 「#1185fe 字 @ai.syui.ai」のように字のあとにことばがあれば (ailog)、アイコンの右にことば。ailog は右のアイコンのいちばん左で、ことばのところを押しても窓のプログラムが動く。窓を出さずに終わるものなら、続けて押せる
import importlib.util, os, re, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT + '/test/%s.py' % name)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


fl, snd = load('aiwm-float'), load('snd')
wall = fl.wall
check, log, vm = wall.check, wall.log, wall.vm
os.makedirs(snd.OUT, exist_ok=True)

A = (0xa0, 0x40, 0x40)
CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()) + '''
output * bg #203040 solid_color
for_window [app_id="w"] wallpaper enable
bindsym Mod1+a exec /tmp/wlprobe a a04040 > /tmp/a.log
bindsym Mod1+s exec /tmp/wlprobe w 406040 > /tmp/w.log
bindsym --inhibited Mod1+i exec echo >> /tmp/inhibited
bindsym Mod1+u exec echo >> /tmp/plain
'''
wall.BINS.append('aivol')
wall.ARGS = '-device intel-hda,id=hda -device hda-output,bus=hda.0,audiodev=w -audiodev wav,id=w,path=%s,out.frequency=48000,out.fixed-settings=on' % snd.REC
wall.PREP = '''[ -e /usr/lib/modules/snd_hda_intel.ko ] || sudo sh -c 'echo aios-module snd_hda_intel > /usr/lib/modules/snd_hda_intel.ko'
sudo modprobe virtio_snd; sudo modprobe snd_hda_intel; sudo ap -Sy > /dev/null 2>&1; sudo ap -S alsa-utils 2>&1 | tail -1
sudo rm -f /usr/bin/ailog /usr/bin/aibox /usr/bin/aime
rm -rf ~/.config/ai.syui.os/vol ~/.config/alsa; cat /proc/asound/cards; which aplay aivol'''


def sh(cmd, secs=30):
    return vm('run', cmd, '-t', str(secs)).strip()


def shot():
    w, h, b = fl.shot()
    return w, h, lambda x, y: tuple(b[(y * w + x) * 3:][:3])


def icon(w, px):
    # バーの右の、明るい点のある四角: (左, 右)。時計 (字のあいだは詰める) と、ワークスペースの番号
    lit = [x for x in range(w - 260, w) if any(sum(px(x, y)) > 360 for y in range(2, 22))]
    runs, start = [], None
    for x in lit:
        if start is None or x - last > 14:
            start = x
            runs.append([x, x])
        last = runs[-1][1] = x
    return runs


def runs(w, px):
    # バーの右の、明るい点のつらなり (icon より広く見る。ことばのあるアイコンは長い)
    lit = [x for x in range(w - 480, w) if any(sum(px(x, y)) > 360 for y in range(2, 22))]
    out, last = [], -99
    for x in lit:
        if x - last > 14:
            out.append([x, x])
        last = out[-1][1] = x
    return out


def steps(q):
    # 装置のグループ (Linux の udev と同じ)。ほかのユーザーは、描くだけの口のほかは開けない
    o = sh("cd /dev; stat -c '%n %a %U:%G' dri/card0 dri/renderD128 fb0 input/event0 snd/controlC1 snd/pcmC0D31c snd/pcmC1D0p snd/timer; "
           "for f in dri/card0 dri/renderD128 fb0 input/event0 snd/controlC1 snd/pcmC0D31c snd/timer; do for u in ai nobody; do sudo -u $u sh -c \": 2>/dev/null < /dev/$f\" 2>/dev/null && echo $u opens $f; done; done")
    check('the devices are for their groups', 'dri/card0 660 root:video' in o and 'dri/renderD128 666 root:render' in o and 'fb0 660 root:video' in o and 'event0 660 root:input' in o
          and o.count(' 660 root:audio') == 4 and o.count('ai opens') == 7 and re.findall('nobody opens (.*)', o) == ['dri/renderD128'], o)
    w, h, px = shot()
    before = icon(w, px)
    check('no program, no icon', len(before) == 2, before)  # 時計と番号
    sh('sudo cp /tmp/aivol /usr/bin/')
    time.sleep(7)
    w, h, px = shot()
    now = icon(w, px)
    check('installed: the icon is there in a few seconds, left of the clock', len(now) == 3 and now[0][1] < before[0][0] and now[0][1] - now[0][0] < 24, (before, now))
    if len(now) != 3:
        return
    ix = (now[0][0] + now[0][1]) // 2
    q.tap('alt', 'a')
    time.sleep(1)
    n = len(log('a'))

    def at(x, y):
        q.move(-2 * w, -2 * h)
        q.move(x, y)

    # 窓は 300 の幅で、右の端から 6 の内側
    left = min(ix - 150, w - 306)
    inside = (left + 150, 34 + 12)
    card = lambda: all(abs(a - b) < 12 for a, b in zip(shot()[2](*inside), (0x16, 0x1a, 0x24)))
    check('nothing is open yet', not card(), shot()[2](*inside))
    at(20, 14)
    q.click()
    time.sleep(1)
    px = shot()[2]
    gold = sum(px(x, y) == (0xf5, 0xc5, 0x18) for y in range(50, 120) for x in range(100, 240))
    check('the ai icon on the left: about this computer', gold > 300 and all(abs(a - b) < 12 for a, b in zip(px(20, 60), (0x16, 0x1a, 0x24))), (gold, px(20, 60)))
    vm('shot', wall.OUT + '/about.ppm')
    q.tap('esc')
    time.sleep(0.5)
    check('  Esc closes it', shot()[2](20, 60) != px(20, 60), shot()[2](20, 60))
    q.tap('alt', '2')
    time.sleep(0.5)
    px = shot()[2]
    check('the workspace numbers are at the right end', sum(px(w - 24, 8)) > sum(px(w - 60, 8)) + 60, (px(w - 24, 8), px(w - 60, 8)))
    n = len(log('a'))
    at(w - 42, 14)
    q.click()
    time.sleep(0.5)
    check('  a click goes there', 'kbd enter' in log('a')[n:], log('a')[n:])
    n = len(log('a'))
    at(ix, 12)
    q.click()
    time.sleep(0.7)
    check('a click opens the panel under the icon', card(), shot()[2](*inside))
    vm('shot', wall.OUT + '/panel.ppm')
    check('  the window lost the keyboard', 'kbd leave' in log('a')[n:], log('a')[n:])

    v = sh('aivol')
    check('  the volume starts full', '100%' in v, v)
    track = (left + 16 + 36 + 9, 300 - 32 - 36 - 18)  # つまみが動くところの左と幅
    y = 34 + 38 + 20
    at(track[0] + track[1], y)
    q.ev(('btn', {'down': True, 'button': 'left'}))
    for _ in range(10):
        q.move(-track[1] // 20, 0)
    q.ev(('btn', {'down': False, 'button': 'left'}))
    time.sleep(0.3)
    v = sh('aivol')
    check('  dragging the knob changes it', re.search(r'\b(4[89]|5[012])%', v), v)
    raw = sh("amixer -c0 cget name='PCM Playback Volume' | tail -2; aivol")
    check('  it is the softvol control', re.search(r'values=1[78]\d,1[78]\d', raw), raw)
    q.click()
    n = len(log('a'))
    at(60, h - 60)
    q.click()
    time.sleep(0.5)
    check('a click outside closes it, and the window does not see that click', not card() and 'kbd enter' in log('a')[n:] and fl.buttons('a') == [], log('a')[n:])
    check('  the program has gone', sh('pidof aivol | wc -w') == '1', sh('ps aux | grep aivol'))
    at(ix, 12)
    q.click()
    time.sleep(0.5)
    opened = card()
    q.click()
    time.sleep(0.5)
    check('a second click on the icon closes it', opened and not card(), opened)
    q.click()
    time.sleep(0.5)
    q.tap('m')
    v = sh('aivol')
    q.tap('esc')
    time.sleep(0.3)
    check('m mutes, Esc closes', ('muted' in v or '消音' in v) and not card(), v)
    m = icon(w, shot()[2])
    n = len(log('a'))
    q.tap('b')
    check('  and the keys go to the window again', 'key 48 1' in log('a')[n:], log('a')[n:])

    q.tap('volumeup')
    time.sleep(0.4)
    v = sh('aivol')
    check('the volume key: louder, not muted', re.search(r'\b5[3-7]%$', v), v)
    for _ in range(2):
        q.tap('volumedown')
    q.tap('audiomute')
    time.sleep(0.4)
    v = sh('aivol; aivol mute off; aivol')
    check('  down, and mute', re.search(r'\b4[3-7]%.+\n.*\b4[3-7]%$', v), v)
    q.tap('alt', 's')
    time.sleep(1)
    q.chord(500)
    inner = 'kbd enter' in log('w')
    q.tap('volumeup')
    time.sleep(0.4)
    v = sh('aivol')
    check('  inside the wallpaper window too', inner and re.search(r'\b(4[89]|5[012])%$', v) and 'key 115 1' not in log('w'), (v, log('w')[-4:]))
    q.tap('alt', 'i')
    q.tap('alt', 'u')
    time.sleep(0.5)
    o = sh('ls /tmp/inhibited /tmp/plain 2>/dev/null')
    check('  and a key bound with --inhibited, but no other', o == '/tmp/inhibited' and 'key 23 1' not in log('w') and 'key 22 1' in log('w'), (o, log('w')[-6:]))
    q.chord(500)

    sh("amixer -q -c0 cset name='PCM Playback Volume' 255")
    time.sleep(1.6)
    v = sh('aivol; cat ~/.config/ai.syui.os/vol/config')
    check('another program changes it: aivol remembers', '100%' in v and re.search(r'volume\.\S+ 100', v), v)

    o = sh('aivol output')
    check('the outputs: both cards, chosen by itself', len(o.splitlines()) == 3 and '(auto)' in o or 'auto' in o.splitlines()[-1], o)
    hda = next((l.split()[-0 if l[0] == '*' else 0] for l in o.splitlines() if 'Intel' in l), '')
    r = sh('aivol output Intel,0 && aivol set 50 && aivol output; amixer -c1 sget Master | tail -1; cat ~/.config/alsa/asoundrc')
    check('output: the HD Audio card, by its Master', 'CARD=Intel,DEV=0' in r and 'softvol' not in r, r)
    sh('aivol output VirtIO,0 || aivol output $(aivol output | sed -n "s/^[ *]* \\([^ ]*,0\\) .*/\\1/p" | grep -v Intel)')
    r = sh('cat ~/.config/alsa/asoundrc; aivol')
    check('  and back, with its own volume', 'softvol' in r and '100%' in r, r)

    sh('aivol output Intel,0; aivol set 100; sh -c "[ -e /tmp/t.wav ]" || head -c 4 /dev/null')
    n = len(snd.heard())
    o = sh('timeout 3 speaker-test -t sine -f 500 -c 2 -r 48000 > /dev/null 2>&1; aivol set 50; timeout 3 speaker-test -t sine -f 500 -c 2 -r 48000 2>&1 | tail -2; amixer -c1 sget Master | tail -1')
    x = snd.heard(n)
    k = len(x) // 480
    lv = [max(abs(v) for v in x[i * 480:(i + 1) * 480]) for i in range(k)]
    loud = [v for v in lv if v > 200]
    top, low = max(lv or [0]), sorted(loud)[len(loud) // 6] if loud else 0
    # QEMU の HDA は、段の数 (57/74) をそのまま倍率にする
    check('speaker-test plays there, quieter at 50%', k > 200 and top > 10000 and 0.7 < low / top < 0.85, (k, top, low, o))

    sh('aivol set 37; sleep 1.5; pkill -x aiwm; sleep 1; amixer -q -c1 sset Master 100%')
    vm('bg', 'XDG_RUNTIME_DIR=/tmp/run /tmp/aiwm > /tmp/aiwm.log 2>&1')
    time.sleep(3)
    v = sh('aivol; pidof aivol | wc -w')
    check('aiwm starts again: the old volume, one aivol', re.search(r'\b3[678]%\n1$', v), v)

    # ことばのあるアイコン (試しの ailog は、bar で 1 行書いて待ち、panel で押されたことを書く)
    w, h, px = shot()
    before = runs(w, px)
    sh('''cat > /tmp/ailog <<'X'
#!/bin/sh
case "$1" in
  bar) printf '%s\\n' '#1185fe \ue003 @ai.syui.ai'; exec sleep 1000 ;;
  panel) echo panel >> /tmp/ailog.ran ;;
esac
X
sudo install -m 755 /tmp/ailog /usr/bin/ailog''')
    time.sleep(7)
    w, h, px = shot()
    now = runs(w, px)
    # 前は aivol、時計、番号。あとは新しいもの (右のアイコンのいちばん左)、aivol (そのまま)、時計、番号
    ok = len(before) == 3 and len(now) == 4 and now[1] == before[0] and now[-1] == before[-1]
    blue = lambda r: sum(all(abs(a - b) < 40 for a, b in zip(px(x, y), (0x11, 0x85, 0xfe))) for x in range(r[0], r[1] + 1) for y in range(2, 26))
    check('a line with words: the icon and the words, left of the other icons',
          ok and now[0][1] - now[0][0] > 60 and blue([now[0][0], now[0][0] + 20]) > 10 and blue([now[0][0] + 30, now[0][1]]) == 0, (before, now))
    vm('shot', wall.OUT + '/label.ppm')
    if ok:
        at(now[0][1] - 10, 12)
        q.click()
        time.sleep(1)
        check('  a click on the words runs the panel', 'panel' in sh('cat /tmp/ailog.ran'), sh('cat /tmp/ailog.ran; tail -3 /tmp/aiwm.log'))
        q.click()
        time.sleep(1)
        check('  it ended without a window: the next click runs it again at once', sh('wc -l < /tmp/ailog.ran') == '2', sh('cat /tmp/ailog.ran'))


wall.CONF, wall.steps = CONF, steps
if __name__ == '__main__':
    wall.main()
