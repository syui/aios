#!/usr/bin/env python3
# aiwm のバーの、日本語入力 (aime) のアイコンと、押すと出る小さな窓を確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aime.py [--kernel .|FILE|COMMIT]      AIME=FILE (既定は ~/ai/me でビルドしたもの)
# 本物の aime は、bar と panel だけ。aime serve、setup、wayland は、ここで書くまね (辞書とモデルは合わせて 130 MB)。見ること:
#   - aime を入れると数秒でアイコンが出て、aime wayland を動かす。用意がまだなら aime serve は動かさない
#   - 押すと窓。「ひらがな」を押すと mode が「あ」になって窓は消え、アイコンも変わる。Esc なら変わらない
#   - ほかが mode を書きかえても、アイコンが変わる
#   - 用意がまだなら「辞書を取ってくる」。押すと aime setup が動き、窓を閉じても続き、終わると aime serve が動く
#   - 動いているものが終われば動かしなおし、aiwm が終われば、みな終わる
import importlib.util, os, re, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('fl', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall = fl.wall
check, vm = wall.check, wall.vm

W = 260
BACK = (0x16, 0x1a, 0x24)
GOLD = (0xf5, 0xc5, 0x18)
wall.CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()) + '\noutput * bg #203040 solid_color\n'
TGT = os.environ.get('CARGO_TARGET_DIR', ROOT + '/desktop/target') + '/aarch64-unknown-linux-musl/release'
AIME = os.environ.get('AIME') or os.path.expanduser('~/ai/me/target/aarch64-unknown-linux-musl/release/aime')
wall.BINS.append(os.path.relpath(AIME, TGT))
wall.PREP = r'''cat > /tmp/aime.sh <<'X'
#!/bin/sh
echo "$1 $$" >> /tmp/aime.log
case $1 in
bar|panel) exec /tmp/aime "$@" ;;
wayland) exec sleep 1002 ;;
serve) exec sleep 1001 ;;
setup) cd ~/.cache/ai.syui.me; mkdir -p mozc v2/models; head -c 3000000 /dev/zero > mozc/a; sleep 6; touch v2/sysdict.bin v2/models/zenz-v3.2-small.gguf ;;
esac
X
chmod 755 /tmp/aime.sh; rm -rf ~/.cache/ai.syui.me /tmp/aime.log'''


def sh(cmd, secs=30):
    return vm('run', cmd, '-t', str(secs)).strip()


def until(f, secs=20):
    end = time.time() + secs
    while time.time() < end:
        if f():
            return True
        time.sleep(0.5)
    return False


def shot():
    w, h, b = fl.shot()
    return w, h, lambda x, y: tuple(b[(y * w + x) * 3:][:3])


def steps(q):
    w, h, px = shot()

    def icon():
        # アイコンのところの、明るい点 (時計の左の 32 画素。時計は 16 字)
        _, _, px = shot()
        lit = [x for x in range(w - 260, w) if any(sum(px(x, y)) > 400 for y in range(4, 24))]
        runs = []
        for x in lit:
            if not runs or x - runs[-1][1] > 12:
                runs.append([x, x])
            runs[-1][1] = x
        if len(runs) != 3:
            return None
        a, b = runs[0]
        return (a + b) // 2, frozenset((x - a, y) for x in range(a, b + 1) for y in range(4, 24) if sum(px(x, y)) > 400)

    started = lambda what: len(re.findall(r'(?m)^%s ' % what, sh('cat /tmp/aime.log 2>/dev/null')))
    mode = lambda: sh('cat ~/.cache/ai.syui.me/mode 2>/dev/null')
    check('no program, no icon', icon() is None)
    sh('sudo cp /tmp/aime.sh /usr/bin/aime')
    check('installed: the icon is there in a few seconds', until(icon), icon())
    first = icon()
    if not first:
        return
    ix, latin = first
    check('  it runs aime wayland, not yet aime serve', started('wayland') == 1 and started('serve') == 0, sh('cat /tmp/aime.log'))
    left = min(ix - W // 2, w - W - 6)
    near = lambda p, q: all(abs(a - b) < 14 for a, b in zip(p, q))
    card = lambda: near(shot()[2](left + W // 2, 34 + 10), BACK)

    def click(x, y):
        q.move(-2 * w, -2 * h)
        q.move(x, y)
        q.click()
        time.sleep(0.7)

    check('nothing is open yet', not card())
    click(ix, 12)
    px = shot()[2]
    vm('shot', wall.OUT + '/aime.ppm')
    check('a click opens the panel under the icon', card(), px(left + W // 2, 44))
    # 行のはじめの丸 (高さ 34、はじめは 38 から)
    dot = lambda i: shot()[2](left + 8 + 10, 34 + 38 + 34 * i + 17 + (8 if i == 2 else 0))
    check('  Latin is chosen', near(dot(1), GOLD) and not near(dot(0), GOLD), (dot(0), dot(1)))
    q.tap('esc')
    time.sleep(0.5)
    check('  Esc closes it and changes nothing', not card() and mode() != 'あ', mode())
    click(ix, 12)
    click(left + 100, 34 + 38 + 17)
    check('a click on Hiragana: the mode changes, the panel goes away', mode() == 'あ' and not card(), mode())
    now = icon()
    check('  and so does the icon', now and now[1] != latin, now)
    click(ix, 12)
    check('  chosen next time', near(dot(0), GOLD) and not near(dot(1), GOLD), (dot(0), dot(1)))
    q.tap('esc')
    sh('echo A > ~/.cache/ai.syui.me/mode')
    time.sleep(0.5)
    now = icon()
    check('changed by another program: the icon follows', now and now[1] == latin, now)

    click(ix, 12)
    click(left + 100, 34 + 38 + 2 * 34 + 8 + 17)
    check('get the dictionary: aime setup runs', started('setup') == 1, sh('cat /tmp/aime.log'))
    vm('shot', wall.OUT + '/aime-setup.ppm')
    q.tap('esc')
    check('  it goes on without the panel, then aime serve runs', until(lambda: started('serve') == 1), sh('cat /tmp/aime.log; ls -R ~/.cache/ai.syui.me'))
    click(ix, 12)
    check('  nothing more to get', not near(shot()[2](left + W // 2, 34 + 38 + 2 * 34 + 30), BACK))
    q.tap('esc')
    sh("kill $(ps -eo pid,args | awk '/[s]leep 1002/{print $1}')")
    check('aime wayland ended: it runs again', until(lambda: started('wayland') == 2), sh('cat /tmp/aime.log'))
    sh('pkill -x aiwm')
    check('aiwm ended: nothing is left', until(lambda: sh("ps -eo args | grep -c '[s]leep 100[12]\\|[a]ime bar'") == '0'), sh('ps -eo pid,args | grep "[s]leep\\|[a]ime"'))


wall.steps = steps
if __name__ == '__main__':
    wall.main()
