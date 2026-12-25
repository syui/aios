#!/bin/sh
set -e
cd "$(dirname "$0")/.."
dry=
[ "$1" = -n ] && dry=1
sha=$(git rev-parse HEAD)
[ "$(git rev-parse origin/main 2>/dev/null)" = "$sha" ] || git fetch -q origin main
[ "$(git rev-parse origin/main)" = "$sha" ] || { echo "publish: HEAD ($(git rev-parse --short HEAD)) is not origin/main; push it first" >&2; exit 1; }
api=https://api.github.com/repos/syui/aios
# GitHub に聞く。gh のログインがあればそれで (なければ 1 時間に 60 回までなので、待つあいだは 1 分ごと)
if gh auth token >/dev/null 2>&1; then
  hub() { gh api "repos/syui/aios/$1" 2>/dev/null; }
  every=15
else
  hub() { curl -fsS "$api/$1" 2>/dev/null; }
  every=60
fi
json() { python3 -c 'import json,sys; d=json.load(sys.stdin); print(eval(sys.argv[1], {"d": d}))' "$1"; }

ci_changed() {
  git cat-file -e "$1^{commit}" 2>/dev/null || { echo "?"; return 0; }
  git diff --name-only "$1" HEAD | python3 -c '
import fnmatch, re, sys
y = open(".github/workflows/unix.yml").read()
m = re.search(r"paths-ignore:\n((?:\s+(?:#.*|- .*)\n)+)", y)
pats = re.findall(r"- \x27([^\x27]+)\x27", m.group(1)) if m else []
for f in sys.stdin.read().split():
    if not any(fnmatch.fnmatch(f, p) for p in pats):
        print(f)
        break'
}

run=
for i in $(seq 1 12); do
  run=$(hub "actions/workflows/unix.yml/runs?head_sha=$sha&per_page=1" | json 'd["workflow_runs"][0]["id"] if d["workflow_runs"] else ""')
  [ -n "$run" ] && break
  sleep 5
done
rsha=$sha
if [ -z "$run" ]; then
  runs=$(hub "actions/workflows/unix.yml/runs?branch=main&per_page=30" | json '"\n".join(str(r["id"]) + " " + r["head_sha"] for r in d["workflow_runs"])')
  newest= changed=
  while read -r id s; do
    [ -n "$id" ] && git merge-base --is-ancestor "$s" HEAD 2>/dev/null || continue
    c=$(ci_changed "$s")
    [ -n "$newest" ] || { newest=$s changed=$c; }
    [ -z "$c" ] && { run=$id rsha=$s; break; }
  done <<RUNS
$runs
RUNS
  if [ -z "$run" ]; then
    echo "publish: no unix.yml run for $(git rev-parse --short HEAD), but it changes what CI builds since the newest run (${newest:+$(git rev-parse --short "$newest")}: ${changed:-?}): GitHub did not start it (yet). Run unix.yml by hand (Actions: unix, Run workflow on main; or workflow_dispatch) or wait, then bin/publish.sh again" >&2
    [ -n "$dry" ] || exit 1
  else
    echo "ci: no unix.yml run for $(git rev-parse --short HEAD) (paths-ignore); using the run of $(git rev-parse --short "$rsha") (nothing CI builds changed since)"
  fi
