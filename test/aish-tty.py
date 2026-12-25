#!/usr/bin/env python3
# 対話する aish のテスト (test/aish.sh から): python3 test/aish-tty.py AISH PLUGINS
#   端末 (pty) につないでキーを打ち、出てくるもの (色のエスケープ) を見る: aish-highlight の色、Tab の補完
#   (aish-complete)、履歴の続きのグレー (aish-suggest) と → で決める、aish-time の終了コード、履歴のファイル、
#   うしろのジョブが端末の設定を変えたときに raw にもどすこと、貼りつけ (動かさずに行に入れる)。
#   aish -c と MCP のテストではためせない、人が打つときの顔。tmux なしで CI でも動く
import fcntl, os, pty, re, select, shutil, struct, sys, tempfile, termios, time

aish, plugins = sys.argv[1], sys.argv[2]
work = tempfile.mkdtemp()
home = work + '/home'
rc = home + '/.config/ai.syui.os/sh'
os.makedirs(rc)
open(rc + '/config', 'w').write('plugin aish-complete\nplugin aish-suggest\nplugin aish-highlight\nplugin aish-time\nPS1="ready$ "\n')
env = {'PATH': '/usr/bin:/bin', 'HOME': home, 'AISH_PLUGIN_PATH': plugins, 'TERM': 'xterm-256color', 'LANG': 'C.UTF-8'}
fails = []

pid, fd = pty.fork()
if pid == 0:
    fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 100, 0, 0))
    os.chdir(work)
    os.execve(aish, [aish], env)

buf = b''


def check(name, ok):
    if not ok:
        fails.append(name)
        print('FAIL', name, repr(buf[-300:]))


def expect(want, timeout=5):
    # want が出るまで読む (プラグインの答えは打ったあとに少しおくれて来る)
    global buf
    end = time.time() + timeout
    # 貼りつけの合図 (?2004) と、コマンドの前後の印 (OSC 133) は、それを見るときのほかは、ないものとして
    while want.encode() not in buf and want.encode() not in re.sub(rb'\x1b\[\?2004[hl]|\x1b\]133;[^\x07]*\x07', b'', buf):
        left = end - time.time()
        if left <= 0 or not select.select([fd], [], [], left)[0]:
            return False
        try:
            data = os.read(fd, 4096)
        except OSError:
            return False
        if not data:
            return False
        buf += data
    return True


def key(s):
    # 前に出たものは見ない (この打ったあとに出たものだけ)
    global buf
    buf = b''
    os.write(fd, s.encode())


def prompt():
    # 次のプロンプト (打てるようになると ?2004h が出る。Enter を押したときの描きなおしにも 'ready$ ' があるので)
    return expect('\x1b[?2004h') and expect('ready$ ')


