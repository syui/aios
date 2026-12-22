#!/usr/bin/env python3
# bin/aish-ssh.py のテスト: python3 test/aish-ssh.py (どこでも。ssh と、つなぐ先の aish は、にせもの)
#   切れたあとに前の部屋とディレクトリに戻ること、戻れないときと、消えた変数を使いそうなときは動かさないこと、
#   はじめに落ちていたマシンが、使うまでに起きたら、そちらで動かすこと
import json, os, shutil, subprocess, sys, tempfile, time

work = tempfile.mkdtemp()
root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
fails, count = [], 0


def check(name, ok, detail=''):
    global count
    count += 1
    if not ok:
        fails.append(name)
        print('FAIL', name, str(detail)[:500])


# にせの ssh ... HOST aish --mcp: $work/down にある HOST には、つながらない。$work/gone にあるところには cd できない
os.mkdir(work + '/bin')
open(work + '/bin/ssh', 'w').write('#!' + sys.executable + r'''
import json, os, sys
work, host = os.environ['HOME'], sys.argv[-3]
has = lambda f, x: os.path.exists(work + '/' + f) and x in open(work + '/' + f).read().split()
if has('down', host):
    sys.exit('ssh: connect to host %s: No route to host' % host)
room, pwd, last = 'outside', '/home/ai', ''
for l in sys.stdin:
    m = json.loads(l)
    if 'id' not in m:
        continue
    r, a = {}, m.get('params', {}).get('arguments', {})
    if m['method'] == 'tools/list':
        r = {'tools': [{'name': 'run'}]}
    elif m['method'] == 'tools/call':
        open(work + '/log', 'a').write('%s %s %s %s\n' % (host, room, pwd, json.dumps(a)))
        o, err = {'status': 0}, False
        if a.get('cmd') == 'die':
            sys.exit(0)
        if m['params']['name'] == 'room':
            err, o = has('gone', a['name']), {}
            room, pwd = a['name'], '/root'
        elif a['cmd'].startswith('cd '):
            o['status'] = 1 if has('gone', a['cmd'][3:]) else 0
            pwd = pwd if o['status'] else a['cmd'][3:]
        # aish と同じに: pwd は、前の答えとちがうときだけ
        if pwd != last:
            o['pwd'] = last = pwd
        if room != 'outside':
            o['room'] = room
        r = {'content': [{'type': 'text', 'text': 'hello\n' + json.dumps(o)}], 'isError': err}
    print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': r}), flush=True)
    if a.get('cmd') == 'bye':
        sys.exit(0)
''')
os.chmod(work + '/bin/ssh', 0o755)
env = dict(os.environ, HOME=work, PATH=work + '/bin:' + os.environ['PATH'])


