#!/usr/bin/env python3
# aish-vim のテスト: python3 test/aish-vim.py PLUGINS (vim は PATH の、+socketserver のもの。なければとばす)
#   端末 (pty) の中の vim を、プラグインの JSON だけで使う: 見る、置きかえる、打って見せる、ex、キー、しくじり、
#   動かして結果とエラーを見る、外で変わったファイル
import json, os, pty, shutil, subprocess, sys, tempfile, threading, time

plug = os.path.join(sys.argv[1], 'aish-vim')
if not shutil.which('vim') or '+socketserver' not in subprocess.run(['vim', '--version'], capture_output=True, text=True).stdout:
    print('aish-vim: skipped (no vim with +socketserver)')
    sys.exit(0)
work = tempfile.mkdtemp(dir='/tmp')
env = dict(os.environ, HOME=work, XDG_RUNTIME_DIR=work, TERM='xterm', LC_ALL='C.UTF-8')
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


say({'ev': 'hello', 'version': 2})
check('no vim yet', 'give file' in vim().get('error', ''), vim())
r = vim(file='a.awk')
check('  and no window where it could start', 'no window for one' in r.get('error', ''), r)
one, fd = start('ONE', 'a.awk')
for _ in range(50):
    r = vim()
    if 'error' not in r:
        break
    time.sleep(0.1)
check('look', 'server' not in r and r['mode'] == 'n' and r['lines'] == 1 and r['file'].endswith('/a.awk'), r)

src = 'BEGIN {\n\tprintf "it\'s %d\\n", 6 * 7 # \\ < > 月\n}\n'
r = vim(old='', new=src)
check('write into an empty buffer', r.get('text') == '1\tBEGIN {\n2\t\tprintf "it\'s %d\\n", 6 * 7 # \\ < > 月\n3\t}' and r['modified'], r)
check('old must be there', vim(old='nosuch', new='x').get('error') == 'old is not in a.awk', r)
check('old must be one', 'more than once: lines 2, 2' in vim(old='n', new='m').get('error', ''), r)
check('the nearest line, when only the spaces differ', 'Nearest, line 2: ' in vim(old='  printf "it\'s %d\\n", 6*7 # \\ < > 月', new='m').get('error', ''), vim(old='  printf "it\'s %d\\n", 6*7 # \\ < > 月', new='m'))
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
check('the second one fails', r.get('error', '').startswith('edit 2 of 3: old is not in d.sh') and r.get('changed') == 1 and r['modified'], r)
vim(keys='u')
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
check('stop', 'running' not in r and r.get('status') != 0 and time.time() - t0 < 15, r)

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
