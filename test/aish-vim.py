#!/usr/bin/env python3
# aish-vim のテスト: python3 test/aish-vim.py PLUGINS (vim は PATH の、+socketserver のもの。なければとばす)
#   端末 (pty) の中の vim を、プラグインの JSON だけで使う: 見る、置きかえる、打って見せる、ex、キー、しくじり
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
        os.execvpe('vim', ['vim', '-u', 'NONE', '-N', '--servername', name, *files], env)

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
    return say({'ev': 'tool', 'name': 'vim', 'args': a, 'pwd': work})


say({'ev': 'hello', 'version': 2})
check('no vim yet', 'start one' in vim().get('error', ''), vim())
one, fd = start('ONE', 'a.awk')
for _ in range(50):
    r = vim()
    if 'error' not in r:
        break
    time.sleep(0.1)
check('look', r.get('server') == 'ONE' and r['mode'] == 'n' and r['lines'] == 1 and r['file'].endswith('/a.awk'), r)

src = 'BEGIN {\n\tprintf "it\'s %d\\n", 6 * 7 # \\ < > 月\n}\n'
r = vim(old='', new=src)
check('write into an empty buffer', r.get('text') == '1\tBEGIN {\n2\t\tprintf "it\'s %d\\n", 6 * 7 # \\ < > 月\n3\t}' and r['modified'], r)
check('old must be there', vim(old='nosuch', new='x').get('error') == 'old is not in the buffer', r)
check('old must be one', 'more than once' in vim(old='n', new='m').get('error', ''), r)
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
check('two at once: one waits for the other', r.get('changed') == 1 and 'y' * 40 in r['text'] and '"changed":1' in got[0], (r, got))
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
check('the hit-enter prompt is seen', r.get('mode', '').startswith('r'), r)
time.sleep(0.2)
n = drawn[0]
vim()
time.sleep(0.2)
check('looking does not draw over what it printed', drawn[0] == n, drawn[0] - n)
r = vim(keys='<CR>')
check('and left', r.get('mode') == 'n', r)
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
check('two vims', r.get('server') == 'TWO' and 'give server' in vim().get('error', ''), (r, vim()))
for n in ('one', 'two'):
    vim(server=n, ex='qa!')
for q in (one, two):
    try:
        os.waitpid(q, 0)
    except ChildProcessError:
        pass
p.stdin.close()
shutil.rmtree(work, ignore_errors=True)
print('aish-vim: %d ok, %d failed' % (count - len(fails), len(fails)))
sys.exit(bool(fails))