check('prompt', prompt())
# aish-highlight: ないコマンドは太い赤
key('ech')
check('highlight unknown command', expect('\x1b[1;31mech'))
# aish-complete: Tab で ech → echo (あるコマンドは緑)
key('\t')
check('tab completes', expect('\x1b[32mecho'))
key('\x15echo hello-aish\r')
check('run a line', expect('\r\nhello-aish\r\n') and prompt())
# aish-suggest: 打っている行に続く履歴をグレーで、→ で決める
key('echo he')
check('suggest from history', expect('\x1b[90mllo-aish'))
key('\x1b[C\r')
check('right arrow takes the suggestion', expect('\r\nhello-aish\r\n') and prompt())
# 人が打つときも配列は bash と同じ (0 から、$a は最初の要素)
key('a=(x y z); echo "[$a ${a[1]}]"\r')
check('arrays as bash', expect('\r\n[x y]\r\n') and prompt())
# うしろのジョブが端末の設定を変えても (SIGTTOU を無視して stty で、Enter が \n になり、行でまとめて読むように)、
# aish はキーを待ちながら見なおして raw にもどす
key('(trap "" TTOU; sleep 0.3; stty icrnl icanon echo </dev/tty) &\r')
check('background stty', prompt())
time.sleep(1.5)
key('echo after-stty\r')
check('raw again after a background stty', expect('\r\nafter-stty\r\n') and prompt())
# 貼りつけ (?2004): 端末に頼み、囲まれて届いたものは、改行があっても動かさずに行に入れる。Enter でまとめて
paste = lambda s: key('\x1b[200~' + s + '\x1b[201~')
key('\r')
check('asks for bracketed paste', expect('\x1b[?2004l') and prompt())
paste('echo one > p1\r\necho "t\tb"\recho 日本\x1b[31m\x07\r')
check('a paste is shown, not run', expect('日本[31m') and not expect('\r\nt\tb', 0.7) and not os.path.exists(work + '/p1'))
key('\x7f\x7f\x7f\x7f語\r')
check('enter runs the pasted lines', expect('\r\nt\tb\r\n日本語\r\n') and prompt() and os.path.exists(work + '/p1'))
key('\x10')
check('pasted lines in the history', expect('\r\necho 日本語'))
key('\x03')
check('cleared', expect('^C') and prompt())
# まんなかに貼る。終わりの改行は落とす
key('echo []\x1b[D')
paste('ab cd\n')
check('paste in the middle', expect('[ab cd]'))
key('\r')
check('paste in the middle runs', expect('\r\n[ab cd]\r\n') and prompt())
# 画面 (24 行) より長いもの: 入る分だけを描き、動かすのはみんな
paste('\n'.join('echo n%d | tr n N' % i for i in range(60)))
check('a long paste', expect('n59') and buf.count(b'\r\n') <= 24)
key('\r')
check('a long paste runs', expect('\r\nN0\r\n') and expect('\r\nN59\r\n', 60) and prompt())
# スクリプトなら終わるまちがい (決めていない変数、readonly) も、打った行だけをやめる
key('f() { echo ${nope:?missing}; }; f; echo no\r')
check('a bad expansion does not end the shell', expect('nope: missing') and prompt() and b'\r\nno' not in buf)
key('exec /nosuch\r')
check('a failed exec does not end the shell', expect('/nosuch: No such file') and prompt())
# wait は Ctrl-C でやめられる
key('sleep 30 & wait; echo st=$?\r')
check('wait started', expect(']') and not expect('st=1', 0.5))
key('\x03')
check('Ctrl-C ends wait', expect('st=130') and prompt())
key('kill %1; wait\r')
check('  and the job', prompt())
# read -s は打った字を見せず、-n はすぐに読む。端末の設定はもとに
key('read -s -p "pw: " x; echo "[$x]"\r')
check('read -s asks', expect('\r\npw: '))
key('sec ret\r')
check('read -s hides', expect('[sec ret]') and prompt() and buf.count(b'sec ret') == 1)
key('read -n1 x; echo "<$x>"\r')
check('read -n1', expect('\x1b]133;C\x07'))
key('q')
check('read -n1 takes a key', expect('<q>') and prompt())
key('stty -a | grep -o " -*echo "\r')
check('echo is back', expect('\r\n echo ') and prompt())
# aish-time: しくじったときの終了コード
key('false\r')
check('time shows exit', expect('\x1b[31mexit 1') and prompt())
# 端末への印: C 出力のはじめ、D;番号 終わり、A プロンプト。続きの行を待つときは A;k=s
key('sh -c "echo m; exit 4"\r')
check('marks around a command', expect('\x1b]133;C\x07m\r\n\x1b]133;D;4\x07') and expect('\x1b]133;A\x07') and prompt())
# 全画面でマウスを使うものが急に落ちたら、つけたままのモードを消してから、わけを言う (消さないと、画面は固まって見え、マウスの字が流れつづけた)
key('sh -c \'printf "\\033[?1049h\\033[?1003h\\033[?1006h"; kill -9 $$\'\r')
check('a killed program leaves no mouse mode', expect('\x1b[?1003l') and expect('\x1b[?1049l') and expect('Killed') and prompt()
      and -1 < buf.rfind(b'\x1b[?1003h') < buf.find(b'\x1b[?1003l') and buf.find(b'\x1b[?1049l') < buf.find(b'Killed'))
# ふつうに終わったものと、パイプの先が先に終わっただけのもの (PIPE) では、何も消さない
key('true; yes | head -1\r')
check('  nothing to reset after others', expect('\r\ny\r\n') and prompt() and b'\x1b[?1003l' not in buf)
key('echo "a\r')
check('a mark for the second prompt', expect('\x1b]133;A;k=s\x07'))
key('\x03')
check('  and back', expect('\x1b]133;A\x07') and prompt())
key('false\r')
check('false again', prompt())
# exit だけなら前のコマンド (false) の 1 で終わる (bash と同じ)
key('exit 0\r')
# 終わらなければ (Enter が届かないなど) 5 秒で止めて FAIL に
end, st = time.time() + 5, None
while st is None and time.time() < end:
    p, s = os.waitpid(pid, os.WNOHANG)
    if p:
        st = s
    else:
        time.sleep(0.1)
if st is None:
    os.kill(pid, 9)
    os.waitpid(pid, 0)
check('exit', st is not None and os.waitstatus_to_exitcode(st) == 0)
hist = open(home + '/.aish_history').read() if os.path.exists(home + '/.aish_history') else ''
check('history file', 'echo hello-aish' in hist and 'false' in hist)
# 端末を閉じたあとも、うしろに残ったものは最後まで動く: 書けないエラーや出力で終わらず、書けなかった x があとのファイルにまざらない
pid, fd = pty.fork()
if pid == 0:
    os.chdir(work)
    os.execve(aish, [aish], env)
buf = b''
ok = prompt()
key('(trap "" HUP; sleep 1; cd /nosuch; pwd; printf x; echo went on > after) &\r')
ok = ok and prompt()
os.close(fd)
os.waitpid(pid, 0)
end = time.time() + 5
while not os.path.exists(work + '/after') and time.time() < end:
    time.sleep(0.1)
time.sleep(0.1)
check('a job outlives the terminal', ok and os.path.exists(work + '/after') and open(work + '/after').read() == 'went on\n')
shutil.rmtree(work, ignore_errors=True)
print('tty: %d failed%s' % (len(fails), (' (' + ', '.join(fails) + ')') if fails else ''))
sys.exit(1 if fails else 0)
