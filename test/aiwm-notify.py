#!/usr/bin/env python3
# aiwm の知らせ (ainotify) を、バーのベルと右上のカードで確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aiwm-notify.py [--kernel .|FILE|COMMIT]
# 見ること:
#   - ainotify が入っていれば、バーにベル。知らせが来ると金色になり、右上 (バーの下) にカード。新しいものが上
#   - カードはキーボードをとらず、押したものは下の窓に届く。録る口 (aivideo が使うもの) の絵にも入っている
#   - --keep でなければ、設定の show 秒で消える。録画中・配信中は --live のものだけ。clear で消える
#   - ベルを押すと、その下に一覧の窓。開くと金色でなくなり、スイッチで「今は出さない」
#   - 種類 (--kind) のアイコンの色と、進みぐあいの棒。作業中のカードは、時間がすすむ
#   - --by が atproto の handle なら、カードの左に丸くその人のアバター (ailog avatar の答えた絵。VM の ailog は試しのもの)
#   - カードの窓は、大きくても右の列 (幅は 400 か画面の 3 分の 1、バーの下から画面の下まで) からはみ出さない。size で大きくしても、その幅まで
import importlib.util, hashlib, os, re, struct, time, zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('fl', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall = fl.wall
check, log, vm = wall.check, wall.log, wall.vm

A = (0xa0, 0x40, 0x40)
# カードと窓の地 (0x161a24 を 244 の濃さで A の上に)
PLATE = (28, 27, 37)
GOLD = (0xf5, 0xc5, 0x18)
N = 'XDG_RUNTIME_DIR=/tmp/run ainotify '
# バーのアイコンは見るものだけ (像に入っているほかのものが並ばないように)
CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()).replace('# item ainotify\n', 'item ainotify\n') + '''
output * bg #203040 solid_color
bindsym Mod1+a exec /tmp/wlprobe a a04040 > /tmp/a.log
bindsym Mod1+b exec /tmp/wlprobe ainotify.card ff00ff 1200x2000 > /tmp/big.log
'''
wall.BINS.append('ainotify')
wall.PREP = r'''sudo cp /tmp/ainotify /usr/bin/; mkdir -p ~/.config/ai.syui.os/notify; echo "show 2" > ~/.config/ai.syui.os/notify/config
cat > /tmp/ailog <<'X'
#!/bin/sh
case "$1" in
  avatar) printf '{"handle":"%s","path":"/tmp/ai.test.png"}\n' "$2" ;;
  *) echo 'not logged in' >&2; exit 1 ;;
esac
X
sudo install -m 755 /tmp/ailog /usr/bin/ailog'''


def png(w, h, rgb):
    raw = b''.join(b'\0' + bytes(rgb) * w for _ in range(h))
    chunk = lambda t, d: struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d))
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b'')


def sh(cmd, secs=30):
    return vm('run', cmd, '-t', str(secs)).strip()


def shot():
    w, h, b = fl.shot()
    return w, h, lambda x, y: tuple(b[(y * w + x) * 3:][:3])


def near(a, b, d=14):
    return all(abs(x - y) <= d for x, y in zip(a, b))


def icons(w, px):
    # バーの右の、明るい点のある四角: (左, 右)。ベル、時計、ワークスペースの番号
    lit = [x for x in range(w - 300, w) if any(sum(px(x, y)) > 360 for y in range(2, 22))]
    runs, last = [], -99
    for x in lit:
        if x - last > 14:
            runs.append([x, x])
        last = runs[-1][1] = x
    return runs


def gold(px, run):
    return sum(near(px(x, y), GOLD, 40) for x in range(run[0], run[1] + 1) for y in range(2, 26))


def screen():
    w, h, px = fl.shot()
    out = bytearray(b'\xff' * (w * h * 4))
    out[0::4], out[1::4], out[2::4] = px[2::3], px[1::3], px[0::3]
    return hashlib.sha256(out).hexdigest()


