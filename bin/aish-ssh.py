#!/usr/bin/env python3
"""よその aios の aish --mcp に ssh でつなぐ: bin/aish-ssh.py HOST... (bin/aish-mcp.sh が呼ぶ)。

1 行に 1 つの JSON-RPC をそのまま通す。切れたら、待っていた呼びだしにそう答えて (やりなおしはしない: 終わっていたかもしれない)、
次の呼びだしでつなぎなおし、前にいた部屋とディレクトリに戻ってから動かす。戻れないか、消えた変数を使いそうなら、動かさずに
そう言う。つながらないあいだも、道具の一覧は覚えから出す (~/.cache/ai.syui.os/sh)。
HOST がいくつもあれば、前から順に、答えたものに。はじめのが答えなかったら、はじめて使うときに、もう 1 度だけためす。
前とちがうマシンになったら、つぎの呼びだしは動かさずに、そう言う。
環境変数 AISH_TOOLS (空白で区切った名前) があれば、そのツールだけを見せて、ほかは断る。"""
import json, os, re, select, shlex, subprocess, sys, time

HOSTS = sys.argv[1:]
SSH = ['ssh', '-T', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-o', 'ServerAliveInterval=5',
       '-o', 'ServerAliveCountMax=3']
MEMO = os.path.expanduser('~/.cache/ai.syui.os/sh/mcp-%s.json' % '_'.join(HOSTS).replace('/', '_'))
MINE = 'aish-ssh'
ONLY = os.environ.get('AISH_TOOLS', '').split()


