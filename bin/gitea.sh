#!/bin/sh
set -e
here=$(pwd)
cd "$(dirname "$0")/.."
host=${GITEA_URL:-https://git.syui.ai}
user=${GITEA_USER:-ai.syui.ai}

usage() {
  echo "usage: bin/gitea.sh id | os | repo | release | mirror" >&2
  echo "  env: GITEA_TOKEN GITEA_USER GITEA_URL GPG_SIGNER AIOS_RELEASE_REMOTE AIOS_RELEASE_SWAP AIOS_RELEASE_SIZE" >&2
  exit 1
}

auth() {
  if [ -n "$GITEA_TOKEN" ]; then
    printf 'http.%s/.extraheader=Authorization: Basic %s' "$host" "$(printf '%s:%s' "$user" "$GITEA_TOKEN" | base64 | tr -d '\n')"
  else
    printf 'gitea.noauth=1'
  fi
}

git_push() {
  git -c "$(auth)" -c push.negotiate=false push "$@"
}

find_key() {
  list=$(gpg --batch --with-colons --list-secret-keys ${GPG_SIGNER:+"$GPG_SIGNER"} 2>/dev/null) || true
  fpr=$(printf '%s\n' "$list" | awk -F: '/^fpr:/ {print $10; exit}')
  uid=$(printf '%s\n' "$list" | awk -F: '/^uid:/ {print $10; exit}')
  if [ -z "$fpr" ] || [ -z "$uid" ]; then
    echo "gpg の鍵の束に秘密鍵がありません (gpg --import してください)" >&2
    return 1
  fi
  # じっさいに署名できる鍵 (主鍵か副鍵)。クラウドには主鍵の秘密がなく (sec#)、副鍵だけがある。db の署名は鍵を名ざしでする
  # (dbsig.sh) ので、これをわたす。信じる鍵 (bin/aios-db.gpg) のものかは dbsig.sh が見る
  key=$(printf '%s\n' "$list" | awk -F: '/^(sec|ssb):/ {ok = $15 != "#" && $12 ~ /s/ && $2 !~ /[re]/} /^fpr:/ && ok {print $10; exit}')
}

identity() {
  find_key
  name=${uid% <*}
  mail=${uid##*<}
  mail=${mail%>}
}

use_identity() {
  identity
  git -C "$1" config user.name "$name"
  git -C "$1" config user.email "$mail"
  git -C "$1" config gpg.format openpgp
  git -C "$1" config user.signingkey "$fpr"
  git -C "$1" config commit.gpgsign true
  echo "commits by $name <$mail>, signed with $fpr" >&2
}

case "$1" in
  id)
    use_identity .
    git config aish.mirror "$host/ai/os.git"
    ;;
  os)
    if [ "$(git rev-parse --abbrev-ref HEAD)" = main ]; then
      ref=main
    else
      git fetch -q origin main
      ref=origin/main
    fi
    git_push "$host/ai/os.git" "$ref:refs/heads/main"
    ;;
  repo)
    arch=${CARCH:-aarch64}
    missing=
    [ -f "repo/$arch/rust/aios.db" ] || { echo "repo/$arch/rust/aios.db がありません (bin/mkrepo.sh で作る)" >&2; exit 1; }
    # db を作ったあとで、だれかがパッケージを入れかえていないか (bin/mkrootfs.sh は base を作りなおす)。そのまま送ると、
    # db にあるのに取れないパッケージができる (2026-12-24 に x86_64 の base で)
    for d in rust c desktop lang; do
      [ ! -f "repo/$arch/$d/aios.db" ] || bin/dbsig.sh files "repo/$arch/$d" || { echo "ai/repo: nothing was sent. Put back the packages that aios.db names (CARCH=$arch bin/fetchpkg.sh $d --all), or, if the ones here are to be sent, make it again (CARCH=$arch bin/mkrepo.sh)" >&2; exit 1; }
    done
    identity
    echo "commits by $name <$mail>, signed with $fpr" >&2
    dir=$PWD/build/airepo
    if [ "$arch" != aarch64 ]; then
      dir=$PWD/build/airepo-$arch
      missing=--missing-ok
      rm -rf "$dir"
      mkdir -p build
      git -c "$(auth)" clone -q --depth 1 --filter=blob:none --no-checkout -b main "$host/ai/repo.git" "$dir"
      base=$(git -C "$dir" rev-parse HEAD)
      export GIT_NO_LAZY_FETCH=1
    elif [ -d "$dir/.git" ]; then
      git -C "$dir" -c "$(auth)" fetch -q --depth 1 "$host/ai/repo.git" main
      base=$(git -C "$dir" rev-parse FETCH_HEAD)
    else
      mkdir -p build
      git -c "$(auth)" clone -q --depth 1 -b main "$host/ai/repo.git" "$dir"
      base=$(git -C "$dir" rev-parse HEAD)
    fi
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    g() { GIT_DIR="$dir/.git" GIT_INDEX_FILE="$tmp/index" git "$@"; }
    if [ "$arch" = aarch64 ]; then
      g read-tree "$(g ls-tree "$base" | awk -F '\t' '$2 != "aarch64" && $2 != "aarch64-c"' | g mktree)"
    else
      g read-tree "$base"
      g rm -r -q --cached --ignore-unmatch "$arch/rust" "$arch/c" "$arch/desktop" "$arch/lang"
    fi
    # db の署名 (bin/dbsig.sh)。db が前と同じなら、前の署名のまま
    sign() {
      new=$(g rev-parse ":$arch/$1/aios.db")
      old=$(g rev-parse -q --verify "$base:$arch/$1/aios.db" || true)
      sig=$(g rev-parse -q --verify "$base:$arch/$1/aios.db.sig" || true)
      if [ "$new" != "$old" ] || [ -z "$sig" ]; then
        bin/dbsig.sh sign "repo/$arch/$1/aios.db" "$arch/$1" "${key:-$fpr}" > "$tmp/sig"
        sig=$(g hash-object -w "$tmp/sig")
      fi
      g update-index --add --cacheinfo "100644,$sig,$arch/$1/aios.db.sig"
    }
    for d in rust c desktop lang; do
      [ -f "repo/$arch/$d/aios.db" ] || continue
      (cd repo && GIT_DIR="$dir/.git" GIT_INDEX_FILE="$tmp/index" GIT_WORK_TREE=. git add -f -- "$arch/$d"/*.pkg.tar.zst "$arch/$d/aios.db" "$arch/$d/aios.db.tar.gz")
      sign "$d"
    done
    tree=$(g write-tree $missing)
    if [ "$tree" = "$(g rev-parse "$base^{tree}")" ] && ! g cat-file -p "$base" | grep -q '^parent '; then
      echo "ai/repo: no change"
      exit 0
    fi
    changes=$(g diff-index --cached --name-status "$base" | sed 's/^/  /')
    commit() { g -c gpg.format=openpgp -c user.name="$name" -c user.email="$mail" commit-tree -S"$fpr" "$@"; }
    old=$base
    push_repo() {
      (cd "$dir" && GIT_NO_LAZY_FETCH=0 git_push -q --force-with-lease="refs/heads/main:$old" "$host/ai/repo.git" "$1:refs/heads/main")
      old=$1
    }
    limit=$((80 * 1024 * 1024))
    batch= size=0 total=0 n=0
    for p in $(g diff-index --cached --diff-filter=AM --name-only "$base" -- '*.pkg.tar.zst'); do
      total=$((total + $(g cat-file -s ":$p")))
    done
    if [ "$total" -gt "$limit" ]; then
      gs() { GIT_DIR="$dir/.git" GIT_INDEX_FILE="$tmp/step" git "$@"; }
      step() {
        n=$((n + 1))
        gs read-tree "$base"
        for q in $batch; do
          gs update-index --add --cacheinfo "100644,$(g rev-parse ":$q"),$q"
        done
        c=$(commit -m "$arch: add new packages ($n)" "$(gs write-tree $missing)")
        echo "ai/repo: sending new packages, part $n ($((size / 1048576)) MB)" >&2
        push_repo "$c"
        size=0
      }
      for p in $(g diff-index --cached --diff-filter=AM --name-only "$base" -- '*.pkg.tar.zst'); do
        s=$(g cat-file -s ":$p")
        [ "$size" -gt 0 ] && [ $((size + s)) -gt "$limit" ] && step
        batch="$batch $p" size=$((size + s))
      done
      [ "$size" -gt 0 ] && step
    fi
    new=$(commit -m "$arch: update packages" -m "$changes" "$tree")
    push_repo "$new"
    if [ "$arch" != aarch64 ]; then
      rm -rf "$dir"
      echo "ai/repo: pushed $arch $new (history squashed)"
      exit 0
    fi
    git -C "$dir" reset -q --hard "$new"
    git -C "$dir" reflog expire --expire=now --all
    git -C "$dir" prune --expire=now
    echo "ai/repo: pushed $(git -C "$dir" rev-parse --short "$new") (history squashed)"
    ;;
  release | mirror)
    api=$host/api/v1/repos/ai/os
    tag=latest imgs=aios-aarch64.img.zst
    hdr=
    [ -n "$GITEA_TOKEN" ] && hdr="Authorization: token $GITEA_TOKEN"
    call() { curl -fsS ${hdr:+-H "$hdr"} "$@"; }
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    if [ "$1" = mirror ]; then
      gh=https://github.com/syui/aios/releases/download/$tag
      info=$(curl -fsS https://api.github.com/repos/syui/aios/releases/tags/$tag)
      notes=$(printf '%s' "$info" | python3 -c 'import json,re,sys; print("\n".join(re.findall(r"^\s*-\s*v\S.*$", json.load(sys.stdin)["body"].replace("\r", ""), re.M)))')
      [ -n "$notes" ] || { echo "ai/os: no version ( - vVER) in the notes of the GitHub release $tag" >&2; exit 1; }
      sha=$(printf '%s' "$info" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_commitish"])')
      imgs=$(printf '%s' "$info" | python3 -c 'import json,re,sys; print(*[a["name"] for a in json.load(sys.stdin)["assets"] if re.fullmatch(r"aios-\w+\.img\.zst", a["name"])])')
      [ -n "$imgs" ] || { echo "ai/os: no image in the GitHub release $tag" >&2; exit 1; }
      for img in $imgs; do
        curl -fsSL -o "$tmp/$img" "$gh/$img"
        zstd -t -q "$tmp/$img"
      done
    else
      bin/mkrootfs.sh ${AIOS_RELEASE_REMOTE:+-r} all > "$tmp/rootfs.log" 2>&1 || { tail "$tmp/rootfs.log" >&2; exit 1; }
      SWAP=${AIOS_RELEASE_SWAP:-1G} bin/mkdisk.sh "${AIOS_RELEASE_SIZE:-8G}"
      zstd -q -19 -T0 -f aios.img -o "$tmp/$imgs"
      notes=" - v$(ls repo/aarch64/rust/aikernel-*.pkg.tar.zst | sed 's|.*/aikernel-||; s|-aarch64.pkg.tar.zst||')"
      sha=$(git rev-parse HEAD)
    fi
    call "$api/git/commits/$sha" > /dev/null 2>&1 || { echo "ai/os: $sha is not in ai/os (push main first: bin/gitea.sh os); the release $tag is left as is" >&2; exit 1; }
    for t in $tag unix-latest; do
      old=$(call "$api/releases/tags/$t" 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])' 2>/dev/null) || true
      [ -n "$old" ] && call -X DELETE "$api/releases/$old" > /dev/null
      call -X DELETE "$api/tags/$t" > /dev/null 2>&1 || true
    done
    body=$(python3 -c 'import json,sys; print(json.dumps({"tag_name": sys.argv[1], "target_commitish": sys.argv[2], "name": "aios", "body": sys.argv[3], "prerelease": False}))' "$tag" "$sha" "$notes")
    id=$(call -X POST -H 'Content-Type: application/json' -d "$body" "$api/releases" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
    [ -n "$id" ] || { echo "ai/os: could not create the release" >&2; exit 1; }
    echo "ai/os: released $tag"
    printf '%s\n' "$notes"
    for img in $imgs; do
      call -X POST -F "attachment=@$tmp/$img" "$api/releases/$id/assets?name=$img" > /dev/null
      echo "  $host/ai/os/releases/download/$tag/$img ($(du -h "$tmp/$img" | cut -f1))"
    done
    ;;
  *)
    usage
    ;;
esac