fi
# CI のいまの step と、前に通った run でのその step の長さ (1 分に 1 度、変わったら 1 行: ship が publish のログの
# 終わりを見せるので、どこで待っているか、いつもより長いか (止まっていないか) がわかる。2026-11-22 に VM test が
# panic で止まり、GitHub を見にいくまでわからなかった)。同じ名前の step がほかの job にもある (Boot test は x86_64 で 200 秒、
# Release で 40 秒) ので、job ごとにくらべる
step_times() {
  python3 -c '
import json, sys
from datetime import datetime
t = lambda s: datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp()
for j in json.load(sys.stdin).get("jobs", []):
    for st in j.get("steps", []):
        if st.get("started_at") and st.get("completed_at"):
            print("%s: %s\t%d" % (j["name"], st["name"], t(st["completed_at"]) - t(st["started_at"])))'
}
step_now() {
  python3 -c '
import json, sys, time
from datetime import datetime
usual = dict(l.rsplit("\t", 1) for l in sys.argv[1].splitlines() if "\t" in l)
m = lambda s: "%dm" % (s // 60) if s >= 60 else "%ds" % s
now = []
for j in json.load(sys.stdin).get("jobs", []):
    for st in j.get("steps", []):
        if st.get("status") == "in_progress" and st.get("started_at"):
            took = time.time() - datetime.fromisoformat(st["started_at"].replace("Z", "+00:00")).timestamp()
            name = "%s: %s" % (j["name"], st["name"])
            u = int(usual[name]) if name in usual else None
            slow = u is not None and took > 1.5 * u + 120
            now.append((slow, "ci: step \"%s\" for %s%s%s" % (name, m(int(took)), " (usually %s)" % m(u) if u is not None else "", "; slow: stuck? look at the run" if slow else "")))
# いくつかの job が並んで動いていれば、いつもより長いものを先に、1 つだけ
if now:
    print(max(now, key=lambda x: x[0])[1])' "$1"
}
if [ -n "$run" ]; then
  prev=$(hub "actions/workflows/unix.yml/runs?branch=main&status=success&per_page=1" | json 'd["workflow_runs"][0]["id"] if d["workflow_runs"] else ""' 2>/dev/null) || prev=
  usual=
  [ -z "$prev" ] || usual=$(hub "actions/runs/$prev/jobs?per_page=50" | step_times 2>/dev/null) || usual=
  n=0 last= miss=0
  while :; do
    # 読めないとき (つなぎの口が一時切れるなど) は、続けて 20 回までは次の回にもう一度
    if ! st=$(hub "actions/runs/$run" | json 'd["status"] + " " + str(d["conclusion"])' 2>/dev/null); then
      miss=$((miss + 1))
      [ "$miss" -lt 20 ] || { echo "publish: cannot read CI run $run" >&2; exit 1; }
      sleep $every
      continue
    fi
    miss=0
    case "$st" in completed*) break ;; esac
    [ -n "$dry" ] && break
    if [ $((n % 4)) = 0 ]; then
      line=$(hub "actions/runs/$run/jobs?per_page=50" | step_now "$usual" 2>/dev/null) || line=
      [ -z "$line" ] || [ "$line" = "$last" ] || { echo "$line"; last=$line; }
    fi
    n=$((n + 1))
    sleep $every
  done
  echo "ci: $st (https://github.com/syui/aios/actions/runs/$run)"
  if [ "$st" = "completed success" ]; then
    for i in $(seq 1 20); do
      t=$(hub "releases/tags/latest" | json 'd["target_commitish"]' 2>/dev/null) || t=
      [ "$t" = "$rsha" ] && break
      sleep 6
    done
    [ "$t" = "$rsha" ] || { echo "publish: the release latest is not $rsha" >&2; exit 1; }
    g=$(curl -fsS "https://git.syui.ai/api/v1/repos/ai/os/releases/tags/latest" | json 'd["target_commitish"]' 2>/dev/null) || g=
    if [ "$g" = "$rsha" ]; then
      echo "ai/os: latest is already $(git rev-parse --short "$rsha")"
    elif [ -n "$dry" ]; then
      echo "would: bin/gitea.sh mirror"
    else
      sh bin/gitea.sh mirror
    fi
  elif [ -n "$dry" ]; then
    case "$st" in completed*) echo "would: stop (CI did not pass)" ;; *) echo "would: wait for CI, then bin/gitea.sh mirror" ;; esac
  else
    echo "publish: CI did not pass; not publishing" >&2
    exit 1
  fi
fi

