#!/usr/bin/env python3
# aiterm の入口 (desktop/src/lib/door.rs と ask.rs) と、それを使うプラグイン aish-term を確かめる (aarch64 の VM。画面は virtio-gpu)
#   test/aish-term.py [--kernel .|FILE|COMMIT]
# 見ること:
#   - 窓を開く、打つ、出るのを待つ (打った行そのものには当たらない)、画面を字で読む。前に出ていない窓にも届く
#   - cmd: コマンドの出力と終了コードだけ (シェルの印 OSC 133)。長くかかるもの、とちゅうの行、全画面のもの
#   - font: 字の大きさ。桁がへっても、出たものは消えず、折りなおすだけ。vim などの下にあるシェルの画面も
#   - 打ちおわるまで、ほかの窓には 1 字も行かない。たくさん打っても落ちない
#   - 入口は自分だけ (0600)。ほかのユーザーと、aibox の中からは届かない。窓を閉じると、なくなる
import base64, importlib.util, json, os, re, subprocess, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location('wall', ROOT + '/test/aiwm-wall.py')
wall = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wall)
check, vm = wall.check, wall.vm
spec = importlib.util.spec_from_file_location('float', ROOT + '/test/aiwm-float.py')
fl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fl)

TGT = os.environ.get('CARGO_TARGET_DIR', ROOT + '/desktop/target') + '/aarch64-unknown-linux-musl/release'
PLUGIN = os.path.join(os.environ.get('CARGO_TARGET_DIR', ROOT + '/shell/target'), 'aarch64-unknown-linux-musl/release/aish-term')
AISH = os.path.join(os.environ.get('CARGO_TARGET_DIR', ROOT + '/user/target'), 'aarch64-unknown-linux-musl/release/aish')


def sh(cmd, secs=30):
    return vm('run', 'export XDG_RUNTIME_DIR=/tmp/run; ' + cmd, '-t', str(secs)).strip()


def term(before='', **a):
    ask = '{"ev":"hello","version":2}\n' + json.dumps({'ev': 'tool', 'name': 'term', 'args': a, 'pwd': '/tmp'}) + '\n'
    out = sh('echo %s | base64 -d | %s aish-term | tail -1 | base64' % (base64.b64encode(ask.encode()).decode(), before), 60)
    try:
        return json.loads(base64.b64decode(re.sub(r'\s', '', out)))
    except ValueError:
        return {'error': 'no answer: ' + out}


def terms(*calls):
    """1 つのつながりで、つづけて"""
    ask = '{"ev":"hello","version":2}\n' + ''.join(json.dumps({'ev': 'tool', 'name': 'term', 'args': a, 'pwd': '/tmp'}) + '\n' for a in calls)
    out = sh('echo %s | base64 -d | aish-term | tail -%d | base64' % (base64.b64encode(ask.encode()).decode(), len(calls)), 60)
    return [json.loads(l) for l in base64.b64decode(re.sub(r'\s', '', out)).splitlines()]


def sizes(r):
    """stty size と同じ順に"""
    return [r.get('rows'), r.get('cols')]


