#!/usr/bin/env python3
# aiterm の、字を選ぶ、コピー、貼りつけを確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aiterm.py [--kernel .|FILE|COMMIT]      AICLIP=FILE (履歴。既定は ~/ai/clip/wayland でビルドしたもの)、
#   AISH=FILE (既定は user/ でビルドしたもの)
# クリップボードの相手は aiclip (copy と paste)。見ること:
#   - ドラッグ、ダブルクリック (語)、トリプルクリック (行) で選んで Ctrl+Shift+C。選ぶだけでは変わらない
#   - 全角は 1 字、行末の空白は落とし、折りかえしただけの行はつなぐ。上の端の外まで引くとスクロールバックへ
#   - Ctrl+Shift+V と Shift+Insert で貼る (自分のコピーも)。制御文字は落とし、?2004 のときは囲んで、抜けだせない
#   - Ctrl+C はそのまま。読まない相手に大きなものを貼っても止まらず、順番も変わらない
#   - aish に何行か貼っても、Enter を押すまで動かない。aiterm が終わっても中身は残る
#   - Ctrl と + - 0 で字の大きさ。シェルには送らず、長い行は折りなおし、戻せば元のとおり
import base64, importlib.util, os, re, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('float', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall = fl.wall
check, vm = wall.check, wall.vm

MUSL = '/aarch64-unknown-linux-musl/release/'
TGT = os.environ.get('CARGO_TARGET_DIR', ROOT + '/desktop/target') + MUSL
AICLIP = os.environ.get('AICLIP') or os.path.expanduser('~/ai/clip/wayland/target' + MUSL + 'aiclip')
AISH = os.environ.get('AISH') or ROOT + '/user/target' + MUSL + 'aish'
MARK, SELECTED = (0xff, 0x00, 0xff), (0x3d, 0x4b, 0x73)
CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()) + '''
output * bg #203040 solid_color
bindsym Mod1+a exec /tmp/aiterm --opacity 1 -e sh /tmp/text.sh
bindsym Mod1+s exec /tmp/aiterm --opacity 1 -e sh /tmp/slow.sh
bindsym Mod1+d exec /tmp/aiterm --opacity 1 -e sh /tmp/many.sh
bindsym Mod1+g exec /tmp/aiterm --opacity 1 -e /tmp/aish
'''
# はじめの行は、升目の大きさを測る印 (10 升)。届いたバイトは、そのままファイルへ
HEAD = "printf '\\033[48;2;255;0;255m          \\033[0m\\r\\n'; "
TEXT = HEAD + '''printf 'hello world  /usr/bin/env   \\r\\n日本語のテスト ok\\r\\n'; seq -s, 1 200; echo end
stty raw -echo; [ -f /tmp/plain ] || printf '\\033[?2004h'; exec cat > /tmp/in'''
SLOW = "stty raw -echo; printf '\\033[?2004h'; touch /tmp/ready; sleep 5; exec cat > /tmp/in2"
MANY = HEAD.replace('printf', 'seq 1 300; printf', 1) + 'sleep 1000'
WRAPPED = ','.join(map(str, range(1, 201)))


def sh(cmd, secs=30):
    return vm('run', 'export XDG_RUNTIME_DIR=/tmp/run; ' + cmd, '-t', str(secs)).strip()


def put(f, text):
    sh('echo %s | base64 -d > %s' % (base64.b64encode(text.encode()).decode(), f))


def clip(text):
    sh('echo %s | base64 -d | aiclip copy' % base64.b64encode(text.encode()).decode())


def data(f):
    return base64.b64decode(re.sub(r'\s', '', sh('base64 < ' + f)))