def shown(tools):
    """tools/list の答えを、ONLY のものだけに"""
    return {**tools, 'tools': [t for t in tools.get('tools', []) if t.get('name') in ONLY]} if ONLY else tools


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
        self.wait = {}     # 待っている呼びだし: id → そのまま
        self.lost = False  # 切れたことを、まだ言っていない
        self.room = ''     # いまいる部屋 (外なら '')
        self.pwd = ''      # いまのディレクトリ (まだ言われていなければ '')
        self.note = {}     # この呼びだしの答えに添えること: id → 文
        self.fresh = False  # つなぎなおしてから、まだ前の場所に戻っていない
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

    def again(self):
        """クライアントがいると思っているマシンが、いまは答えるなら、そちらに移る。移ったか。
        ほかのマシンでは、まだ何も動かしていないので、待っているもの (一覧など) は送りなおせる"""
        old = self.host, self.child, self.out
        self.host = self.told
        if self.open() is not None:
            self.host, self.child, self.out = old
            return False
        old[1].kill()
        old[1].wait()
        for m in self.wait.values():
            self.send(m)
        self.say({'jsonrpc': '2.0', 'method': 'notifications/tools/list_changed'})
        return True

    def call(self, method, params, sec):
        """自分から 1 つ聞いて、その答え (result)。来なければ None"""
        self.send({'jsonrpc': '2.0', 'id': MINE, 'method': method, 'params': params})
        end = time.time() + sec
        while select.select([self.out.fd], [], [], max(0, end - time.time()))[0]:
            lines = self.out.read()
            if lines is None:
                break
            # ほかの答えは、クライアントのもの (待っているあいだに来たもの)
            mine = None
            for m in map(json.loads, filter(None, lines)):
                if m.get('id') == MINE:
                    mine = m.get('result') or {}
                else:
                    self.answer(m)
            if mine is not None:
                return mine
        return None

    def back(self):
        """新しい aish で、前にいた部屋とディレクトリに戻る。戻れなかったわけ (戻れたら None)"""
        room, pwd = self.room, self.pwd
        self.room, self.pwd = '', ''
        for name, args, why in [('room', {'name': room}, 'the room %s' % room)] * bool(room) + [('run', {'cmd': 'cd ' + shlex.quote(pwd)}, pwd)] * bool(pwd):
            r = self.call('tools/call', {'name': name, 'arguments': args}, 40)
            if r is None or r.get('isError') or self.here(r).get('status', 0) != 0:
                return 'cannot go back to ' + why
        return None

    def here(self, result):
        """答えの終わりの行 {"pwd": ..., "room": ...} から、いまの場所を覚える。その行を返す"""
        try:
            o = json.loads(result['content'][0]['text'].rstrip('\n').split('\n')[-1])
        except (KeyError, IndexError, TypeError, ValueError):
            return {}
        if not isinstance(o, dict):
            return {}
        if isinstance(o.get('room'), str):
            self.room = '' if o['room'] == 'outside' else o['room']
        if isinstance(o.get('pwd'), str):
            self.pwd = o['pwd']
        return o

    def open(self):
        """self.host につないで initialize まで"""
        self.child = subprocess.Popen(SSH + [self.host, 'aish', '--mcp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.out = Lines(self.child.stdout.fileno())
        try:
            r = self.call('initialize', self.params, 15)
            if r is not None:
                self.keep('init', r)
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
        self.lost = self.fresh = True
        for i, m in self.wait.items():
            self.fail(i, m['method'], 'the connection broke while this was running: it may or may not have finished. The next call '
                      'connects again and goes back to where you were, but variables and jobs are gone')
        self.lost = self.lost and not self.wait
        self.wait = {}
        self.note = {}

    def ask(self, m):
        """クライアントから 1 つ"""
        i, method = m.get('id'), m.get('method')
        if method == 'initialize':
            self.params = m.get('params', {})
            why = self.child is None and self.connect()
            if why and 'init' not in self.memo:
                sys.exit('aish-ssh.py: ' + why)
            # 見せないツールの使いかたは、言わない
            return self.say({'jsonrpc': '2.0', 'id': i, 'result': {k: v for k, v in self.memo['init'].items() if not ONLY or k != 'instructions'}})
        if method == 'notifications/initialized' or (i is None and self.child is None):
            return
        if method == 'tools/call' and ONLY and m.get('params', {}).get('name') not in ONLY:
            return self.fail(i, method, 'not allowed here: only %s' % ' '.join(ONLY))
        now = self.child is None
        if now:
            why = self.connect()
            if why and method == 'tools/list' and 'tools' in self.memo:
                return self.say({'jsonrpc': '2.0', 'id': i, 'result': shown(self.memo['tools'])})
            if why:
                return self.fail(i, method, 'cannot connect: %s' % why)
            self.say({'jsonrpc': '2.0', 'method': 'notifications/tools/list_changed'})
        if method == 'tools/call' and self.host != self.told and (now or not self.again()):
            moved, self.told, self.lost, self.room, self.pwd = self.told, self.host, False, '', ''
            return self.fail(i, method, 'not run: %s does not answer, so this is %s now, with a new aish (outside any room, in '
                             'the home directory). Go where you want to be, then call again' % (moved, self.host))
        if method == 'tools/call' and self.fresh:
            self.fresh = False
            lost, self.lost = self.lost, False
            place = ' in the room %s' % self.room * bool(self.room) + ' in %s' % self.pwd * bool(self.pwd)
            try:
                why = self.back()
            except OSError:
                self.cut()
                return self.fail(i, method, 'not run: the connection broke again')
            if why:
                return self.fail(i, method, 'not run: the connection had broken since the last call, and the new aish %s. Go '
                                 'where you want to be, then call again' % why)
            if lost and place:
                new = 'the connection had broken since the last call: this is a new aish, again%s. Variables and jobs are gone' % place
                # 消えた変数を使うもの (rm -r "$d"/x) は、そのまま動かさない
                if re.search(r'\$[A-Za-z_{]', json.dumps(m.get('params', {}).get('arguments', {}))):
                    return self.fail(i, method, 'not run, because it has a $ in it: %s. Call again if it does not need them' % new)
                self.note[i] = new
        if i is not None:
            self.wait[i] = m
        try:
            self.send(m)
        except OSError:
            self.cut()

    def answer(self, m):
        was = None if 'method' in m else self.wait.pop(m.get('id'), {}).get('method')
        if was == 'tools/list' and 'result' in m:
            self.keep('tools', m['result'])
            m['result'] = shown(m['result'])
        if was == 'tools/call' and isinstance(m.get('result'), dict):
            self.here(m['result'])
            note = self.note.pop(m['id'], None)
            if note and isinstance(m['result'].get('content'), list):
                m['result']['content'].append({'type': 'text', 'text': json.dumps({'note': note})})
        self.say(m)

    def run(self):
        me = Lines(0)
        while True:
            fds = [0] + ([self.out.fd] if self.child else [])
            ready = select.select(fds, [], [])[0]
            if self.child and self.out.fd in ready:
                lines = self.out.read()
                for l in filter(None, lines or []):
                    self.answer(json.loads(l))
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