def steps(q):
    # 動いているもの (aish、aiwm のバーの aibox) は、名前をかえて入れかえる
    r = sh('for x in aiterm aish-term aish aibox; do sudo cp /tmp/$x /usr/bin/$x.new && sudo mv /usr/bin/$x.new /usr/bin/$x || echo FAILED $x; done')
    check('the new programs are in place', 'FAILED' not in r, r)
    r = term()
    check('no window yet', 'open one' in r.get('error', ''), r)
    r = term(open='ai')
    check('open a window', r.get('window') == 'ai' and r['text'].strip() and r.get('shell') == 'prompt', r)
    r = term(open='ai')
    check('  not twice', 'already open' in r.get('error', ''), r)
    r = term(keys='echo $((6 * 7)) "日本" a\\<b<CR>', wait='42 日本 a<b')
    check('type and read what came out', r.get('ok') is True and '42 日本 a<b' in r['text'].split('\n'), r)
    check('  the cursor is on the last line', r.get('line') == len(r['text'].split('\n')), r)
    t0 = time.time()
    r = term(keys='no-such-command<CR>', wait='never')
    check('waiting ends when the command failed', r.get('ok') is False and r.get('status') == 127 and time.time() - t0 < 5, (time.time() - t0, r))
    t0 = time.time()
    r = term(keys='sleep 2; echo DONE<CR>', wait='DONE')
    check('waiting is not fooled by the typed line', r.get('ok') is True and 'DONE' in r['text'].split('\n') and time.time() - t0 > 2, (time.time() - t0, r))
    r = term(keys='clear; echo DONE<CR>', wait='DONE')
    check('  nor by clear', r.get('ok') is True and r['text'].startswith('DONE\n'), r)
    r = term(keys='echo no<CR>', wait='never', timeout_ms=700)
    check('  and gives up', r.get('ok') is False and 'no' in r['text'].split('\n'), r)
    r = term(keys='sleep 100<CR>')
    r = term(keys='<C-c>echo stop$((1 + 1))ped<CR>', wait='stop2ped')
    check('Ctrl+C', r.get('ok') is True, r)

    # cmd: 出力と終了コードだけ
    r = term(cmd='echo out; echo err >&2; sh -c "exit 7"')
    check('a command: its output and status', r.pop('ms') < 3000 and r == {'window': 'ai', 'status': 7, 'out': 'out\nerr'}, r)
    r = term(cmd='printf abc')
    check('  no newline at the end', r.get('out') == 'abc' and r['status'] == 0, r)
    r = term(cmd='for i in 1 2; do\n  echo "n $i"\ndone')
    check('  some lines at once', r.get('out') == 'n 1\nn 2', r)
    r = term(cmd='clear; echo after')
    check('  after clear', r.get('out') == 'after', r)
    r = term(cmd='true')
    check('  nothing', r.get('out') == '' and r['status'] == 0, r)
    r = term(cmd='seq 1 3000')
    check('  long: the head and the tail', r.get('out', '').startswith('1\n2\n') and r['out'].endswith('\n2999\n3000') and 'lines cut' in r['out'] and len(r['out']) < 7000, r)
    r = term(cmd='echo "open')
    check('  not complete: it did not run', 'not complete' in r.get('error', '') and term().get('shell') == 'prompt', r)
    r = term(cmd='echo a; sleep 6; echo b; false', timeout_ms=500)
    check('  still running', r.get('running') is True and r['out'] == 'a', r)
    check('    and busy', 'busy' in term(cmd='echo x').get('error', ''), r)
    r = term(timeout_ms=9000)
    check('    and then', r.get('status') == 1 and r['out'] == 'a\nb', r)
    sh(r"printf 'printf \"\\033[?1049h\\033[?1hwhole\"; trap \"printf \\\\\\\\033[?1049l\" INT; cat\n' > /tmp/whole.sh")
    r = term(cmd='sh /tmp/whole.sh')
    check('  a full-screen program: the screen', r.get('fullscreen') is True and r['text'].split('\n')[-1] == 'whole', (r, sh('cat /tmp/whole.sh')))
    r = term(keys='<C-c>')
    check('    and back', r.get('shell') == 'prompt', r)

    # ほかの窓が前に出ていても
    term(open='two', size='90x20')
    r = {w['window']: w for w in term().get('windows', [])}
    check('a second window is in front', r['two'].get('focused') is True and not r['ai'].get('focused'), r)
    rows = r['two']['rows']
    r = term()
    check('look without a name: the list', [w['window'] for w in r.get('windows', [])] == ['ai', 'two'], r)
    r = term(keys='x')
    check('  typing needs a name', 'give window' in r.get('error', ''), r)
    r = terms(dict(window='ai', cmd='x=here'), {}, dict(cmd='echo $x'))
    check('  but not after it was given once', r[2].get('window') == 'ai' and r[2].get('out') == 'here' and len(r[1].get('windows', [])) == 2, r)
    was = term(window='two')['text']
    long = ''.join(chr(97 + i % 26) for i in range(1500))
    r = term(window='ai', keys='clear; echo %s | md5sum<CR>' % long, wait='  -')
    want = subprocess.run(['md5', '-q'], input=long + '\n', capture_output=True, text=True).stdout.strip() if os.uname().sysname == 'Darwin' else subprocess.run(['md5sum'], input=long + '\n', capture_output=True, text=True).stdout.split()[0]
    check('1500 characters into the window behind, none lost', r.get('ok') is True and want in r['text'], (want, r))
    check('  and none into the one in front', term(window='two')['text'] == was, was)
    t0 = time.time()
    r = term(window='two', keys='echo "The Quick (Brown) Fox_{1}"<CR>', pace=40, wait='The Quick (Brown) Fox_{1}')
    check('typed at a pace', r.get('ok') is True and time.time() - t0 > 1.2, (time.time() - t0, r))

    r = term(window='two', keys='clear; seq 1 200<CR>', wait='200')
    n = rows
    back = term(window='two', back=20)['text'].split('\n')
    check('lines above the screen', '1' not in r['text'].split('\n') and len(back) >= n + 15 and back[0] == str(200 - n + 2 - 20), (n, back[:3]))
    # 字の大きさ
    rows, cols = {w['window']: sizes(w) for w in term().get('windows', [])}['two']
    long = ''.join('%04d' % i for i in range(50))
    r = term(window='two', cmd='clear; echo ' + long)
    check('text size: a long line', r.get('out') == long, r)
    r = term(window='two', font=32)
    check('  larger: fewer columns and rows', r.get('font') == 32 and abs(r['cols'] * 2 - cols) <= 3 and abs(r['rows'] * 2 - rows) <= 3, (r, cols, rows))
    check('  the line is folded again, whole', long in r['text'].replace('\n', ''), r['text'])
    now = sizes(r)
    r = term(window='two', cmd='stty size')
    check('  the shell knows', r.get('out', '').split() == [str(x) for x in now], (r, now))
    r = term(window='two', cmd='sh /tmp/whole.sh')
    check('  under a full-screen program too', r.get('fullscreen') is True, r)
    r = term(window='two', font=0)
    check('  0: as it was', r.get('font') == 16 and sizes(r) == [rows, cols] and r.get('fullscreen') is True, (r, rows, cols))
    r = term(window='two', keys='<C-c>', back=99)
    check('    and the screen below has all it had', r.get('shell') == 'prompt' and long in r['text'].replace('\n', ''), r)
    r = term(window='two', font=500)
    check('  not a size', 'font: 8 to 96' in r.get('error', ''), r)
    r = term(window='two', font=96)
    check('  no larger than ten columns and three lines allow', 32 < r.get('font', 0) <= 96 and r['cols'] >= 10 and r['rows'] >= 3, r)
    term(window='two', font=0)
    sh(r"printf 'printf \"\\033[?1049h\\033[?1hfull\"; cat -v\n' > /tmp/full.sh")
    r = term(window='two', keys='sh /tmp/full.sh<CR>', wait='full')
    check('a full-screen program', r.get('fullscreen') is True and r['text'].split('\n')[-1] == 'full', r)
    r = term(window='two', keys='<Up><Home><CR>', wait='^[OA^[[H')
    check('  gets the arrow keys it asked for', r.get('ok') is True, r)
    r = terms(dict(window='two'), dict(cmd='echo here'), dict(cmd='echo again'), dict(keys='exit<CR>'))[1:]
    check('  a command without a window does not go there: the window run', r[0].get('window') == 'run' and r[0].get('out') == 'here', r[0])
    check('    and again, the same one', r[1].get('window') == 'run' and r[1].get('out') == 'again', r[1])
    check('    closed at once, however short it was', r[2] == {'window': 'run', 'closed': True}, r[2])
    term(window='two', keys='<C-c>')

    r = sh('ls -l /tmp/run/ | grep aiterm; chmod 711 /tmp/run')
    check('only for its user', r.count('srw-------') == 2, r)
    r = term(before='sudo -u nobody XDG_RUNTIME_DIR=/tmp/run', window='ai')
    check('  nobody gets no window', 'no aiterm window' in r.get('error', ''), r)
    r = term(before='sudo XDG_RUNTIME_DIR=/tmp/run', window='ai')
    check('  root does (the test above can see the directory)', r.get('window') == 'ai', r)
    r = term(before='aibox -- env XDG_RUNTIME_DIR=/tmp/run', window='ai')
    check('  and it refuses a program inside aibox', 'sandbox' in r.get('error', ''), r)
    r = term(before='aibox -- env XDG_RUNTIME_DIR=/tmp/run', window='ai', keys='touch /tmp/escaped<CR>')
    time.sleep(0.5)
    check('  typing too', 'sandbox' in r.get('error', '') and 'escaped' not in sh('ls /tmp') and 'escaped' not in term(window='ai')['text'], r)

    r = term(window='two', keys='exit 3<CR>')
    check('a shell that failed: the window waits', r.get('ended') is True and 'exit status 3' in r['text'], r)
    r = term(window='two', keys='<CR>')
    check('a closed window is gone', r == {'window': 'two', 'closed': True} and 'aiterm.two' not in sh('ls /tmp/run') and term().get('window') == 'ai', sh('ls /tmp/run'))
    sh('kill -9 $(pidof aiterm)')
    time.sleep(0.5)
    r = (sh('ls /tmp/run'), term())
    check('a killed one leaves a file, not a window', 'aiterm.ai' in r[0] and 'no aiterm window' in r[1].get('error', ''), r)
    r = term(open='ai')
    check('  and its name can be used again', r.get('window') == 'ai', r)
    # 窓を出す場所: 題の帯と線 (30 と 1) の内側に、升目のまわり 4 画素。画面の端からは 8 画素
    bar = int(re.search(r'const BAR_H: i32 = (\d+)', open(ROOT + '/desktop/src/bin/aiwm.rs').read())[1])
    paint = "clear; printf '\\033[48;2;255;0;255m          \\033[0m'; sleep 1000<CR>"
    for place, wide, tall in (('top-right', 1, 0), ('left-bottom', 0, 1), ('center', 0.5, 0.5)):
        term(open='put', size='40x10', place=place)
        term(window='put', keys=paint)
        (x, y, w, h), (sw, sh_, _) = fl.box((0xff, 0, 0xff)), fl.shot()
        free = (sw - 18 - 4 * w - 8, sh_ - bar - 16 - 32 - 10 * h - 8)
        got = (x - 4 - 9, y - 4 - bar - 8 - 31)
        check('a window at the %s' % place, all(abs(g - f * k) <= 1 for g, f, k in zip(got, free, (wide, tall))), (got, free))
        term(window='put', keys='<C-c>exit 0<CR>')
    r = term(open='large', size='40x10', place='center', font=24)
    all_ = {w['window']: w for w in term().get('windows', [])}.get('large', {})
    check('a window opened with large letters has the size it was given', (r.get('font'), r.get('cols'), r.get('rows'), all_.get('font')) == (24, 40, 10, 24), (r, all_))
    term(window='large', keys='exit 0<CR>')
    check('  a place that is not one', 'place' in term(open='put', place='up').get('error', ''), '')
    r = terms(dict(open='none', room='nothere'), dict(keys='<CR>'))
    check('no such room: the window tells', r[0].get('ended') is True and 'no such room' in r[0]['text'] and r[1] == {'window': 'none', 'closed': True}, r)


if __name__ == '__main__':
    subprocess.run(['cargo', 'build', '-q', '--release', '--target', 'aarch64-unknown-linux-musl', '-p', 'aish-term'], cwd=ROOT + '/shell', check=True)
    subprocess.run(['cargo', 'build', '-q', '--release', '--target', 'aarch64-unknown-linux-musl', '--bin', 'aish', '--bin', 'aibox'], cwd=ROOT + '/user', check=True)
    wall.BINS += [os.path.relpath(PLUGIN, TGT), os.path.relpath(AISH, TGT), os.path.relpath(os.path.dirname(AISH) + '/aibox', TGT)]
    wall.CONF = re.sub(r'(?m)^exec \$term$', '', open(ROOT + '/desktop/etc/aiwm/config').read()) + 'output * bg #203040 solid_color\n'
    wall.steps = steps
    wall.main()
