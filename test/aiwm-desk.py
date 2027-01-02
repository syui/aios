#!/usr/bin/env python3
# AI が画面を使う口 (aiwm の desktop/src/lib/hand.rs と door.rs)、撮るもの (`aiwm shot`)、それを使うプラグイン aish-desk を
# 確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aiwm-desk.py [--kernel .|FILE|COMMIT]
# 見ること:
#   - 窓の一覧。開く、動かす、大きさ、ワークスペースへ送る、全画面 (どれも窓を名前で言って)
#   - ポインタはすべるように動き、光の輪が出て、しばらくすると消える。押す、2 度押す、引く、ホイール
#   - キーと字は作業中の窓に。日本語は、入力欄のある窓には確定した字で。なければ、そう言う
#   - 場所や窓、端末の中の字を、光るわくでかこむ
#   - 窓が伝えた字を絵なしで読み、字で押す。押したあとに変わったところと字がわかる。効かないことも、窓が固まっていることも
#   - ことばが画面の下に出て、消える。声 (aivoice) といっしょなら、言った字から色がつく
#   - 撮った絵は、QEMU が見ている画面と同じ。窓だけ、一部だけも。場所は絵の画素で言える。aish --mcp は絵として渡す
#   - 人がマウスを使うと止まる。押したままのボタンは、頼みがとだえたら離す
#   - 窓がポインタを留めているあいだ (ゲームの中) は、動かした長さだけが届く。見えないバーの字は、ないと言う
#   - 口は自分だけ (0600)。ほかのユーザーと、aibox の中からは使えない
import base64, importlib.util, json, os, re, struct, subprocess, threading, time, zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('float', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)
wall, box = fl.wall, fl.box
check, vm, log = wall.check, wall.vm, wall.log

A, B = (0xa0, 0x40, 0x40), (0x40, 0x60, 0x40)
CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()) + '''
output * bg #203040 solid_color
for_window [app_id="s"] floating enable
for_window [app_id="g"] wallpaper enable
'''
TGT = os.environ.get('CARGO_TARGET_DIR', ROOT + '/desktop/target') + '/aarch64-unknown-linux-musl/release'
OUT = lambda d, n: os.path.join(os.environ.get('CARGO_TARGET_DIR', ROOT + '/%s/target' % d), 'aarch64-unknown-linux-musl/release', n)


def sh(cmd, secs=30):
    return vm('run', 'export XDG_RUNTIME_DIR=/tmp/run PATH=/tmp:$PATH; ' + cmd, '-t', str(secs)).strip()


def pipe(lines, cmd, n=1, secs=60):
    """lines を cmd に渡し、答えのさいごの n 行 (JSON)"""
    text = '\n'.join(json.dumps(l) for l in lines) + '\n'
    out = sh('echo %s | base64 -d | %s | tail -%d > /tmp/answer; gzip -c /tmp/answer | base64' % (base64.b64encode(text.encode()).decode(), cmd, n), secs)
    try:
        return [json.loads(l) for l in zlib.decompress(base64.b64decode(re.sub(r'\s', '', out)), 31).splitlines()]
    except Exception as e:
        return [{'error': 'no answer: %s: %s' % (e, out[-300:])}] * n


HELLO = {'ev': 'hello', 'version': 2}


def desks(*calls, before=''):
    """1 つのつながりで、つづけて"""
    return pipe([HELLO] + [{'ev': 'tool', 'name': 'desk', 'args': a, 'pwd': '/tmp'} for a in calls], before + ' /tmp/aish-desk', len(calls))


def desk(**a):
    return desks(a)[0]


def hand(lines):
    """aiwm の口に、じかに"""
    return json.loads(sh('echo %s | base64 -d | wlprobe ask' % base64.b64encode(lines.encode()).decode()))


