#!/usr/bin/env python3
# kernel/kernel.json (カーネルの地図) とソースがそろっているか。CI と手元で: python3 test/kernel-json.py
#   core   起動して /init が動き、シリアルに書けるのに要るファイル。いつも小さく
#   extra  Linux の口 (syscall、/proc、ioctl、ファイルシステム)、aios の機能。なくてもカーネルは動く
#   driver extra のうち、装置を動かすもの。class (装置の種類) と tested (どこで動かして確かめたか: real は本物の機械、
#          qemu は仮想機械だけ) がつく
#   quirk  ある機械やプログラムのつごうで入れた手当て (Linux の quirk と同じ考え)。原因 (cause) と、外せる条件 (until)
# core と extra と driver は 1 つのファイルに 1 行で、kernel/src の .rs がみなちょうど 1 度ずつ。quirk は 1 つの手当てに 1 行で、
# src のファイルには札 [quirk NAME] があり、ソースの札はみな一覧の quirk の src のファイルにある。.aios.json の kernel は、
# ここから aish-pkg sync が作るもの (driver を種類ごとに、quirk の名前)。off (起動の引数 aios.off= で切れるものと、切るとどうなるか) の
# あるものは src/parts.rs の NAMES (と enum Part の順) と同じ。bench (速さを測るもの) はあるファイルで、prof の区間の名前は
# part:what (part は kernel.json の名前。/proc/ai/prof が part ごとに足す)
# aios がえらんだちがい (Linux とちがうふるまいを、えらんでとったもの): test/sysdiff.c の chosen の名前は、doc/linux.md の
# 表と、カーネルのソースの「aios がえらんだちがい (名前)」にもあること (Linux に合わせようとして消さないように)。
# その手前の候補の一覧 (doc/better.json) の形と、移したものが残っていないこと
# 終わりの番号はくいちがいの数。おしまいに数と、core が extra を使っているところ (いまはまだ多い。減らしていく。
# CORE_USES_EXTRA_MAX より増えれば落ちる)
import json
import os
import re
import sys

root = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "kernel")
errors = []


def err(msg):
    errors.append(msg)
    print("FAIL " + msg)


with open(os.path.join(root, "kernel.json"), encoding="utf-8") as f:
    entries = json.load(f)

sources = sorted(os.path.relpath(os.path.join(d, n), root) for d, _, ns in os.walk(os.path.join(root, "src")) for n in ns if n.endswith(".rs"))
text = {s: open(os.path.join(root, s), encoding="utf-8").read() for s in sources}
CLASSES = ("bus", "disk", "gpu", "hwmon", "input", "net", "rng", "sound", "usb", "watchdog")
TESTED = ("real", "qemu")
names, files, quirks = set(), {}, {}
for e in entries:
    n, t = e.get("name", ""), e.get("type", "")
    if not n or n in names:
        err("name %r is empty or listed twice" % n)
    names.add(n)
    if t in ("core", "extra", "driver"):
        src = e.get("src")
        if not isinstance(src, str) or src not in text:
            err("%s: src %r is not a file in kernel/src" % (n, src))
        elif src in files:
            err("%s: %s is already listed as %s" % (n, src, files[src][0]))
        else:
            files[src] = (n, t)
        if not e.get("what"):
            err("%s: no what" % n)
        at = "src/drivers/%s/" % e.get("class") if t == "driver" else None
        if isinstance(src, str) and src != "src/drivers/mod.rs" and (not src.startswith(at) if at else src.startswith("src/drivers/")):
            err("%s: %s should be %s" % (n, src, "in " + at if at else "outside src/drivers (only type driver goes there)"))
        for k, want in (("class", CLASSES), ("tested", TESTED)):
            if t == "driver" and e.get(k) not in want:
                err("%s: %s %r (want one of %s)" % (n, k, e.get(k), " ".join(want)))
            elif t != "driver" and k in e:
                err("%s: %s is only for type driver" % (n, k))
    elif t == "quirk":
        src = e.get("src")
        if not isinstance(src, list) or not src:
            err("%s: src should be a list of files" % n)
            continue
        for s in src:
            if s not in text:
                err("%s: src %s is not a file in kernel/src" % (n, s))
            elif "[quirk %s]" % n not in text[s]:
                err("%s: %s has no [quirk %s] in it" % (n, s, n))
        for k in ("cause", "what", "until"):
            if not e.get(k):
                err("%s: no %s" % (n, k))
        quirks[n] = set(src)
    else:
        err("%s: type %r (core, extra, driver or quirk)" % (n, t))

