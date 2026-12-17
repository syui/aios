#!/usr/bin/env python3
# aiwm のモニター 2 枚 (aarch64 の VM。画面は virtio-gpu 1 枚で、AIWM_SPLIT=1 が左右に分けて 2 枚のようにあつかう)
#   test/aiwm-outputs.py [--kernel .|FILE|COMMIT]
# desktop/examples/wlprobe の窓と壁紙を、/etc/aiwm/config の決まったキー (修飾キーは Mod1) で使う。見ること:
#   - はじめは、左がワークスペース 1、右が 2。壁紙は左だけ。バーはどちらにも
#   - 新しい窓は、作業中のモニターに。マウスで右を押すか、$mod+矢印で右へ行けば、右に出る
#   - $mod+Shift+矢印: 並んだ窓は、端にいればとなりのモニターへ。浮いた窓は、まんなかがこえたら、そこの窓になる
#   - $mod+数字: そのワークスペースは、いつものモニターに出る。新しい番号は、作業中のモニターに
#   - $mod+Shift+数字: 浮いた窓は、ほかのモニターの同じところに
#   - 全画面と、壁紙の中に入るのは、そのモニターだけ。となりの窓は見えたままで、押せば使える
#   - wl_output が 2 つ (場所と大きさ)。窓には、どちらにいるかの enter と leave が届く
import importlib.util, os, re, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('fl', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall, check, log, vm = fl.wall, fl.check, fl.log, fl.vm

A, B, F, WALL, DESK = (0xa0, 0x40, 0x40), (0x40, 0x60, 0x40), (0x30, 0x60, 0xa0), (0x80, 0x80, 0x20), (0x20, 0x30, 0x40)
CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()) + '''
output * bg #203040 solid_color
for_window [app_id="f"] floating enable
for_window [app_id="game"] wallpaper enable
bindsym Mod1+a exec /tmp/wlprobe a a04040 > /tmp/a.log
bindsym Mod1+s exec /tmp/wlprobe b 406040 > /tmp/b.log
bindsym Mod1+z exec /tmp/wlprobe f 3060a0 > /tmp/f.log
bindsym Mod1+x exec /tmp/wlprobe game 808020 > /tmp/game.log
bindsym Mod1+g wallpaper toggle
'''