class Client:
    def __init__(self, *hosts):
        self.p = subprocess.Popen([sys.executable, root + '/bin/aish-ssh.py', *hosts], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
        self.n = 0
        self.got = {}   # 先に来た、ほかの答え
        self.ask('initialize', {})

    def send(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': self.n, 'method': method, 'params': params}) + '\n')
        self.p.stdin.flush()
        return self.n

    def get(self, i):
        while i not in self.got:
            m = json.loads(self.p.stdout.readline())
            self.got[m.get('id')] = m
        return self.got.pop(i)

    def ask(self, method, params):
        return self.get(self.send(method, params))

    def tool(self, name, /, **a):
        r = self.ask('tools/call', {'name': name, 'arguments': a})['result']
        # 切れたことが伝わるまで (伝わる前なら、動いているあいだに切れたことになる)
        if a.get('cmd') == 'bye':
            time.sleep(0.3)
        return '\n'.join(c['text'] for c in r['content'])


def put(f, text):
    open(work + '/' + f, 'w').write(text)


def log():
    t = open(work + '/log').read().splitlines()
    put('log', '')
    return t


c = Client('one')
check('run', c.tool('run', cmd='true') == 'hello\n{"status": 0, "pwd": "/home/ai"}')
log()
c.tool('run', cmd='bye')
t = c.tool('run', cmd='next')
check('outside a room: runs again where it was', 'hello' in t and '"note"' in t and 'in /home/ai. Variables' in t
      and log()[1:] == ['one outside /home/ai {"cmd": "cd /home/ai"}', 'one outside /home/ai {"cmd": "next"}'], t)
check('  said once', 'note' not in c.tool('run', cmd='next'))
c.tool('room', name='ai')
c.tool('run', cmd='cd /root/x')
c.tool('run', cmd='bye')
log()
t = c.tool('run', cmd='next')
check('in the room and the directory', 'hello' in t and 'again in the room ai in /root/x' in t
      and log() == ['one outside /home/ai {"name": "ai"}', 'one ai /root {"cmd": "cd /root/x"}', 'one ai /root/x {"cmd": "next"}'], t)
c.tool('run', cmd='bye')
log()
t = c.tool('run', cmd='rm -r "$d"/x')
check('what uses a variable does not run', 'not run' in t and '$ in it' in t and len(log()) == 2, t)
check('  until asked again', 'hello' in c.tool('run', cmd='rm -r "$d"/x') and log()[-1] == 'one ai /root/x {"cmd": "rm -r \\"$d\\"/x"}')
t = c.tool('run', cmd='die')
check('broken while it runs: not again', 'may or may not have finished' in t and len(log()) == 1, t)
t = c.tool('run', cmd='next')
check('  and the next one is back there', t.startswith('hello') and 'note' not in t and log()[-1] == 'one ai /root/x {"cmd": "next"}', t)
c.tool('run', cmd='bye')
put('gone', '/root/x')
log()
t = c.tool('run', cmd='next')
check('the directory is gone: not run', 'not run' in t and 'cannot go back to /root/x' in t and not any('next' in l for l in log()), t)
check('  and then, where it is', 'hello' in c.tool('run', cmd='next') and log()[-1].startswith('one ai /root '))
c.tool('run', cmd='bye')
put('gone', 'ai')
t = c.tool('run', cmd='next')
check('the room is gone: not run', 'not run' in t and 'the room ai' in t, t)
put('gone', '')
c.ask('tools/list', {})
c.tool('run', cmd='bye')
put('down', 'one')
check('nobody there', 'cannot connect: one: ssh: connect to host one' in c.tool('run', cmd='next'))
check('  the list of tools, from memory', c.ask('tools/list', {}).get('result') == {'tools': [{'name': 'run'}]})
put('down', '')
# 一覧を頼んだすぐあとの呼びだし: どちらの答えも届く
c.tool('run', cmd='true')
c.tool('run', cmd='bye')
a, b = c.send('tools/list', {}), c.send('tools/call', {'name': 'run', 'arguments': {'cmd': 'true'}})
check('two at once', 'tools' in c.get(a)['result'] and 'content' in c.get(b)['result'])

c = Client('one', 'two')
c.tool('room', name='ai')
c.tool('run', cmd='bye')
put('down', 'one')
log()
t = c.tool('run', cmd='next')
check('another machine: not run', 'not run: one does not answer, so this is two now' in t and log() == [], t)
t = c.tool('run', cmd='next')
check('  then from its home', t == 'hello\n{"status": 0, "pwd": "/home/ai"}' and log() == ['two outside /home/ai {"cmd": "next"}'], t)
c.p.stdin.close()

# はじめのマシンが、つなぐときは落ちていて、使うまでに起きた
c = Client('one', 'two')
put('down', '')
log()
t = c.tool('run', cmd='next')
check('it woke up before the first call: runs there', t == 'hello\n{"status": 0, "pwd": "/home/ai"}' and log() == ['one outside /home/ai {"cmd": "next"}'], t)
c.tool('run', cmd='bye')
log()
t = c.tool('run', cmd='next')
check('  and comes back there', 'hello' in t and log()[-1] == 'one outside /home/ai {"cmd": "next"}', t)
c.p.stdin.close()
put('down', 'one')
c = Client('one', 'two')
put('down', '')
a, b = c.send('tools/list', {}), c.send('tools/call', {'name': 'run', 'arguments': {'cmd': 'true'}})
check('  what was waiting is answered too', 'tools' in c.get(a)['result'] and 'hello' in c.get(b)['result']['content'][0]['text'])
c.p.stdin.close()
put('down', 'one')
c = Client('one', 'two')
log()
t = c.tool('run', cmd='next')
check('still down at the first call: not run', 'not run: one does not answer, so this is two now' in t and log() == [], t)
put('down', '')
t = c.tool('run', cmd='next')
check('  and does not move in the middle of the work', 'hello' in t and log() == ['two outside /home/ai {"cmd": "next"}'], t)
c.p.stdin.close()
shutil.rmtree(work, ignore_errors=True)
print('aish-ssh: %d ok, %d failed' % (count - len(fails), len(fails)))
sys.exit(bool(fails))
