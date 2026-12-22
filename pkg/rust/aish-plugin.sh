# aish のプラグインのパッケージ (aish-*) の PKGBUILD から . で読む: shell/ の $_plugins を作って /usr/lib/aish/plugins に、
# それを読む設定 $pkgname.rc を /etc/aishrc.d に置く。/etc/aishrc がそこを読むので、入れたら、次に起きた aish から使える
# (動いている aish --mcp は、つぎに呼ばれたときに読みなおす)

# 版は、入れるプラグインと SDK と、このパッケージを変えたコミットの数
plugin_ver() {
  local p paths=(shell/plugin "pkg/rust/$pkgname")
  for p in "${_plugins[@]}"; do paths+=("shell/$p"); done
  cd "$startdir/../../.."
  printf '0.0.1.r%s.g%s' "$(git rev-list --count HEAD -- "${paths[@]}")" "$(git log -1 --format=%h -- "${paths[@]}")"
}

plugin_build() {
  local p args=()
  for p in "${_plugins[@]}"; do args+=(-p "aish-$p"); done
  cd "$startdir/../../../shell"
  unset CFLAGS CXXFLAGS LDFLAGS RUSTFLAGS
  cargo build --release --locked --target $CARCH-unknown-linux-musl "${args[@]}"
}

plugin_package() {
  local p
  for p in "${_plugins[@]}"; do
    install -Dm755 "$startdir/../../../shell/target/$CARCH-unknown-linux-musl/release/aish-$p" "$pkgdir/usr/lib/aish/plugins/aish-$p"
  done
  install -Dm644 "$startdir/$pkgname.rc" "$pkgdir/etc/aishrc.d/$pkgname.rc"
}
