#!/usr/bin/env python3
# aiwm の浮いた窓 (自由ウィンドウ) を、キーボードとマウスで動かして確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aiwm-float.py [--kernel .|FILE|COMMIT]
# desktop/examples/wlprobe の 320x200 の窓を、/etc/aiwm/config の決まったキー (修飾キーは Mod1) で使う。見ること:
#   - for_window [app_id=".*"] floating enable で、どの窓も浮く。同じところに出る窓は、ずらして重ねる
#   - $mod+Shift+矢印 で動き、押しつづけると動きつづける。窓の外へは逃げない
#   - $mod+Ctrl+矢印 で大きさが変わる。$mod+矢印 でほかの窓へ移って、いちばん上に出る
#   - $mod を押しながら、左ボタンのドラッグで動き、右ボタンのドラッグで大きさが変わる (窓にはボタンが届かない)
#   - 全画面にして、もどすと、もとの場所と大きさ。タイルに戻して、また浮かせられる
#   - 題の帯をつかんで動かせる。右の端の赤いボタンを押して、その上で離すと閉じる (外で離せば閉じない)。窓の角は丸い
#   - その左の緑のボタンで、並べるのと浮かせるのを切りかえる
#   - $mod+t (tiling toggle) で、みな並ぶ。あとから開いた窓も。もう一度で、もとの場所と大きさ
#   - 窓の中で押したまま外へ出ても、離すまで動きはその窓に届く
import importlib.util, os, re, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('wall', ROOT + '/test/aiwm-wall.py')
wall = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wall)
check, log, vm = wall.check, wall.log, wall.vm

A, B, DESK = (0xa0, 0x40, 0x40), (0x40, 0x60, 0x40), (0x20, 0x30, 0x40)
CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()) + '''
output * bg #203040 solid_color
for_window [app_id=".*"] floating enable
bindsym Mod1+a exec /tmp/wlprobe a a04040 > /tmp/a.log
bindsym Mod1+s exec /tmp/wlprobe s 406040 > /tmp/s.log
bindsym Mod1+z exec /tmp/wlprobe z 3060a0 > /tmp/z.log
'''


def shot():
    f = wall.OUT + '/shot.ppm'
    vm('shot', f)
    b = open(f, 'rb').read()
    w, h = map(int, b.split(b'\n', 2)[1].split())
    return w, h, b[-w * h * 3:]