for s in sources:
    if s not in files:
        err("%s is not in kernel.json (core, extra or driver)" % s)
    for m in re.finditer(r"\[quirk ([^\]\s]+)\]", text[s]):
        q = m.group(1)
        if q not in quirks:
            err("%s: [quirk %s] is not in kernel.json" % (s, q))
        elif s not in quirks[q]:
            err("%s: [quirk %s], but %s is not in its src" % (s, q, s))

# CPU の種類ごとに書くものは src/arch の中だけ: ほかのファイルは、CPU の命令 (asm!、core::arch) も、その種類だけのレジスタ
# (TrapFrame の x と elr など) もじかに書かない (arch/mod.rs の名前で呼ぶ。ほかの種類の CPU で動かせるように)
for s in sources:
    if s.startswith("src/arch/"):
        continue
    for i, l in enumerate(text[s].split("\n")):
        m = re.search(r"\b(asm!|naked_asm!|core::arch::|target_arch|tf(\(\))?\.(x\[|elr\b|spsr\b|sp_el0\b))", l.split("//")[0])
        if m:
            err("%s:%d: %s belongs in src/arch (the CPU-specific part)" % (s, i + 1, m.group(1)))

# 切れるもの (起動の引数 aios.off=): src/parts.rs の NAMES が kernel.json の off のあるものと同じで、Part がその順か
parts_rs = text.get("src/parts.rs", "")
m = re.search(r"const NAMES: \[&str; \d+\] = \[(.*?)\];", parts_rs, re.S)
switch = re.findall(r'"([^"]+)"', m.group(1)) if m else []
m = re.search(r"pub enum Part \{(.*?)\}", parts_rs, re.S)
variants = re.findall(r"(\w+),", m.group(1)) if m else []
camel = ["".join(w[:1].upper() + w[1:] for w in re.split(r"[-_]", n)) for n in switch]
if variants != camel:
    err("src/parts.rs: enum Part should be NAMES in the same order (%s)" % ", ".join(camel))
with_off = [e["name"] for e in entries if "off" in e]
if sorted(switch) != sorted(with_off):
    err("src/parts.rs NAMES and kernel.json off differ: only in parts.rs %s, only in kernel.json %s" % (sorted(set(switch) - set(with_off)), sorted(set(with_off) - set(switch))))
for e in entries:
    if "off" in e and not e["off"]:
        err("%s: off is empty" % e.get("name"))

# bench (速さを測るもの) のファイルがあるか。prof の区間 (core は debug::span("part:what")、extra は prof::span でも) の part が kernel.json の名前か
repo = os.path.join(root, "..")
for e in entries:
    b = e.get("bench")
    if b is not None and not os.path.isfile(os.path.join(repo, b.split()[0])):
        err("%s: bench %s is not a file" % (e.get("name"), b.split()[0]))
spans = set()
for s in sources:
    # 注釈 (// から) はのぞく。prof.rs の sys_span は、システムコールの番号ごとの区間の名前の表
    code = "\n".join(l.split("//")[0] for l in text[s].split("\n"))
    spans.update(re.findall(r'(?:prof|debug)::span\("([^"]+)"\)', code))
    m = re.search(r"fn sys_span\(.*?\n\}\n", code, re.S)
    if m:
        spans.update(re.findall(r'=> "([^"]+)"', m.group(0)))
for sp in sorted(spans):
    part = sp.split(":")[0]
    if ":" not in sp:
        err("prof span %r has no part (name it part:what, part a kernel.json name)" % sp)
    elif part not in names:
        err("prof span %r: %s is not a name in kernel.json" % (sp, part))

# .aios.json の kernel が、ここから作ったもの (shell/pkg/src/up.rs の kernel_map) と同じか
with open(os.path.join(root, "..", ".aios.json"), encoding="utf-8") as f:
    summary = json.load(f).get("kernel")
drivers = {}
for e in entries:
    if e.get("type") == "driver":
        drivers.setdefault(e.get("class"), {})[e.get("name")] = e.get("tested")
if summary != {"parts": "kernel/kernel.json", "driver": drivers, "quirk": [e.get("name") for e in entries if e.get("type") == "quirk"]}:
    err(".aios.json kernel is not what kernel.json gives: run aish-pkg sync")

# aios がえらんだちがい: ロボット (test/sysdiff.c の chosen)、doc/linux.md の表、カーネルのソースの印がそろっているか
top = os.path.join(root, "..")
with open(os.path.join(top, "test", "sysdiff.c"), encoding="utf-8") as f:
    robot = f.read()
