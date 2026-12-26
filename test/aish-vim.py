#!/usr/bin/env python3
# aish-vim のテスト: python3 test/aish-vim.py PLUGINS (vim は PATH の、+socketserver のもの。なければとばす)
#   端末 (pty) の中の vim を、プラグインの JSON だけで使う: 見る、置きかえる、打って見せる、ex、キー、しくじり、
#   動かして結果とエラーを見る、外で変わったファイル、保存したあとの確かめ (cargo と cc は台本)、話しながら見せる実演 (demo)
import fcntl, glob, json, os, pty, shutil, signal, socket, struct, subprocess, sys, tempfile, termios, threading, time

plug = os.path.join(sys.argv[1], 'aish-vim')
if not shutil.which('vim') or '+socketserver' not in subprocess.run(['vim', '--version'], capture_output=True, text=True).stdout:
    print('aish-vim: skipped (no vim with +socketserver)')
    sys.exit(0)
work = tempfile.mkdtemp(dir='/tmp')
env = dict(os.environ, HOME=work, XDG_RUNTIME_DIR=work, TERM='xterm', LC_ALL='C.UTF-8', PATH=work + '/bin:' + os.environ['PATH'])
fails, count = [], 0
drawn = [0]


def check(name, ok, detail=''):
    global count
    count += 1
    if not ok:
        fails.append(name)
        print('FAIL', name, str(detail)[:500])


def start(name, *files):
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(work)
        os.execvpe('vim', ['vim', '-u', 'NONE', '-N', *(['--servername', name] if name else []), *files], env)

    def drain():
        try:
            while b := os.read(fd, 65536):
                drawn[0] += len(b)
        except OSError:
            pass

    threading.Thread(target=drain, daemon=True).start()
    return pid, fd


p = subprocess.Popen([plug], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)


def say(o):
    p.stdin.write(json.dumps(o) + '\n')
    p.stdin.flush()
    return json.loads(p.stdout.readline())


def vim(**a):
    r = say({'ev': 'tool', 'name': 'vim', 'args': a, 'pwd': work})
    # 言わなくてもわかるもの (ノーマルモード、保存してある) は、答えに入っていない
    if 'file' in r:
        r = {'mode': 'n', 'modified': False, **r}
    return r


def put(name, text):
    os.makedirs(os.path.dirname(os.path.join(work, name)), exist_ok=True)
    open(os.path.join(work, name), 'w').write(text)
    # 変えた時刻の秒がちがうように (vim は、時刻と大きさでくらべる)
    put.t += 2
    os.utime(os.path.join(work, name), (put.t, put.t))


put.t = time.time()


# にせの cargo: ワークスペースの根を言って、$work/diag の行 (rustc の JSON) をそのまま出し、$work/log に何で呼ばれたか
os.mkdir(work + '/bin')
for name, text in {
    'cargo': '''#!/bin/sh
case $1 in
locate-project) echo "$HOME/ws/Cargo.toml"; exit ;;
esac
echo "$(pwd) $*" >> "$HOME/log"
sleep "$(cat "$HOME/slow" 2>/dev/null || echo 0)"
cat "$HOME/diag"
[ ! -s "$HOME/broken" ] || { cat "$HOME/broken" >&2; exit 101; }
! grep -q '"level":"error"' "$HOME/diag" || { echo "error: could not compile" >&2; exit 101; }
''',
    'cc': '''#!/bin/sh
echo "$(pwd) $*" >> "$HOME/log"
for f; do :; done
grep -n 'bad' "$f" | sed "s,^\\([0-9]*\\):.*,$f:\\1:5: error: 'bad' undeclared," >&2
grep -n 'include "no' "$f" | sed "s,^\\([0-9]*\\):.*,$f:\\1:10: fatal error: no.h: No such file or directory," >&2
! grep -q 'bad\\|include "no' "$f"
'''}.items():
    open(work + '/bin/' + name, 'w').write(text)
    os.chmod(work + '/bin/' + name, 0o755)
os.symlink('cc', work + '/bin/musl-gcc')


def diag(level, code, message, label, file, line, col, text, **more):
    at = {'file_name': file, 'line_start': line, 'line_end': line, 'column_start': col, 'column_end': col + 1, 'is_primary': True, 'label': label, 'expansion': None, **more}
    draw = '%s%s: %s\n  --> %s:%d:%d\n   |\n%d  | %s\n   |\n\n' % (level, '[%s]' % code if code else '', message, file, line, col, line, text)
    m = {'level': level, 'code': {'code': code} if code else None, 'message': message, 'spans': [at] if file else [], 'children': [], 'rendered': draw}
    return json.dumps({'reason': 'compiler-message', 'message': m}, separators=(',', ':')) + '\n'


say({'ev': 'hello', 'version': 2})
r = vim()
check('no vim yet', 'give file' in r.get('error', ''), r)
r = vim(file='a.awk')
check('  and no window where it could start', 'no window for one' in r.get('error', ''), r)
one, fd = start('ONE', 'a.awk')
for _ in range(50):
    r = vim()
    if 'error' not in r:
        break
    time.sleep(0.1)
check('nothing to wait for', 'error' not in vim(wait_ms=100), vim(wait_ms=100))
check('look', 'server' not in r and r['mode'] == 'n' and r['lines'] == 1 and r['file'].endswith('/a.awk'), r)

