#!/usr/bin/env python3
# aibox の部屋を、バーのアイコンと、押すと出る窓と、キーで切りかえて確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aibox-bar.py [--kernel .|FILE|COMMIT]
#   先に作っておく: user/ の aibox と aipkg (aarch64-unknown-linux-musl の release)。公開しているパッケージで部屋を作るので、ネットが要る
# 見ること:
#   - アイコンは、外なら白、部屋を選んでいれば色つき。aibox use でも、キーでも、窓で選んでも変わる
#   - 部屋を選んでいれば、新しい端末はその部屋の中。もう開いている端末はそのまま。-e のコマンドはいつも外
#   - 窓の「New room」で名前を打って作れる。しくじったら、わけが出る
#   - 部屋がこわれていたら、端末はわけを出して、外のシェルは開かない
import importlib.util, os, re, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('fl', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall, check, vm = fl.wall, fl.check, fl.vm
CYAN, WHITE = (0x5f, 0xd7, 0xff), (0xe6, 0xea, 0xf4)
# 窓の 1 行目 (Outside) のまんなかの高さと、行の高さ
TOP = 96
ROOMS = '~/.local/share/ai.syui.os/box/'
ROW = 38


def sh(cmd, secs=40):
    o = vm('run', 'export XDG_RUNTIME_DIR=/tmp/run; ' + cmd, '-t', str(secs), t=secs + 60)
    return '\n'.join(l for l in o.splitlines() if not l.startswith('aish: why:')).strip()


def lit():
    # バーの中の、色のついたアイコン
    b = fl.box(CYAN)
    return b if b and b[1] < 40 else None


def wait(f, secs=8):
    # f が本当になるまで
    for _ in range(secs * 2):
        r = f()
        if r:
            return r
        time.sleep(0.5)
    return f()


def steps(q):
    def word(s):
        for c in s:
            q.tap({' ': 'spc', '-': 'minus'}.get(c, c))

    def touch(name):
        word('touch ' + name)
        q.tap('ret')
        time.sleep(1)

    at = [0, 0]

    def point(x, y):
        # いまの場所から動かす (はじめは左の上のすみから)
        if at == [0, 0]:
            q.move(-3000, -3000)
        q.move(x - at[0], y - at[1])
        at[:] = [x, y]
        time.sleep(0.2)

    def snap(name):
        vm('shot', wall.OUT + '/%s.ppm' % name)

    o = sh('aibox new one > /dev/null; echo rc $?; aibox use', 300)
    check('a room, and still outside', o == 'rc 0\noutside', o)
    check('the icon is white', not lit(), lit())
    snap('outside')
    sh('aibox use one')
    icon = wait(lit)
    check('aibox use: the icon has a color', icon, icon)
    if not icon:
        return
    snap('inside')
    q.tap('alt', 'shift', 'b')
    check('the key: outside', wait(lambda: not lit()) and sh('aibox use') == 'outside')
    q.tap('alt', 'shift', 'b')
    check('  and back to the room', wait(lit) and sh('aibox use') == 'one')
    q.tap('alt', 'shift', 'b')
    time.sleep(1)

    # 外の端末
    q.tap('alt', 'ret')
    time.sleep(3)
    touch('outside')
    # 端末の作業ディレクトリは、aiwm を起こしたところ (/tmp)
    check('a terminal opens outside', sh('ls /tmp/outside') == '/tmp/outside')

    # 窓で選ぶ
    x, y = icon[0] + icon[2] // 2, icon[1] + icon[3] // 2
    point(x, y)
    q.click()
    b = wait(lambda: next((b for b in [fl.box(WHITE)] if b and b[3] > 20), None))
    time.sleep(1)
    snap('panel')
    o = sh('tail -3 /tmp/aiwm.log')
    check('the icon opens the window', b, (b, o))
    if not b:
        return
    left = b[0] + 60
    point(left, TOP + ROW)
    q.click()
    check('its second row chooses the room', wait(lit) and sh('aibox use') == 'one', sh('aibox use'))
    touch('still')
    check('the open terminal stays outside', sh('ls /tmp/still') == '/tmp/still')
    q.tap('alt', 'ret')
    time.sleep(4)
    touch('inside')
    o = sh('ls /tmp/inside; ls %sone/root/root; aibox ls' % ROOMS)
    check('a new terminal is in the room', 'No such file' in o and re.search(r'\binside$', o, re.M) and re.search(r'^\* one +running', o, re.M), o)
    snap('room')
    vm('bg', 'XDG_RUNTIME_DIR=/tmp/run WAYLAND_DISPLAY=$(basename $(ls /tmp/run/wayland-? | head -1)) aiterm -e "touch /tmp/by-e; sleep 2"')
    time.sleep(3)
    check('aiterm -e is outside', sh('ls /tmp/by-e') == '/tmp/by-e')

    # 窓で作る
    point(x, y)
    q.click()
    time.sleep(1.5)
    snap('panel-room')
    point(left, TOP + 2 * ROW)
    q.click()
    time.sleep(0.5)
    snap('panel-name')
    q.tap('backspace')
    word('-a')
    q.tap('ret')
    time.sleep(1)
    snap('panel-making')
    o = sh('aibox ls')
    check('New room: it is being made', re.search(r'^  room-a +making', o, re.M), o)
    check('  and it is there', wait(lambda: re.search(r'^  room-a +stopped', sh('aibox ls'), re.M), 60), sh('aibox ls'))
    time.sleep(1)
    snap('panel-made')
    point(left, TOP)
    q.click()
    check('the first row goes outside', wait(lambda: not lit()) and sh('aibox use') == 'outside')

    # 作れないとき (パッケージを取れない)
    sh('sudo mv /usr/bin/aipkg /usr/bin/aipkg.away')
    point(x, y)
    q.click()
    time.sleep(1.5)
    point(left, TOP + 3 * ROW)
    q.click()
    q.tap('ret')
    time.sleep(2)
    snap('panel-failed')
    o = sh('cat /tmp/run/aibox.log; ls -A %s' % ROOMS)
    check('it cannot be made: the reason, and nothing is left', o.startswith('aibox: ') and 'room1' not in o.split('\n', 1)[-1], o)
    q.tap('esc')
    time.sleep(1)
    check('  the reason is told once', 'No such file' in sh('ls /tmp/run/aibox.log'))
    sh('sudo mv /usr/bin/aipkg.away /usr/bin/aipkg')

    # こわれた部屋: 窓は開くが、その子 (シェル) はない。キーで閉じる
    sh('aibox use room-a; mv %sroom-a/root %sroom-a/gone' % (ROOMS, ROOMS))
    count = 'pidof aiterm | wc -w; pgrep -P $(pidof aiterm | tr " " ,) | wc -l'
    wins, shells = map(int, sh(count).split())
    q.tap('alt', 'ret')
    time.sleep(3)
    snap('broken')
    o = sh(count)
    check('a broken room: a window, and no shell', o == '%d\n%d' % (wins + 1, shells), (wins, shells, o))
    q.tap('spc')
    time.sleep(1)
    o = sh(count)
    check('  a key closes it', o == '%d\n%d' % (wins, shells), (wins, shells, o))

if __name__ == '__main__':
    u = os.path.relpath(ROOT + '/user/target/aarch64-unknown-linux-musl/release', ROOT + '/desktop/target/aarch64-unknown-linux-musl/release')
    wall.BINS = wall.BINS + [u + '/aibox', u + '/aipkg']
    wall.PREP = 'sudo install -m 755 /tmp/aibox /tmp/aipkg /tmp/aiterm /usr/bin/; ls -la /usr/bin/aibox'
    wall.CONF, wall.steps = fl.CONF + '# wallpaper\n', steps
    wall.main()
