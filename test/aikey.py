#!/usr/bin/env python3
# aikey (キーの入れかえ。git.syui.ai の ai/key の wayland/) を、aiwm の上で確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aikey.py [--kernel .|FILE|COMMIT]      AIKEY=FILE (既定は ~/ai/key/wayland でビルドしたもの)。隣の aikey-test があれば、それも
# 見ること:
#   - 入れると数秒で動き、既定の設定を置く。simple、rules (app の条件、ほかの修飾キーがまざらない)
#   - 入れかえたキーでも bindsym がきく。入力メソッドがキーをつかんでいても、1 度ずつ届く
#   - run は、押しつづけても 1 度。設定のまちがいは飛ばして、知らせる
#   - 切ると、もとのキーボード。押したまま落とされても、キーは離れて、キーボードは使える
import importlib.util, json, os, re, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('items', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall = fl.wall
check, log, vm = wall.check, wall.log, wall.vm

BIN = os.environ.get('AIKEY') or os.path.expanduser('~/ai/key/wayland/target/aarch64-unknown-linux-musl/release/aikey')
TGT = os.environ.get('CARGO_TARGET_DIR', ROOT + '/desktop/target') + '/aarch64-unknown-linux-musl/release'
EXTRA = [f for f in (BIN, BIN + '-test') if os.path.exists(f)]
CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()) + '''
output * bg #203040 solid_color
bindsym Mod1+a exec /tmp/wlprobe a a04040 still > /tmp/a.log
bindsym Mod1+s exec /tmp/wlprobe aiterm 406040 still > /tmp/s.log
bindsym Mod1+i exec /tmp/wlprobe im > /tmp/im.log
bindsym Mod1+g exec echo alt-g >> /tmp/bound
'''
MINE = {
    'simple': [{'from': 'right_shift', 'to': 'left_option'}, {'from': 'caps', 'to': 'a'}],
    'rules': [{'from': 'f2', 'run': 'echo ran >> /tmp/ran; echo noise'}, {'from': 'comand+m', 'run': 'touch /tmp/never'}],
}


def sh(cmd, secs=30):
    return vm('run', 'export XDG_RUNTIME_DIR=/tmp/run; ' + cmd, '-t', str(secs)).strip()


