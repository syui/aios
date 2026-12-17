#!/usr/bin/env python3
# aiwm の画面を録る口 (desktop/src/lib/capture.rs) を、wlprobe shot で確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aiwm-capture.py [--kernel .|FILE|COMMIT]
# GPU のバッファを渡すところは、この VM にはない (NVIDIA の実機で aivideo が使う)。見ること:
#   - 受けとった絵が、QEMU の画面とすべての画素で同じ。途中で窓が出ても、動いても
#   - 変わらないあいだは何も来ない。カーソルを動かすと、その場所が来る
#   - 読み終わったと言わないあいだは、書きかえない。言えば、いちばん新しいものが来る
#   - 録っている人が死んでも、aiwm はそのまま
import hashlib, importlib.util, os, re, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('fl', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall, check, vm = fl.wall, fl.check, fl.vm
SHOT = 'XDG_RUNTIME_DIR=/tmp/run /tmp/wlprobe shot '


def sh(cmd, secs=30):
    return vm('run', cmd, '-t', str(secs)).strip()


def screen():
    w, h, px = fl.shot()
    out = bytearray(b'\xff' * (w * h * 4))
    out[0::4], out[1::4], out[2::4] = px[2::3], px[1::3], px[0::3]
    return hashlib.sha256(out).hexdigest()


def frames(o):
    return [[int(x) for x in re.findall(r'-?\d+', l.split('frame', 1)[1])] for l in o.splitlines() if ' frame ' in l]


def steps(q):
    w, h, _ = fl.shot()

    def same(name, cmd, n=1):
        for _ in range(3):
            a = screen()
            o = sh(cmd + '; sha256sum /tmp/a.raw')
            if a == screen():
                break
        check(name, a in o and len(frames(o)) == n, (a, o))
        return o

    o = same('one picture: every pixel is the same as the screen', SHOT + '- /tmp/a.raw')
    check('  its size', 'start %dx%d' % (w, h) in o, o)
    q.tap('alt', 'a')
    time.sleep(1)
    q.tap('alt', 's')
    time.sleep(1)
    same('  with two windows', SHOT + '- /tmp/a.raw')
    o = sh(SHOT + 'nothing /tmp/b.raw; echo rc $?')
    check('a monitor that is not there', 'no output nothing' in o and 'rc 1' in o, o)

    # still の窓だけなら、何も変わらない
    sh('pkill wlprobe; sleep 0.5; (%s- /tmp/a.raw 60 > /tmp/shot.log 2>&1 &) ; sleep 2; cat /tmp/shot.log' % SHOT)
    n = len(frames(sh('cat /tmp/shot.log')))
    time.sleep(2)
    m = len(frames(sh('cat /tmp/shot.log')))
    check('nothing comes while nothing changes', n >= 1 and m - n <= 1, (n, m))
    q.move(-3000, -3000)
    for _ in range(5):
        q.move(30, 20)
    time.sleep(0.5)
    last = frames(sh('cat /tmp/shot.log'))
    check('the place of the cursor comes when it moves', len(last) >= m + 5 and 100 < last[-1][-2] < 400 and 60 < last[-1][-1] < 300 and last[-1][-2] > last[-3][-2] - 1, last[-6:])
    q.tap('alt', 'z')
    time.sleep(1)
    sh('for i in $(seq 100); do pidof wlprobe > /dev/null && grep -c frame /tmp/shot.log | grep -q 60 && break; sleep 0.1; done')
    check('the client ends at its count', len(frames(sh('cat /tmp/shot.log'))) == 60, sh('tail -3 /tmp/shot.log'))

    q.tap('alt', 'shift', 'q')
    time.sleep(0.5)
    sh('pkill wlprobe; true')
    q.tap('alt', 'a')
    time.sleep(0.5)
    o = same('a slow reader: frames are skipped, the last one is the newest', SHOT + '- /tmp/a.raw 3 hold', 3)
    ser = [f[0] for f in frames(o)]
    check('  in order', ser == sorted(ser) and len(ser) == 3, o)
    o = sh('(%s- /tmp/b.raw 100000 > /tmp/shot.log 2>&1 &); sleep 1; ls /proc/$(pidof aiwm)/fd | wc -l; pkill -9 -f "wlprobe shot"; sleep 0.5; ls /proc/$(pidof aiwm)/fd | wc -l; pidof aiwm | wc -w' % SHOT).split()
    check('killed while recording: aiwm goes on', o[-1] == '1' and int(o[1]) < int(o[0]), o)
    same('  and the next one works', SHOT + '- /tmp/a.raw')


if __name__ == '__main__':
    wall.CONF, wall.steps = fl.CONF + '# wallpaper\n', steps
    wall.main()