def png(b):
    """(幅, 高さ, RGB)。このテストが読む形 (8 ビットの RGB) だけ"""
    at, data, size = 8, b'', None
    while at < len(b):
        n, kind = struct.unpack('>I4s', b[at:at + 8])
        if kind == b'IHDR':
            size = struct.unpack('>IIBBBBB', b[at + 8:at + 8 + n])
        data += b[at + 8:at + 8 + n] if kind == b'IDAT' else b''
        at += 12 + n
    w, h = size[:2]
    assert size[2:] == (8, 2, 0, 0, 0), size
    raw, rows, last = zlib.decompress(data), [], bytes(w * 3)
    for y in range(h):
        f, row = raw[y * (w * 3 + 1)], bytearray(raw[y * (w * 3 + 1) + 1:][:w * 3])
        for i in range(w * 3):
            a, u, c = row[i - 3] if i >= 3 else 0, last[i], last[i - 3] if i >= 3 else 0
            if f == 4:
                p = a + u - c
                pick = min((abs(p - a), 0, a), (abs(p - u), 1, u), (abs(p - c), 2, c))[2]
            else:
                pick = (0, a, u, (a + u) // 2)[f]
            row[i] = (row[i] + pick) & 255
        rows.append(bytes(row))
        last = rows[-1]
    return w, h, b''.join(rows)


def near(a, b, by=2):
    return bool(a) and bool(b) and all(abs(x - y) <= by for x, y in zip(a, b))


def yellow(x0, y0, x1, y1):
    """四角の中の、光の輪の色に近い画素の数"""
    w, _, px = fl.shot()
    at = (px[(y * w + x) * 3:][:3] for y in range(max(y0, 0), y1) for x in range(max(x0, 0), x1))
    return sum(p[0] > 170 and p[1] > 150 and p[2] < 90 for p in at)


def steps(q):
    r = sh('for x in aibox aish aiwm; do sudo cp /tmp/$x /usr/bin/$x.new && sudo mv /usr/bin/$x.new /usr/bin/$x || echo FAILED $x; done; sudo mkdir -p /usr/lib/aish/plugins')
    check('the new programs are in place', 'FAILED' not in r, r)
    sw, sh_, _ = fl.shot()
    r = desk()
    check('an empty desktop', r.get('windows') == [] and r['screens'][0]['rect'] == [0, 0, sw, sh_] and r['screens'][0]['active'] is True, r)

    # 窓
    r = desk(**{'do': ['exec /tmp/wlprobe a a04040 > /tmp/a.log'], 'wait': 8})
    a = r.get('opened')
    check('open a window, and hear which it is', a and [(w['id'], w['app'], w.get('focused')) for w in r['windows']] == [(a, 'a', True)], r)
    r = desk(**{'do': ['exec /tmp/wlprobe s 406040 text > /tmp/s.log'], 'wait': 8})
    s = r.get('opened')
    w = {w['id']: w for w in r.get('windows', [])}
    check('  another, floating', s in w and w[s].get('floating') is True and 'floating' not in w[a] and w[s]['rect'][2:] == [320, 200], r)
    r = desk(**{'win': 's', 'do': ['move absolute position 300 200', 'resize set 400 240']})
    w = {w['id']: w for w in r.get('windows', [])}
    check('move it and change its size', w.get(s, {}).get('rect') == [300, 200, 400, 240] and box(B) and box(B)[:2] == (300, 200), (r, box(B)))
    r = desk(**{'win': 'a', 'do': ['focus']})
    check('to the other one, by name', [w['id'] for w in r.get('windows', []) if w.get('focused')] == [a], r)
    r = desk(**{'win': s, 'do': ['move container to workspace number 3']})
    w = {w['id']: w for w in r.get('windows', [])}
    check('send one to a workspace: it is not on the screen', w.get(s, {}).get('workspace') == 3 and 'rect' not in w[s] and w[a].get('focused') is True and box(B) is None, r)
    r = desk(**{'win': s, 'do': ['focus']})
    check('  go to it', r.get('screens', [{}])[0].get('workspace') == 3 and near(box(B), (300, 200, 400, 240)), (r, box(B)))
    r = desk(**{'win': s, 'do': ['move container to workspace number 1', 'fullscreen enable', 'fullscreen enable']})
    check('  back, over the whole screen (twice is once)', box(B) == (0, 0, sw, sh_), (r, box(B)))
    r = desk(**{'win': s, 'do': ['fullscreen disable']})
    check('  and as before', near(box(B), (300, 200, 400, 240)), (r, box(B)))
    for bad, why in ({'do': ['dance']}, 'unknown command'), ({'do': ['exit']}, 'person'), ({'win': 'gimp', 'do': ['kill']}, 'no window'), ({'click': [1]}, 'numbers'), ({'pic': 9, 'click': [1, 1]}, 'not shown'):
        r = desk(**bad)
        check('  %s: says why not' % json.dumps(bad), why in r.get('error', ''), r)

    # マウス
    n = len(log('s'))
    r = desk(move=[500, 300])
    moves = [l for l in log('s')[n:] if l.startswith('motion')]
    check('the pointer glides there', r.get('pointer') == [500, 300] and r['over']['id'] == s and len(moves) > 5 and moves[-1] == 'motion 200 100', (r, moves[-3:], len(moves)))
    ring = yellow(470, 270, 535, 340)
    time.sleep(3)
    check('  a ring of light on it, for a while', ring > 100 and yellow(470, 270, 535, 340) == 0, (ring, yellow(470, 270, 535, 340)))
    n = len(fl.buttons('s'))
    r = desk(click=[], times=2)
    check('click twice where it is', fl.buttons('s')[n:] == ['button 0x110 1', 'button 0x110 0'] * 2, (r, fl.buttons('s')[n:]))
    r = desk(click=[400, 250], button='right')
    check('  the right button, somewhere else', fl.buttons('s')[-2:] == ['button 0x111 1', 'button 0x111 0'] and r.get('pointer') == [400, 250], r)
    r = desk(scroll=3)
    check('scroll', [l for l in log('s') if l == 'axis'] == ['axis'] * 3, (r, log('s')[-4:]))
    r = desk(drag=[400, 185, 340, 145])
    check('drag it by its title', near(box(B), (240, 160, 400, 240)) and (r.get('over') or {}).get('id') == s, (r, box(B)))

    # キーと字
    n = len(log('s'))
    r = desk(keys='Ctrl+Shift+s Return')
    got = [l for l in log('s')[n:] if re.match('key|mods', l)]
    check('keys, the modifiers too', got == ['key 29 1', 'key 42 1', 'mods 5', 'key 31 1', 'key 31 0', 'key 42 0', 'key 29 0', 'mods 0', 'mods 0', 'key 28 1', 'key 28 0', 'mods 0'], (r, got))
    n = len(log('s'))
    r = desk(text='AI の字\nok')
    got = [l for l in log('s')[n:] if re.match('commit|key', l)]
    check('text, one letter at a time', ''.join(json.loads(l[7:]) if l.startswith('commit') else '|' for l in got) == 'AI の字||ok' and len(got) == 9, (r, got))
    n = len(log('a'))
    r = desk(win='a', text='Hi!')
    got = [l for l in log('a')[n:] if re.match(r'key \d+ 1', l)]
    check('  by keys, to a window without a text field', got == ['key 42 1', 'key 35 1', 'key 23 1', 'key 42 1', 'key 2 1'], (r, got))
    r = desk(text='あ')
    check('    which cannot take all letters', 'keyboard' in r.get('error', ''), r)

    # ことば
    low = lambda: yellow(sw // 4, sh_ - 140, sw * 3 // 4, sh_ - 40)
    was = low()
    r = desk(say='こんにちは、アイだよ')
    said = low()
    time.sleep(5)
    check('words at the bottom of the screen, for a while', was == 0 and said > 60 and low() == 0, (was, said, low(), r))

    # 声といっしょに: 1 秒に 1 字の声。鳴らすかわりに、その長さだけ待つ
    chars = 'あいうえおかきく'
    times = {'characters': list(chars), 'character_start_times_seconds': list(range(8)), 'character_end_times_seconds': list(range(1, 9))}
    conf = 'player cat > /dev/null; sleep 8\nsource cat > /tmp/asked; cat /tmp/voice.json\n'
    b64 = lambda s: 'echo %s | base64 -d' % base64.b64encode(s.encode()).decode()
    sh('mkdir -p /tmp/cfg/ai.syui.os/voice; %s > /tmp/cfg/ai.syui.os/voice/config; { %s; head -c 768000 /dev/zero | base64 | tr -d "\\n"; %s; } > /tmp/voice.json' % (b64(conf), b64('{"audio_base64":"'), b64('","alignment":%s}\n' % json.dumps(times))))
    r = desks({'say': chars, 'voice': True}, before='XDG_CONFIG_HOME=/tmp/cfg')[0]
    lit = []
    while len(lit) < 60 and not (len(lit) > 4 and lit[-1] == 0):
        lit.append(low())
    grow = [n for n in lit[:lit.index(max(lit)) + 1] if n]
    check('  with a voice: they light up as they are said, and go', 'error' not in r and len(set(grow)) > 3 and grow == sorted(grow) and lit[-1] == 0, (r, lit, sh('cat /tmp/asked; aivoice')))

    # かこみ
    edge = lambda: (yellow(500, 296, 700, 300), yellow(494, 320, 700, 380))
    was = edge()
    r = desk(mark=[500, 300, 200, 100])
    now = edge()
    desk(mark=[])
    time.sleep(0.5)
    check('a frame around a place, not over it', was == (0, 0) and now[0] > 700 and 200 < now[1] < 500 and edge() == (0, 0), (was, now, edge(), r))
    r = desk(win='s', mark=[])
    now = (yellow(240, 156, 640, 160), yellow(236, 180, 240, 380))
    desk(mark=[])
    check('  around a window', now[0] > 1300 and now[1] > 700, (now, r))

    # 端末の中の場所を、字で。見つけてほしいところだけ、地の色をちがえておく
    show = "printf 'one two\\n  3 日本 \\033[48;2;255;0;255m語の  字\\033[0m two\\n'; exec sleep 600\n"
    sh('%s > /tmp/find.sh' % b64(show))
    desk(**{'do': ['exec /tmp/aiterm --name find -e sh /tmp/find.sh', 'fullscreen enable'], 'wait': 8})
    r = desk(find='語の 字')
    p = box((255, 0, 255))
    x, y, w, h = p or (0, 0, 9, 9)
    now = (yellow(x, y - 4, x + w, y), yellow(x - 10, y, x - 6, y + h), yellow(x, y, x + w, y + h))
    check('a frame around letters in a terminal', p and now[0] > 2 * w and now[1] > h and now[2] == 0, (r, p, now))
    r = desk(find='語の 字', click=[])
    check('  click there', near(r.get('pointer'), (x + w // 2, y + h // 2)), (r, p))
    r = [desk(find=t).get('error', '') for t in ('two', 'three')]
    check('  not there, or in two places: says so', '2 places' in r[0] and 'not on the screen' in r[1], r)
    r = desk(find='one two\n日本')
    check('  over two lines', 'error' not in r and all('pid' not in w for w in r['windows']), r)
    desk(mark=[])
    desk(**{'win': 'aiterm', 'do': ['kill']})
    desk(**{'win': 'a', 'do': ['focus']})

    # 字で読んで、字で押す
    sh('(sleep 2; exec wlprobe w 305070 words > /tmp/w.log 2>&1) > /dev/null 2>&1 &')
    r = desk(until='なまえ')
    f = r.get('found') or {}
    check('wait for a word: a window comes and tells its words', f.get('text') == 'なまえ' and f.get('in', '').endswith(' w'), r)
    v = {w['app']: w for w in desk().get('windows', [])}
    w, (x, y, _, _) = f.get('in', '?'), v.get('w', {}).get('rect', [0] * 4)
    r = desk(read=True)
    words = r.get('words', {})
    check('  read the screen without a picture', words.get(w) == [[x + 20, y + 40, 60, 20, 'おす'], [x + 20, y + 100, 80, 20, 'なまえ'], [x + 20, y + 140, 80, 20, 'なまえ']] and 'image' not in r, r)
    check('    the bar too, and which windows tell nothing', [l[4] for l in words.get('bar', [])][:2] == ['ai', 'w'] and sorted(l.split(' ')[1] for l in r['silent']) == ['a', 's'], r)
    r = desk(find='おす', click=[])
    at = [x + 20, y + 40, 60, 20]
    check('  click a word: where it changed, the new words and the old', r.get('pointer') == [x + 50, y + 50] and r.get('changed') == {w: [at]} and r.get('new_words') == {w: [at + ['おした']]} and r.get('gone_words') == ['おす'], r)
    r = desk(click=[x + 200, y + 200], peek=True)
    check('  a click that does nothing says so', r.get('changed') == {} and not {'new_words', 'gone_words', 'image', 'not_answering'} & set(r), r)
    r = desk(find='おした', click=[], peek=True)
    p = r.get('peek', {})
    of = p.get('at', [0] * 4)
    check('  a picture of what changed, only', p.get('size') == [320, 160] and of[0] <= at[0] and of[1] <= at[1] and at[0] + 60 <= of[0] + of[2] and r.get('pic') == 0, r)
    r = [desk(find='なまえ').get('error', ''), desk(find='ない字').get('error', ''), desk(until='ない字', wait=1).get('found')]
    check('  a word in two places, or nowhere', '2 places' in r[0] and 'not on the screen' in r[1] and re.search(r'do not tell their letters.* s\b', r[1]) and r[2] is False, r)
    sh('pkill -STOP -f "wlprobe [w]"')
    r = desk(find='おす', click=[])
    sh('pkill -CONT -f "wlprobe [w]"')
    check('  a window that is stuck: not answering', r.get('not_answering') == [w] and r.get('changed') == {}, r)
    desk(**{'win': 's', 'do': ['move absolute position %d %d' % (x, y + 96)]})
    r = desk(read=True, win='w').get('words')
    check('  what is under another window is not read', [l[4] for l in (r or {}).get(w, [])] == ['おした'] and list(r) == [w], r)
    desk(**{'win': 's', 'do': ['move absolute position 240 160']})
    desk(**{'win': 'w', 'do': ['kill']})
    desk(**{'win': 'a', 'do': ['focus']})

    # 絵
    sh('rm -f /tmp/run/aish-desk.png')
    r = desks({'shot': True}, {'area': [240, 160, 100, 60]}, {'move': [50, 30]}, {'move': [250, 170], 'pic': 1}, {'win': 's', 'shot': True})
    check('pictures: of the screen, of a part, of a window', [x.get('size') for x in r] == [[sw, sh_], [100, 60], None, None, [400, 240]] and [x.get('pic') for x in r] == [1, 2, 2, 2, 3], r)
    check('  a place in the last picture, or in the one named', (r[2].get('pointer'), r[3].get('pointer')) == ([50, 30], [10, 10]), r)
    v = [w['id'] for w in desk()['windows'] if w.get('focused')]
    check('  looking at a window does not take the keyboard to it', v == [a], v)
    time.sleep(2)
    f = wall.OUT + '/desk.png'
    size = desk(shot=True)
    vm('get', '/tmp/run/aish-desk.png', f)
    w, h, px = png(open(f, 'rb').read())
    _, _, real = fl.shot()
    # バーの時計とアイコンは、あいだに変わることがある
    top = 40 * w * 3
    diff = sum(x != y for x, y in zip(px[top:], real[top:]))
    check('  the same picture QEMU sees', (w, h) == (sw, sh_) and diff < 600, (w, h, diff, size))
    sh('aiwm shot --max 640 /tmp/small.png > /tmp/said; cat /tmp/said')
    vm('get', '/tmp/small.png', f)
    w, h, px = png(open(f, 'rb').read())
    x, y = (240 + 200) * 640 // sw, (160 + 120) * 640 // sw
    check('  a smaller one', (w, h) == (640, 640 * sh_ // sw) and tuple(px[(y * w + x) * 3:][:3]) == B, (w, h, sh('cat /tmp/said')))
    rpc = lambda i, m, p: {'jsonrpc': '2.0', 'id': i, 'method': m, 'params': p}
    sh('printf "plugin /tmp/aish-desk\\n" > /tmp/desk.rc')
    r = pipe([rpc(1, 'initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 't', 'version': '0'}}), rpc(2, 'tools/call', {'name': 'desk', 'arguments': {'area': [240, 160, 40, 30]}})], 'aish --mcp /tmp/desk.rc')[0]
    c = r.get('result', {}).get('content', [])
    ok = len(c) == 2 and c[1].get('type') == 'image' and c[1]['mimeType'] == 'image/png'
    check('  aish --mcp hands it over as a picture', ok and png(base64.b64decode(c[1]['data']))[:2] == (40, 30), str(r)[:400])

    # 人が先
    t = threading.Thread(target=lambda: got.append(desk(move=[1200, 700], click=[20, 700], text='x' * 40)))
    got = []
    t.start()
    while t.is_alive():
        q.move(9, 9)
        time.sleep(0.05)
    r = got[0]
    check('it stops when a person takes the mouse', 'a person' in r.get('error', ''), r)
    time.sleep(1.5)
    n = len(fl.buttons('s'))
    r = desk(win='s', move=[440, 280])
    r = hand('button left 1\n')
    check('a button held down', fl.buttons('s')[n:] == ['button 0x110 1'] and r.get('pointer') == [440, 280], r)
    time.sleep(4)
    check('  is let go when nothing more is asked', fl.buttons('s')[n:] == ['button 0x110 1', 'button 0x110 0'], fl.buttons('s')[n:])
    r = hand('point 10 10\nnonsense\n')
    check('  what cannot be read does nothing', 'cannot read' in r.get('error', '') and r.get('pointer') == [440, 280], r)

    # だれが使えるか
    r = sh('ls -l /tmp/run/aiwm; chmod 711 /tmp/run')
    check('only for its user', r.startswith('srw-------'), r)
    r = desks({}, before='sudo -u nobody XDG_RUNTIME_DIR=/tmp/run PATH=$PATH')[0]
    check('  nobody cannot', 'Permission denied' in r.get('error', '') or 'no aiwm' in r.get('error', ''), r)
    r = desks({}, before='sudo XDG_RUNTIME_DIR=/tmp/run PATH=$PATH')[0]
    check('  root can (the test above can see the directory)', len(r.get('windows', [])) == 2, r)
    r = desks({'do': ['exec touch /tmp/escaped']}, before='aibox -- env XDG_RUNTIME_DIR=/tmp/run PATH=/tmp:/usr/bin:/bin')[0]
    time.sleep(0.5)
    check('  nor a program inside aibox', 'sandbox' in r.get('error', '') and 'escaped' not in sh('ls /tmp'), r)

    r = desk(**{'win': 's', 'do': ['kill']})
    check('close a window', box(B) is None and log('s')[-1] == 'close' and [w['id'] for w in r.get('windows', [])] == [a], r)

    # ゲームの中: 窓がポインタを留めている
    desk(**{'do': ['exec /tmp/wlprobe g 306030 lock > /tmp/g.log'], 'wait': 3})
    r = desk(**{'do': ['wallpaper toggle'], 'wait': 1})
    check('inside a window that holds the pointer', 'locked' in log('g') and r.get('inside_wallpaper', True) is True, (r, log('g')[-5:]))

    def turned(*calls):
        """頼んで、届いた動きの合計"""
        n = len(log('g'))
        r = desks(*calls)
        time.sleep(0.3)
        rel = [tuple(map(float, l.split()[1:])) for l in log('g')[n:] if l.startswith('rel ')]
        return r, len(rel), [round(sum(c)) for c in zip(*rel)] or [0, 0]

    x0, y0 = desk().get('pointer')
    r, n, d = turned({'move': [x0 + 300, y0 - 100]})
    check('  a move in many steps: as far as asked, once', n > 5 and d == [300, -100] and r[0].get('pointer') == [x0 + 300, y0 - 100], (r, n, d))
    r, n, d = turned({'move': [x0 + 100, y0]}, {'move': [x0, y0]})
    check('  the next ones go on from there', d == [-300, 100], (r, n, d))
    desk(move=[x0 + 200, y0])
    q.move(40, 0)
    time.sleep(0.3)
    r, n, d = turned({'move': [x0 + 50, y0]})
    check('  after a person moved it: from the place it is held at', d == [50, 0], (r, n, d))
    r, n, d = turned({'find': 'ai', 'win': 'bar', 'click': []}, {'read': True})
    check('  the bar is not there to read or to click', 'error' in r[0] and 'bar' not in r[1].get('words', {}) and n == 0 and not any(l.startswith('button') for l in log('g')), (r, n))
    r = desk(**{'do': ['wallpaper toggle'], 'wait': 1, 'read': True})
    check('  and is back outside', 'bar' in r.get('words', {}) and log('g')[-1:] != [] and 'unlocked' in log('g'), (r, log('g')[-4:]))


if __name__ == '__main__':
    subprocess.run(['cargo', 'build', '-q', '--release', '--target', 'aarch64-unknown-linux-musl', '-p', 'aish-desk'], cwd=ROOT + '/shell', check=True)
    subprocess.run(['cargo', 'build', '-q', '--release', '--target', 'aarch64-unknown-linux-musl', '--bin', 'aish', '--bin', 'aibox'], cwd=ROOT + '/user', check=True)
    wall.BINS = ['aiwm', 'aiterm', 'examples/wlprobe'] + [os.path.relpath(p, TGT) for p in (OUT('desktop', 'aivoice'), OUT('shell', 'aish-desk'), OUT('user', 'aish'), OUT('user', 'aibox'))]
    wall.CONF, wall.steps = CONF, steps
    wall.main()
