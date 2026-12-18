#!/usr/bin/env python3
# aiwm の壁紙の層を、キーボードとマウスを動かして確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aiwm-wall.py [--kernel .|FILE|COMMIT]
# desktop/examples/wlprobe (来たものを 1 行ずつ書くだけの窓) を、壁紙と、ふつうの窓 (term) に使う。見ること:
#   - 壁紙は画面いっぱいで、ほかの窓のいちばん下に、どのワークスペースでも出ている
#   - 中に入る操作 (Space を押したまま Enter) をするまで、キーもポインタも 1 つも壁紙に届かない
#   - 打っていて Space と Enter が少し重なっただけでは入らない
#   - 入ったら壁紙だけが映り、キーもポインタもみんなそちらへ。同じ操作で出る。入っているときに壁紙が終わっても出る
#   - ポインタを留める (zwp_pointer_constraints_v1) と、動き (zwp_relative_pointer_v1) だけが届く
#   - aiterm の背景は透けて、うしろの壁紙とまざる (字とカーソルは透けない)。--opacity 1 なら透けない
import glob, json, os, re, shutil, socket, subprocess, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = ROOT + '/build/aiwm-wall'
QMP = '/tmp/aiwm-wall-%d.qmp' % os.getpid()
WALL, TERM, LATE = (0xa0, 0x40, 0x40), (0x40, 0x60, 0x40), (0x40, 0x40, 0xa0)
CONF = '''
output * bg #203040 solid_color
bindsym Mod1+Return exec /tmp/wlprobe term 406040 > /tmp/term.log
bindsym Mod1+w exec /tmp/wlprobe wall 4040a0 late > /tmp/late.log
bindsym Mod1+n exec /tmp/wlprobe "" 404040 > /tmp/none.log
bindsym Space+Return wallpaper toggle
bindsym Mod4+Return wallpaper toggle
bindsym Mod1+t exec /tmp/aiterm -e /bin/sleep 60
bindsym Mod1+y exec /tmp/aiterm --opacity 1 -e /bin/sleep 60
bindsym Mod1+3 workspace number 3
bindsym Mod1+4 workspace number 4
bindsym Mod1+2 workspace number 2
bindsym Mod1+1 workspace number 1
for_window [app_id="wall"] wallpaper enable
exec /tmp/wlprobe wall a04040 lock nocursor > /tmp/wall.log
'''
# ほかのテストが足すもの: 写すプログラム、QEMU の引数、aiwm を動かす前にすること、aiwm の環境変数
BINS = ['aiwm', 'aiterm', 'examples/wlprobe']
ARGS = PREP = ENV = ''
bad = 0


def vm(*a, t=120):
    r = subprocess.run(['python3', 'test/vm.py', *a], cwd=ROOT, capture_output=True, text=True, timeout=t)
    return r.stdout


class Qmp:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(path)
        self.f = self.s.makefile('rw')
        self.f.readline()
        self.cmd('qmp_capabilities')

    def cmd(self, name, **a):
        self.f.write(json.dumps({'execute': name, 'arguments': a}) + '\n')
        self.f.flush()
        while True:
            r = json.loads(self.f.readline())
            if 'error' in r:
                sys.exit('qmp: %s: %s' % (name, r['error']))
            if 'return' in r:
                return r['return']

    def ev(self, *events):
        self.cmd('input-send-event', events=[{'type': t, 'data': d} for t, d in events])
        time.sleep(0.02)

    def key(self, name, down):
        self.ev(('key', {'down': down, 'key': {'type': 'qcode', 'data': name}}))

    def tap(self, *names):
        for n in names:
            self.key(n, True)
        for n in reversed(names):
            self.key(n, False)
        time.sleep(0.1)

    def chord(self, ms):
        # Space を押したまま Enter を押し、ms だけ両方
        self.key('spc', True)
        time.sleep(0.05)
        self.key('ret', True)
        time.sleep(ms / 1000)
        self.key('ret', False)
        self.key('spc', False)
        time.sleep(0.4)

    def move(self, dx, dy):
        self.ev(('rel', {'axis': 'x', 'value': dx}))
        self.ev(('rel', {'axis': 'y', 'value': dy}))

    def click(self):
        for d in (True, False):
            self.ev(('btn', {'down': d, 'button': 'left'}))


