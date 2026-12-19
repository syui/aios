#!/usr/bin/env python3
"""よその aios の aish --mcp に ssh でつなぐ: bin/aish-ssh.py HOST... (bin/aish-mcp.sh が呼ぶ)。

1 行に 1 つの JSON-RPC をそのまま通す。切れたら、待っていた呼びだしにそう答えて、次の呼びだしでつなぎなおす (やりなおしは
しない: 終わっていたかもしれない)。つながらないあいだも、道具の一覧は覚えから出す (~/.cache/ai.syui.os/sh)。
HOST がいくつもあれば、前から順に、答えたものに。前とちがうマシンになったら、つぎの呼びだしは動かさずに、そう言う。"""
import json, os, select, subprocess, sys, time

HOSTS = sys.argv[1:]
SSH = ['ssh', '-T', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-o', 'ServerAliveInterval=5',
       '-o', 'ServerAliveCountMax=3']
MEMO = os.path.expanduser('~/.cache/ai.syui.os/sh/mcp-%s.json' % '_'.join(HOSTS).replace('/', '_'))
MINE = 'aish-ssh'


class Lines:
    """fd から行を。read() は、いま読めるぶんの行 (終わりなら None)"""
    def __init__(self, fd):
        self.fd, self.rest = fd, b''

    def read(self):
        d = os.read(self.fd, 1 << 16)
        if not d:
            return None
        *lines, self.rest = (self.rest + d).split(b'\n')
        return lines


class Proxy:
    def __init__(self):
        self.child = None
        self.out = None
        self.params = {}   # クライアントの initialize の params (つなぎなおすときに)
        self.wait = {}     # 待っている呼びだし: id → method
        self.lost = False  # 切れたことを、まだ言っていない
        self.host = None   # いまつないでいるマシン
        self.told = HOSTS[0]   # クライアントが、そこだと思っているマシン
        try:
            self.memo = json.load(open(MEMO))
        except (OSError, ValueError):
            self.memo = {}

    def say(self, m):
        sys.stdout.write(json.dumps(m, ensure_ascii=False) + '\n')
        sys.stdout.flush()

    def send(self, m):
        self.child.stdin.write(json.dumps(m, ensure_ascii=False).encode() + b'\n')
        self.child.stdin.flush()

    def keep(self, key, v):
        if self.memo.get(key) == v:
            return
        self.memo[key] = v
        os.makedirs(os.path.dirname(MEMO), exist_ok=True)
        with open(MEMO + '.new', 'w') as f:
            json.dump(self.memo, f, ensure_ascii=False)
        os.replace(MEMO + '.new', MEMO)

    def connect(self):
        """答えたマシンに (いたところが先)。答えは、しくじったわけ (つながったら None)"""
        why = []
        for self.host in sorted(HOSTS, key=lambda h: h != self.told):
            w = self.open()
            if w is None:
                return None
            why.append('%s: %s' % (self.host, w))
        return ', '.join(why)

    def open(self):
        """self.host につないで initialize まで"""
        self.child = subprocess.Popen(SSH + [self.host, 'aish', '--mcp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.out = Lines(self.child.stdout.fileno())
        try:
            self.send({'jsonrpc': '2.0', 'id': MINE, 'method': 'initialize', 'params': self.params})
            end = time.time() + 15
            while select.select([self.out.fd], [], [], max(0, end - time.time()))[0]:
                lines = self.out.read()
                if lines is None:
                    break
                for m in map(json.loads, filter(None, lines)):
                    if m.get('id') == MINE:
                        self.keep('init', m['result'])
                        self.send({'jsonrpc': '2.0', 'method': 'notifications/initialized'})
                        return None
        except (OSError, ValueError, KeyError):
            pass
        self.child.kill()
        why = self.child.stderr.read().decode(errors='replace').strip().split('\n')[-1]
        self.child.wait()
        self.child = None
        return why or 'no answer'

    def fail(self, i, method, text):
        if method == 'tools/call':
            r = {'content': [{'type': 'text', 'text': json.dumps({'error': text})}], 'isError': True}
            self.say({'jsonrpc': '2.0', 'id': i, 'result': r})
        else:
            self.say({'jsonrpc': '2.0', 'id': i, 'error': {'code': -32000, 'message': text}})

    def cut(self):
        """切れた"""
        self.child.kill()
        self.child.wait()
        self.child = None
        self.lost = True
        for i, method in self.wait.items():
            self.fail(i, method, 'the connection broke while this was running: it may or may not have finished. The next call '
                      'connects again, with a new aish (outside any room, in the home directory)')
        self.lost = self.lost and not self.wait
        self.wait = {}

    def ask(self, m):
        """クライアントから 1 つ"""
        i, method = m.get('id'), m.get('method')
        if method == 'initialize':
            self.params = m.get('params', {})
            why = self.child is None and self.connect()
            if why and 'init' not in self.memo:
                sys.exit('aish-ssh.py: ' + why)
            return self.say({'jsonrpc': '2.0', 'id': i, 'result': self.memo['init']})
        if method == 'notifications/initialized' or (i is None and self.child is None):
            return
        if self.child is None:
            why = self.connect()
            if why and method == 'tools/list' and 'tools' in self.memo:
                return self.say({'jsonrpc': '2.0', 'id': i, 'result': self.memo['tools']})
            if why:
                return self.fail(i, method, 'cannot connect: %s' % why)
            self.say({'jsonrpc': '2.0', 'method': 'notifications/tools/list_changed'})
        if method == 'tools/call' and (self.lost or self.host != self.told):
            moved = self.host != self.told and '%s does not answer, so this is %s now' % (self.told, self.host)
            self.lost, self.told = False, self.host
            return self.fail(i, method, 'not run: %s, with a new aish (outside any room, in the home directory). Go where you '
                             'want to be, then call again' % (moved or 'the connection had broken since the last call'))
        if i is not None:
            self.wait[i] = method
        try:
            self.send(m)
        except OSError:
            self.cut()

    def answer(self, line):
        m = json.loads(line)
        if 'method' not in m and self.wait.pop(m.get('id'), None) == 'tools/list' and 'result' in m:
            self.keep('tools', m['result'])
        self.say(m)

    def run(self):
        me = Lines(0)
        while True:
            fds = [0] + ([self.out.fd] if self.child else [])
            ready = select.select(fds, [], [])[0]
            if self.child and self.out.fd in ready:
                lines = self.out.read()
                for l in filter(None, lines or []):
                    self.answer(l)
                if lines is None:
                    self.cut()
            elif 0 in ready:
                lines = me.read()
                if lines is None:
                    break
                for l in filter(None, lines):
                    self.ask(json.loads(l))
        if self.child:
            self.child.stdin.close()
            try:
                self.child.wait(5)
            except subprocess.TimeoutExpired:
                self.child.kill()


Proxy().run()
