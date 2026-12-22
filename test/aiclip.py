#!/usr/bin/env python3
# aiwm のクリップボードと、aiclip (履歴。git.syui.ai の ai/clip の wayland/) を確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aiclip.py [--kernel .|FILE|COMMIT]      AICLIP=FILE (既定は ~/ai/clip/wayland でビルドしたもの)。隣の aiclip-test があれば、それも
# 窓は desktop/examples/wlprobe の clip (wl_data_device で、c はコピー、x はパスワードの印つき、v は読む)。見ること:
#   - ある窓のコピーが、ほかの窓で読める。作業中の窓になる前に selection が届く。前の持ち主には cancelled
#   - aiclip が履歴にため (自分だけが読めるファイル)、パスワードの印があるものはためない
#   - 持っていた窓が終わっても中身が残る。パスワードは残さない
#   - aiclip copy / paste、大きいもの。履歴の窓で、打ってさがして Enter、行を押してえらぶ、Esc
#   - 窓のごみ箱: 1 度目はきくだけ、2 度目で履歴がみな消える (ダブルクリックでは消えない)。クリップボードはそのまま
import importlib.util, os, re, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('items', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall = fl.wall
check, log, vm = wall.check, wall.log, wall.vm

BIN = os.environ.get('AICLIP') or os.path.expanduser('~/ai/clip/wayland/target/aarch64-unknown-linux-musl/release/aiclip')
TGT = os.environ.get('CARGO_TARGET_DIR', ROOT + '/desktop/target') + '/aarch64-unknown-linux-musl/release'
EXTRA = [f for f in (BIN, BIN + '-test') if os.path.exists(f)]
CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()) + '''
output * bg #203040 solid_color
bindsym Mod1+a exec /tmp/wlprobe a a04040 still clip > /tmp/a.log
bindsym Mod1+s exec /tmp/wlprobe s 406040 still clip > /tmp/s.log
bindsym Mod1+d exec /tmp/wlprobe d 404080 still clip > /tmp/d.log
'''
TEXT = 'selection text/plain;charset=utf-8'


def sh(cmd, secs=30):
    return vm('run', 'export XDG_RUNTIME_DIR=/tmp/run; ' + cmd, '-t', str(secs)).strip()


def history():
    return sh("while read -r l; do echo \"$l\" | base64 -d; echo; done < ~/.config/ai.syui.clip/history").splitlines()


