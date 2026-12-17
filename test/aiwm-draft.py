#!/usr/bin/env python3
# 入力メソッドの下書きを、aiwm がかわりに描く (aarch64 の VM。画面は virtio-gpu)
#   test/aiwm-draft.py [--kernel .|FILE|COMMIT]
# desktop/examples/wlprobe が、入力欄 (text はカーソルの場所を言わない、caret は言う) と、入力メソッド (im draft) になる。見ること:
#   - 場所を言わない入力欄: まだ押していなければ窓の下のほうのまんなか、押したら、そのすぐ上に (上になければ下) 下書き
#   - 変換している文節に太い下線。候補の窓は、下書きのむこうに (押したところをかくさない)
#   - 確定すると消えて、字は入力欄に届く。下書きも届く (自分で描くもののため)
#   - 長い下書きは、画面に入るだけ。カーソルは見えたまま
#   - 場所を言う入力欄には描かない。候補の窓は、そのカーソルのすぐ下
#   - 壁紙の中に入っているとき (ゲーム) も同じ。出たら消える
import importlib.util, os, re, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('fl', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall, check, log, vm = fl.wall, fl.check, fl.log, fl.vm

BACK, LIST = (0x16, 0x1a, 0x24), (0xff, 0x00, 0xff)
GOLD = (0xf5, 0xc5, 0x18)
H, GAP = 38, 18
CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()) + '''
output * bg #203040 solid_color
for_window [app_id="game"] wallpaper enable
bindsym Mod1+a exec /tmp/wlprobe a a04040 text > /tmp/a.log
bindsym Mod1+s exec /tmp/wlprobe b 406040 caret > /tmp/b.log
bindsym Mod1+x exec /tmp/wlprobe game 808020 text > /tmp/game.log
bindsym Mod1+i exec /tmp/wlprobe im draft > /tmp/im.log
bindsym Mod1+g wallpaper toggle
'''


def steps(q):
    w, h, _ = fl.shot()

    def tap(*k, wait=0.6):
        q.tap(*k)
        time.sleep(wait)

    def click(x, y):
        q.move(-2 * w, -2 * h)
        q.move(x, y)
        time.sleep(0.2)
        q.click()
        time.sleep(0.4)

    def draft():
        # 下書きの四角 (線までの外側)
        b = fl.box(BACK)
        return b and (b[0] - 1, b[1] - 1, b[2] + 2, b[3] + 2)

    def gold(r):
        # 四角 r の中の、注目のところ (金色)
        sw, _, px = fl.shot()
        at = [(x, y) for y in range(r[1], r[1] + r[3]) for x in range(r[0], r[0] + r[2]) if tuple(px[(y * sw + x) * 3:][:3]) == GOLD]
        return at and (min(x for x, _ in at), min(y for _, y in at), max(x for x, _ in at) + 1, max(y for _, y in at) + 1)

    tap('alt', 'i', wait=1)
    tap('alt', 'a', wait=1.5)
    a = fl.box((0xa0, 0x40, 0x40))
    check('a window with a field', bool(a), a)
    tap('n')
    d = draft()
    check('not clicked yet: the draft is low in the middle', d and abs(d[0] + d[2] / 2 - (a[0] + a[2] / 2)) <= 2 and d[1] > h / 2 and d[3] == H, d)
    check('  the field gets it too', 'preedit "にほんごを"' in log('a'), log('a')[-4:])
    x, y = w // 3, h * 2 // 3
    click(x, y)
    d = draft()
    check('after a click: just above it', d and d[:2] == (x, y - GAP - H) and d[3] == H, (d, x, y))
    c = d and gold(d)
    check('  with a cursor at its end', c and c[2] - c[0] == 2 and c[2] > d[0] + d[2] - 20, (c, d))
    tap('spc')
    d, l = draft(), fl.box(LIST)
    check('converting: the candidates above the draft', d and l and l[:2] == (d[0], d[1] - 6 - 60) and l[2:] == (120, 60), (d, l))
    os.replace(wall.OUT + '/shot.ppm', wall.OUT + '/draft.ppm')
    c = d and gold(d)
    check('  a thick line under the chosen words', c and c[3] - c[1] == 3 and d[2] * 0.5 < c[2] - c[0] < d[2] * 0.8, (c, d))
    tap('ret')
    check('done: both are gone', draft() is None and fl.box(LIST) is None, (draft(), fl.box(LIST)))
    check('  and the words are in the field', 'commit "日本語を"' in log('a'), log('a')[-4:])
    tap('n')
    click(x, a[1] + 8)
    tap('spc')
    d, l = draft(), fl.box(LIST)
    check('a click near the top: below it, with the candidates below', d and l and d[1] == a[1] + 8 + GAP and l[1] == d[1] + H + 6, (d, l))
    tap('m')
    d = draft()
    c = d and gold(d)
    check('a long one stays on the screen, its end in sight', d and d[0] >= 0 and d[0] + d[2] <= w and d[2] == w - 2 * GAP and c and c[2] > d[0] + d[2] - 40, (d, c))
    tap('ret')

    tap('alt', 's', wait=1.5)
    b = fl.box((0x40, 0x60, 0x40))
    tap('n')
    check('a field that tells its cursor: nothing drawn for it', b and draft() is None and 'preedit "にほんごを"' in log('b'), (b, draft()))
    tap('spc')
    l = fl.box(LIST)
    check('  the candidates right below its cursor', l and l[:2] == (b[0] + 40, b[1] + 50), (b, l))
    tap('ret')
    tap('alt', 'shift', 'q', wait=1)
    tap('alt', 'shift', 'q', wait=1)

    tap('alt', 'x', wait=1.5)
    tap('alt', 'g', wait=1)
    click(x, y)
    tap('n')
    d = draft()
    check('inside the wallpaper: the same', d and d[:2] == (x, y - GAP - H) and 'preedit "にほんごを"' in log('game'), (d, log('game')[-3:]))
    tap('alt', 'g', wait=1)
    check('  gone when leaving it', draft() is None, draft())


if __name__ == '__main__':
    wall.CONF, wall.steps = CONF, steps
    wall.OUT = ROOT + '/build/aiwm-draft'
    wall.main()