# ai/repo にある版 (NAME ARCH)
repo_ver() {
  curl -fsS "https://git.syui.ai/api/v1/repos/ai/repo/contents/$2/rust?ref=main" |
    json '" ".join(x["name"] for x in d)' | tr ' ' '\n' | sed -n "s/^$1-\(0\.0\.1\.r[0-9]*\.g[0-9a-f]*-[0-9]*\)-$2\.pkg\.tar\.zst$/\1/p"
}
plugins() {
  bash -c 'startdir=$1; . "$1/PKGBUILD"; echo "${_plugins[@]}"' _ "$PWD/pkg/rust/$1"
}
paths() {
  case $1 in
    base) echo "user etc shell/Cargo.toml shell/Cargo.lock shell/plugin shell/complete shell/suggest shell/highlight shell/time shell/near shell/pick shell/powerline pkg/rust/base" ;;
    aish-*) echo "shell/Cargo.toml shell/Cargo.lock shell/plugin pkg/rust/aish-plugin.sh pkg/rust/$1$(printf ' shell/%s' $(plugins "$1"))" ;;
    aikernel) echo "kernel Cargo.toml Cargo.lock pkg/rust/aikernel" ;;
    aiboot) echo "boot pkg/rust/aiboot" ;;
  esac
}
now_ver() {
  bash -c 'startdir=$1; . "$1/PKGBUILD"; pkgver' _ "$PWD/pkg/rust/$1"
}
rev() {
  echo "$1" | sed -n 's/^0\.0\.1\.r\([0-9]*\)\.g.*/\1/p'
}
# ai/repo のものが古いパッケージ (ARCH)
stale() {
  # aish-video の使う aivideo は、NVIDIA の x86_64 だけ
  for p in base aikernel aiboot aish-code aish-sys aish-ai aish-vim aish-term aish-desk aish-voice aish-notify $([ "$1" != x86_64 ] || echo aish-video); do
    v=$(repo_ver "$p" "$1")
    old=$(echo "$v" | sed -n 's/.*\.g\([0-9a-f]*\)-[0-9]*$/\1/p')
    if [ -n "$old" ] && git cat-file -e "$old^{commit}" 2>/dev/null && git diff --quiet "$old" HEAD -- $(paths "$p"); then
      echo "pkg: $1 $p ${v:-?} is up to date" >&2
    elif [ -n "$old" ] && ! git cat-file -e "$old^{commit}" 2>/dev/null && [ "$(rev "$v")" = "$(rev "$(now_ver "$p")")" ]; then
      echo "pkg: $1 $p $v is up to date (g$old is not in this history; same r$(rev "$v"), taken as rewritten)" >&2
    elif [ "$v" = "$(now_ver "$p")-$(sed -n 's/^pkgrel=//p' "pkg/rust/$p/PKGBUILD")" ]; then
      # ほかのプラグインが増えて shell/Cargo.lock だけが変わったとき。版が同じものは、送っても ap は入れなおさない
      echo "pkg: $1 $p $v is up to date (only files that it shares with others changed)" >&2
    elif [ -n "$v" ] && [ "$(rev "$v")" -gt "$(rev "$(now_ver "$p")")" ]; then
      # CI を待つあいだに、ほかの箱が、もっと新しい main から出していた
      echo "pkg: $1 $p $v is newer than this commit" >&2
    else
      echo "pkg: $1 $p ${v:-none} -> this commit" >&2
      echo "$p"
    fi
  done
}
todo=$(stale aarch64)
x86=$(stale x86_64)
[ -n "$todo$x86" ] || exit 0
[ -n "$dry" ] && { echo "would: build and send aarch64:" $todo "x86_64:" $x86; exit 0; }
host=$(rustc -vV | sed -n 's/^host: //p')
pkg=shell/target/$host/release/aish-pkg
[ -x "$pkg" ] || (cd shell && cargo build -q --release --locked --target "$host" -p aish-pkg)
clean() {
  dirty=$(git status --porcelain -- $(paths "$1"))
  [ -z "$dirty" ] && return
  echo "publish: $1 would not be $(git rev-parse --short HEAD): uncommitted changes in its sources ($(echo "$dirty" | awk '{print $2}' | head -5 | tr '\n' ' ')); commit or stash them and run bin/publish.sh again" >&2
  exit 1
}
[ -z "$todo" ] || for p in $todo; do
  clean "$p"
  "$pkg" build "$p" >/dev/null || { echo "publish: aish-pkg build $p failed (build/aish-pkg/build-$p.log)" >&2; exit 1; }
  clean "$p"
  "$pkg" test "$p" | sed -n '2,5p'
done
[ -z "$todo" ] || "$pkg" push

# x86_64: 同じコミットの CI の x86_64 が通っているので、作って、作ったものだけを入れかえる (doc/pkg.md の「x86_64」)
[ -n "$x86" ] || exit 0
CARCH=x86_64
CLANG=${CLANG:-$(command -v clang || command -v clang-20 || echo clang)}
export CARCH CLANG
mkdir -p build/aish-pkg
for p in $x86; do
  clean "$p"
  log=build/aish-pkg/build-$p-x86_64.log
  bin/mkpkg.sh "pkg/rust/$p" > "$log" 2>&1 || { tail -20 "$log" >&2; echo "publish: x86_64 $p failed ($log)" >&2; exit 1; }
  clean "$p"
  # いま作ったものだけをのこす (送るのは 1 つ)
  ls -t "repo/x86_64/rust/$p"-[0-9]*-x86_64.pkg.tar.zst | sed 1d | while read -r old; do rm -f "$old"; done
  ls "repo/x86_64/rust/$p"-[0-9]*-x86_64.pkg.tar.zst
done
# 作っているあいだに、ほかの箱が出したものは、送らない
left=$(stale x86_64 2>/dev/null)
send=
for p in $x86; do
  case " $(echo $left) " in *" $p "*) send="$send $p" ;; *) echo "pkg: x86_64 $p: another machine sent it while this one was building" >&2 ;; esac
done
[ -z "$send" ] || bin/gitea.sh pkg $send