def box(color):
    # その色の画素を囲む四角 (x, y, 幅, 高さ)
    w, h, px = shot()
    want = bytes(color)
    xs, ys = [], []
    for y in range(h):
        row = px[y * w * 3:(y + 1) * w * 3]
        i = row.find(want)
        while i >= 0 and i % 3:
            i = row.find(want, i + 1)
        if i < 0:
            continue
        j = row.rfind(want)
        while j % 3:
            j = row.rfind(want, 0, j + 2)
        xs += [i // 3, j // 3]
        ys.append(y)
    return (min(xs), ys[0], max(xs) - min(xs) + 1, ys[-1] - ys[0] + 1) if ys else None


def buttons(name):
    return [l for l in log(name) if l.startswith('button')]


def steps(q):
    sw, sh, _ = shot()

    def drag(button, dx, dy):
        q.key('alt', True)
        q.ev(('btn', {'down': True, 'button': button}))
        for _ in range(10):
            q.move(dx // 10, dy // 10)
        q.ev(('btn', {'down': False, 'button': button}))
        q.key('alt', False)
        time.sleep(0.5)

    q.tap('alt', 'a')
    time.sleep(1)
    a = box(A)
    check('a new window floats in the middle, at its own size', a and a[2:] == (320, 200) and abs(a[0] * 2 + 320 - sw) <= 1, a)
    if not a:
        return
    q.tap('alt', 's')
    time.sleep(1)
    b = box(B)
    check('the next one is put a little lower right, on top', b == (a[0] + 32, a[1] + 32, 320, 200), (a, b))

    for _ in range(3):
        q.tap('alt', 'shift', 'left')
    q.tap('alt', 'shift', 'up')
    time.sleep(0.3)
    check('$mod+Shift+arrows move it 20 pixels at a time', box(B) == (b[0] - 60, b[1] - 20, 320, 200), (b, box(B)))
    for k in ('alt', 'shift', 'left'):
        q.key(k, True)
    time.sleep(3)
    for k in ('left', 'shift', 'alt'):
        q.key(k, False)
    time.sleep(0.3)
    c = box(B)
    check('held, it keeps moving, and a part stays on the screen', c and c[0] == 0 and c[2] == 64, c)
    n = len([l for l in log('s') if l.startswith('key 105')])
    check('  the window does not get those keys', n == 0, log('s')[-6:])
    for _ in range(16):
        q.tap('alt', 'shift', 'right')
    time.sleep(0.3)
    b = box(B)
    check('  and it comes back', b and b[2:] == (320, 200), b)

    for _ in range(2):
        q.tap('alt', 'ctrl', 'right')
    q.tap('alt', 'ctrl', 'up')
    time.sleep(0.5)
    check('$mod+Ctrl+arrows change its size, the corner stays', box(B) == (b[0], b[1], 360, 180), (b, box(B)))
    check('  the window was told', 'configure 360x180 [4]' in log('s'), log('s')[-5:])

    q.tap('alt', 'right')
    time.sleep(0.4)
    check('$mod+arrow goes to the other window, and puts it on top', box(A) == a and log('a')[-1] != 'kbd leave' and 'kbd leave' in log('s'), (a, box(A)))
    q.tap('alt', 'f')
    time.sleep(0.5)
    check('full screen', box(A) == (0, 0, sw, sh), box(A))
    q.tap('alt', 'shift', 'right')
    q.tap('alt', 'f')
    time.sleep(0.5)
    check('  and back to the same place and size', box(A) == a, (a, box(A)))

    q.move(-2 * sw, -2 * sh)
    q.move(a[0] + 200, a[1] + 150)
    drag('left', 100, 50)
    check('$mod and the left button drag it', box(A) == (a[0] + 100, a[1] + 50, 320, 200), (a, box(A)))
    drag('right', 80, 40)
    check('$mod and the right button change its size', box(A) == (a[0] + 100, a[1] + 50, 400, 240), (a, box(A)))
    check('  the window does not get the buttons', buttons('a') == [], buttons('a'))
    q.click()
    check('  without $mod it does', buttons('a') == ['button 0x110 1', 'button 0x110 0'], buttons('a'))

    def grab(x, y, dx, dy):
        # (x, y) を押して、動かして、離す
        q.move(-2 * sw, -2 * sh)
        q.move(x, y)
        q.ev(('btn', {'down': True, 'button': 'left'}))
        for _ in range(10):
            q.move(dx // 10, dy // 10)
        q.ev(('btn', {'down': False, 'button': 'left'}))
        time.sleep(0.5)

    c, n = box(A), len(buttons('a'))
    grab(c[0] + 100, c[1] - 15, -50, -30)
    d = box(A)
    check('the title bar drags it', d == (c[0] - 50, c[1] - 30, 400, 240), (c, d))
    w, _, px = shot()
    at = lambda x, y: tuple(px[(y * w + x) * 3:][:3])
    check('the corners are round', at(d[0], d[1] + d[3] - 1) != A and at(d[0] + 12, d[1] + d[3] - 1) == A, at(d[0], d[1] + d[3] - 1))
    close = (d[0] + d[2] + 1 - 18, d[1] - 15)
    check('  a red button on the right', at(*close) == (0xff, 0x5f, 0x57), at(*close))
    grab(*close, -100, 100)
    check('  let go elsewhere: nothing', box(A) == d and buttons('a')[n:] == [], (box(A), buttons('a')[n:]))
    q.tap('alt', 'z')
    time.sleep(1)
    z = (0x30, 0x60, 0xa0)
    e = box(z)
    grab(e[0] + e[2] + 1 - 18, e[1] - 15, 0, 0)
    time.sleep(0.5)
    check('  a click closes the window', log('z')[-1] == 'close' and box(z) is None and box(A) == d, (e, box(A), log('z')[-3:]))

    # 左の緑のボタン: 並べる、浮かせる
    m = len(buttons('a'))
    green = (d[0] + d[2] + 1 - 40, d[1] - 15)
    check('  a green button beside it', shot()[2][(green[1] * w + green[0]) * 3:][:3] == bytes((0x28, 0xc8, 0x40)), green)
    q.move(-2 * sw, -2 * sh)
    q.move(*green)
    time.sleep(0.3)
    px = shot()[2]
    dark = lambda x, y: sum(sum(px[((y + j) * w + x + i) * 3:][:3]) < 200 for i in range(-3, 4) for j in range(-3, 4))
    check('  the pointer on it: a mark on both', dark(*green) > 5 and dark(*close) > 5, (dark(*green), dark(*close)))
    grab(*green, 0, 100)
    check('  let go elsewhere: nothing', box(A) == d, box(A))
    grab(*green, 0, 0)
    t = box(A)
    check('  a click tiles the window', t and t[2] > sw * 0.95 and t[3] > sh * 0.9 and box(B) is not None, t)
    vm('shot', wall.OUT + '/tiled.ppm')
    grab(t[0] + t[2] + 1 - 40, t[1] - 15, 0, 0)
    f = box(A)
    check('  another floats it again', f and f[2:] == (t[2] * 3 // 4, t[3] * 3 // 4), (t, f))
    check('  the window does not get these', buttons('a')[m:] == [], buttons('a')[m:])

    # 窓の中で押したまま外へ出ても、離すまでその窓へ (離してから leave)
    n = len(log('a'))
    grab(f[0] + 20, f[1] + 20, -10, -(f[1] + 10) // 10 * 10)
    g = log('a')[n:]
    up = g.index('button 0x110 0') if 'button 0x110 0' in g else 0
    check('a button held: the window hears of it until it is let go outside', up and 'ptr leave' not in g[:up] and 'ptr leave' in g[up:] and any(re.match(r'motion \d+(\.\d+)? -', l) for l in g[:up]), g[-8:])

    q.tap('alt', 'shift', 'spc')
    time.sleep(0.5)
    t = box(A)
    check('$mod+Shift+space: tiled, under the floating one', t and t[2] > sw * 0.95 and t[3] > sh * 0.9 and box(B) is not None, t)
    q.tap('alt', 'spc')
    q.tap('a')
    check('$mod+space goes to the floating one', 'key 30 1' in log('s'), log('s')[-5:])
    q.tap('alt', 'spc')
    q.tap('alt', 'shift', 'spc')
    time.sleep(0.5)
    f = box(A)
    check('  and floats again, at three quarters', f and f[2:] == (t[2] * 3 // 4, t[3] * 3 // 4) and f[0] == t[0] + t[2] // 8, (t, f))

    was = box(A), box(B)
    q.tap('alt', 't')
    time.sleep(0.7)
    a, b = box(A), box(B)
    check('$mod+t: side by side', a and b and abs(a[2] - b[2]) < 4 and a[2] > sw * 0.45 and min(a[3], b[3]) > sh * 0.9, (a, b))
    q.tap('alt', 'z')
    time.sleep(1.5)
    z = box((0x30, 0x60, 0xa0))
    check('  a new window too', z and abs(z[2] - sw // 3) < 20 and z[3] > sh * 0.9, z)
    q.tap('alt', 'shift', 'q')
    q.tap('alt', 't')
    time.sleep(0.7)
    back = [(box(A), box(B))]
    # 作業中の窓が変わっていれば、重なり方だけがちがう
    q.tap('alt', 'left')
    time.sleep(0.3)
    back.append((box(A), box(B)))
    check('  again: where they were, at their size', was in back, (was, back))


wall.CONF, wall.steps = CONF, steps
if __name__ == '__main__':
    wall.main()