def steps(q):
    w, h, _ = fl.shot()

    def keys(name, *names, hold=0.0):
        # 打って、その窓に届いたキー
        n = len(log(name))
        for k in names:
            q.key(k, True)
            time.sleep(hold)
        for k in reversed(names):
            q.key(k, False)
        time.sleep(0.3)
        return [l for l in log(name)[n:] if l.startswith('key')]

    def tap(code):
        return ['key %d 1' % code, 'key %d 0' % code]

    if len(EXTRA) > 1:
        t = sh('/tmp/aikey-test 2>&1 | tail -4', 60)
        check('the unit tests pass on aios', 'test result: ok' in t, t)

    q.tap('alt', 'a')
    time.sleep(1)
    check('without aikey: caps lock is caps lock', keys('a', 'caps_lock') == tap(58), log('a')[-4:])
    keys('a', 'caps_lock')
    sh('sudo cp /tmp/aikey /usr/bin/')
    time.sleep(7)
    check('installed: aikey bar runs by itself', sh('pidof aikey | wc -w') == '1' and sh('aikey status').split('\n')[0] == 'on', sh('aikey status; cat /tmp/aiwm.log'))
    check('  with the default config, only for this user', sh('stat -c %a ~/.config/ai.syui.key/config.json; aikey --check | wc -l').split() == ['600', '6'], sh('aikey --check'))

    check('a plain key goes through once', keys('a', 'b') == tap(48), log('a')[-4:])
    n = len(log('a'))
    k = keys('a', 'caps_lock', 'c')
    check('caps lock is control', k == ['key 29 1', 'key 46 1', 'key 46 0', 'key 29 0'] and 'mods 4' in log('a')[n:], log('a')[n:])
    check('escape also turns the input method off (muhenkan)', keys('a', 'esc') == tap(1) + tap(94), log('a')[-4:])
    check('  not with a modifier', keys('a', 'ctrl', 'esc') == ['key 29 1'] + tap(1) + ['key 29 0'], log('a')[-4:])
    check('the app condition: not here', keys('a', 'shift', 'ret') == ['key 42 1'] + tap(28) + ['key 42 0'], log('a')[-6:])
    q.tap('alt', 's')
    time.sleep(1)
    check('  but in aiterm, without the held shift', keys('s', 'shift', 'ret') == ['key 42 1', 'key 42 0'] + tap(43) + tap(28) + ['key 42 1', 'key 42 0'], log('s')[-12:])

    open(wall.OUT + '/key.json', 'w').write(json.dumps(MINE))
    sh('cd /tmp; fetch http://10.0.2.2:8000/key.json > k; cat k > ~/.config/ai.syui.key/config.json')
    t = sh('aikey reload')
    check('reload: the mistakes are skipped and told', t.split('\n')[0] == 'on' and t.split('\n')[1].split()[0] == '2' and t.count('unknown') == 2, t)
    sh('rm -f /tmp/bound')
    k = keys('s', 'shift_r', 'g')
    check('a binding of aiwm, by a remapped modifier', sh('cat /tmp/bound') == 'alt-g' and k == ['key 56 1', 'key 56 0'], (sh('cat /tmp/bound'), k))
    k = keys('s', 'f2', hold=1.0)
    check('run: once, however long it is held', sh('cat /tmp/ran') == 'ran' and k == [], (sh('cat /tmp/ran'), k))

    q.tap('alt', 'i')
    time.sleep(1)
    n = len(log('im'))
    k = keys('s', 'b')
    check('an input method holds the keyboard: each key once, by way of it', k == tap(48) and log('im')[n:] == tap(48), (k, log('im')[n:]))
    sh('rm -f /tmp/bound')
    keys('s', 'shift_r', 'g')
    check('  and the bindings still work', sh('cat /tmp/bound') == 'alt-g', sh('cat /tmp/bound'))
    sh('kill $(pgrep -f "wlprobe im")')

    q.key('b', True)
    time.sleep(0.2)
    n = len(log('s'))
    # aiwm は 5 秒ごとに動かしなおすので、そのあいだは置き場所から外しておく
    sh('sudo mv /usr/bin/aikey /usr/bin/aikey-away; kill -9 $(pidof aikey)')
    time.sleep(0.5)
    check('killed with a key down: aiwm lets go of it', 'key 48 0' in log('s')[n:], log('s')[n:])
    q.key('b', False)
    check('  and the keyboard works without aikey', keys('s', 'shift_r') == tap(54), log('s')[-4:])
    sh('sudo mv /usr/bin/aikey-away /usr/bin/aikey')
    time.sleep(7)
    check('  aiwm starts it again', sh('pidof aikey | wc -w') == '1' and keys('s', 'shift_r') == tap(56), log('s')[-4:])

    px = fl.shot()[2]
    lit = [x for x in range(w - 260, w) if any(sum(px[(y * w + x) * 3:][:3]) > 360 for y in range(2, 22))]
    ix = lit[0] + 8
    q.move(-2 * w, -2 * h)
    q.move(ix, 12)
    q.click()
    time.sleep(0.8)
    vm('shot', wall.OUT + '/aikey.ppm')
    left = min(max(ix - 150, 6), w - 306)
    q.move(left + 264 - ix, 34 + 25 - 12)
    q.click()
    time.sleep(0.4)
    vm('shot', wall.OUT + '/aikey-off.ppm')
    check('the switch in the window turns it off', sh('aikey status').split('\n')[0] == 'off', sh('aikey status'))
    q.tap('esc')
    time.sleep(0.3)
    check('  the keyboard is as it was', keys('s', 'shift_r') == tap(54), log('s')[-4:])
    sh('aikey toggle')
    check('  and on again', keys('s', 'shift_r') == tap(56), log('s')[-4:])
    sh('pkill -x aiwm; sleep 1')
    check('aikey ends with aiwm', sh('pidof aikey | wc -w') == '0', sh('ps aux | grep aikey'))


if __name__ == '__main__':
    wall.BINS += [os.path.relpath(f, TGT) for f in EXTRA]
    wall.CONF = CONF
    wall.steps = steps
    wall.main()
