#!/usr/bin/env python3
"""aiwm のある機械の aiear に、この Mac の耳と、頭 (Claude Code) をつなぐ: bin/aiear-serve.py HOST [--model NAME] [--mute] [--deaf] [--debug]

耳は desktop/mac/aiear.swift (マイクの音を、この Mac の中で文字にする。開くのは、向こうの aiear が on のあいだだけ)。
頭は claude を 1 つ起こしたままにして、話しかけられた文を渡し、返事を 1 文ずつ aivoice に話させる。使えるのは、向こうの画面を見て
動かすツール (設定の tools) だけで、この Mac のファイルやシェルには、さわれない。声の元 (bin/aivoice-serve.py) も、いっしょに起こす
(--mute なら起こさない: 字幕だけ)。--deaf なら、この Mac の耳はつながない (ほかの耳を使うとき)。切れたら、つなぎなおす。Ctrl+C で終わる。
呼ばれていない文は、向こうの aiear が捨てるので、頭には来ない。--debug なら、聞こえた文をみな端末に出す。
設定は desktop/etc/aiear/serve (1 行に「名前 値」) で、この Mac の ~/.config/ai.syui.os/ear/serve に書いた行が勝つ。話しかたの決まりは
desktop/etc/aiear/prompt で、~/.config/ai.syui.os/ear/prompt があれば、代わりにそれ。会話を Mac に残すのは、keep on のときだけ
(~/.claude/projects に、いつもの会話と同じように)。"""
import argparse, json, os, re, signal, subprocess, sys, threading, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HOME = os.path.expanduser('~/.cache/ai.syui.os/ear')
SWIFT = ROOT + '/desktop/mac/aiear.swift'
SET = ROOT + '/desktop/etc/aiear/'
MINE = (os.environ.get('XDG_CONFIG_HOME') or os.path.expanduser('~/.config')) + '/ai.syui.os/ear/'
SSH = ['ssh', '-T', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-o', 'ServerAliveInterval=5', '-o', 'ServerAliveCountMax=3']
args = None
quit = threading.Event()
kids = set()


def settings():
    """既定に、自分のものを重ねる"""
    c = {}
    for path in (SET + 'serve', MINE + 'serve'):
        if os.path.exists(path):
            for l in open(path):
                k, _, v = l.strip().partition(' ')
                if k and k[0] != '#':
                    if path.startswith(MINE) and k not in c:
                        sys.exit('%s: unknown setting %s' % (path, k))
                    c[k] = v.strip()
    return c


def prompt():
    return open(next(p for p in (MINE + 'prompt', SET + 'prompt') if os.path.exists(p))).read()


def log(*a):
    print(time.strftime('%H:%M:%S'), *a, flush=True)


def start(cmd, **kw):
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1, **kw)
    kids.add(p)
    return p


def end(p):
    kids.discard(p)
    if p.poll() is None:
        p.terminate()
    return p.wait()


class Pipe:
    """向こうの 1 つのコマンドにつなぎっぱなしにする。来た行は each に、send で送る。切れたら 3 秒でつなぎなおす"""
    def __init__(self, cmd, each=None):
        self.cmd, self.each, self.p, self.lock = cmd, each, None, threading.Lock()
        threading.Thread(target=self.run, daemon=True).start()

    def run(self):
        while not quit.is_set():
            self.p = start(SSH + [args.host] + self.cmd)
            for l in self.p.stdout:
                if self.each:
                    self.each(json.loads(l))
            n = end(self.p)
            if self.each:
                self.each({'on': False, 'stop': True})
            if not quit.wait(3):
                log('%s: the connection ended (%d); again' % (' '.join(self.cmd), n))

    def send(self, v):
        with self.lock:
            try:
                self.p.stdin.write(json.dumps(v, ensure_ascii=False) + '\n')
                self.p.stdin.flush()
            except (OSError, ValueError, AttributeError):
                pass


