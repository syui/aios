#!/usr/bin/env python3
# .aios.json (リポジトリの見取り図: aigpt import os で PDS の ai.syui.gpt.os にも) が、本物とそろっているか。
# CI と手元で: python3 test/aios-json.py。1 つのことは 1 か所 (本物) にあり、.aios.json はそれを写したもの:
#   pkg       パッケージの版は pkg/KIND/NAME/PKGBUILD の pkgver、種類は KIND (rust c desktop)、組は自作なら
#             "aios" (pkg/upstream.json の skip が "aios")、ほかは "linux"。どの PKGBUILD もちょうど 1 度。npm と uv の
#             下は人が書く (PKGBUILD のない、npm / uv で入れるもの)。only は、片方の CPU だけのもの (PKGBUILD の arch が
#             any でも、上の段の arch のみなでもないもの) を、作れる CPU ごとに。どれも名前の順
#   aish      plugins はパッケージごとの、入れるプラグイン (base は PKGBUILD の install の並び、aish-* は _plugins)
#   kernel    parts は部品の地図の場所 (kernel/kernel.json)。driver (種類ごとに、どこで確かめたか) と quirk はそこから
#             (test/kernel-json.py が見る)。ほかのキーは置かない
#   ailang    part は ai/lang の kernel/ で書いているカーネルの部品 (kernel.json の名前) と、どこまで来たか: draft (書いただけ)、
#             built (動いて、Rust のものと答えが同じ)、proved (契約を証明した)、used (aikernel に入っている)
#   ほか      上の段のキーは決まったものだけ (課題は doc/todo.json に、のぞむ設定は OS の中の /etc/aios.json に)
# kernel と pkg は aish-pkg sync が本物から作る (pkg_check、pkg_edit、pkg_build のときにも)。終わりの番号はくいちがいの数
import json
import os
import re
import sys

top = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
errors = []


def err(msg):
    errors.append(msg)
    print("FAIL " + msg)


with open(os.path.join(top, ".aios.json"), encoding="utf-8") as f:
    aios = json.load(f)

KEYS = ["branch", "arch", "updated", "repo", "toolchain", "graphics", "aish", "kernel", "ailang", "pkg"]
for k in aios:
    if k not in KEYS:
        err("unknown top-level key %r (put todos in doc/todo.json, settings in /etc/aios.json)" % k)
for k in aios.get("kernel", {}):
    if k not in ("parts", "driver", "quirk"):
        err("unknown kernel key %r (kernel.json has the parts; todos go to doc/todo.json)" % k)
with open(os.path.join(top, "kernel", "kernel.json"), encoding="utf-8") as f:
    parts = {e["name"] for e in json.load(f)}
for k, v in aios.get("ailang", {}).get("part", {}).items():
    if k not in parts:
        err("ailang.part.%s is not a part in kernel/kernel.json" % k)
    if v not in ("draft", "built", "proved", "used"):
        err("ailang.part.%s is %r (want draft, built, proved or used)" % (k, v))
if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", str(aios.get("updated", ""))):
    err("updated %r is not YYYY-MM-DD" % aios.get("updated"))

# arch は、土台のパッケージ (base) の arch と同じ
with open(os.path.join(top, "pkg", "rust", "base", "PKGBUILD"), encoding="utf-8") as f:
    arches = re.findall(r"[\w]+", re.search(r"^arch=\(([^)]*)\)", f.read(), re.M).group(1))
if aios.get("arch") != arches:
    err("arch is %r, but pkg/rust/base has %r" % (aios.get("arch"), arches))
if not set(aios.get("ailang", {}).get("arch", [])) <= set(arches):
    err("ailang.arch %r is not in arch %r" % (aios["ailang"]["arch"], arches))

KINDS = ["rust", "c", "desktop"]


def pkgver(path):
    """PKGBUILD の pkgver (同じファイルの変数 $x、${x}、${x:0:N} はひらく)"""
    text = open(path, encoding="utf-8").read()
    vars_ = dict(re.findall(r"^(\w+)=['\"]?([^'\"\s]*)['\"]?\s*$", text, re.M))
    v = vars_.get("pkgver", "")

    def sub(m):
        name, a, n = m.group(1) or m.group(4), m.group(2), m.group(3)
        val = vars_.get(name, "")
        return val[int(a):int(a) + int(n)] if a is not None else val

    return re.sub(r"\$\{(\w+)(?::(\d+):(\d+))?\}|\$(\w+)", sub, v)