def check(name, ok, why=''):
    global bad
    bad += not ok
    print('%s %s%s' % ('ok  ' if ok else 'FAIL', name, '' if ok else ': %s' % (why,)), flush=True)


def log(name):
    # 時刻を除いた行
    return [l.split(' ', 1)[1] for l in vm('run', 'cat /tmp/%s.log' % name).splitlines() if re.match(r'\d+ ', l)]


def inputs(lines):
    return [l for l in lines if re.match(r'(key|mods|kbd|ptr|motion|rel|button|axis|locked|unlocked)\b', l)]


def pixels(*at):
    f = OUT + '/shot.ppm'
    vm('shot', f)
    b = open(f, 'rb').read()
    w, h = map(int, b.split(b'\n', 2)[1].split())
    px = b[-w * h * 3:]
    return [tuple(px[(y * w + x) * 3:][:3]) for x, y in at]


def main():
    kernel = sys.argv[sys.argv.index('--kernel') + 1] if '--kernel' in sys.argv else '.'
    shutil.rmtree(OUT, ignore_errors=True)
    os.makedirs(OUT)
    tgt = os.environ.get('CARGO_TARGET_DIR', ROOT + '/desktop/target') + '/aarch64-unknown-linux-musl/release'
    subprocess.run(['cargo', 'build', '-q', '--release', '--bins', '--examples'], cwd=ROOT + '/desktop', check=True)
    for f in BINS:
        shutil.copy(tgt + '/' + f, OUT)
    font = sorted(glob.glob(ROOT + '/repo/*/desktop/aifont-*.zst'))
    if not font:
        sys.exit('aiwm-wall: no aifont package in repo/ (bin/mkpkg.sh pkg/desktop/aifont)')
    tar = subprocess.run(['zstd', '-dcq', font[-1]], capture_output=True, check=True).stdout
    ttf = subprocess.run(['tar', '-xOf', '-', 'usr/share/fonts/aifont/aifont.ttf'], input=tar, capture_output=True, check=True).stdout
    open(OUT + '/aifont.ttf', 'wb').write(ttf)
    open(OUT + '/config', 'w').write(CONF)
    os.environ['AIOS_DISPLAY'] = 'none'
    os.environ['AIOS_QEMU_ARGS'] = '-device virtio-mouse-pci -qmp unix:%s,server,nowait ' % QMP + ARGS
    r = vm('start', '--www', OUT, '--snapshot', '--kernel', kernel, t=1200)
    if '"ready": true' not in r:
        sys.exit('vm: ' + r)
    try:
        # http の口が開くまで (ホストの名前を引くので遅いことがある)
        for _ in range(30):
            if 'READY' in vm('run', 'cd /tmp && fetch http://10.0.2.2:8000/config > c 2>/dev/null && grep -q wallpaper c && echo READY'):
                break
            time.sleep(1)
        # /dev/input は root:input (994)。グループのなかったころのイメージなら、足して、ログインしなおす (getty がまた入れる)
        if '994' not in vm('run', 'id -G').split():
            vm('run', "grep -q ^input: /etc/group || sudo sh -c 'echo input:x:994:ai >> /etc/group'")
            vm('run', 'kill -HUP $$', '-t', '8')
        vm('run', 'cd /tmp; for x in ' + ' '.join(map(os.path.basename, BINS)) + ' aifont.ttf; do fetch http://10.0.2.2:8000/$x > $x; chmod 755 $x; done; '
                  'sudo mkdir -p /usr/share/fonts/aifont; sudo cp aifont.ttf /usr/share/fonts/aifont/; '
                  'mkdir -p ~/.config/ai.syui.os/wm run; chmod 700 run; cp c ~/.config/ai.syui.os/wm/config')
        if PREP:
            print(vm('run', PREP, '-t', '200', t=300).strip())
        vm('bg', 'XDG_RUNTIME_DIR=/tmp/run %s /tmp/aiwm > /tmp/aiwm.log 2>&1' % ENV)
        time.sleep(3)
        steps(Qmp(QMP))
        print(vm('run', 'cat /tmp/aiwm.log').strip())
    finally:
        vm('stop')
    print('%s: %d failed' % (os.path.basename(sys.argv[0])[:-3], bad))
    sys.exit(1 if bad else 0)