m = re.search(r"\} chosen\[\] = \{(.*?)\n\};", robot, re.S)
chosen = re.findall(r'\{"([a-z0-9-]+)", "', m.group(1)) if m else []
if not chosen:
    err("test/sysdiff.c: no chosen list")
m = re.search(r"\} linux_bugs\[\] = \{(.*?)\n\};", robot, re.S)
linux_bugs = re.findall(r'\{"([a-z0-9-]+)", "', m.group(1)) if m else []
with open(os.path.join(top, "doc", "linux.md"), encoding="utf-8") as f:
    doc = f.read()
# 見出しからつぎの見出しまでの表の名前
def names(heading):
    table = doc.split(heading, 1)[-1].split("\n#", 1)[0]
    return set(re.findall(r"^\| ([a-z0-9-]+) \|", table, re.M))
in_doc = names("## aios がえらんだちがい\n")
marked = {n for s in text.values() for n in re.findall(r"aios がえらんだちがい \(([a-z0-9-]+)\)", s)}
for n in chosen:
    if n not in in_doc:
        err("chosen %s (test/sysdiff.c) is not in the table of doc/linux.md (aios がえらんだちがい)" % n)
    if n not in marked:
        err("chosen %s (test/sysdiff.c) has no 「aios がえらんだちがい (%s)」 in kernel/src" % (n, n))
for n in sorted((in_doc | marked) - set(chosen)):
    err("chosen %s is in doc/linux.md or kernel/src but not in test/sysdiff.c (the robot would not check it)" % n)
# 手本の Linux のまちがい (test/sysdiff.c の linux_bugs) も、doc/linux.md の表とそろっているか
bugs_doc = names("## 手本の Linux のまちがい\n")
for n in linux_bugs:
    if n not in bugs_doc:
        err("linux bug %s (test/sysdiff.c) is not in the table of doc/linux.md (手本の Linux のまちがい)" % n)
for n in sorted(bugs_doc - set(linux_bugs)):
    err("linux bug %s is in doc/linux.md but not in test/sysdiff.c (the robot would not correct it)" % n)

# Linux よりよくする候補 (doc/better.json、移行リスト): 1 行 1 つ。status は idea (候補) → seen (Linux と aios で動かして
# たしかめた) → doing → (えらんだちがいへ移したら、chosen に足して行を消す)。wait は Linux の次の版を待つもの、keep は
# Linux のままにすると決めたもの (why にわけ)。移したものと手本の Linux のまちがいは、ここに残さない (1 つのことは 1 か所)
BETTER_STATUS = ("idea", "seen", "doing", "wait", "keep")
try:
    with open(os.path.join(top, "doc", "better.json"), encoding="utf-8") as f:
        better = json.load(f)
except (OSError, ValueError) as e:
    better = []
    err("doc/better.json: %s" % e)
ids = set()
for i, b in enumerate(better if isinstance(better, list) else []):
    bid = b.get("id", "") if isinstance(b, dict) else ""
    if not re.fullmatch(r"[a-z0-9]+(-[a-z0-9]+)*", bid):
        err("doc/better.json item %d: id %r is not kebab-case" % (i + 1, bid))
        continue
    if bid in ids:
        err("doc/better.json: %s twice" % bid)
    ids.add(bid)
    if b.get("status") not in BETTER_STATUS:
        err("doc/better.json %s: status %r is not one of %s" % (bid, b.get("status"), "/".join(BETTER_STATUS)))
    need = ["area", "since", "linux", "why", "src"] + ([] if b.get("status") == "keep" else ["better"])
    for k in need:
        if not isinstance(b.get(k), str) or not b[k].strip():
            err("doc/better.json %s: no %s" % (bid, k))
    if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", str(b.get("since", ""))):
        err("doc/better.json %s: since %r is not YYYY-MM-DD" % (bid, b.get("since")))
    if bid in chosen:
        err("doc/better.json %s is already chosen (test/sysdiff.c): remove the line from doc/better.json" % bid)
    if bid in linux_bugs:
        err("doc/better.json %s is a linux bug (test/sysdiff.c), not a candidate: remove the line from doc/better.json" % bid)
if not isinstance(better, list):
    err("doc/better.json: not a list")

# 数と、core が extra を使っているところ (crate::NAME)
lines = {t: sum(text[s].count("\n") for s, (_, k) in files.items() if k == t) for t in ("core", "extra", "driver")}
count = {t: sum(1 for _, k in files.values() if k == t) for t in ("core", "extra", "driver")}
extra = {n for n, k in files.values() if k != "core"}
uses = {}
for s, (n, k) in sorted(files.items()):
    if k == "core":
        used = sorted({u for u in re.findall(r"crate::(\w+)", text[s]) if u in extra})
        if used:
            uses[n] = used
