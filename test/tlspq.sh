# fetch の TLS の鍵の交換 (user/src/lib/pqkx.rs) を、OpenSSL (3.5 から ML-KEM がある) を相手に: sh test/tlspq.sh [FETCH]
# 相手が 1 つの組だけを持つときと、耐量子のないとき。証明書はここで作ったもので、fetch の信じる一覧はシステムのものだけなので、
# つながったあとに証明書でことわられるところまで行けば、鍵の交換は合っている (ServerHello のあとはみな、交換した秘密で暗号になる)。
# どの組になったかは OpenSSL が言う。1 行に ok NAME か FAIL NAME、おしまいに tlspq: N, N failed
F=${1:-fetch}
D=$(mktemp -d) || exit 1
n=0 bad=0 pid=
trap 'kill $pid 2>/dev/null; rm -rf "$D"' EXIT
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-384 -nodes -keyout "$D/k" -out "$D/c" -days 2 -subj /CN=localhost \
  -addext subjectAltName=DNS:localhost 2>/dev/null || { echo "FAIL openssl"; exit 1; }
# try NAME WANT ARG...: s_server に ARG を足して、fetch がつないだときの組が WANT か (- は、つながらないこと)
try() {
  name=$1 want=$2; shift 2
  n=$((n + 1)) port=$((14430 + n))
  openssl s_server -accept 127.0.0.1:$port -cert "$D/c" -key "$D/k" -trace -www "$@" > "$D/log" 2>&1 &
  pid=$!
  i=0
  while [ $i -lt 50 ] && ! grep -q ACCEPT "$D/log"; do sleep 0.1; i=$((i + 1)); done
  "$F" "https://localhost:$port/" > "$D/out" 2>&1
  sleep 0.2
  kill $pid 2>/dev/null; wait $pid 2>/dev/null; pid=
  # ServerHello の key_share の組 (HelloRetryRequest のものは鍵のないもの)
  got=$(sed -n '/ServerHello/,/^Sent TLS Record/p' "$D/log" | sed -n 's/^ *NamedGroup: \([A-Za-z0-9_]*\).*/\1/p' | tail -1)
  grep -q "certificate" "$D/out" || got="- ($(head -c 200 "$D/out"))"
  case $got in
    "$want"|"$want ("*) echo "ok $name" ;;
    *) echo "FAIL $name: want $want, got $got"; bad=$((bad + 1)) ;;
  esac
}
try "X25519MLKEM768 only" X25519MLKEM768 -groups X25519MLKEM768
try "SecP384r1MLKEM1024 only" SecP384r1MLKEM1024 -groups SecP384r1MLKEM1024
try "what OpenSSL has by default" X25519MLKEM768
try "no post-quantum: P-384 before X25519" secp384r1 -groups P-384:X25519
try "X25519 only" ecdh_x25519 -groups X25519
try "none in common" - -groups X448
echo "tlspq: $n, $bad failed"
[ $bad = 0 ]
