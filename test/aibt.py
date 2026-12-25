#!/usr/bin/env python3
# Bluetooth の係 (aibt) を、部品と装置のまね (desktop/examples/btmock.rs) で確かめる (aarch64 の VM。aiwm も動かす)
#   test/aibt.py [--kernel .|FILE|COMMIT]
# 見ること:
#   - Realtek の部品に、ROM の版に合うところを切り出したファームウェアを送る
#   - さがす: 入力の道具だけが、名前と種類つきで出る。電話とビーコンは出ない
#   - LE のマウス: ペアリング (LE Secure Connections と前からのやりかた)、ポインタが動く (aiwm が、あとから来たマウスに気づく)、
#     電池、切れてもひとりでにつながる、鍵が合わないとき
#   - コントローラー: ペアリング、カーネルの DualSense のドライバ、ボタン、aiwm はさわらない。むこうからつなぎなおす
#   - キーボード: 画面の数字を打つ、窓に字が届く。押したまま切れたら離す
#   - 部品を抜いて、さしなおす。覚えていない装置は入れない。切る、入れる、忘れる。鍵のファイルは root だけ
#   - バーのアイコンと窓
import importlib.util, os, re, struct, sys, time, zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('aiwm_float', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall = fl.wall
check, log, vm = wall.check, wall.log, wall.vm
MOUSE, PAD, KEYS = 'E0:C0:00:00:00:03', 'A0:C0:00:00:00:01', 'A0:C0:00:00:00:02'

A = (0xa0, 0x40, 0x40)
# バーのアイコンは見るものだけ (像に入っているほかのものが並ばないように)
wall.CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()).replace('# item aibt\n', 'item aibt\n') + '''
output * bg #203040 solid_color
for_window [app_id="none"] wallpaper enable
bindsym Mod1+a exec /tmp/wlprobe a a04040 > /tmp/a.log
'''
wall.BINS += ['aibt', 'examples/btmock']