with open(os.path.join(top, "pkg", "upstream.json"), encoding="utf-8") as f:
    own = {e["name"] for e in json.load(f) if e.get("skip") == "aios"}

builds, has_arch = {}, {}
for kind in KINDS:
    d = os.path.join(top, "pkg", kind)
    for name in sorted(os.listdir(d)):
        p = os.path.join(d, name, "PKGBUILD")
        if os.path.isfile(p):
            builds[name] = (kind, pkgver(p))
            m = re.search(r"^arch=\(([^)]*)\)", open(p, encoding="utf-8").read(), re.M)
            has_arch[name] = re.findall(r"\w+", m.group(1)) if m else []
            for a in has_arch[name] or ["(no arch)"]:
                if a not in arches + ["any"]:
                    err("%s: arch %s (want any, or some of %s)" % (name, a, " ".join(arches)))

seen = {}
pkg = aios.get("pkg", {})
for group in pkg:
    if group not in ("aios", "linux", "only"):
        err("unknown pkg group %r (aios, linux or only)" % group)
for group in ("aios", "linux"):
    for kind, items in pkg.get(group, {}).items():
        if kind in ("npm", "uv"):
            continue
        if kind not in KINDS:
            err("pkg.%s.%s: unknown kind" % (group, kind))
            continue
        if list(items) != sorted(items):
            err("pkg.%s.%s is not in the order of the names: run aish-pkg sync" % (group, kind))
        for name, ver in items.items():
            seen.setdefault(name, []).append((group, kind, ver))
for name, (kind, ver) in builds.items():
    where = seen.get(name, [])
    if len(where) != 1:
        err("pkg/%s/%s is listed %d times in .aios.json pkg (want once)" % (kind, name, len(where)))
        continue
    group, k, v = where[0]
    want = "aios" if name in own else "linux"
    if k != kind:
        err("%s: listed as %s, but its PKGBUILD is in pkg/%s" % (name, k, kind))
    if group != want:
        err("%s: listed in pkg.%s, but it belongs in pkg.%s (upstream.json skip %s)" % (name, group, want, "aios" if want == "aios" else "is not aios"))
    if v != ver:
        err("%s: .aios.json has %s, PKGBUILD pkgver is %s" % (name, v, ver))
for name in seen:
    if name not in builds:
        err("%s is in .aios.json pkg but has no pkg/*/%s/PKGBUILD" % (name, name))

# only: 片方の CPU だけのもの
only = {a: sorted(n for n, h in has_arch.items() if a in h and not set(arches) <= set(h)) for a in arches}
got = pkg.get("only", {})
for a in sorted(set(only) | set(got)):
    w, g = only.get(a, []), got.get(a)
    if g != w:
        g = g or []
        err("pkg.only.%s is not the sorted names of the PKGBUILDs (missing %s, extra %s)" % (a, [n for n in w if n not in g], [n for n in g if n not in w]))

# aish のプラグイン: base が入れるもの (install の並び) と、aish-* が入れるもの (_plugins)
base = open(os.path.join(top, "pkg", "rust", "base", "PKGBUILD"), encoding="utf-8").read()
m = re.search(r"for p in ((?:aish-\S+ ?)+); do\n\s+install [^\n]*/usr/lib/aish/plugins/", base)
want = {"base": [p[len("aish-"):] for p in m.group(1).split()] if m else []}
for d in sorted(os.listdir(os.path.join(top, "pkg", "rust"))):
    f = os.path.join(top, "pkg", "rust", d, "PKGBUILD")
    p = re.search(r"(?m)^_plugins=\(([^)]*)\)", open(f, encoding="utf-8").read()) if os.path.isfile(f) else None
    if p:
        want[d] = p.group(1).split()
if not m:
    err("pkg/rust/base/PKGBUILD: cannot find the loop that installs aish-* into /usr/lib/aish/plugins")
got = aios.get("aish", {}).get("plugins", {})
if got != want:
    err("aish.plugins is %s; the packages install %s" % (got, want))

print("aios-json: %d failed (%d packages, %s, %d plugins)" % (len(errors), len(builds), ", ".join("%d only for %s" % (len(only[a]), a) for a in arches), sum(map(len, want.values()))))
sys.exit(1 if errors else 0)