def steps(q):
    w = log('wall')
    size = re.match(r'configure (\d+)x(\d+) \[2\]', next((l for l in w if l.startswith('configure')), ''))
    check('wallpaper: full screen, not activated', bool(size), w[:3])
    if not size:
        return
    sw, sh = map(int, size.groups())
    mid, edge = (sw // 2, sh // 2), (1, 1)
    check('wallpaper alone is on the screen', pixels(mid, edge) == [WALL, WALL], pixels(mid, edge))

    q.tap('alt', 'ret')
    time.sleep(1)
    check('a window goes on top, the wallpaper shows around it', pixels(mid, edge) == [TERM, WALL], pixels(mid, edge))
    q.tap('a')
    q.tap('spc')
    q.tap('ret')
    q.move(20, 10)
    q.click()
    q.move(-2 * sw, -2 * sh)  # 左上のすみ: 壁紙の上
    q.click()
    q.move(1, 0)
    t = inputs(log('term'))
    check('keys and the pointer go to the window', {'key 30 1', 'key 57 1', 'key 28 1', 'button 0x110 1'} <= set(t) and any(l.startswith('motion') for l in t), t)
    q.chord(100)
    check('a short overlap of Space and Enter is just typing', 'kbd leave' not in log('term') and log('term').count('key 28 0') == 2, log('term'))
    check('nothing has reached the wallpaper', inputs(log('wall')) == [], inputs(log('wall')))

    q.tap('alt', '2')
    check('the wallpaper is on the other workspace too', pixels(mid) == [WALL], pixels(mid))
    q.tap('alt', '1')
    q.move(sw // 2, sh // 2)
    n = len(log('term'))

    q.chord(500)
    w, t = inputs(log('wall')), log('term')[n:]
    check('Space+Enter held: inside', w[:1] == ['kbd enter'] and any(l.startswith('ptr enter') for l in w) and 'locked' in w, w)
    check('  the keys of it do not reach the wallpaper', not any(l.startswith('key') for l in w), w)
    check('  the window sees them released, then leaves', t.index('key 28 0') < t.index('kbd leave') and 'key 57 0' in t and 'ptr leave' in t, t)
    check('  activated', 'configure %dx%d [2, 4]' % (sw, sh) in log('wall'), log('wall')[-8:])
    check('  only the wallpaper is on the screen', pixels(mid, edge) == [WALL, WALL], pixels(mid, edge))

    n, m = len(inputs(log('wall'))), len(inputs(log('term')))
    q.tap('w')
    q.tap('alt', 'ret')
    q.move(7, -5)
    q.click()
    w = inputs(log('wall'))[n:]
    want = ['key 17 1', 'key 17 0', 'key 56 1', 'mods 8', 'key 28 1', 'key 28 0', 'rel 7 0', 'rel 0 -5', 'button 0x110 1', 'button 0x110 0']
    check('  keys (the bindings too), relative motion and buttons go to the wallpaper', [l for l in w if l in want][:2] == want[:2] and set(want) <= set(w), w)
    check('  the pointer is locked: no motion', not any(l.startswith('motion') for l in w), w)
    check('  nothing goes to the window', inputs(log('term'))[m:] == [], inputs(log('term'))[m:])

    n, m = len(inputs(log('wall'))), len(inputs(log('term')))
    q.chord(500)
    w, t = inputs(log('wall'))[n:], inputs(log('term'))[m:]
    check('Space+Enter held: out', {'kbd leave', 'ptr leave', 'unlocked'} <= set(w) and t[:1] == ['kbd enter'] and any(l.startswith('ptr enter') for l in t), (w, t))
    check('  the window is back on top', pixels(mid, edge) == [TERM, WALL], pixels(mid, edge))
    n, m = len(inputs(log('wall'))), len(inputs(log('term')))
    q.tap('a')
    q.move(3, 3)
    q.click()
    check('  and gets the keys and the pointer', {'key 30 1', 'button 0x110 1'} <= set(inputs(log('term'))[m:]) and inputs(log('wall'))[n:] == [], (inputs(log('wall'))[n:], inputs(log('term'))[m:]))

    n, m = len(inputs(log('wall'))), len(inputs(log('term')))
    q.tap('meta_l', 'ret')
    time.sleep(0.3)
    w = inputs(log('wall'))[n:]
    check('a modifier and Enter: inside at once', 'kbd enter' in w and 'kbd leave' not in w and pixels(mid, edge) == [WALL, WALL], (w, pixels(mid, edge)))
    q.tap('w')
    q.tap('meta_l', 'ret')
    time.sleep(0.3)
    w, t = inputs(log('wall'))[n:], inputs(log('term'))[m:]
    check('  and out again', {'key 17 1', 'kbd leave'} <= set(w) and pixels(mid, edge) == [TERM, WALL], (w, pixels(mid, edge)))
    check('  nobody sees that Enter', not any(l.startswith('key 28') for l in w + t), (w, t))

    def frames():
        return [int(l.split()[1]) for l in log('wall') if l.startswith('frames')][-1]
    a = frames()
    time.sleep(2.2)
    check('the wallpaper keeps moving', frames() > a, (a, frames()))

    q.chord(500)
    m = len(inputs(log('term')))
    vm('run', 'kill $(pidof wlprobe | tr " " "\\n" | sort -n | head -1)')
    time.sleep(0.5)
    q.tap('a')
    t = inputs(log('term'))[m:]
    check('the wallpaper quits while we are inside: out', t[:1] == ['kbd enter'] and 'key 30 1' in t and pixels(mid) == [TERM], (t, pixels(mid)))
    n = len(log('term'))
    q.chord(500)
    t = log('term')[n:]
    check('without a wallpaper Space+Enter is just typing', [l for l in t if not l.startswith('frames')] == ['key 57 1', 'key 28 1', 'key 28 0', 'key 57 0'], t)

    q.tap('alt', 'w')
    time.sleep(1)
    n, m = len(inputs(log('late'))), len(inputs(log('term')))
    q.tap('a')
    check('a window that names itself after the first configure: straight to the wallpaper', [l for l in log('late') if l.startswith('configure')][:2] == ['configure 0x0 []', 'configure %dx%d [2]' % (sw, sh)] and pixels(mid, edge) == [TERM, LATE], (log('late')[:6], pixels(mid, edge)))
    check('  and the keys stay with the window', n == 0 and inputs(log('late')) == [] and 'key 30 1' in inputs(log('term'))[m:], (inputs(log('late')), inputs(log('term'))[m:]))
    q.tap('alt', 'n')
    time.sleep(1)
    c = [l for l in log('none') if l.startswith('configure')]
    check('a window without a name is tiled', len(c) == 2 and c[0] == 'configure 0x0 []' and c[1].endswith('x%d [5, 6, 7, 8, 4]' % (sh - 2 * 8 - 32)), c)

    def near(a, b):
        return all(abs(x - y) <= 2 for x, y in zip(a, b))  # aiwm は重ねるときに端数を切りすてる
    back, low = (0x16, 0x18, 0x21), (sw // 2, sh - 60)
    for ws, key, opacity in (('3', 't', 0.7), ('4', 'y', 1)):
        q.tap('alt', ws)
        q.tap('alt', key)
        time.sleep(1.5)
        want = tuple(b * opacity + l * (1 - opacity) for b, l in zip(back, LATE))
        # 余白 (8) と線 (1) と題の帯 (30) の内側の、はじめの升目がカーソル
        got = pixels(low, (15, 45))
        check('aiterm: the background at %s over the wallpaper, the cursor solid' % opacity, near(got[0], want) and got[1] == (0xf5, 0xc5, 0x18), (got, want))
        shutil.copy(OUT + '/shot.ppm', OUT + '/aiterm-%s.ppm' % opacity)


if __name__ == '__main__':
    main()