def firmware():
    """ROM 0 と 1 のための 2 つが入ったもの。送られるはずの中身も"""
    a, b = bytes(range(256)) * 4, bytes((i * 7 + i // 256) & 255 for i in range(33000))
    head = b'Realtech' + struct.pack('<IH', 0x56781234, 2)
    at = len(head) + 16
    f = head + struct.pack('<HHHHII', 1, 2, len(a), len(b), at, at + len(a)) + a + b
    # 終わりから: 種類 0 (どの部品か)、長さ 1、値 14 (8761B)
    f += bytes([14, 1, 0]) + bytes([0x51, 0x04, 0xfd, 0x77])
    c = b'\x55\xab\x23\x87\x08\x00config!!'
    return f, c, b[:-4] + struct.pack('<I', 0x56781234) + c


wall.PREP = '''mkdir -p /tmp/fw; cd /tmp/fw; for f in rtl8761bu_fw.bin rtl8761bu_config.bin; do fetch http://10.0.2.2:8000/$f > $f; done
sudo rm -rf /tmp/state; ls -l /dev/uhid; which od'''


def sh(cmd, secs=30):
    return vm('run', cmd, '-t', str(secs)).strip()


def tell(*a):
    sh('/tmp/btmock tell /tmp/ctl ' + ' '.join(map(str, a)))


def until(f, secs=15):
    t = time.time() + secs
    while True:
        v = f()
        if v or time.time() > t:
            return v
        time.sleep(0.3)


def state():
    return sh('LANG=C /tmp/aibt')


def line(addr):
    return next((l for l in state().splitlines() if addr in l), '')


def mock():
    return sh('cat /tmp/mock.log')


def devices():
    # 1 つを 1 行に
    return sh('cd /sys/class/input; for e in event*; do d=$e/device; echo "Bus=$(cat $d/id/bustype) Vendor=$(cat $d/id/vendor) Product=$(cat $d/id/product) Version=$(cat $d/id/version) '
              'Name=\\"$(cat $d/name)\\" Phys=$(cat $d/phys) Uniq=$(cat $d/uniq) $e"; done')


def daemon():
    vm('bg', 'sudo env AIBT_STATE=/tmp/state AIBT_FIRMWARE=/tmp/fw AIBT_DEBUG=1 /tmp/aibt daemon --hci /tmp/hci >> /tmp/aibt.log 2>&1')


def steps(q):
    f, c, sent = firmware()
    w, h, _ = fl.shot()
    vm('bg', '/tmp/btmock serve /tmp/hci /tmp/ctl > /tmp/mock.log 2>&1')
    time.sleep(0.5)
    daemon()
    up = until(lambda: state().startswith('on'))
    check('the adapter comes up', up, sh('cat /tmp/aibt.log'))
    if not up:
        return
    want = 'firmware %d %08x' % (len(sent), zlib.crc32(b'\0' + sent))
    check('  the right part of the firmware went to it', want in mock(), (want, mock()))
    check('  ordinary users can ask, the keys are for root', sh('ls -ld /tmp/state /run/aibt.sock').count('root') >= 2 and 'drwx------' in sh('ls -ld /tmp/state'), sh('ls -ld /tmp/state /run/aibt.sock'))

    s = sh('LANG=C /tmp/aibt scan 8', 60)
    check('a search finds the three, with names', all(re.search(r, s) for r in (MOUSE + '  LOGI M240  mouse  new', PAD + '  DualSense Wireless Controller  gamepad  new', KEYS + '  Keyboard  keyboard  new')), s)
    check('  no phone, no beacon', '09:09' not in s and 'Tag' not in s and '08:08' not in s, s)

    # マウス
    q.tap('alt', 'a')
    time.sleep(1)
    n = len(log('a'))
    s = sh('LANG=C /tmp/aibt connect m240', 60)
    check('mouse: paired and connected, 85%', re.search(r'\* .*LOGI M240  mouse  85%', s), (s, sh('cat /tmp/aibt.log'), mock()))
    check('  LE Secure Connections', re.search(r'pairing \[01, 03, 00, 09, 10, 00, 03\]', mock()), mock())
    check('  the interval it asked for', 'params [6, 9, 44, 216]' in mock(), mock())
    d = devices()
    check('  the kernel has it', 'Name="LOGI M240"' in d and re.search(r'Bus=0005 Vendor=046d Product=b03a Version=0011', d) and 'Phys=11:22:33:44:55:66' in d and 'Uniq=' + MOUSE.lower() in d, d)
    for _ in range(10):
        tell('mouse', 0, 20, 10, 0)
    tell('mouse', 1, 0, 0, 0)
    tell('mouse', 0, 0, 0, 1)
    time.sleep(0.3)
    g = log('a')[n:]
    check('  it moves the pointer, clicks, scrolls (aiwm was already running)', any(l.startswith(('motion', 'ptr enter')) for l in g) and 'button 0x110 1' in g and 'button 0x110 0' in g and any(l.startswith('axis') for l in g), g)

    def back(a, secs=20):
        return until(lambda: re.search(r'\* ', line(a)), secs)
    ev = (re.search(r'Name="LOGI M240".*(event\d+)', d) or ['', 'none'])[1]
    tell('mouse', 1, 0, 0, 0)
    n = len(log('a'))
    tell('sleep', 'mouse')
    tell('bye', 'mouse')
    time.sleep(0.5)
    check('  asleep: not connected, and the button is let go', 'not connected' in line(MOUSE) and 'button 0x110 0' in log('a')[n:], (line(MOUSE), log('a')[n:]))
    check('  the kernel keeps it', ev in devices() and 'LOGI' in devices(), devices())
    tell('wake', 'mouse')
    check('  awake: connected again by itself', back(MOUSE), (state(), sh('cat /tmp/aibt.log')))
    n = len(log('a'))
    tell('mouse', 0, 5, 5, 0)
    time.sleep(0.2)
    check('  and moves', any(l.startswith('motion') for l in log('a')[n:]), log('a')[n:])
    check('  without pairing again', mock().count('pairing') == 1, mock())

    # コントローラー
    s = sh('LANG=C /tmp/aibt connect dualsense', 60)
    check('controller: paired and connected', re.search(r'\* .*DualSense Wireless Controller  gamepad', s), (s, sh('cat /tmp/aibt.log'), mock()))
    time.sleep(1)
    m, d = mock(), devices()
    check('  the kernel asked for its three features', all('get ' + x in m for x in ('09', '20', '05')), m)
    check('  lights went to it', 'output DualSense Wireless Controller [a2, 31' in m, m)
    check('  the kernel has it', re.search(r'Vendor=054c Product=0ce6 Version=8100 Name="DualSense Wireless Controller"', d), d)
    ev = re.search(r'Product=0ce6.*(event\d+)', d)
    if ev:
        vm('bg', 'timeout 3 cat /dev/input/%s > /tmp/pad.bin' % ev[1])
        time.sleep(0.5)
        n = len(log('a'))
        tell('pad', 2)
        tell('pad', 0)
        time.sleep(3)
        p = sh('od -An -v -tx1 /tmp/pad.bin').split()
        b = bytes(int(x, 16) for x in p)
        e = [struct.unpack('<HHi', b[i + 16:i + 24]) for i in range(0, len(b) // 24 * 24, 24)]
        check('  the cross button: BTN_SOUTH', (1, 0x130, 1) in e and (1, 0x130, 0) in e, e)
        check('  aiwm leaves it alone', wall.inputs(log('a')[n:]) == [], log('a')[n:])
    check('  battery 75%', '75%' in line(PAD), line(PAD))
    tell('bye', 'pad')
    time.sleep(0.5)
    check('  off: the kernel forgets it', 'not connected' in line(PAD) and '0ce6' not in devices(), (line(PAD), devices()))
    tell('call', 'pad')
    check('  the PS button: it connects itself', back(PAD) and '0ce6' in devices(), (state(), sh('cat /tmp/aibt.log'), mock()))
    check('  with the same key', mock().count('io DualSense') == 1, mock())

    # キーボード
    vm('bg', 'LANG=C /tmp/aibt connect keyboard > /tmp/kc.log 2>&1')
    number = until(lambda: re.search(r'Enter: (\d{6})', sh('cat /tmp/kc.log')))
    check('keyboard: a number to type', number, (sh('cat /tmp/kc.log'), mock()))
    if number:
        tell('type', number[1])
        check('  typed: connected', until(lambda: '* ' in sh('cat /tmp/kc.log')), (sh('cat /tmp/kc.log'), sh('cat /tmp/aibt.log')))
        n = len(log('a'))
        tell('key', 4)
        tell('key', 0)
        tell('key', 5)
        time.sleep(0.2)
        g = log('a')[n:]
        check('  a key reaches the window', 'key 30 1' in g and 'key 30 0' in g, g)
        tell('bye', 'keys')
        time.sleep(0.5)
        check('  cut off while a key is down: let go', 'key 48 0' in log('a')[n:], log('a')[n:])

    # 窓
    sh('sudo cp /tmp/aibt /usr/bin/')
    time.sleep(7)
    w, h, b = fl.shot()
    px = lambda x, y: tuple(b[(y * w + x) * 3:][:3])
    lit = [x for x in range(w - 260, w) if any(sum(px(x, y)) > 360 for y in range(2, 22))]
    runs = []
    for x in lit:
        if not runs or x - runs[-1][1] > 14:
            runs.append([x, x])
        runs[-1][1] = x
    check('the bar has the icon', len(runs) == 3 and runs[0][1] - runs[0][0] < 24, runs)
    ix = (runs[0][0] + runs[0][1]) // 2
    q.move(-2 * w, -2 * h)
    q.move(ix, 12)
    q.click()
    time.sleep(1)
    vm('shot', wall.OUT + '/panel.ppm')
    _, _, b = fl.shot()
    left = min(ix - 160, w - 326)
    check('  a click opens the panel', all(abs(x - y) < 14 for x, y in zip(tuple(b[(40 * w + left + 160) * 3:][:3]), (0x16, 0x1a, 0x24))), tuple(b[(40 * w + left + 160) * 3:][:3]))
    q.move(left + 320 - 16 - 20 - ix, 34 + 22 - 12)
    q.click()
    check('  its switch turns Bluetooth off', until(lambda: state().startswith('off')), state())
    check('  everything is gone from the kernel', not re.search(r'Bus=0005', devices()), devices())
    time.sleep(0.5)
    vm('shot', wall.OUT + '/panel-off.ppm')
    q.click()
    check('  and on again: the mouse comes back', back(MOUSE), (state(), sh('cat /tmp/aibt.log')))
    q.tap('esc')

    # 部品を抜く、係をやりなおす
    tell('lost')
    check('the adapter is pulled out and put back: the mouse comes back', until(lambda: 'gone' in sh('cat /tmp/aibt.log')) and back(MOUSE), (state(), sh('cat /tmp/aibt.log')))
    sh('sudo pkill -f "aibt daemon"; true')
    time.sleep(0.5)
    daemon()
    check('the daemon starts again: it remembers', back(MOUSE) and 'DualSense' in state(), state())
    check('  the files are for root only', set(re.findall(r'(?m)^(-\S+)', sh('sudo ls -l /tmp/state'))) == {'-rw-------'}, sh('sudo ls -l /tmp/state'))

    # 鍵が合わない、忘れる
    tell('forget', 'pad')
    tell('call', 'pad')
    time.sleep(2)
    check('a controller with no key does not get in', '0ce6' not in devices() and mock().count('io DualSense') == 1, (state(), mock()))
    check('  and says why', 'forgotten' in state(), state())
    sh('/tmp/aibt forget dualsense')
    tell('call', 'pad')
    time.sleep(0.5)
    check('forgotten: refused at the door', 'refused 0f' in mock() and 'DualSense' not in state(), (state(), mock()))
    tell('legacy')
    sh('/tmp/aibt forget m240; true')
    sh('LANG=C /tmp/aibt scan 3', 40)
    s = sh('LANG=C /tmp/aibt connect m240', 60)
    check('a mouse that only knows the old way of pairing', re.search(r'\* .*LOGI M240', s), (s, sh('cat /tmp/aibt.log'), mock()[-600:]))
    tell('bye', 'mouse')
    time.sleep(0.5)
    check('  comes back with the key it gave', back(MOUSE), (state(), sh('cat /tmp/aibt.log')))
    tell('sleep', 'mouse')
    tell('forget', 'mouse')
    tell('bye', 'mouse')
    tell('wake', 'mouse')
    time.sleep(3)
    check('  it forgot us: said so', 'forgotten' in state(), state())
    print(sh('cat /tmp/aibt.log'))


wall.steps = steps
if __name__ == '__main__':
    os.makedirs(wall.OUT, exist_ok=True)
    f, c, _ = firmware()
    copy = wall.shutil.copy

    def with_firmware(a, b):
        open(wall.OUT + '/rtl8761bu_fw.bin', 'wb').write(f)
        open(wall.OUT + '/rtl8761bu_config.bin', 'wb').write(c)
        return copy(a, b)
    wall.shutil.copy = with_firmware
    wall.main()
