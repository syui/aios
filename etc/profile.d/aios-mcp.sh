# Claude の MCP サーバー (/etc/claude-code/managed-mcp.json の aigpt と aish) を ~/mcp にマウントする (aios mcp)。
# mcpfs のパッケージ (sudo ap -S mcpfs) があるときだけ。ツールが ~/mcp/tools/read_core のようなコマンドになり、
# zsh やスクリプト、ローカルの AI からも Claude と同じものが使える。もうマウントしていれば何もしない。
# ログインを待たせないようにうしろで (ログは ~/.cache/ai.syui.os/mcpfs.log)。しないときは ~/.config/ai.syui.os/no-mcp を作る
# (はじめの場所 ~/.config/aios のものも効く)
if [ -z "${AISH_MCP:-}" ] && [ ! -e "$HOME/.config/ai.syui.os/no-mcp" ] && [ ! -e "$HOME/.config/aios/no-mcp" ] && command -v mcpfs-fusefs >/dev/null 2>&1; then
  (aios mcp -q >/dev/null 2>&1 &)
fi