src = 'BEGIN {\n\tprintf "it\'s %d\\n", 6 * 7 # \\ < > 月\n}\n'
r = vim(old='', new=src)
check('write into an empty buffer', r.get('text') == '1\tBEGIN {\n2\t\tprintf "it\'s %d\\n", 6 * 7 # \\ < > 月\n3\t}' and r['modified'], r)
check('old must be there', vim(old='nosuch', new='x').get('error') == 'old is not in a.awk', r)
check('old must be one', 'more than once: lines 2, 2' in vim(old='n', new='m').get('error', ''), r)
r = vim(old='  printf "it\'s %d\\n", 6*7 # \\ < > 月', new='m')
check('the nearest lines, instead of what is in the window', r.get('error', '').endswith(': nearest, line 2:\n2\t\tprintf "it\'s %d\\n", 6 * 7 # \\ < > 月') and 'text' not in r, r)
check('old is empty, buffer is not', 'not' in vim(old='', new='x').get('error', ''), r)
r = vim(old='6 * 7', new='6 * 8', ex='w')
check('edit and write', r.get('changed') == 1 and r['line'] == 2 and not r['modified'] and open(work + '/a.awk').read() == src.replace('6 * 7', '6 * 8'), r)
vim(old='BEGIN', new='END')
r = vim(keys='u')
check('u takes one edit back', '6 * 8' in r['text'] and 'BEGIN' in r['text'], r)
r = vim(keys='u')
check('and the one before', '6 * 7' in r['text'] and r['modified'], r)