def steps(q):
    w, h, _ = fl.shot()
    put('/tmp/text.sh', TEXT)
    put('/tmp/slow.sh', SLOW)
    put('/tmp/many.sh', MANY)
    sh('sudo cp /tmp/aiclip /usr/bin/')
    time.sleep(7)
    q.tap('alt', 'a')
    time.sleep(1.5)
    x0, y0, cw, ch = fl.box(MARK)
    cw //= 10

    def at(col, row):
        q.move(-2 * w, -2 * h)
        q.move(x0 + int(col * cw), y0 + row * ch + ch // 2)

    def button(down):
        q.ev(('btn', {'down': down, 'button': 'left'}))

    def drag(a, b):
        at(*a)
        button(True)
        q.move(int((b[0] - a[0]) * cw) // 2, (b[1] - a[1]) * ch // 2)
        at(*b)
        button(False)

    def clicks(col, row, n):
        time.sleep(0.5)
        at(col, row)
        for _ in range(n):
            q.click()

    def copied():
        q.tap('ctrl', 'shift', 'c')
        time.sleep(0.4)
        return sh('aiclip paste')

    clip('before')
    drag((0, 1), (5, 1))
    time.sleep(0.3)
    px = fl.shot()[2]
    color = lambda col, row: tuple(px[((y0 + row * ch + 1) * w + x0 + int(col * cw) + 1) * 3:][:3])
    check('a drag selects, in another colour', color(0, 1) == SELECTED and color(4, 1) == SELECTED and color(5, 1) != SELECTED, [color(c, 1) for c in range(7)])
    vm('shot', wall.OUT + '/select.ppm')
    check('  selecting alone copies nothing', sh('aiclip paste') == 'before', sh('aiclip paste'))
    t = copied()
    check('Ctrl+Shift+C copies it', t == 'hello', t)
    clicks(16.5, 1, 2)
    t = copied()
    check('a double click takes a path', t == '/usr/bin/env', t)
    clicks(8.5, 1, 3)
    t = copied()
    check('a triple click takes the line, without the blanks at its end', t == 'hello world  /usr/bin/env', t)
    drag((1, 2), (7.2, 2))
    t = copied()
    check('wide characters', t == '日本語の', t)
    clicks(30.5, 4, 3)
    t = copied()
    check('a wrapped line is one line', t == WRAPPED, t)
    drag((6, 1), (4, 2))
    t = copied()
    check('more than one line', t == 'world  /usr/bin/env\n日本', t)
    # Shift を押しながらのクリックで、終わりを動かす
    q.key('shift', True)
    at(6, 2)
    q.click()
    q.key('shift', False)
    t = copied()
    check('a click with Shift moves the end', t == 'world  /usr/bin/env\n日本語', t)

    # 字の大きさ: 16 → 24 → 16
    time.sleep(0.5)
    q.click()
    q.move(-2 * w, -2 * h)
    time.sleep(0.4)
    small, was = (x0, y0, cw, ch), fl.shot()[2]
    for _ in range(4):
        q.tap('ctrl', 'equal')
    time.sleep(0.6)
    x0, y0, cw, ch = fl.box(MARK)
    cw //= 10
    vm('shot', wall.OUT + '/large.ppm')
    check('Ctrl and + makes the letters larger', abs(cw / small[2] - 1.5) < 0.11 and abs(ch / small[3] - 1.5) < 0.11 and (x0, y0) == small[:2], (small, (x0, y0, cw, ch)))
    clicks(10.5, 4, 3)
    t = copied()
    check('  a wrapped line is folded again, and is still one line', t == WRAPPED, t)
    q.tap('ctrl', 'minus')
    time.sleep(0.4)
    cw2 = fl.box(MARK)[2] // 10
    check('  Ctrl and - smaller', small[2] < cw2 < cw, (small[2], cw2, cw))
    q.click()
    q.tap('ctrl', '0')
    q.move(-2 * w, -2 * h)
    time.sleep(0.6)
    now = fl.shot()[2]
    x0, y0, cw, ch = small
    # 時計のあるバーと、となりは見ない
    body = lambda p: [p[(y * w + x0) * 3:(y * w + x0 + 60 * cw) * 3] for y in range(y0, y0 + 6 * ch)]
    check('  Ctrl+0: as it was', body(now) == body(was), fl.box(MARK))
    t = data('/tmp/in')
    check('  the shell saw none of it', t == b'', t)
    sh('true > /tmp/in')
    drag((6, 1), (6, 2))
    copied()

    q.tap('ctrl', 'shift', 'v')
    time.sleep(0.5)
    t = data('/tmp/in')
    check('Ctrl+Shift+V pastes its own copy, in brackets', t == '\x1b[200~world  /usr/bin/env\r日本語\x1b[201~'.encode(), t)
    sh('true > /tmp/in')
    clip('a\x1b[201~\r\nrm x\x03\tb\u009b201~')
    q.tap('shift', 'insert')
    q.tap('ctrl', 'c')
    time.sleep(0.5)
    t = data('/tmp/in').lstrip(b'\0')
    check('Shift+Insert: nothing in the text gets out of the brackets. Ctrl+C is still Ctrl+C', t == b'\x1b[200~a[201~\rrm x\tb201~\x1b[201~\x03', t)
    q.tap('alt', 'shift', 'q')
    time.sleep(0.5)
    check('the copy of a closed aiterm was kept', 'world  /usr/bin/env\n日本語' in [base64.b64decode(l).decode() for l in sh('cat ~/.config/ai.syui.clip/history').split()], sh('cat ~/.config/ai.syui.clip/history'))

    sh('touch /tmp/plain')
    q.tap('alt', 'a')
    time.sleep(1.5)
    clip('ls\n')
    q.tap('ctrl', 'shift', 'v')
    time.sleep(0.4)
    clip('a\nb\n')
    q.tap('ctrl', 'shift', 'v')
    time.sleep(0.4)
    t = data('/tmp/in')
    check('without brackets: one line does not run by itself', t == b'lsa\rb\r', t)
    q.tap('alt', 'shift', 'q')

    # 5 秒読まない相手に 3 MB。そのあいだも選べて、打った字はあとに続く
    q.tap('alt', 's')
    sh('head -c 3000000 /dev/zero | tr "\\0" x | aiclip copy; while [ ! -e /tmp/ready ]; do sleep 0.1; done')
    q.tap('ctrl', 'shift', 'v')
    q.tap('z')
    t0 = time.time()
    while time.time() - t0 < 40 and sh('tail -c 1 /tmp/in2 2>/dev/null') != 'z':
        time.sleep(1)
    t = sh('wc -c < /tmp/in2; head -c 8 /tmp/in2 | od -An -c | tr -d " "; tail -c 8 /tmp/in2 | od -An -c | tr -d " "').split()
    check('a big paste to one that does not read for a while', t == ['3000013', '033[200~xx', 'x033[201~z'], t)
    q.tap('alt', 'shift', 'q')
    time.sleep(0.3)

    # 上の端の外 (aiwm のバー) まで引いて、待つ
    q.tap('alt', 'd')
    time.sleep(1.5)
    x0, y0, _, _ = fl.box(MARK)
    time.sleep(0.5)
    at(0, -2)
    button(True)
    q.move(0, -2 * h)
    time.sleep(1.5)
    button(False)
    vm('shot', wall.OUT + '/edge.ppm')
    t = copied().split('\n')
    n = y0 // ch
    check('dragging past the top goes into the scrollback', t == [str(i) for i in range(int(t[0] or 0), 299)] and len(t) > n + 5, (len(t), t[:2], t[-2:]))
    q.tap('alt', 'shift', 'q')
    time.sleep(0.3)

    q.tap('alt', 'g')
    time.sleep(1.5)
    clip('touch /tmp/p1\n  echo "日本 語" > /tmp/p2\n')
    q.tap('ctrl', 'shift', 'v')
    time.sleep(1)
    vm('shot', wall.OUT + '/aish.ppm')
    check('aish: lines pasted do not run', sh('ls /tmp/p1 /tmp/p2 2>/dev/null') == '', sh('ls /tmp'))
    q.tap('ret')
    time.sleep(1)
    check('  until Enter', sh('ls /tmp/p1; cat /tmp/p2') == '/tmp/p1\n日本 語', sh('ls /tmp'))


if __name__ == '__main__':
    wall.BINS += [os.path.relpath(f, TGT) for f in (AICLIP, AISH)]
    wall.CONF = CONF
    wall.steps = steps
    wall.main()