print("kernel.json: %s, quirk %d" % (", ".join("%s %d files (%d lines)" % (t, count[t], lines[t]) for t in count), len(quirks)))
print("drivers: %s" % "; ".join("%s %s" % (c, " ".join(n + (" (qemu only)" if v == "qemu" else "") for n, v in sorted(m.items()))) for c, m in sorted(drivers.items())))
print("core uses extra in %d files: %s" % (len(uses), "; ".join("%s → %s" % (n, " ".join(u)) for n, u in uses.items())))
# core は extra を名前で呼ばない (core は、なくてもカーネルが動く extra に寄りかからない。2026-11-09 に 25 から 0 に)。
# extra が要るときは core に入り口を作って main.rs でつなぐ (下の BEHIND_HOOKS のように)
CORE_USES_EXTRA_MAX = 0
# フック (入り口) の向こうへ移したものと、その入り口。core はもう名前で呼ばない (入り口を呼ぶ。つなぐのは main.rs)。
# ひとつ移したら足す: security.rs (Linux の security.c: LSM と seccomp と audit)、debug.rs (Linux の Kernel hacking:
# tracepoint と fault-inject、aios の prof)、why.rs (しくじったわけをためるもの)、vm.rs (Linux の swap.h: スワップの区画)、
# vfs.rs (Linux の register_filesystem: 装置のないファイルシステム)、syscall.rs (Linux の COND_SYSCALL: システムコールの表)、
# file.rs の FileOps (Linux の file_operations: 開いたものの中身)。見せるだけのもの (lockstat) は extra の procfs と aiproc から
BEHIND_HOOKS = {"apparmor": "security.rs", "landlock": "security.rs", "seccomp": "security.rs", "audit": "security.rs", "auditfilter": "security.rs",
                "trace": "debug.rs", "prof": "debug.rs", "fail": "debug.rs", "whylog": "why.rs", "swap": "vm.rs and syscall.rs",
                "sysfs": "vfs.rs", "securityfs": "vfs.rs", "module": "syscall.rs",
                "epoll": "file.rs (FileOps) and syscall.rs", "timerfd": "file.rs (FileOps) and syscall.rs", "signalfd": "file.rs (FileOps) and syscall.rs", "shm": "syscall.rs (register)",
                "block": "file.rs (FileOps, register_blkdev)", "gpu": "file.rs (FileOps, register_chrdev)", "input": "file.rs (FileOps, register_chrdev)",
                "sound": "file.rs (FileOps, register_chrdev)", "inotify": "vfs.rs (notify) and syscall.rs", "efivarfs": "vfs.rs (register_filesystem)",
                "procfs": "vfs.rs (register_filesystem) and sysfile.rs (register_fd_link)",
                "extfs": "fastdir.rs (FastFs), vm.rs (register_shrinker) and fs.rs (DiskRoot from block::mount_root)",
                "unix": "file.rs (FileOps, register_release_deferred, register_fast_rw_sock)", "inet": "file.rs (FileOps)",
                "socket": "file.rs (FileOps) and syscall.rs", "netlink": "file.rs (FileOps)", "netif": "file.rs (FileOps::ioctl)",
                "net": "file.rs (FileOps) and timer.rs (every)", "splice": "syscall.rs (register, register_fast_splice)",
                "lockstat": "aiproc.rs and procfs.rs (only extra calls it)", "locks": "file.rs (FileLocks) and syscall.rs",
                "posix_timers": "syscall.rs and timer.rs (every)", "lsm_syscalls": "syscall.rs", "sysrq": "debug.rs (sysrq)"}
for n, u in uses.items():
    back = [x for x in u if x in BEHIND_HOOKS]
    if back:
        err("%s uses %s: call it through %s" % (n, " ".join(back), " ".join(sorted(set(BEHIND_HOOKS[x] for x in back)))))
if len(uses) > CORE_USES_EXTRA_MAX:
    err("core uses extra in %d files, more than %d: keep core off extra (%s): add an entry point in core and connect it in main.rs" % (len(uses), CORE_USES_EXTRA_MAX, " ".join(uses)))
elif len(uses) < CORE_USES_EXTRA_MAX:
    err("core uses extra in %d files, fewer than %d: lower CORE_USES_EXTRA_MAX in test/kernel-json.py" % (len(uses), CORE_USES_EXTRA_MAX))