def steps(q):
    w, h, _ = fl.shot()

    def key(k, name):
        # 打って、その窓のログに増えたもの
        n = len(log(name))
        q.tap(k)
        time.sleep(0.4)
        return log(name)[n:]

    if len(EXTRA) > 1:
        t = sh('/tmp/aiclip-test 2>&1 | tail -4', 60)
        check('the unit tests pass on aios', 'test result: ok' in t, t)

    # aiclip なしで: 窓から窓へ
    q.tap('alt', 'a')
    time.sleep(1)
    check('nothing in the clipboard at first', 'selection none' in log('a'), log('a'))
    check('the focused window can copy', TEXT in key('c', 'a'), log('a'))
    check('  and read it back itself', 'paste "a のコピー"' in key('v', 'a'), log('a'))
    q.tap('alt', 's')
    time.sleep(1)
    t = log('s')
    check('the next window hears of it before the keyboard enters', TEXT in t and t.index(TEXT) < t.index('kbd enter'), t)
    check('  and can paste', 'paste "a のコピー"' in key('v', 's'), log('s'))
    n = len(log('a'))
    key('c', 's')
    check('a new copy: the old owner is cancelled, and hears nothing else in the back', log('a')[n:] == ['cancelled'], log('a')[n:])
    sh('kill $(pidof wlprobe)')
    time.sleep(0.5)

    sh('sudo cp /tmp/aiclip /usr/bin/')
    time.sleep(7)
    check('installed: aiclip bar runs by itself', sh('pidof aiclip | wc -w') == '1', sh('cat /tmp/aiwm.log'))
    q.tap('alt', 'a')
    time.sleep(1)
    q.tap('alt', 's')
    time.sleep(1)
    check('the owner has gone and aiclip was not there: empty', 'selection none' in log('s'), log('s'))
    key('c', 's')
    q.tap('alt', 'h')
    key('c', 'a')
    check('aiclip keeps both', history() == ['s のコピー', 'a のコピー'], history())
    check('  in a file only for this user', sh('stat -c %a ~/.config/ai.syui.clip ~/.config/ai.syui.clip/history').split() == ['700', '600'], sh('ls -la ~/.config/ai.syui.clip'))
    key('x', 'a')
    check('a password is not kept', history() == ['s のコピー', 'a のコピー'], history())
    q.tap('alt', 'l')
    check('  but can be pasted', 'paste "a の秘密"' in key('v', 's'), log('s')[-4:])
    n = len(log('s'))
    sh('kill $(pgrep -f "wlprobe a ")')
    time.sleep(0.5)
    check('  and goes away with its owner', log('s')[n:].count('selection none') == 1 and sh('aiclip paste') == 'aiclip: the clipboard is empty', (log('s')[n:], sh('aiclip paste')))

    key('c', 's')
    q.tap('alt', 'd')
    time.sleep(1)
    n = len(log('d'))
    sh('kill $(pgrep -f "wlprobe s ")')
    time.sleep(0.5)
    t = log('d')[n:]
    check('an ordinary copy outlives its owner', any('application/x-aiclip' in l for l in t), t)
    check('  and can be pasted', 'paste "s のコピー"' in key('v', 'd'), log('d')[-3:])
    check('aiclip copy', sh('printf "1 行目\\n2 行目" | aiclip copy; aiclip paste') == '1 行目\n2 行目', sh('aiclip paste'))
    check('  in the window too', 'paste "1 行目\\n2 行目"' in key('v', 'd'), log('d')[-3:])
    check('a big one goes through, but is not kept', sh('head -c 3000000 /dev/zero | tr "\\0" x | aiclip copy; aiclip paste | wc -c; wc -l < ~/.config/ai.syui.clip/history').split() == ['3000000', '3'], sh('wc ~/.config/ai.syui.clip/history'))

    # 履歴の窓: 520x432、右の端から 6 の内側か、アイコンの下
    sh('for i in $(seq 1 30); do echo "line $i of many" | aiclip copy; done; printf "git push origin main" | aiclip copy; printf "日本語の とても長い行 %s" "$(seq -s " " 1 200)" | aiclip copy')
    n = len(log('d'))
    q.tap('alt', 'shift', 'v')
    time.sleep(1)
    vm('shot', wall.OUT + '/aiclip.ppm')
    check('the key opens the window, which takes the keyboard', 'kbd leave' in log('d')[n:] and sh('pidof aiclip | wc -w') == '2', log('d')[n:])
    for c in 'push':
        q.tap(c)
    q.tap('spc')
    for c in 'GIT':
        q.tap('shift', c.lower())
    time.sleep(0.3)
    vm('shot', wall.OUT + '/aiclip-search.ppm')
    q.tap('ret')
    time.sleep(0.5)
    check('search and Enter', sh('aiclip paste; echo; pidof aiclip | wc -w').split('\n') == ['git push origin main', '1'], sh('aiclip paste'))
    check('  the window has the keyboard and the clip again', 'paste "git push origin main"' in key('v', 'd'), log('d')[-4:])
    check('  and it is at the top of the history', history()[-1] == 'git push origin main' and history().count('git push origin main') == 1, history()[-3:])
    q.tap('alt', 'shift', 'v')
    time.sleep(0.7)
    for _ in range(2):
        q.tap('down')
    q.tap('ctrl', 'n')
    q.tap('up')
    q.tap('ret')
    time.sleep(0.5)
    check('the arrows', sh('aiclip paste') == 'line 30 of many', sh('aiclip paste'))

    px = fl.shot()[2]
    lit = [x for x in range(w - 260, w) if any(sum(px[(y * w + x) * 3:][:3]) > 360 for y in range(2, 22))]
    ix = lit[0] + 8
    q.move(-2 * w, -2 * h)
    q.move(ix, 12)
    q.click()
    time.sleep(0.8)
    left = min(max(ix - 260, 6), w - 526)
    q.move(left + 100 - ix, 34 + 44 + 27 * 4 + 12 - 12)
    q.click()
    time.sleep(0.5)
    check('a click on the icon, then on the fifth row', sh('aiclip paste') == 'line 28 of many', sh('aiclip paste'))
    q.tap('alt', 'shift', 'v')
    time.sleep(0.7)
    q.tap('esc')
    time.sleep(0.3)
    check('Esc closes it and changes nothing', sh('aiclip paste; pidof aiclip | wc -w').split('\n') == ['line 28 of many', '1'], sh('aiclip paste; pidof aiclip'))

    # ごみ箱: 窓の中の (496, 22)
    count = lambda: sh('wc -l < ~/.config/ai.syui.clip/history')
    procs = lambda: sh('pidof aiclip | wc -w')
    n = count()
    q.tap('alt', 'shift', 'v')
    time.sleep(0.7)
    q.move(-2 * w, -2 * h)
    q.move(left + 496, 34 + 22)
    q.click()
    time.sleep(0.7)
    vm('shot', wall.OUT + '/aiclip-trash.ppm')
    check('the trash: the first click only asks', int(n) > 30 and (count(), procs()) == (n, '2'), (n, count(), procs()))
    q.tap('p')
    time.sleep(0.6)
    q.click()
    time.sleep(0.6)
    check('  typing takes it back: a click asks again', (count(), procs()) == (n, '2'), (count(), procs()))
    q.tap('backspace')
    time.sleep(0.6)
    q.click()
    q.click()
    time.sleep(0.6)
    check('  a double click does not clear', (count(), procs()) == (n, '2'), (count(), procs()))
    q.click()
    time.sleep(0.5)
    t = sh('stat -c "%s %a" ~/.config/ai.syui.clip/history')
    check('  the second click clears, and the window stays', (t, procs()) == ('0 600', '2'), (t, procs()))
    check('  the clipboard is left alone', sh('aiclip paste') == 'line 28 of many', sh('aiclip paste'))
    for _ in range(2):
        q.click()
        time.sleep(0.6)
    check('  on an empty history it does nothing', procs() == '2', procs())
    q.tap('esc')
    time.sleep(0.4)
    sh('printf after | aiclip copy')
    check('  a new copy does not bring the old ones back', (procs(), history()) == ('1', ['after']), (procs(), history()))
    # 口のない、前の aiclip bar が動いているとき。ポインタの下に出た窓には、動かすまで enter が来ない
    sh('rm $XDG_RUNTIME_DIR/aiclip-clear.sock')
    q.tap('alt', 'shift', 'v')
    time.sleep(0.7)
    q.move(1, 0)
    for _ in range(2):
        q.click()
        time.sleep(0.7)
    check('  the bar does not answer: the window closes and nothing is lost', (procs(), history()) == ('1', ['after']), (procs(), history()))
    sh('pkill -x aiwm; sleep 1')
    check('aiclip ends with aiwm', sh('pidof aiclip | wc -w') == '0', sh('ps aux | grep aiclip'))


if __name__ == '__main__':
    wall.BINS += [os.path.relpath(f, TGT) for f in EXTRA]
    wall.CONF = CONF
    wall.steps = steps
    wall.main()