t0 = time.time()
r = vim(old='}\n', new='}\n# 終わり\n\n\tlast line\n', pace=10)
ms = (time.time() - t0) * 1000
check('typed at a pace', r.get('text', '').endswith('3\t}\n4\t# 終わり\n5\t\n6\t\tlast line') and 300 < ms < 3000, (ms, r))
r = vim(keys='u')
check('u takes the typed back at once', r['lines'] == 3, r)
r = vim(old='}\n', new='}\n# ' + 'x' * 58 + '\n', pace=30)
check('typing for more than a second', r.get('changed') == 1 and r['text'].endswith('x' * 58), r)
vim(keys='u')
# 描くのがおそい機械 (1 度に 60 ms): 遅れた分の字は描かずに、時間どおりに終わる (vim は 10 秒しか待ってもらえない)
vim(ex="let [&laststatus, &statusline] = [2, '%{execute(\"sleep 60m\")}%c']")
t0, z = time.time(), ['z' * 50 + str(n) for n in range(6)]
r = vim(old='}\n', new='}\n' + '\n'.join(z) + '\n', pace=10)
check('typed in time where drawing is slow', r.get('changed') == 1 and time.time() - t0 < 6 and vim(lines='4-9')['text'].split('\n') == ['%d\t%s' % (n + 4, x) for n, x in enumerate(z)], (time.time() - t0, r))
vim(ex='set laststatus& statusline&')
vim(keys='u')
# たくさんの所を 1 度に: 所ごとのひと息も、その時間のうち
put('many', ''.join('%d:\n' % n for n in range(20)))
t0 = time.time()
r = vim(file='many', edits=[{'old': '\n%d:\n' % n, 'new': '\n%d:%s\n' % (n, 'm' * 20)} for n in range(1, 20)], pace=40)
check('many places, in time too', 'error' not in r and time.time() - t0 < 9.5 and vim(lines='1-20')['text'].count('m' * 20) == 19, (time.time() - t0, r))
vim(ex='bwipeout! | b 1')
t0 = time.time()
r = vim(keys='Go# <lt>b> 月<Esc>:let b:n = 5<CR>', pace=50)
ms = (time.time() - t0) * 1000
check('keys at a pace, one by one', r.get('text', '').endswith('4\t# <b> 月') and r['mode'] == 'n' and 1000 < ms < 6000, (ms, r))
check('  a command too', vim(ex='echo b:n').get('out', '').strip() == '5', r)
vim(keys='u')
got = []
q = subprocess.Popen([plug], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
th = threading.Thread(target=lambda: got.append(q.communicate('{"ev":"hello","version":2}\n' + json.dumps({'ev': 'tool', 'name': 'vim', 'args': {'old': '}\n', 'new': '}\n' + 'y' * 40 + '\n', 'pace': 40}, 'pwd': work}) + '\n')[0]))
th.start()
time.sleep(0.8)
r = vim(old='BEGIN', new='END')
th.join()
check('two at once: one waits for the other', r.get('changed') == 1 and r['lines'] == 4 and 'y' * 40 in vim()['text'] and '"changed":1' in got[0], (r, got))
vim(keys='uu')
r = vim(old='6 * 7', new='(6 + 1) * 7', pace=5)
check('only the difference is typed', '"it\'s %d\\n", (6 + 1) * 7 # \\ < > 月' in r.get('text', ''), r)
r = vim(old='\tprintf', new='\tif (1)\n\t\tprintf', pace=1)
check('a line more', r['lines'] == 4 and '2\t\tif (1)\n3\t\t\tprintf' in r['text'], r)
r = vim(old='\tif (1)\n\t\tprintf', new='\tprintf')
check('a line less', r['lines'] == 3 and '2\t\tprintf' in r['text'], r)

r = vim(ex='echo 6 * 7')
check('ex answers', r.get('out') == '42', r)
r = vim(ex='nosuchcommand', keys='dd')
check('a wrong ex stops the keys', 'E492' in r.get('error', '') and vim()['lines'] == 3, r)
r = vim(keys='ggOfirst<CR>a <lt>b> c')
check('keys, and insert mode is seen', r['mode'] == 'i' and r['text'].startswith('1\tfirst\n2\ta <b> c\n'), r)
r = vim(old='first', new='FIRST')
check('edit while a person types', r['mode'] == 'i' and r['text'].startswith('1\tFIRST'), r)
r = vim(keys='<Esc>')
check('back to normal mode', r['mode'] == 'n', r)
check('lines', vim(lines='2-3')['text'].split('\n')[0] == '2\ta <b> c' and len(vim(lines='2-')['text'].split('\n')) == 4, vim(lines='2-3'))
r = vim(keys=':!echo hello<CR>')
check('no hit-enter prompt after :!', r.get('mode') == 'n', r)
time.sleep(0.2)
n = drawn[0]
vim()
time.sleep(0.2)
check('looking does not draw over what it printed', drawn[0] == n, drawn[0] - n)
vim(ex='set nomodifiable')
check('nomodifiable', 'E21' in vim(old='FIRST', new='x').get('error', ''), vim())
vim(ex='set modifiable')

# 見ている人のために: 変えた行が光って、すみに何をしたかが出て、消える
time.sleep(1.6)
vim(old='FIRST\n', new='FIRST\nshow\nthis\n')
look = lambda: json.loads(vim(ex='echo json_encode([map(prop_list(1, {"end_lnum": -1}), "v:val.lnum"), map(popup_list(), "getbufline(winbufnr(v:val), 1)[0]")])')['out'])
check('what changed glows', look() == [[2, 3], [' 直した: 1 か所 ']], look())
time.sleep(1.8)
check('  for a while', look() == [[], []], look())
# 人が選んだところ (人のキーは端末に)
os.write(fd, b'2GVj')
time.sleep(0.3)
r = vim()
check('what the person selects', r.get('selected') == {'lines': '2-3', 'text': 'show\nthis'} and r['mode'] == 'V' and vim().get('selected') == r['selected'], r)
os.write(fd, b'\x1b')
time.sleep(1.3)
r = vim()
check('  and let go: once', r.get('selected') == {'lines': '2-3', 'text': 'show\nthis'} and 'selected' not in vim(), r)
os.write(fd, b'2Gwbvly')
time.sleep(0.3)
r = vim()
check('  a part of a line', r.get('selected') == {'lines': 2, 'text': 'sh'}, r)
os.write(fd, b'2GVjd')
time.sleep(0.3)
check('  not what is gone', 'selected' not in vim(), vim())
check('  nor what my own keys selected', 'selected' not in vim(keys='ggVGy') and 'selected' not in vim(), vim())

open(work + '/b.txt', 'w').write('b\n')
r = vim(file='b.txt')
check('open another file', r['file'].endswith('/b.txt') and r['text'] == '1\tb', r)
two, fd2 = start('TWO')
for _ in range(50):
    r = vim(server='two')
    if 'error' not in r:
        break
    time.sleep(0.1)
check('two vims', r.get('server') == 'TWO' and vim().get('server') == 'TWO', (r, vim()))
check('  and back', vim(server='one').get('server') == 'ONE' and vim()['file'].endswith('/b.txt'), vim())
check('the vim in use is gone', vim(ex='qa!') == {'closed': True, 'server': 'ONE'}, vim())
check('  another one is not taken silently', 'give server: TWO' in vim(old='', new='x').get('error', ''), vim())

# いくつものファイル、動かす
put('c.sh', 'echo one\necho two\necho three\n')
put('d.sh', '. ./c.sh\n')
r = vim(server='two', edits=[{'file': 'c.sh', 'old': 'one', 'new': '1'}, {'old': 'echo three\n', 'new': 'echo 3\necho 4\n'}, {'file': 'd.sh', 'old': '. ./c.sh', 'new': 'sh c.sh'}], run='sh d.sh')
check('many files, saved and run', r.get('changed') == 3 and r.get('status') == 0 and r.get('out', '').startswith('1\ntwo\n3\n4\n') and open(work + '/c.sh').read() == 'echo 1\necho two\necho 3\necho 4\n', r)
check('  where, not what', r['text'] == '%s/c.sh: 1, 3-4\n%s/d.sh: 1' % (os.path.realpath(work), os.path.realpath(work)) or r['text'] == '%s/c.sh: 1, 3-4\n%s/d.sh: 1' % (work, work), r)
r = vim(edits=[{'old': 'sh c.sh', 'new': 'sh  c.sh'}, {'old': 'nosuch', 'new': 'x'}, {'old': 'sh', 'new': 'x'}])
check('the second one fails: nothing changes', r.get('error') == 'nothing was changed. edit 2 of 3: old is not in d.sh' and 'changed' not in r and not r['modified'] and vim()['text'] == '1\tsh c.sh', r)
r = vim(edits=[{'old': 'sh c.sh', 'new': 'sh  c.sh'}, {'old': 'sh  c', 'new': 'sh c'}], ex='nosuchcommand')
check('  each one sees the one before; what fails after them leaves them', 'Not an editor command' in r.get('error', '') and r.get('changed') == 2 and vim()['text'] == '1\tsh c.sh', r)
vim(ex='e!')
bad = "echo start; echo 'c.sh:3:6: error: bad word'; echo 'nosuch.sh:1:1: error: not a file here'; exit 3"
r = vim(run=bad)
check('a run that fails goes to the error', r.get('status') == 3 and r['errors'] == ['c.sh:3:6: bad word'] and r['file'].endswith('/c.sh') and (r['line'], r['col']) == (3, 6) and '3\techo 3' in r['text'], r)
r = vim(run='!!')
check('  again', r.get('status') == 3 and 'start' in r['out'], r)
check('  what it was', r.get('cmd') == bad and 'cmd' not in vim(run='true'), r)
put('sub/in/e.sh', 'one\ntwo\n')
r = vim(run='cd sub && cd "in"; echo "e.sh:2:1: error: deep"; exit 1')
check('  an error seen from where the command went (cd)', r.get('errors') == ['sub/in/e.sh:2:1: deep'] and r['file'].endswith('/sub/in/e.sh') and r['line'] == 2, r)
r = vim(run='seq 1 5000')
check('long output: the head and the tail', r.get('status') == 0 and len(r['out']) < 7000 and r['out'].startswith('1\n2\n') and '\n5000' in r['out'] and 'cut' in r['out'], r)
check('  the rest is in vim', vim(ex='echo join(g:aish_vim_run.out[2999:3001], " ")').get('out', '').strip() == '3000 3001 3002', vim())
t0 = time.time()
r = vim(run='echo a; sleep 1.5; echo b', wait_ms=300)
check('not done yet', r.get('running') is True and r['out'].startswith('a') and time.time() - t0 < 1.2, (time.time() - t0, r))
r = vim(wait_ms=5000)
check('  and then', 'running' not in r and r.get('status') == 0 and r['out'].startswith('a\nb'), r)
vim(run='sleep 30', wait_ms=100)
r = vim(stop=True)
check('stop', 'error' not in r and 'running' not in r and r.get('status') != 0 and time.time() - t0 < 15, r)

# ぴったりでない old: 字下げのちがい、... のあいだ
code = 'def a():\n    if x:\n        one()\n        two()\n    return 1\n\ndef b():\n    return 2\n'
put('fit.txt', code)
r = vim(file='fit.txt', ex='w', edits=[{'old': 'if x:\n    one()\n', 'new': 'if y:\n    zero()\n    one()\n'}, {'old': 'return 2', 'new': 'return 3'},
                                        {'old': 'def a():\n...\n    return 1\n', 'new': 'def c():\n...\n    return 4\n'}])
check('old with another indentation, and with a gap', r.get('changed') == 3 and 'error' not in r and r.get('note') == 'indented by +4, as in the file; ... was lines 2-5 (4)'
      and open(work + '/fit.txt').read() == 'def c():\n    if y:\n        zero()\n        one()\n        two()\n    return 4\n\ndef b():\n    return 3\n', r)
r = vim(old='def c():\n...\n    return 4\n\n', new='', ex='w')
check('  a whole function goes', r.get('note') == '... was lines 2-5 (4)' and open(work + '/fit.txt').read() == 'def b():\n    return 3\n', r)
check('  and comes back with one u', vim(keys='u')['lines'] == 9, vim())
r = vim(edits=[{'old': 'return 3', 'new': 'return 5'}, {'old': '    zero()\n...\n  nosuch()', 'new': ''}], ex='w')
check('  one that does not fit: where it might be, and nothing changes', r.get('error', '').startswith('nothing was changed. edit 2 of 2: old is not in fit.txt: nearest, line 3:\n') and 'changed' not in r and 'note' not in r and 'return 3' in vim(lines='9')['text'], r)
check('only waiting, or what ex prints: no lines', 'text' not in vim(wait_ms=100) and 'text' not in vim(ex='echo 7') and vim(ex='echo 7', lines='2')['text'] == '2\t    if y:', vim(ex='echo 7', lines='2'))
vim(ex='e!')

# 名前をつけずに起きた vim (パッケージの plugin/aish.vim)。いくつもあるうちの、あとから起きたもの
time.sleep(1.1)
start(None, '-S', os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + '/shell/vim/plugin/aish.vim')
ask = lambda x: subprocess.run(['vim', '--servername', 'VIM', '--remote-expr', x], env=env, capture_output=True, text=True).stdout.strip()
t0 = time.time()
while not ask('1') and time.time() - t0 < 5:
    time.sleep(0.1)
check('a vim without a name can be reached', ask('v:servername').endswith('VIM'), subprocess.run(['vim', '--serverlist'], env=env, capture_output=True, text=True).stdout)
check('  and tells when it was started', abs(int(ask('g:aish_vim_born') or 0) - time.time()) < 10, ask('g:aish_vim_born'))
check('  the one in use stays', vim().get('server') == 'TWO', vim())
r = vim(server='vim', ex='qa!')
check('    until it is named', r.get('closed') and 'error' not in vim(server='two'), r)

# 外で変わったファイル: 聞いて止まらない
r = vim(file='c.sh:2')
check('path:line', r['line'] == 2, r)
put('c.sh', 'echo outside\n')
r = vim()
check('changed outside: read again', r['text'] == '1\techo outside', r)
vim(old='outside', new='mine')
put('c.sh', 'echo theirs\n')
r = vim(ex='w')
check('changed on both sides: not written', 'changed outside too' in r.get('error', '') and r['text' if 'text' in r else 'same'] and open(work + '/c.sh').read() == 'echo theirs\n', r)
check('  nor run', 'changed outside too' in vim(run='cat c.sh').get('error', ''), r)
r = vim(ex='w!')
check('  mine, when told', 'error' not in r and not r['modified'] and open(work + '/c.sh').read() == 'echo mine\n', r)
vim(old='mine', new='mine 2')
put('c.sh', 'echo theirs 2\n')
vim(ex='w')
r = vim(ex='e!')
check('  theirs, when told', r['lines'] == 1 and vim(lines='1')['text'] == '1\techo theirs 2' and not r['modified'], r)

# 保存したら、うしろで確かめる (ws がワークスペース、ws/x がクレート)
log = lambda: open(work + '/log').read().splitlines() if os.path.exists(work + '/log') else []
put('ws/Cargo.toml', '[workspace]\n')
put('ws/x/Cargo.toml', '[package]\n')
put('ws/x/src/lib.rs', 'fn a() {}\nfn b() { a(1) }\n')
put('ws/x/src/m.rs', 'fn m() {}\n')
bad = diag('error', 'E0061', 'takes 0 arguments', 'unexpected argument', 'x/src/lib.rs', 2, 13, 'fn b() { a(1) }')
put('diag', json.dumps({'reason': 'compiler-artifact'}) + '\n' + bad + bad + diag('warning', 'dead_code', 'never used', None, 'x/src/m.rs', 1, 4, 'fn m() {}') + diag('error', None, 'aborting due to 1 previous error', None, None, 0, 0, ''))
r = vim(file='ws/x/src/lib.rs', ex='w')
check('saved: checked, and the error is told', r.get('check') == '1 error' and r.get('errors') == ['ws/x/src/lib.rs:2:13: error[E0061]: takes 0 arguments\n2  | fn b() { a(1) }'], r)
check('  in the crate, once', log() == [os.path.realpath(work) + '/ws/x check --message-format=json'] and 'out' not in r, (log(), r))
check('  and the cursor stays', r['line'] == 1, r)
seen = lambda: json.loads(vim(ex='echo json_encode(map(filter(prop_list(1, {"end_lnum": -1}), "has_key(v:val, \'text\')"), {_, p -> [p.lnum, p.type, p.text]}))')['out'])
check('  shown at its line', seen() == [[2, 'AishVimError', ' takes 0 arguments: unexpected argument ']], seen())
check('  and in quickfix', vim(ex='echo map(getqflist(), "v:val.lnum .. v:val.type")')['out'] == "['2E', '1W']", vim(ex='clist'))
r = vim()
check('  told once', 'check' not in r and 'errors' not in r, r)
r = vim(file='ws/x/src/m.rs', ex='w')
check('a warning of an open file', r.get('check') == '1 error' and len(r['errors']) == 2 and r['errors'][1].startswith('ws/x/src/m.rs:1:4: warning: never used'), r)
check('  is told once', len(vim(ex='w').get('errors', [])) == 1, r)
check('  with its mark, in a file opened later', seen() == [[1, 'AishVimWarning', ' never used ']], seen())
put('log', '')
put('diag', '')
put('ws/x/src/t.rs', '#[cfg(test)]\nmod t {}\n')
r = vim(edits=[{'file': 'ws/x/src/lib.rs', 'old': 'a(1)', 'new': 'a()'}, {'file': 'ws/x/src/m.rs', 'old': 'm()', 'new': 'n()'}], ex='wa')
check('two files of a crate: one check, with its tests', r.get('check') == 'ok' and 'errors' not in r and log() == [os.path.realpath(work) + '/ws/x check --message-format=json --tests'], (r, log()))
check('  the marks are gone', seen() == [], seen())
put('slow', '1')
t0 = time.time()
r = vim(ex='w', wait_ms=100)
check('a slow one', r.get('check') == 'running' and time.time() - t0 < 0.9, r)
r = vim()
check('  looking does not wait', r.get('check') == 'running' and time.time() - t0 < 1, r)
put('diag', bad)
r = vim(wait_ms=5000)
check('  and then', r.get('check') == '1 error' and 'status' not in r, r)
vim(ex='w', wait_ms=0)
r = vim(ex='w')
check('saved again while it runs: the new one', r.get('check') == '1 error' and len(r['errors']) == 1, r)
t0 = time.time()
r = vim(old='{ a()', new='{ a(2)', file='ws/x/src/lib.rs', run='cargo check; false')
check('a run that builds takes its place', 'check' not in r and r.get('status') == 1 and time.time() - t0 < 1.9, (time.time() - t0, r))
r = vim(old='{ a(2)', new='{ a(3)', run='echo hi')
check('  another does not', r.get('check') == 'running' and r['out'].startswith('hi'), r)
vim(wait_ms=5000)
put('slow', '0')
put('diag', '')
put('broken', 'error: failed to parse manifest\n\nCaused by:\n  a key is missing\n')
r = vim(file='ws/x/Cargo.toml', ex='w')
check('Cargo.toml is broken', r.get('check') == 'failed: error: failed to parse manifest\nCaused by:\n  a key is missing', r)
put('broken', '')
put('log', '')
put('c/a.c', 'int main() {\n  bad;\n}\n')
r = vim(file='c/a.c', ex='w')
check('C', r.get('check') == '1 error' and r.get('errors') == ["c/a.c:2:5: error: 'bad' undeclared\n2 |   bad;"], r)
put('c/compile_flags.txt', '-I\ninc\n\n-DX=1\n')
r = vim(old='bad;', new='good;', ex='w')
check('  with its flags', r.get('check') == 'ok' and log()[-1].endswith('/c -fsyntax-only -Wall -I inc -DX=1 %s/c/a.c' % os.path.realpath(work)), (r, log()))
open(work + '/bin/cc', 'a').write('# exec /opt/zig/zig cc "$@"\n')
vim(ex='w')
check('  cc is zig: what it can do', ' -c -o ' in log()[-1] and log()[-1].endswith('/check.o -Wall -I inc -DX=1 %s/c/a.c' % os.path.realpath(work)), log())
r = vim(old='int main', new='#include "no.h"\nint main', ex='w')
check('  a header is missing: not an error', r.get('check', '').startswith('not checked: ') and 'compile_flags.txt' in r['check'] and 'errors' not in r and seen() == [], r)
put('s.sh', 'if true; then\n')
r = vim(file='s.sh', ex='w')
check('sh', r.get('check', 'ok') != 'ok', r)
put('p.py', 'x = 1\ndef f(:\n  pass\n')
r = vim(file='p.py', ex='w')
check('python', r.get('check') == '1 error' and r['errors'][0].startswith('p.py:2:') and r['errors'][0].endswith('\n2 | def f(:'), r)
vim(ex="let g:aish_vim_check = 'echo p.py:1:2: warning: mine; echo c/a.c:1:2: warning: not open; echo p.py:3:1: error: yours; exit 1'")
r = vim(ex='w')
check('my own command', r.get('check') == '1 error' and [e.split('\n')[0] for e in r['errors']] == ['p.py:3:1: error: yours', 'p.py:1:2: warning: mine'], r)
vim(ex='let g:aish_vim_check = 0')
say_ = lambda: json.loads(vim(ex='echo json_encode(map(popup_list(), "trim(getbufline(winbufnr(v:val), 1)[0])"))')['out'])
check('  and said in the corner', say_() == ['まちがい: 1'], say_())
check('or none', 'check' not in vim(ex='w'), vim())
put('long.txt', '  ' + 'word ' * 20 + '\n')
vim(ex='let g:aish_vim_errors = [{"file": expand("%:p:h") .. "/long.txt", "line": 1, "text": "why", "warning": v:false}]')
vim(file='long.txt')
check('a long line: below it', json.loads(vim(ex='echo json_encode(map(prop_list(1), "v:val.text_align"))')['out']) == ['below'], vim(ex='echo prop_list(1)'))

# demo: 見ている人に話しながら。画面 (aiwm)、端末 (aiterm)、声 (aivoice) は、にせもの: 頼まれたことを did に、起きた順に残す。
# 端末は、vim の画面の字をそのまま見て答える (升目は 10x20、すきま 4)
did = []
SCREEN = "join(map(range(1, &lines), {_, r -> join(map(range(1, &columns), {_, c -> screenstring(r, c)}), '')}), \"\\n\")"


def door(name, answer):
    s = socket.socket(socket.AF_UNIX)
    s.bind(work + '/' + name)
    s.listen(8)

    def serve():
        while True:
            c, _ = s.accept()
            said = b''
            while b := c.recv(65536):
                said += b
            c.sendall(answer(said.decode()).encode())
            c.close()

    threading.Thread(target=serve, daemon=True).start()


# 端末の字の大きさ。変えると、同じ窓に入る桁と行に (16 で 120x36)
size = [16]


def aiwm(said):
    if said != 'see\n':
        did.append(said.strip())
    return json.dumps({'windows': [{'id': '1.1', 'pid': os.getpid(), 'rect': [100, 50, 8 + 1200 * 16 // size[0], 8 + 720 * 16 // size[0]]}, {'id': '2.1', 'pid': 1, 'rect': [0, 0, 9, 9]}]})


def aiterm(said):
    if said.split(' ')[0] in ('see', 'font'):
        if said.startswith('font'):
            size[0] = int(said.split()[1]) or 16
            did.append(said.strip())
            fcntl.ioctl(fd2, termios.TIOCSWINSZ, struct.pack('4H', 36 * 16 // size[0], 120 * 16 // size[0], 0, 0))
            os.kill(two, signal.SIGWINCH)
        return '%d %d 0 0 focused font=%d pid=%d\nvim\n' % (120 * 16 // size[0], 36 * 16 // size[0], size[0], os.getpid())
    want = said.split('\n')[1:]
    rows = subprocess.run(['vim', '--servername', 'TWO', '--remote-expr', SCREEN], capture_output=True, text=True, env=env).stdout.split('\n')
    hit = ['%d %d %d %d' % (4 + 10 * r.index(want[0]), 4 + 20 * i, 10 * len(want[0]), 20 * len(want)) for i, r in enumerate(rows) if want[0] in r]
    return '\n'.join([str(os.getpid())] + hit)


def demo(*steps, **a):
    del did[:]
    if os.path.exists(work + '/said'):
        os.remove(work + '/said')
    return say({'ev': 'tool', 'name': 'demo', 'args': {**({'steps': list(steps), 'font': 0} if steps else {}), **a}, 'pwd': work})


def said():
    return open(work + '/said').read().splitlines() if os.path.exists(work + '/said') else []


VOICE = """#!/bin/sh
[ ! -e "$HOME/mute" ] || { echo 'aivoice: no' >&2; exit 1; }
for f; do :; done
echo "$1 $2 $f" >> "$HOME/said"
[ "$1" = stop ] || sleep "$(cat "$HOME/long" 2>/dev/null || echo 0.1)"
"""
open(work + '/bin/aivoice', 'w').write(VOICE)
os.chmod(work + '/bin/aivoice', 0o755)
door('aiwm', aiwm)
door('aiterm.x', aiterm)
aiterm('font 16')
put('d.awk', 'BEGIN {\n  a = 6\n  print a\n}\n' + '#\n' * 60 + 'END {\n  print a\n}\n')
vim(file='d.awk', ex='only')
r = demo({'say': 'ここを', 'find': 'a = 6'}, {'old': 'a = 7', 'new': 'a = 8'})
check('demo: tried before it is shown', 'nothing was shown yet. step 2: old is not in' in r.get('error', '') and did == said() == [], (r, did))
check('  a place must be one', 'lines 3, 66' in demo({'find': 'print a'}).get('error', ''), demo({'find': 'print a'}))
r = demo({'say': 'ここを', 'find': 'a = 6'}, {'say': 'こう\nするよ', 'old': 'a = 6', 'new': 'a = 7'}, {'run': 'echo got it; awk -f d.awk < /dev/null'},
         {'say': 'でたよ', 'find': 'got it', 'output': True}, {'say': 'ここも', 'find': 'END {\nprint a'}, pace=5)
check('  shown', (r.get('done'), r.get('of')) == (5, 5) and 'note' not in r and r['runs'] == [{'step': 3, 'status': 0, 'out': 'got it\n7\n7'}] and open(work + '/d.awk').read().startswith('BEGIN {\n  a = 7\n'), r)
check('  with a voice', said() == ['say -w ここを', 'say -w こう するよ', 'say -w でたよ', 'say -w ここも'], said())
marks = [tuple(map(int, x.split()[1:])) for x in did if x.startswith('mark ')]
# 2 行目の 3 桁目から。わくは左右に 6 ずつ広く
check('  and frames: there, and there again', marks[:2] == [(100 + 4 + 20 - 6, 50 + 4 + 20, 62, 20)] * 2, did)
check('  gone before it is typed over', did[2] == 'mark', did)
check('  in the output, and in a line that was not in the window', len(marks) == 4 and marks[2][1] > marks[0][1] and marks[3][2:] == (62, 40) and r['line'] == 65, (did, r.get('line')))
check('  and not left on the next step, that points at nothing', did[2:4] == ['mark', 'mark'], did)
put('long', '2.6')
r = demo({'say': 'ゆっくり', 'find': 'a = 7'})
check('  the frame stays as long as the voice takes', len(set(did)) == 2 and did[0] == did[1] != 'mark' and did[-1] == 'mark', did)
put('long', '0.1')
# 録画の章: かわりの aivideo は、題を残す
open(work + '/bin/aivideo', 'w').write('#!/bin/sh\n[ ! -e "$HOME/off" ] || { echo "aivideo: not recording" >&2; exit 1; }\necho "$@" >> "$HOME/said"\n')
os.chmod(work + '/bin/aivideo', 0o755)
r = demo({'chapter': ' はじめ ', 'say': 'ここが', 'find': 'a = 7'}, {'say': 'つづき'}, {'chapter': 'おわり'})
check('  chapters of the recording, before the words', r.get('done') == 3 and 'note' not in r and said() == ['chapter はじめ', 'say -w ここが', 'say -w つづき', 'chapter おわり'], (r, said()))
put('off', '')
r = demo({'chapter': 'はじめ', 'say': 'ここが'}, {'chapter': 'おわり'})
check('  not recording: said once, and it goes on', r.get('done') == 2 and r.get('note', '') == 'no chapters: not recording' and said() == ['say -w ここが'], (r, said()))
r = demo({'say': 'しくじるよ', 'run': 'exit 3', 'fails': True}, {'run': 'exit 4'}, {'say': 'ここには来ない'})
check('  a run that fails ends it, but one that is meant to', r.get('done') == 1 and r.get('error', '').startswith('step 2: "exit 4" failed (status 4)') and said() == ['say -w しくじるよ'], (r, said()))
check('  and one that should have', 'did not fail' in demo({'run': 'true', 'fails': True}).get('error', ''), r)
# 動く絵: 本物の端末の窓で (ソースの右)。左上に戻って描きなおすので、さいごに見えているものだけが out に
put('turn', '''test -t 1 || exit 9
for i in 1 2 3 4 5 6; do printf '\\033[H\\033[33m@\\033[0m %s\\033[K\\n%s' $i "$(stty size)"; sleep 0.2; done
echo; echo done >> said; exit $1
''')
open(work + '/bin/aivoice', 'a').write('[ "$1" = stop ] || echo spoken >> "$HOME/said"\n')
wins = lambda: vim(ex="echo map(range(1, winnr('$')), {_, n -> [win_screenpos(n)[1] > 1, getbufvar(winbufnr(n), '&buftype'), winwidth(n)]})").get('out')
r = demo({'say': 'みてて', 'run': 'sh turn 0', 'live': True, 'talk': 'ほら、\nまわってる'}, {'say': 'できた', 'find': '@ 6', 'output': True})
check('  live: a real terminal, and only what it shows in the end', r.get('done') == 2 and 'note' not in r and [x['out'].split('\n')[0] for x in r['runs']] == ['@ 6'] and r['runs'][0]['out'].split('\n')[1].endswith(' 60'), r)
check('    words while it runs', said() == ['say -w みてて', 'spoken', 'say -w ほら、 まわってる', 'spoken', 'done', 'say -w できた', 'spoken'], said())
check('    to the right of the source, which stays the one in use', wins() == "[[0, '', 59], [1, 'terminal', 60]]" and vim().get('file', '').endswith('d.awk'), (wins(), vim()))
r = vim(run='sh turn 5', live=True, wait_ms=500)
check('  live, still running: what it shows now', r.get('running') is True and r['out'].startswith('@ ') and r['out'][2] in '1234', r)
r = vim(wait_ms=5000)
check('    and in the end', r.get('status') == 5 and r['out'].startswith('@ 6\n') and 'running' not in r, r)
check('    only one such window', wins() == "[[0, '', 59], [1, 'terminal', 60]]", wins())
r = vim(run='sh turn 0', live=True, wait_ms=300)
r = vim(stop=True, wait_ms=3000)
check('    stopped', 'error' not in r and 'running' not in r and r.get('status') not in (None, 0), r)
r = vim(run='echo plain; test -t 1')
check('  the next one, not live, below as ever', r.get('status') == 1 and r['out'] == 'plain' and wins() == "[[0, '', 120], [0, 'nofile', 120]]", (r, wins()))
r = demo({'run': 'exit 3', 'live': True, 'talk': 'いわない'})
check('  no words about what failed at once', 'failed (status 3)' in r.get('error', '') and said() == [], (r, said()))
r = demo({'run': 'echo out; exit 3', 'live': True, 'talk': 'おちた', 'fails': True})
check('    but if it was meant to', r.get('done') == 1 and r['runs'][0]['out'] == 'out' and said() == ['say -w おちた', 'spoken'], (r, said()))
check('  words with nothing that runs', 'step 1: live, talk and fails go with run' in demo({'talk': 'x'}).get('error', '') and 'go with run' in demo({'say': 'x', 'live': True}).get('error', ''), r)
vim(ex='only')
open(work + '/bin/aivoice', 'w').write(VOICE)
put('long', '30')
r = demo({'say': 'ながい', 'find': 'a = 7'}, {'old': 'a = 7', 'new': 'a = 9'}, wait_ms=400)
check('  longer than a call may take', r == {'running': True, 'step': 1, 'of': 2}, r)
check('  the vim is not for others then', 'a demo is on in vim (step 1 of 2)' in vim(keys='dd').get('error', '') and 'is on' in demo({'say': 'x'}).get('error', ''), vim())
t0 = time.time()
r = demo(stop=True)
check('  stopped', r.get('error') == 'step 1: stopped, as asked' and r.get('done') == 0 and time.time() - t0 < 5 and said()[-1].startswith('stop'), (r, said()))
check('  nothing to stop, nothing to wait for', 'no demo' in demo(stop=True).get('error', '') and 'give steps' in demo().get('error', ''), r)
# 書かれた質問には、カードに出して、ステップのあいだでこたえて、つづきへ (カードも、起きた順に said に)
open(work + '/bin/ainotify', 'w').write('#!/bin/sh\necho "card $*" | sed "s/asked-[0-9]*-[0-9]*/ID/" >> "$HOME/said"\n')
os.chmod(work + '/bin/ainotify', 0o755)


def more(**a):
    return say({'ev': 'tool', 'name': 'demo', 'args': a, 'pwd': work})


put('long', '1')
vim(ex='60')
Q, SENT = {'asked': 'なんで\n7なの?', 'by': 'syui.ai', 'say': '6に、1をたしたからだよ'}, 'card send --live --keep --id ID --by syui.ai -- なんで'
r = demo({'say': 'いち'}, {'say': 'に', 'ex': 'let g:line = line(".")'}, wait_ms=300)
t0 = time.time()
r = more(**Q, find='a = 7')
check('  asked while it goes on: at once on a card', r == {'running': True, 'step': 1, 'of': 2, 'asks': 1} and time.time() - t0 < 0.5 and SENT in said(), (r, said()))
r = more()
check('    answered between two steps', r.get('done') == 2 and r.get('answered') == 1 and 'note' not in r and [x for x in said() if x != '7なの?'] == ['say -w いち', SENT, 'say -w ' + Q['say'], 'card clear ID', 'say -w に'], (r, said()))
check('    pointing at it, and the cursor goes back', [x[:5] for x in did][:3] == ['mark', 'mark ', 'mark'] and vim(ex='echo g:line').get('out') == '60', did)
put('long', '0.1')
r = demo({'say': 'みせるね'}, **Q)
check('  asked with the steps: answered first', r.get('done') == 1 and r.get('answered') == 1 and [x for x in said() if 'say' in x] == ['say -w ' + Q['say'], 'say -w みせるね'], (r, said()))
r = demo(**Q)
check('  asked with no demo on: now', r == {'answered': 1} and said()[-1] == 'card clear ID' and did[0] == 'mark', (r, said(), did))
check('  asked, and no answer', 'go together' in demo(asked='なんで?').get('error', '') and 'go together' in demo(say='x').get('error', '') and said() == [], said())
put('long', '30')
r = demo(**Q, wait_ms=200)
check('  the vim is free while it only answers', r == {'running': True, 'step': 1, 'of': 0} and 'error' not in vim() and 'still answering' in more(steps=[{'say': 'x'}]).get('error', ''), r)
more(asked='つぎ', say='あと')
r = more(stop=True)
check('  stopped: what was not answered', r.get('note') == 'not answered: つぎ' and 'answered' not in r and said().count('card clear ID') == 2, (r, said()))
put('long', '0')
os.remove(work + '/bin/ainotify')
r = demo(**Q)
check('  no cards: still answered', r.get('answered') == 1 and 'no card: ainotify' in r.get('note', ''), r)
r = demo({'say': 'おおきく', 'find': 'a = 7'}, {'ex': 'let g:wide = &columns'}, font=None)
was = vim(ex='echo g:wide &columns').get('out')
check('  letters as large as 96 columns allow, and back', [x for x in did if x.startswith('font')] == ['font 20', 'font 16'] and was == '96 120' and 'note' not in r, (r, did, was))
check('    the frame is where it is then', did[0] == 'font 20' and did[1].startswith('mark ') and did[-2:] == ['mark', 'font 16'], did)
r = demo({'run': 'exit 1'}, font=32)
check('  as large as asked, and back when it fails', [x for x in did if x.startswith('font')] == ['font 32', 'font 16'] and 'failed' in r.get('error', ''), (r, did))
check('  not a size', 'font: 8 to 96' in demo({'say': 'x'}, font=200).get('error', '') and did == said() == [], did)
# 入れてある台本を、はじめから終わりまで (打つのは一度に。動く絵の、1 枚ごとに待つ時間も短く)
os.remove(work + '/off')
os.remove(work + '/bin/cc')
if shutil.which('rustc', path=env['PATH']):
    open(work + '/bin/rustc', 'w').write("""#!/bin/sh
mkdir -p "$HOME/fast" && sed 's/from_millis([0-9]*)/from_millis(1)/' "$2" > "$HOME/fast/$2" && exec %s "$1" "$HOME/fast/$2"
""" % shutil.which('rustc', path=env['PATH']))
    os.chmod(work + '/bin/rustc', 0o755)
for f in sorted(glob.glob(os.path.join(os.path.dirname(os.path.abspath(__file__)), '../shell/vim/demo/*.json'))):
    name, j = os.path.basename(f)[:-5], json.load(open(f))
    steps, lost = j['steps'], [c for c in j.get('needs', {}) if not shutil.which(c, path=env['PATH'])]
    if lost:
        check('script %s: says what it needs' % name, lost[0] + ' (ap -S ' in demo(script=f).get('error', ''), lost)
        continue
    r = demo(script=f, pace=0, font=0)
    while r.get('running'):
        r = say({'ev': 'tool', 'name': 'demo', 'args': {}, 'pwd': work})
    check('script %s: all of it, with every place framed' % name, r.get('done') == r.get('of') == len(steps) and 'note' not in r and r.get('dir') == work + '/demo/' + name, r)
    check('  every word of it', len(said()) == sum(k in x for x in steps for k in ('chapter', 'say', 'talk')), said())
    print('  %s: %s' % (name, [x['out'].split('\n')[0] for x in r.get('runs', []) if x['out']]))
    made = sorted(os.listdir(work + '/demo/' + name))
    r = demo(script=f, pace=0, font=0, wait_ms=0)
    demo(stop=True)
    check('  once more: in a new place', os.path.isdir(work + '/demo/' + name + '-2') and made == sorted(os.listdir(work + '/demo/' + name)) != [], (made, os.listdir(work + '/demo')))
vim(file='d.awk', ex='only | cd ' + work)
put('mute', '')
r = demo({'say': 'こえが', 'find': 'a = 7'}, {'say': 'ない'})
check('  no voice: the words', r.get('done') == 2 and 'no voice: aivoice: no' in r.get('note', '') and [x for x in did if x.startswith('say')] == ['say こえが', 'say ない'], (r, did))
os.remove(work + '/mute')
os.remove(work + '/aiwm')
r = demo({'say': 'がめんが', 'find': 'a = 7'}, {'old': 'a = 7', 'new': 'a = 5'})
check('  no screen: only the voice', r.get('done') == 2 and 'no frames' in r.get('note', '') and said() == ['say -w がめんが'], r)

vim(ex='qa!')
for q in (one, two):
    try:
        os.waitpid(q, 0)
    except ChildProcessError:
        pass
p.stdin.close()
shutil.rmtree(work, ignore_errors=True)
print('aish-vim: %d ok, %d failed' % (count - len(fails), len(fails)))
sys.exit(bool(fails))