print("aios.off= can turn off %d: %s" % (len(switch), " ".join(switch)))
print("prof spans in %d parts: %s; bench for %s" % (len({s.split(':')[0] for s in spans}), " ".join(sorted({s.split(':')[0] for s in spans})), " ".join(e["name"] for e in entries if "bench" in e)))
# static mut (だれが守るのかを書いていない。BKL を外した道が触っても、Rust のコンパイラは何も言わない) は増やさない:
# kernel/src/cell.rs の Bkl (大きなロック)、Once (1 度だけ入れる)、Early (起動のときだけ書く)、PerCpu (CPU ごと)、
# Raw (番地を渡すだけ)、atomic、SpinLock にする。残りは arch の boot.rs のアセンブリが持つページ表 (memlayout.rs の、
# aarch64 の boot_l1_hi と、x86_64 の boot_pd_ram、boot_pd_dev、boot_pdpt_vmap: extern の中なので型を変えられない)。減ったら
# STATIC_MUT_MAX も下げる (ちがえば落ちる: 戻らないように)
STATIC_MUT_MAX = 4
static_mut = [(s, i + 1) for s in sources for i, l in enumerate(text[s].split("\n")) if re.match(r"\s*(pub(\(\w+\))?\s+)?static mut ", l)]
if len(static_mut) > STATIC_MUT_MAX:
    err("static mut: %d, more than %d: use cell::Bkl / cell::Once, an atomic or a SpinLock (%s)" % (len(static_mut), STATIC_MUT_MAX, " ".join("%s:%d" % x for x in static_mut)))
elif len(static_mut) < STATIC_MUT_MAX:
    err("static mut: %d, fewer than %d: lower STATIC_MUT_MAX in test/kernel-json.py" % (len(static_mut), STATIC_MUT_MAX))
cells = {c: sum(1 for t in text.values() for l in t.split("\n") if re.match(r"\s*(pub(\(\w+\))?\s+)?static \w+: (crate::cell::)?%s<" % c, l)) for c in ("Bkl", "Once", "Early", "PerCpu", "Raw")}
print("static mut %d (cell: %s)" % (len(static_mut), ", ".join("%s %d" % c for c in cells.items())))
# cell::PerCpu は割り込みを止めたまま触る (それを実行のたびには見ない: DAIF を読むのは QEMU で重い)。カーネルが割り込みを
# 開けるのは、スケジューラが眠るところ (proc.rs が trap::intr_on を 1 度) と、開いていたものを戻す SpinLock (arch の cpu.rs の
# intr_restore) だけであること。ほかで開けるなら、そこで触る PerCpu を考えなおして、ここを変える
# x86_64 は割り込みを止めたままでは hlt から起きないので、cpu.rs の眠るところ (idle) も sti する (hlt のすぐあとに止める)。
# NVIDIA のドライバ (AIOS_NVIDIA のときだけ) が長く走るあいだに受けるところ (cpu.rs の intr_window。大きなロックもほかのロックも
# 持たないところで、3 命令だけ) も
opens = [s for s in sources for l in text[s].split("\n") if re.search(r'daifclr|asm!\("sti"', l.split("//")[0])]
if sorted(opens) != ["src/arch/aarch64/cpu.rs", "src/arch/aarch64/trap.rs", "src/arch/x86_64/cpu.rs", "src/arch/x86_64/cpu.rs", "src/arch/x86_64/cpu.rs", "src/arch/x86_64/trap.rs"]:
    err("IRQs should be opened (msr daifclr, sti) only by trap::intr_on, the SpinLock restore, the x86_64 idle and its intr_window, once each: %s (cell::PerCpu needs IRQs off)" % " ".join(opens))
callers = ["%s:%d" % (s, i + 1) for s in sources for i, l in enumerate(text[s].split("\n")) if "intr_on()" in l.split("//")[0] and "fn intr_on" not in l]
if callers != [c for c in callers if c.startswith("src/proc.rs:")] or len(callers) != 1:
    err("trap::intr_on() should be called once, by the scheduler in proc.rs (cell::PerCpu needs IRQs off): %s" % " ".join(callers))
print("chosen (aios がえらんだちがい) %d: %s" % (len(chosen), " ".join(chosen)))
print("linux bugs (手本の Linux のまちがい) %d: %s" % (len(linux_bugs), " ".join(linux_bugs)))
if isinstance(better, list):
    by = {st: sum(1 for b in better if isinstance(b, dict) and b.get("status") == st) for st in BETTER_STATUS}
    print("better (Linux よりよくする候補、doc/better.json) %d: %s" % (len(better), ", ".join("%s %d" % kv for kv in by.items() if kv[1])))
print("kernel-json: %d failed" % len(errors))
sys.exit(min(len(errors), 125))
