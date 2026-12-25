#!/usr/bin/env python3
# aiwm の設定の読みなおし (reload)、include、書きまちがいの知らせかたを確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aiwm-reload.py [--kernel .|FILE|COMMIT]
# 自分の設定は `include /etc/aiwm/config` と足したものだけ。見ること:
#   - 既定のキーと、足したキーの両方がきく。include の前に set した変数で、既定のほうも変わる
#   - $mod+Shift+c でも aiwm reload でも、窓もプログラムもそのまま (作業中の窓も) で、キー、背景、バーの場所が新しくなる
#   - exec は動きなおさず、exec_always は動く
#   - バーのアイコンと status_command: 同じものは動いたまま、消したものは終わり、足したものが出る
#   - 配列を変えると、開いている窓にも新しいキーマップ
#   - 終わるとき (SIGTERM) は、起こしたものがいなくなるまで待つ
#   - まちがいのある行は、ファイルの名前と行の番号を言って飛ばす (aiwm -C は 1)。SIGUSR1 で終わらない
import importlib.util, os, re, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('fl', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall, check, log, vm = fl.wall, fl.check, fl.log, fl.vm

A, B = fl.A, fl.B
# 「wallpaper」の字は、届いたかを aiwm-wall.py が見る
CONF = '''set $term /bin/true
include /etc/aiwm/config
output * bg #203040 solid_color
for_window [app_id="b"] floating enable
bindsym $mod+a exec /tmp/wlprobe a a04040 >> /tmp/a.log
bindsym $mod+s exec /tmp/wlprobe b 406040 >> /tmp/b.log
exec echo started >> /tmp/exec.log
exec_always echo always >> /tmp/exec.log
bar {
    item /tmp/one
    item /tmp/two
    status_command while echo first; do sleep 1; done
}
# wallpaper
'''
NEW = '''set $mod Mod4
set $term /bin/true
include /etc/aiwm/config
include more*
output * bg #402030 solid_color
input type:keyboard xkb_layout jp
unbindsym $mod+f
exec echo started >> /tmp/exec.log
exec_always echo always >> /tmp/exec.log
bar {
    position bottom
    item /tmp/one
    item /tmp/three
    status_command while echo second; do sleep 1; done
}
'''
MORE = 'bindsym $mod+w exec /tmp/wlprobe b 406040 >> /tmp/b.log\n'
open_etc = open(ROOT + '/desktop/etc/aiwm/config').read()
wall.PREP = '''sudo mkdir -p /etc/aiwm; fetch http://10.0.2.2:8000/etc > /tmp/etc; sudo cp /tmp/etc /etc/aiwm/config
for x in one two three; do printf '#!/bin/sh\\n[ "$1" = bar ] || exit 0\\necho $$ >> /tmp/%s.pids\\nwhile echo "*"; do sleep 1; done\\n' $x > /tmp/$x; chmod 755 /tmp/$x; done'''


def sh(cmd, secs=30):
    return vm('run', cmd, '-t', str(secs)).strip()


def put(name, text):
    sh("cat > ~/.config/ai.syui.os/wm/%s <<'EOF'\n%sEOF" % (name, text))


def steps(q):
    w, h, _ = fl.shot()
    corner = lambda: wall.pixels((3, 40), (3, h - 40))
    alive = lambda: sh('for x in one two three; do n=$(tail -1 /tmp/$x.pids 2> /dev/null); [ -n "$n" ] && kill -0 $n 2> /dev/null && echo -n "$x:$(wc -l < /tmp/$x.pids) "; done; true')
    feeds = lambda: sh('ps ax -o args | grep -c "[w]hile echo first"; ps ax -o args | grep -c "[w]hile echo second"').split()
    q.tap('alt', 'a')
    time.sleep(1)
    a = fl.box(A)
    check('the included default and the own keys both work', a and a[2] > w * 0.9, a)
    q.tap('alt', 's')
    time.sleep(1)
    b = fl.box(B)
    check('  for_window too', b and b[2:] == (320, 200), b)
    check('exec and exec_always at the start', sh('sort /tmp/exec.log') == 'always\nstarted', sh('cat /tmp/exec.log'))
    check('the icons and status_command run', alive() == 'one:1 two:1' and feeds()[1] == '0', (alive(), feeds()))
    check('the desk has the colour', corner()[0] == (0x20, 0x30, 0x40), corner())
    pids = sh('pidof wlprobe')

    put('config', NEW)
    put('more.conf', MORE)
    n, m = len(log('a')), len(log('b'))
    q.tap('alt', 'shift', 'c')
    time.sleep(2.5)
    check('$mod+Shift+c: the windows are the same ones', sh('pidof wlprobe') == pids and len(pids.split()) == 2, (pids, sh('pidof wlprobe')))
    check('  the same one is active, where it was', 'kbd leave' not in log('b')[m:] and fl.box(B) == b, (b, fl.box(B), log('b')[m:]))
    check('  the new colour', corner()[0] == (0x40, 0x20, 0x30), corner())
    t = fl.box(A)
    check('  the bar went to the bottom', t and t[1] == a[1] - 28 and t[3] == a[3], (a, t))
    check('  exec_always again, exec not', sh('sort /tmp/exec.log') == 'always\nalways\nstarted', sh('cat /tmp/exec.log'))
    check('  a kept icon was not started again, the others changed', alive() == 'one:1 three:1', alive())
    check('  status_command is the new one', feeds()[0] == '0' and feeds()[1] != '0', feeds())
    check('  the open windows get the new key map', 'keymap' in log('b')[m:] and 'keymap' in log('a')[n:], (log('a')[n:], log('b')[m:]))
    n = len(pids.split())
    q.tap('alt', 's')
    time.sleep(0.7)
    check('  the old keys are gone', len(sh('pidof wlprobe').split()) == n and 'key 31 1' in log('b')[m:], log('b')[m:])
    q.tap('meta_l', 'w')
    time.sleep(1)
    check('  the new ones work, with the $mod set before include', len(sh('pidof wlprobe').split()) == n + 1, sh('pidof wlprobe'))
    q.tap('meta_l', 'f')
    time.sleep(0.5)
    check('  unbindsym: the default key goes to the window', (fl.box(B) or (0, 0, 0, 0))[2] < w, fl.box(B))

    put('config', NEW.replace('Mod4', 'Mod1').replace('#402030', '#203040').replace('    item /tmp/one\n', '').replace('    status_command', '    colour red\n    status_command'))
    o = sh('export XDG_RUNTIME_DIR=/tmp/run; /tmp/aiwm -C; echo "is $?"; /tmp/aiwm reload; echo "is $?"')
    line = 'aiwm: config: /home/ai/.config/ai.syui.os/wm/config:13: bar: ignored: colour red'
    check('aiwm -C and aiwm reload say which line is wrong', o.splitlines() == [line, 'is 1', line, 'is 0'], o)
    time.sleep(1.5)
    check('  and the rest is read', corner()[0] == (0x20, 0x30, 0x40) and alive() == 'three:1', (corner(), alive()))
    put('config', 'output * bg #305020 solid_color\nfor_window [app_id="w"] wallpaper enable\nbindsym Mod1+Return wallpaper toggle\nbindsym Mod1+p exec /tmp/wlprobe w 705020 > /tmp/w.log\n')
    sh('XDG_RUNTIME_DIR=/tmp/run /tmp/aiwm reload')
    q.tap('alt', 'p')
    time.sleep(1)
    q.tap('alt', 'ret')
    time.sleep(0.5)
    inside = fl.box(A)
    put('config', 'bindsym Mod1+p exec true\n')
    sh('XDG_RUNTIME_DIR=/tmp/run /tmp/aiwm reload; pkill -f "wlprobe w "')
    time.sleep(0.7)
    check('inside the wallpaper, and no key to leave it any more: outside', inside is None and fl.box(A) is not None, (inside, fl.box(A)))
    sh('rm ~/.config/ai.syui.os/wm/config; kill -USR1 $(pidof aiwm)')
    time.sleep(1)
    check('no own file: /etc/aiwm/config, the default icons', corner()[0] == (0x0e, 0x10, 0x18) and alive() == '' and feeds() == ['0', '0'], (corner(), alive(), feeds()))
    for _ in range(20):
        sh('XDG_RUNTIME_DIR=/tmp/run /tmp/aiwm reload')
    check('  20 times more: still there, no open files left behind', len(sh('pidof wlprobe').split()) == n + 1 and int(sh('ls /proc/$(pidof aiwm)/fd | wc -l')) < 40, sh('ls -l /proc/$(pidof aiwm)/fd'))
    o = sh('XDG_RUNTIME_DIR=/tmp/none /tmp/aiwm reload; echo "is $?"; : > /tmp/run/wayland-0.lock; XDG_RUNTIME_DIR=/tmp/run /tmp/aiwm reload; echo "is $?"; pidof aiwm | wc -w')
    check('none running, or an older one: it says so, and sends nothing', [l for l in o.splitlines() if l[:4] not in ('aiwm', 'aish')] == ['is 1', 'is 1', '1'] and 'not running' in o and 'older' in o, o)

    # 終わるのに 3 秒かかるものと、TERM を聞かないもの。起こしなおしたら、前のものがいなくなってから
    put('config', 'exec /tmp/slow\n')
    sh("""cat > /tmp/slow <<'EOF'
#!/bin/sh
trap 'sleep 3; echo end >> /tmp/slow.log; exit 0' TERM
echo start >> /tmp/slow.log
while :; do sleep 0.2; done
EOF
chmod 755 /tmp/slow""")
    up = '(XDG_RUNTIME_DIR=/tmp/run /tmp/aiwm > /tmp/aiwm2.log 2>&1 &); sleep 2; '
    t = sh('kill $(pidof aiwm); while pidof aiwm > /dev/null; do sleep 0.1; done; pidof wlprobe | wc -w; ' + up + 'kill $(pidof aiwm); while pidof aiwm > /dev/null; do sleep 0.1; done; ' + up + 'cat /tmp/slow.log', 60)
    # aish が、いま終わったプロセスを pidof が見そこねたわけを言うことがある (aish: why: ...)
    said = lambda t: [l.strip() for l in t.splitlines() if l.strip() and not l.startswith('aish: why:')]
    check('told to end: the windows go, and it waits for its programs', said(t) == ['0', 'start', 'end', 'start'], t)
    sh("sed -i \"s/^trap.*/trap '' TERM/\" /tmp/slow")
    t = sh('kill $(pidof aiwm); while pidof aiwm > /dev/null; do sleep 0.1; done; ' + up + 'date +%s; kill $(pidof aiwm); while pidof aiwm > /dev/null; do sleep 0.1; done; date +%s; pgrep -f /tmp/slow | wc -l; grep -c "did not end" /tmp/aiwm2.log', 60)
    t = said(t)
    check('  one that does not listen is killed after 10 s', len(t) == 4 and 10 <= int(t[1]) - int(t[0]) <= 13 and t[2:] == ['0', '1'], t)


def www():
    open(wall.OUT + '/etc', 'w').write(open_etc)


if __name__ == '__main__':
    real = wall.vm

    def start(*a, **k):
        if a[0] == 'start':
            www()
        return real(*a, **k)

    wall.vm = start
    wall.CONF, wall.steps = CONF, steps
    wall.main()