class Ear:
    """Mac の耳。on のあいだだけ、マイクを開く"""
    def __init__(self):
        exe = HOME + '/aiear-mac'
        if not os.path.exists(exe) or os.path.getmtime(exe) < os.path.getmtime(SWIFT):
            log('building the ear')
            subprocess.run(['swiftc', '-O', '-swift-version', '6', '-suppress-warnings', '-parse-as-library', '-o', exe + '.new', SWIFT], check=True)
            os.replace(exe + '.new', exe)
        self.exe, self.p, self.on = exe, None, False
        self.pipe = Pipe(['aiear', 'source'], self.switch)

    def switch(self, v):
        on = v.get('on') is True
        if on != self.on:
            self.on = on
            log('listening' if on else 'not listening')
        if on and (self.p is None or self.p.poll() is not None):
            words = {'AIEAR_WORDS': v['name']} if v.get('name') else {}
            self.p = start([self.exe, args.locale], env={'AIEAR_QUIET': args.quiet, **os.environ, **words})
            threading.Thread(target=self.read, args=(self.p,), daemon=True).start()
        if self.p and self.p.poll() is None:
            try:
                self.p.stdin.write('on\n' if on else 'off\n')
                self.p.stdin.flush()
            except OSError:
                pass

    def read(self, p):
        for l in p.stdout:
            v = json.loads(l)
            if 'error' in v:
                log('the ear:', v['error'])
            if 'text' in v and args.debug:
                log('<', v['text'], v['to'])
            if 'ready' not in v:
                self.pipe.send(v)
        n = end(p)
        if n and self.on and not quit.is_set():
            log('the ear ended (%d): off and on starts it again' % n)
            self.pipe.send({'error': 'the ear ended (%d)' % n})