def steps(q):
    for _ in range(20):
        w, h, px = shot()
        bell = icons(w, px)
        if len(bell) == 3:
            break
        time.sleep(0.5)
    check('the bell is on the bar, left of the clock', len(bell) == 3 and bell[0][1] - bell[0][0] < 24, bell)
    if len(bell) != 3:
        return
    ix = (bell[0][0] + bell[0][1]) // 2
    check('  not gold yet', gold(px, bell[0]) < 10, gold(px, bell[0]))
    q.tap('alt', 'a')
    time.sleep(1)
    n = len(log('a'))

    # カードは 340 の幅で、右の端から 6、上はバーの下 (34)。見る点は窓の題の帯 (y 67 まで) より下に
    left, top = w - 6 - 340, 34
    inside = lambda y: (left + 6, top + y)
    sh(N + 'send --keep --by syui こんにちは、アイ。これはカードに出る知らせ')
    time.sleep(0.8)
    w, h, px = shot()
    check('a notice: a card at the top right, under the bar', near(px(*inside(50)), PLATE) and px(left - 10, top + 50) == A and px(left + 6, top - 4) != PLATE, (px(*inside(50)), px(left - 10, top + 50)))
    vm('shot', wall.OUT + '/card.ppm')
    check('  the bell turns gold', gold(px, bell[0]) > 20, gold(px, bell[0]))
    check('  the window keeps the keyboard', 'kbd leave' not in log('a')[n:], log('a')[n:])
    a = screen()
    o = sh('XDG_RUNTIME_DIR=/tmp/run /tmp/wlprobe shot - /tmp/c.raw; sha256sum /tmp/c.raw')
    check('  it is in the picture a recorder gets', a in o, (a, o))
    q.move(-2 * w, -2 * h)
    q.move(left + 170, top + 50)
    q.click()
    time.sleep(0.3)
    b = fl.buttons('a')
    check('a click on the card goes to the window under it', 'button 0x110 1' in b, b)

    sh(N + 'send --keep --by ai 二つ目')
    time.sleep(0.8)
    w, h, px = shot()
    # 1 枚目 (新しいもの、1 行) の板は 69 の高さ、あいだ 8
    check('a second one: on top, the first below it', near(px(*inside(50)), PLATE) and px(left + 6, top + 73) == A and near(px(*inside(69 + 8 + 50)), PLATE), (px(left + 6, top + 73), px(*inside(127))))
    sh(N + 'send すぐ消える')
    time.sleep(0.8)
    tall = shot()[2](*inside(69 * 2 + 16 + 50))
    time.sleep(2.5)
    w, h, px = shot()
    check('not kept: gone after show seconds (2)', near(tall, PLATE) and px(*inside(69 * 2 + 16 + 50)) == A and near(px(*inside(50)), PLATE), (tall, px(*inside(69 * 2 + 16 + 50))))

    sh('printf "mode live\\npid %s\\n" $(pidof aiwm) > /tmp/run/aivideo.state')
    time.sleep(1.5)
    w, h, px = shot()
    check('on air: no card for notices not meant for it', px(*inside(50)) == A, px(*inside(50)))
    sh(N + 'send --keep --live --by syui 配信のコメント')
    time.sleep(0.8)
    w, h, px = shot()
    check('  a --live one is shown', near(px(*inside(50)), PLATE) and px(*inside(69 + 8 + 50)) == A, (px(*inside(50)), px(*inside(127))))
    vm('shot', wall.OUT + '/live.ppm')
    sh('printf "mode idle\\npid 0\\n" > /tmp/run/aivideo.state')
    time.sleep(1.5)
    check('  after it, all again', near(shot()[2](*inside(69 * 2 + 16 + 50)), PLATE), shot()[2](*inside(69 * 2 + 16 + 50)))
    sh(N + 'clear')
    time.sleep(0.8)
    check('clear: the cards go', shot()[2](*inside(50)) == A, shot()[2](*inside(50)))

    # 種類の色と、進みぐあいの棒 (1 行のカードは 69 の高さで、棒があれば 81)。棒は下から 16〜12
    BLUE, GREEN, FILL = (0x6a, 0xb7, 0xf5), (0x5f, 0xd3, 0x8d), (0x2a, 0x30, 0x40)
    has = lambda px, c: sum(near(px(x, y), c, 40) for x in range(left + 14, left + 30) for y in range(top + 14, top + 32))
    sh(N + 'send --id job --kind busy --progress 1/2 --keep 半分まで来た')
    time.sleep(0.8)
    w, h, px = shot()
    bar = [px(left + x, top + 67) for x in (24, 160, 180, 316)]
    check('work going on: blue, and a bar half way', has(px, BLUE) > 10 and near(bar[0], BLUE) and near(bar[1], BLUE) and near(bar[2], FILL) and near(bar[3], FILL), (has(px, BLUE), bar))
    vm('shot', wall.OUT + '/busy.ppm')
    corner = lambda px: [px(x, y) for y in range(top + 14, top + 30) for x in range(left + 240, left + 326)]
    was = corner(px)
    time.sleep(1.2)
    check('  its time goes on', corner(shot()[2]) != was, '')
    sh(N + 'send --id job --kind ok --keep できた')
    time.sleep(0.8)
    w, h, px = shot()
    check('  done: green, without the bar', has(px, GREEN) > 10 and has(px, BLUE) == 0 and px(left + 24, top + 74) == A, (has(px, GREEN), px(left + 24, top + 74)))
    vm('shot', wall.OUT + '/done.ppm')
    was = corner(px)
    time.sleep(1.2)
    check('  and its time stands still', corner(shot()[2]) == was, '')
    sh(N + 'clear')
    time.sleep(0.8)

    # 大きさ: 1.2 倍なら幅 408 で、列 (画面の 3 分の 1) より大きくしても、列の幅まで
    left_of = lambda px: next(x for x in range(w // 2, w) if px(x, top + 40) != A)
    sh(N + 'send --id big --kind ok --keep 大きく')
    sizes = []
    for s in ('100%', '120%', '300%', '100%'):
        sh(N + 'size ' + s)
        time.sleep(0.8)
        px = shot()[2]
        sizes.append(w - 6 - left_of(px))
        if s == '300%':
            vm('shot', wall.OUT + '/size.ppm')
    check('size: the card grows, as far as its column', [abs(a - b) <= 1 for a, b in zip(sizes, (340, 408, max(400, w // 3), 340))] == [True] * 4, sizes)
    sh(N + 'clear')
    time.sleep(0.8)

    # atproto の handle なら、左に丸くアバター (試しの ailog が /tmp/ai.test.png と答える。VM はネットに行かない)
    face_png = wall.OUT + '/ai.test.png'
    open(face_png, 'wb').write(png(64, 64, (0xe0, 0x20, 0x20)))
    vm('put', face_png, '/tmp/ai.test.png')
    sh(N + 'send --keep --by ai.test アバターのある人')
    time.sleep(1.2)
    w, h, px = shot()
    face, corner = px(left + 14 + 18, top + 14 + 18), px(left + 16, top + 16)
    check('a handle: its avatar, round, at the left of the card', face == (0xe0, 0x20, 0x20) and not near(corner, face, 60), (face, corner))
    vm('shot', wall.OUT + '/face.ppm')
    sh(N + 'clear')
    time.sleep(0.8)

    # 大きすぎるカードの窓 (1200x2000): 右の列 (幅は 400 か画面の 3 分の 1、右の端から 6、バーの下から画面の下の 6 まで) だけに出る
    q.tap('alt', 'b')
    time.sleep(1.5)
    w, h, px = shot()
    M = (0xff, 0, 0xff)
    col = w - 6 - max(400, w // 3)
    check('a card window too big: only in the right column', px(col + 4, top + 50) == M and px(w - 8, h - 8) == M and px(col - 4, top + 50) == A and px(w - 3, top + 50) != M and px(col + 4, h - 3) != M and px(col + 4, top - 4) != M,
          (px(col + 4, top + 50), px(w - 8, h - 8), px(col - 4, top + 50), px(w - 3, top + 50), px(col + 4, h - 3), px(col + 4, top - 4)))
    vm('shot', wall.OUT + '/big.ppm')
    sh('kill $(pidof wlprobe | tr " " "\\n" | sort -n | tail -1)')
    time.sleep(0.8)
    check('  gone with it', shot()[2](col + 4, top + 50) == A, shot()[2](col + 4, top + 50))

    q.move(-2 * w, -2 * h)
    q.move(ix, 12)
    q.click()
    time.sleep(1)
    w, h, px = shot()
    pl = min(ix - 160, w - 6 - 320)
    check('a click on the bell: the list under it', near(px(pl + 6, top + 20), PLATE), px(pl + 6, top + 20))
    vm('shot', wall.OUT + '/panel.ppm')
    check('  and the bell is not gold any more', gold(px, bell[0]) < 10, gold(px, bell[0]))
    q.move(pl + 320 - 16 - 20 - ix, top + 23 - 12)
    q.click()
    time.sleep(0.5)
    check('  the switch: do not disturb', sh(N + 'quiet') == 'on', sh(N + 'quiet'))
    q.move(0, 64 - 23)
    q.click()
    time.sleep(0.5)
    check('  the switch under it: atproto notifications', sh(N + 'atproto') == 'off', sh(N + 'atproto'))
    sh(N + 'send --keep 静か')
    time.sleep(0.8)
    q.tap('esc')
    time.sleep(0.5)
    w, h, px = shot()
    check('  Esc closes it, and quiet shows no card', px(*inside(50)) == A and px(pl + 6, top + 50) == A, (px(*inside(50)), px(pl + 6, top + 50)))
    sh(N + 'quiet off')
    print(sh('cat /tmp/aiwm.log | grep -i ainotify | tail -5'))


wall.CONF, wall.steps = CONF, steps
if __name__ == '__main__':
    wall.main()
