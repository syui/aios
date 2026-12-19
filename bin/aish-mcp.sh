#!/bin/sh
cd "$(dirname "$0")/.."
if grep -qs '^ID=aios$' /etc/os-release; then
  exec aish --mcp
fi
if [ "$(uname -s)" != Linux ]; then
  host=${AISH_HOST:-$(sed -n 's/^AISH_HOST=//p' .env 2> /dev/null | tr -d '"')}
  [ -n "$host" ] && exec bin/aish-ssh.py $host
  echo "aish-mcp.sh: aish は Linux (と aios) で動く。ほかでは、.env に AISH_HOST=HOST と書けば、その aios の aish に ssh でつなぐ (いくつもなら \"HOST1 HOST2\")" >&2
  exit 1
fi
host=$(rustc -vV | sed -n 's/^host: //p')
build() {
  (cd user && cargo build -q --release --bin aish --target "$host") &&
    (cd shell && cargo build -q --release --target "$host")
}
if [ "$1" = --build ]; then
  build >&2
  exit
fi
if [ -x "user/target/$host/release/aish" ] && [ -d "shell/target/$host/release" ]; then
  (build > /dev/null 2>&1 &)
else
  build >&2 || exit 1
fi
AISH_SRC=$PWD AISH_PLUGIN_PATH=$PWD/shell/target/$host/release \
  exec "user/target/$host/release/aish" --mcp shell/mcp.rc