class Mind:
    """claude 1 つ。文を渡し、返事を 1 文ずつ声に"""
    def __init__(self):
        self.p, self.lock, self.asked, self.cut, self.rest, self.t0 = None, threading.Lock(), 0, False, '', 0.0
        # さいごに声を出した (か、頼まれた) 時刻と、だまっていてよい長さ
        self.spoke, self.quiet = 0.0, 0.0
        self.open()
        self.voice = Pipe(['aivoice', 'say', '--by', args.by])
        self.pipe = Pipe(['aiear', 'mind'], self.hear)
        if float(args.still) > 0:
            threading.Thread(target=self.still, daemon=True).start()

    def open(self):
        mcp = {'mcpServers': {'aish': {'command': ROOT + '/bin/aish-ssh.py', 'args': [args.host], 'env': {'AISH_TOOLS': args.tools}}}}
        env = {k: v for k, v in os.environ.items() if not k.startswith('CLAUDE')} | {'ENABLE_TOOL_SEARCH': 'false'}
        self.p = start(['claude', '-p', '--input-format', 'stream-json', '--output-format', 'stream-json', '--verbose', '--include-partial-messages',
                        '--model', args.model, '--effort', args.effort, '--tools', '', '--strict-mcp-config', '--mcp-config', json.dumps(mcp),
                        '--allowedTools', ','.join('mcp__aish__' + t for t in args.tools.split()), '--append-system-prompt', prompt()]
                       + ([] if args.keep == 'on' else ['--no-session-persistence']), cwd=HOME, env=env)
        self.asked = 0
        threading.Thread(target=self.read, args=(self.p,), daemon=True).start()

    def write(self, v):
        try:
            self.p.stdin.write(json.dumps(v, ensure_ascii=False) + '\n')
            self.p.stdin.flush()
        except OSError:
            pass

    def hear(self, v):
        with self.lock:
            if 'text' in v:
                if self.p.poll() is not None:
                    self.open()
                # 前の返事のとちゅうなら、やめて、こちらを
                if self.asked:
                    self.interrupt()
                self.asked, self.t0 = self.asked + 1, time.time()
                self.spoke, self.quiet = self.t0, float(args.still)
                self.pipe.send({'busy': True})
                self.write({'type': 'user', 'message': {'role': 'user', 'content': v['text']}})
            elif v.get('stop') and self.asked:
                self.interrupt()

    def still(self):
        """だまったまま長く働いていたら、そう言う。つぎは、倍の長さだまっていてから"""
        while not quit.wait(0.5):
            with self.lock:
                if self.asked and not self.cut and time.time() - self.spoke > self.quiet:
                    self.speak(args.say_still)
                    self.quiet *= 2

    def speak(self, s):
        self.spoke = time.time()
        if args.debug:
            log('>', s)
        self.voice.send({'text': s})

    def interrupt(self):
        self.cut, self.rest = True, ''
        self.write({'type': 'control_request', 'request_id': 'stop-%f' % time.time(), 'request': {'subtype': 'interrupt'}})

    def say(self, last=False):
        """たまった字を、文の終わりごとに声へ"""
        while True:
            # はじめのひとことは、長い文なら、文の終わりを待たずに、読点まで
            m = re.search(r'[。！？!?\n]+[」』）)]*', self.rest) or (self.t0 and re.search(r'(?<=.{12})[、，]', self.rest))
            if not m and not last:
                return
            s, self.rest = (self.rest[:m.end()], self.rest[m.end():]) if m else (self.rest, '')
            s = s.strip()
            # 声にならないもの (見出し、コマンド、コードのわく、表、箇条書きのただし書き) は、書かれても読まない
            if re.search(r'\w', s) and s[0] not in '#$`|-':
                if self.t0:
                    log('first sentence after %.2f s' % (time.time() - self.t0))
                    self.t0 = 0.0
                self.speak(s)
                self.quiet = float(args.still)
            if not m:
                return

    def read(self, p):
        for l in p.stdout:
            v = json.loads(l)
            with self.lock:
                e = v.get('event', {})
                if v['type'] == 'stream_event' and e.get('delta', {}).get('type') == 'text_delta' and not self.cut:
                    self.rest += e['delta']['text']
                    self.say()
                elif v['type'] == 'stream_event' and e.get('type') == 'content_block_stop' and not self.cut:
                    self.say(True)
                elif v['type'] == 'assistant' and args.debug:
                    for c in v['message']['content']:
                        if c['type'] == 'tool_use':
                            log('*', c['name'], json.dumps(c['input'], ensure_ascii=False)[:200])
                elif v['type'] == 'result':
                    self.asked, self.cut = max(0, self.asked - 1), False
                    if v.get('is_error') and v.get('subtype') != 'error_during_execution':
                        log('claude:', v.get('result') or v.get('subtype'))
                    if not self.asked:
                        self.pipe.send({'busy': False})
        end(p)
        with self.lock:
            self.asked = 0
        self.pipe.send({'busy': False})


def main():
    global args
    a = argparse.ArgumentParser(description='connect this Mac\'s ear and Claude Code to aiear on HOST')
    a.add_argument('host')
    for k, v in settings().items():
        a.add_argument('--' + k, default=v)
    a.add_argument('--mute', action='store_true', help='do not start the voice source')
    a.add_argument('--deaf', action='store_true', help='do not use the microphone of this Mac')
    a.add_argument('--debug', action='store_true', help='show what is heard and said')
    args = a.parse_args()
    os.makedirs(HOME, exist_ok=True)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    try:
        if not args.mute:
            kids.add(subprocess.Popen([ROOT + '/bin/aivoice-serve.py', args.host], stdout=None if args.debug else subprocess.DEVNULL))
        ear, mind = None if args.deaf else Ear(), Mind()
        log('ready: aiear on (or the icon in the bar) on', args.host)
        while True:
            time.sleep(60)
    except KeyboardInterrupt:
        pass
    finally:
        quit.set()
        for p in list(kids):
            p.terminate()


main()