def steps(q):
    w, h, _ = fl.shot()
    half = w // 2
    size = '%dx%d' % (half, h)

    def at(x, y):
        # そこへマウスを
        q.move(-2 * w, -2 * h)
        q.move(x, y)
        time.sleep(0.2)

    def tap(*k, wait=0.5):
        q.tap(*k)
        time.sleep(wait)

    side = lambda c: (lambda b: b and ('left' if b[0] + b[2] <= half else 'right' if b[0] >= half else 'both'))(fl.box(c))
    keys = lambda n: 'key 48 1' in log(n)[marks.get(n, 0):]
    marks = {}

    def typed(*names):
        # b を打って、届いた窓
        for n in names:
            marks[n] = len(log(n))
        tap('b')
        return [n for n in names if keys(n)]

    l = vm('run', 'cat /tmp/aiwm.log')
    check('two outputs', '%s at 0 0' % size in l and '%s at %d 0' % (size, half) in l, l)
    tap('alt', 'x', wait=1.5)
    g = fl.box(WALL)
    check('the wallpaper only on the first one', g and (g[0], g[2]) == (0, half) and wall.pixels((w - 5, h - 5)) == [DESK], g)
    tap('alt', 'a', wait=1)
    a = fl.box(A)
    check('a new window on the first one, tiled', a and side(A) == 'left' and a[2] > half * 0.9 and 'on at 0 0 %s' % size in log('a'), (a, log('a')[:6]))
    outs = sorted(x for x in log('a') if x.startswith('output'))
    check('  it sees two wl_outputs, with names', len(outs) == 2 and any(x.endswith('at %d 0 %s' % (half, size)) for x in outs) and len({x.split()[1] for x in outs}) == 2, outs)

    at(half + half // 2, h // 2)
    q.click()
    tap('alt', 's', wait=1)
    b = fl.box(B)
    check('a click on the other one: new windows there', b and side(B) == 'right' and b[2] > half * 0.9 and fl.box(A) == a, (a, b))
    check('  told so', 'on at %d 0 %s' % (half, size) in log('b'), log('b')[:6])
    check('  keys go there', typed('a', 'b') == ['b'])
    tap('alt', 'left')
    check('$mod+Left: to the window on the first one', typed('a', 'b') == ['a'])
    tap('alt', 'right')
    check('$mod+Right: back', typed('a', 'b') == ['b'])

    tap('alt', 'f')
    check('full screen on the second one only', fl.box(B) == (half, 0, w - half, h) and fl.box(A) == a, (fl.box(B), fl.box(A)))
    tap('alt', 'f')
    check('  and back', fl.box(B) == b, fl.box(B))

    tap('alt', 'shift', 'left')
    a2, b2 = fl.box(A), fl.box(B)
    check('$mod+Shift+Left: the window goes to the first one, beside the other', side(B) == 'left' and side(A) == 'left' and a2[0] < b2[0], (a2, b2))
    check('  told so', log('b')[-30:].count('off at %d 0 %s' % (half, size)) == 1 and 'on at 0 0 %s' % size in log('b'), log('b')[-8:])
    check('  and keeps the keys', typed('a', 'b') == ['b'])
    tap('alt', 'shift', 'left')
    check('  again: changes places there', fl.box(B)[0] < fl.box(A)[0], (fl.box(A), fl.box(B)))
    tap('alt', 'shift', 'right')
    tap('alt', 'shift', 'right')
    check('$mod+Shift+Right twice: over to the second one', side(B) == 'right' and fl.box(A) == a, (fl.box(A), fl.box(B)))

    tap('alt', '1')
    check('$mod+1: the first one, both stay on the screen', typed('a', 'b') == ['a'] and side(B) == 'right')
    tap('alt', '3')
    check('$mod+3: a new one, on the first monitor', fl.box(A) is None and side(B) == 'right' and wall.pixels((half // 2, h // 2)) == [WALL], fl.box(A))
    tap('alt', '2')
    check('$mod+2: to the second monitor, which shows it already', typed('b') == ['b'] and fl.box(A) is None)
    tap('alt', '1')
    check('$mod+1: back on the first monitor', fl.box(A) == a and side(B) == 'right' and typed('a', 'b') == ['a'], fl.box(A))

    tap('alt', 'z', wait=1)
    f = fl.box(F)
    check('a floating window in the middle of the first one', f and f[2:] == (320, 200) and abs(f[0] * 2 + 320 - half) <= 1, f)
    tap('alt', 'shift', '2')
    f2 = fl.box(F)
    check('$mod+Shift+2: the same place on the second one', f2 == (f[0] + half, f[1], 320, 200), (f, f2))
    check('  the keys stay here', typed('a', 'f') == ['a'])
    at(f2[0] + 100, f2[1] - 15)
    q.ev(('btn', {'down': True, 'button': 'left'}))
    for _ in range(10):
        q.move(-(f2[0] - half + 100) // 10, 0)
    time.sleep(0.5)
    f3 = fl.box(F)
    check('dragged over the edge: on both', side(F) == 'both' and f3[2] == 320, f3)
    vm('shot', wall.OUT + '/both.ppm')
    for _ in range(10):
        q.move(-20, 0)
    q.ev(('btn', {'down': False, 'button': 'left'}))
    time.sleep(0.5)
    check('  past the middle: a window of the first one', log('f')[-40:].count('on at 0 0 %s' % size) >= 1 and log('f')[-1] != 'close' and typed('b', 'f') == ['f'], log('f')[-6:])
    tap('alt', '3')
    check('  it goes away with the workspace there', fl.box(F) is None and side(B) == 'right', fl.box(F))
    tap('alt', '1')

    tap('alt', 'g')
    check('inside the wallpaper: only it on the first one, the second one as before', fl.box(A) is None and fl.box(F) is None and wall.pixels((5, 5)) == [WALL] and side(B) == 'right')
    check('  keys go to it', typed('game', 'b') == ['game'])
    at(half + half // 2, h // 2)
    q.click()
    check('  a click on the second one: its window has the keys, the wallpaper stays', typed('game', 'b') == ['b'] and wall.pixels((5, 5)) == [WALL])
    at(half // 2, h // 2)
    q.click()
    check('  a click on the wallpaper: back in', typed('game', 'b') == ['game'])
    tap('alt', 'g')
    check('  and out', fl.box(A) == a and typed('game', 'a', 'b', 'f') != ['game'], fl.box(A))

    vm('run', 'pkill -f "wlprobe b"')
    time.sleep(1)
    check('its window ended: the second one is empty', fl.box(B) is None and wall.pixels((w - 5, h - 5)) == [DESK])
    vm('shot', wall.OUT + '/end.ppm')


if __name__ == '__main__':
    wall.CONF, wall.steps, wall.ENV = CONF, steps, 'AIWM_SPLIT=1'
    wall.OUT = ROOT + '/build/aiwm-outputs'
    wall.main()
