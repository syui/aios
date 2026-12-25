# bash とくらべた、いろいろな書き方 (1 つずつ、新しいディレクトリで、サブシェルの中で動かす。答えは標準出力だけ)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export HOME=/tmp LC_ALL=C.UTF-8
n=0
t() {
  n=$((n + 1))
  c=$(cat)
  mkdir "$work/$n"
  (cd "$work/$n"; eval "$c") 2> /dev/null < /dev/null
  echo "== $n: $?"
}
t <<'CASE'
path=/foo; echo $path "$path" ${path}
CASE
t <<'CASE'
OIFS=$IFS; IFS=,; x=a,b; echo $x; IFS=$OIFS; y="p q"; for i in $y; do echo $i; done
CASE
t <<'CASE'
f() ( exit 4 ); f; echo after $?
CASE
t <<'CASE'
f() ( cd /; x=2; echo in ); x=1; f; echo $x; [ "$PWD" = / ] && echo leaked
CASE
t <<'CASE'
f() ( return 3 ); f; echo $?
CASE
t <<'CASE'
if ls /nonexist &>/dev/null; then echo yes; else echo no; fi
CASE
t <<'CASE'
ls /nonexist &> o; echo $?; wc -l < o; echo x &>> o; wc -l < o
CASE
t <<'CASE'
ls /nonexist |& wc -l
CASE
t <<'CASE'
{ ls /nonexist; echo a; } |& wc -l
CASE
t <<'CASE'
ls /nonexist >& o; wc -l < o; echo x >&2
CASE
t <<'CASE'
f() { local v="a b"; local x=$v; export Y=$v; readonly Z=$v; declare w=$v; echo "[$x][$Y][$Z][$w]"; }; f
CASE
t <<'CASE'
f() { local a=("$@"); echo ${#a[@]}; printf '[%s]' "${a[@]}"; }; f x "y z" w ""
CASE
t <<'CASE'
a=(1 2 3); f() { local a=(9); echo ${a[@]}; }; f; echo ${a[@]}
CASE
t <<'CASE'
a=(1 2 3); f() { local a; a=5; echo $a; }; f; echo ${a[@]}
CASE
t <<'CASE'
declare -A m=([x]=1); f() { local -A m=([y]=2); echo ${!m[@]}; }; f; echo ${!m[@]} ${m[x]}
CASE
t <<'CASE'
declare -i n=5; f() { local n=abc; echo $n; }; f; n=2+3; echo $n
CASE
t <<'CASE'
n=0; echo $(( n ? 10/n : 0 )); i=0; (( i>0 && (i=5) )); echo $i; (( 1 || (i=7) )); echo $i
CASE
t <<'CASE'
a=(1 2 3); echo $((a[1]+1)) $((a[1]*a[2])); (( a[0]++ )); echo ${a[@]}; (( a[5]=9 )); echo ${a[5]}; i=0; (( a[i++]+=10 )); echo ${a[0]} $i
CASE
t <<'CASE'
e=1+2; echo $((e)) $((e*2)); f=e; echo $((f))
CASE
t <<'CASE'
m=08; echo $((m+1)); echo after
CASE
t <<'CASE'
echo $((08)); echo after
CASE
t <<'CASE'
echo $((10#08 + 1)) $((0x1F)) $((017)) $((2#101)) $((64#_)) $((36#z))
CASE
t <<'CASE'
set -u; [[ -n "${FOO:-}" && "$FOO" == x ]]; echo $?
CASE
t <<'CASE'
set -u; [[ -z "${FOO:-}" || "$FOO" == x ]]; echo $?
CASE
t <<'CASE'
f(){ : ${X:?missing}; echo in; }; f; echo out
CASE
t <<'CASE'
set -u; f(){ echo $nope; echo in; }; f; echo out
CASE
t <<'CASE'
set -e; { echo a; } > /nonexist/x; echo survived
CASE
t <<'CASE'
set -e; if true; then echo a; fi > /nonexist/x; echo survived
CASE
t <<'CASE'
set -C; echo old > f; echo new > f; echo $?; cat f; echo new >| f; cat f; echo n > /dev/null; echo $?; echo z > g; cat g
CASE
t <<'CASE'
getfn(){ OPTIND=1; while getopts ab o; do case $o in a) return;; esac; done; }; getfn -ab; getfn -a; echo ok
CASE
t <<'CASE'
export "=x"; echo $?
CASE
t <<'CASE'
export X=$(printf 'a\0b'); echo $X
CASE
t <<'CASE'
trap 'echo CLEAN' EXIT; ( trap 'echo x' TERM; echo a ); echo b
CASE
t <<'CASE'
trap 'echo T' TERM; trap
CASE
t <<'CASE'
trap 'echo T' TERM; x=$(trap); echo "$x"
CASE
t <<'CASE'
x=$(printf 'a\351b'); printf '%s' "$x" | od -An -tx1; echo "$x" | od -An -tx1
CASE
t <<'CASE'
f=$(printf 'n\351'); echo hi > "$f"; ls | od -An -tx1; cat "$f"; [ -f "$f" ] && echo yes; for i in n*; do cat "$i"; done; cat n*
CASE
t <<'CASE'
export E=$(printf 'v\351'); env | grep -a ^E= | od -An -tx1; sh -c 'printf %s "$E"' | od -An -tx1
CASE
t <<'CASE'
printf '#x\necho "\351"\n' > s; . ./s | od -An -tx1; sh s | od -An -tx1
CASE
t <<'CASE'
printf 'echo hi $1\n' > s; chmod +x s; ./s there; echo $?
CASE
t <<'CASE'
./nonexist; echo $?; nonexist; echo $?; mkdir d; ./d; echo $?; echo x > ne; ./ne; echo $?
CASE
t <<'CASE'
[[ axb =~ a\.b ]]; echo $?; [[ a.b =~ a\.b ]]; echo $?; [[ axb =~ "a.b" ]]; echo $?; re='a.b'; [[ axb =~ $re ]]; echo $?; [[ axb =~ "$re" ]]; echo $?
CASE
t <<'CASE'
[[ foobar =~ ^(foo)(bar)$ ]]; echo ${BASH_REMATCH[@]}
CASE
t <<'CASE'
[[ "a b" =~ a\ b ]]; echo $?; [[ 'x"y' =~ x\"y ]]; echo $?
CASE
t <<'CASE'
umask u=rwx,g=rx,o=; umask; umask -S; umask g+w; umask; umask 022; umask
CASE
t <<'CASE'
case a in a) echo 1;;& b) echo 2;; *) echo 3;; esac; case a in a) echo 1;& b) echo 2;; *) echo 3;; esac
CASE
t <<'CASE'
printf 'a\\\nb c\\ d\n' | { read x y; echo "[$x][$y]"; }
CASE
t <<'CASE'
printf 'a:b:\n' | { IFS=: read x y; echo "[$x][$y]"; }; printf 'a:b:c:\n' | { IFS=: read x y; echo "[$x][$y]"; }; printf 'a:b::\n' | { IFS=: read x y; echo "[$x][$y]"; }
CASE
t <<'CASE'
echo $((RANDOM >= 0)) $(( )); (( )); echo $?
CASE
t <<'CASE'
x=1; echo $((x=5, x+1)) $x; echo $((x=1,y=2)) $x $y
CASE
t <<'CASE'
(( 1/0 )); echo $?
CASE
t <<'CASE'
set -u; echo $((nope+1)); echo after
CASE
t <<'CASE'
readonly r=1; (( r=2 )); echo $r
CASE
t <<'CASE'
true & wait -n; echo $?; (exit 3) & wait -n; echo $?
CASE
t <<'CASE'
echo ~root ~/x; P=~/a:~/b; echo $P; export Q=~/c:~root/d; echo $Q; echo a:~/b x=~/c
CASE
t <<'CASE'
x=5; [[ x -eq 5 ]]; echo $?; [[ 2+3 -eq x ]]; echo $?
CASE
t <<'CASE'
[[ -f /etc/passwd && ! -d /etc/passwd ]]; echo $?; [[ "(" == "(" ]]; echo $?; x=-f; [[ $x ]]; echo $?; [[ $x == -f ]]; echo $?; [[ ! ( -n "" ) ]]; echo $?
CASE
t <<'CASE'
set -e; [[ a == b ]]; echo no
CASE
t <<'CASE'
set -e; f() { [[ a == b ]] && echo x; }; f || true; echo yes
CASE
t <<'CASE'
a+=x env | grep ^a=; b=1; b+=2 env | grep ^b=; echo $b
CASE
t <<'CASE'
x='a b'; case $x in "a b") echo ok;; esac; for i in "$x"; do echo "$i"; done
CASE
t <<'CASE'
i=3; while (( i-- )); do echo $i; done
CASE
t <<'CASE'
echo $((1<2 ? 3 : 4)) $((!0)) $((~0)) $((- -3)) $((--3)) $((2**3**2)) $((-2**2)) $((7%3)) $((-7/2)) $((1,2))
CASE
t <<'CASE'
a=3; echo $((a++ + ++a)) $a $((a--)) $a
CASE
t <<'CASE'
declare -A m; k=q; (( m[$k]++ )); (( m[$k]+=4 )); echo ${m[q]} $((m[q]))
CASE
t <<'CASE'
sleep 0.4 & a=$!; (sleep 0.1; exit 7) & wait -n; echo $?; wait $a; echo $?; wait -n; echo $?
CASE
t <<'CASE'
(exit 3) & p=$!; sleep 0.2; wait $p; echo $?
CASE
t <<'CASE'
(exit 3) & (exit 4) & wait %1; echo $?; wait %2; echo $?
CASE
t <<'CASE'
trap 'echo bye' EXIT; (echo sub); x=$(echo y); echo $x; ( exit 3 ); echo $?
CASE
t <<'CASE'
trap 'echo bye' EXIT; x=$(trap); echo "$x"
CASE
t <<'CASE'
(trap 'echo in' EXIT; echo a); echo b
CASE
t <<'CASE'
trap 'echo I' INT; trap; trap - INT; trap
CASE
t <<'CASE'
f(){ trap 'echo r' RETURN; echo in; }; f; echo out
CASE
t <<'CASE'
set -e; { false; } 2>/dev/null; echo no
CASE
t <<'CASE'
set -e; f(){ false; echo in; }; f || echo or; f; echo no
CASE
t <<'CASE'
set -e; if ! { echo x > /nonexist/a; }; then echo caught; fi; echo go
CASE
t <<'CASE'
set -e; { echo x; } > /nonexist/a; echo no
CASE
t <<'CASE'
set -e; while false; do :; done; [[ a == b ]] || echo z; (( 0 )) || echo y; [[ a == b ]]; echo no
CASE
t <<'CASE'
set -C; echo a > f; echo b > f; echo $?; echo c >| f; cat f; echo d > /dev/null; echo $?; echo e >> f; cat f; set +C; echo z > f; cat f
CASE
t <<'CASE'
set -C; echo a > f; { echo b; } &> f; echo $?; cat f
CASE
t <<'CASE'
case abc in a*) echo 1;& x) echo 2;; *) echo 3;; esac
CASE
t <<'CASE'
case abc in a*) echo 1;;& *c) echo 2;;& x) echo 3;; *) echo 4; esac
CASE
t <<'CASE'
case x in x) ;; esac; echo $?; false; case x in y) ;; esac; echo $?
CASE
t <<'CASE'
exec 3>o; echo hi >&3; exec 3>&-; cat o; echo b >&3; echo $?
CASE
t <<'CASE'
exec 3>o 4>&3-; echo hi >&4; cat o; echo b >&3; echo $?
CASE
t <<'CASE'
while getopts ab:c o; do echo "$o $OPTARG $OPTIND"; done
CASE
t <<'CASE'
set -- -ab x -c y; while getopts ab:c o; do echo "$o $OPTARG $OPTIND"; done; shift $((OPTIND-1)); echo $@
CASE
t <<'CASE'
f(){ local OPTIND o; while getopts xy o; do echo $o; done; }; f -xy; f -yx; echo $OPTIND
CASE
t <<'CASE'
f(){ OPTIND=1; while getopts xy o; do echo $o; done; }; f -xy; f -y -x
CASE
t <<'CASE'
while getopts :a: o -a; do echo "$o $OPTARG"; done; OPTIND=1; while getopts :a o -z; do echo "$o $OPTARG"; done
CASE
t <<'CASE'
export "=x"; echo $?; export 1a=2; echo $?; export a-b; echo $?; export A=1 B; echo $A; env | grep -c ^B=
CASE
t <<'CASE'
a=1; a+=2; echo $a; a+=x env | grep ^a=; echo $a; f(){ echo $a; }; a+=y f; echo $a
CASE
t <<'CASE'
a=x; a=y b=$a; echo $b
CASE
t <<'CASE'
a=1 b=$a env | grep ^b=
CASE
t <<'CASE'
x=1; f(){ echo $x; x=3; }; x=2 f; echo $x
CASE
t <<'CASE'
unset x; x=2 : ; echo ${x-none}; x=2 eval 'echo $x'; echo ${x-none}
CASE
t <<'CASE'
readonly r=1; r=2 env > /dev/null; echo after
CASE
t <<'CASE'
printf '%s|' "$(printf 'a\n\n')" ; printf '%q\n' "a b" "" "x'y" $'a\nb'
CASE
t <<'CASE'
printf 'a\xff\xfeb' > f; x=$(cat f); printf %s "$x" | od -An -tx1; echo ${#x}; x=$(<f); printf '%s' "$x" | cmp - f && echo same
CASE
t <<'CASE'
f=$(printf 'n\xe9'); echo hi > "$f"; ls | od -An -tx1; cat n*; for i in n*; do [ -e "$i" ] && echo exists; done; [[ $i == n? ]]; echo $?
CASE
t <<'CASE'
printf 'caf\xe9 x\n' | while read -r a b; do printf '%s-%s' "$a" "$b" | od -An -tx1; done
CASE
t <<'CASE'
export V=$(printf '\xff'); env | grep -a ^V= | od -An -tx1; sh -c 'printf %s "$V"' | od -An -tx1
CASE
t <<'CASE'
printf '#!/bin/sh\necho $1\n' > a; chmod +x a; ./a hi; printf 'echo raw $1 $0\n' > b; chmod +x b; ./b yo; ./nope; echo $?; mkdir d; ./d; echo $?; touch c; ./c; echo $?
CASE
t <<'CASE'
printf 'x\\\ny z\\ w\n' | { read a b; echo "$a|$b"; }
CASE
t <<'CASE'
printf 'a:b:\n' | { IFS=: read x y; echo "$x|$y"; }; printf 'a:b:c:\n' | { IFS=: read x y; echo "$x|$y"; }; printf 'a:b::\n' | { IFS=: read x y; echo "$x|$y"; }
CASE
t <<'CASE'
printf 'a b c' | { read x y; echo "$? $x|$y"; }; read z < /dev/null; echo $?
CASE
t <<'CASE'
printf 'one\ntwo\n' > f; while read -r l || [ -n "$l" ]; do echo "$l"; done < f; mapfile -t a < f; echo ${#a[@]} ${a[1]}
CASE
t <<'CASE'
printf 'a\0b\0' | while IFS= read -r -d '' x; do echo "$x"; done
CASE
t <<'CASE'
IFS=:; a="x:y z"; for i in $a; do echo "$i"; done; set -- 1 2; echo "$*"; unset IFS; echo "$*"; x="a  b"; echo $x
CASE
t <<'CASE'
x="a b"; y=$x; echo "$y"; z=$x$x; echo "$z"; declare q=$x; echo "$q"; export e=$(echo "1  2"); echo "$e"
CASE
t <<'CASE'
a=(x "" "y z"); echo ${#a[@]}; b=("${a[@]}"); echo ${#b[@]}; declare -a c=("${a[@]}" *nomatch*); echo ${#c[@]} "${c[3]}"
CASE
t <<'CASE'
declare -A m=([a b]=1 ["c"]=2); echo ${m[a b]} ${m[c]} ${#m[@]}; m[d]+=x; m[d]+=y; echo ${m[d]}; k=c; echo $((m[$k]+1)); (( m[$k]++ )); echo ${m[c]}
CASE
t <<'CASE'
a=([3]=x [1]=y); echo ${!a[@]} ${a[3]}
CASE
t <<'CASE'
echo $((1<<3|1)) $((7&3^1)) $((-7/2)) $((-7%3)) $((2**10)) $((!0)) $((~5)) $((1,2)) $((16#ff)) $((2#101)) $((010)) $((0x1F))
CASE
t <<'CASE'
x=5; echo $((x++ + ++x)) $x $((x--)) $((--x)) $((x+=3)) $((x<<=1)) $((x>10?1:0))
CASE
t <<'CASE'
echo $((  )); echo "$((1 +
2))"; echo $(( (1+2)*3 )) $((- -3)) $((+-3)) $((!!4))
CASE
t <<'CASE'
echo $((1/0)); echo after
CASE
t <<'CASE'
(( 1/0 )); echo $?; let 1/0; echo $?; echo go
CASE
t <<'CASE'
for ((i=0;i<3;i++)); do echo $i; done; for ((;;)); do break; done; for ((i=0,j=9;i<j;i+=4,j--)); do echo $i $j; done
CASE
t <<'CASE'
until [ ${n:=0} -ge 3 ]; do n=$((n+1)); done; echo $n; for i in 1 2 3; do [ $i = 2 ] && continue; echo $i; done
CASE
t <<'CASE'
for i in 1 2; do for j in 1 2; do [ $j = 2 ] && continue 2; echo $i$j; done; done; while :; do while :; do break 2; done; done; echo ok
CASE
t <<'CASE'
[[ -n "" || -n x && ! -z y ]]; echo $?; [[ ( a == b || c == c ) && 2 -gt 1 ]]; echo $?; [[ -e /etc && ! -e /nope ]]; echo $?
CASE
t <<'CASE'
x=; [[ -n $x && $((1/0)) ]]; echo $?; [[ $nope == "" ]]; echo $?; x="a b"; [[ $x == a* ]]; echo $?; [[ $x == "a*" ]]; echo $?
CASE
t <<'CASE'
x=5; [[ x -eq 5 ]]; echo $?; [[ 3+2 -eq x ]]; echo $?; [[ 010 -eq 8 ]]; echo $?; [ 010 -eq 10 ]; echo $?
CASE
t <<'CASE'
[[ a < b ]]; echo $?; [[ b < a ]]; echo $?; [[ -v HOME ]]; echo $?; a=(1); [[ -v a[0] ]]; echo $?; [[ -v a[3] ]]; echo $?
CASE
t <<'CASE'
r='^([0-9]+)-([a-z]+)$'; [[ 12-ab =~ $r ]] && echo "${BASH_REMATCH[2]}${BASH_REMATCH[1]}"; [[ 12-ab =~ "$r" ]]; echo $?; [[ "a b" =~ a[[:space:]]b ]]; echo $?
CASE
t <<'CASE'
umask 022; umask g+w; umask; umask -S; umask u=rwx,go=; umask; umask 9; echo $?
CASE
t <<'CASE'
f() { return; }; false; f; echo $?; f() { false; return; }; f; echo $?; f() { return 256; }; f; echo $?
CASE
t <<'CASE'
set -o pipefail; false | true; echo $?; set +o pipefail; false | true; echo $? ; true | false; echo ${PIPESTATUS[@]}
CASE
t <<'CASE'
echo a | { read x; echo $x; }; echo ${x:-unset}; { echo b; } | cat; (echo c; exit 2) | cat; echo $?
CASE
t <<'CASE'
cat <<EOF
$((1+1)) $(echo x) `echo y` \$z ${HOME}
EOF
cat <<'EOF'
$x `y`
EOF
cat <<-EOF
	tab
	EOF
CASE
t <<'CASE'
cat <<A; cat <<B
one
A
two
B
CASE
t <<'CASE'
x=abcabc; echo ${x#*b} ${x##*b} ${x%b*} ${x%%b*} ${x/b/X} ${x//b/X} ${x:1:2} ${x: -2} ${#x} ${x^} ${x^^} ${x/#a/Z} ${x/%c/Z}
CASE
t <<'CASE'
x="a*b"; echo "${x%\**}" "${x#*"*"}"; p='b*'; y=abbb; echo ${y%$p} ${y%"$p"} ${y%%$p}
CASE
t <<'CASE'
unset x; echo ${x-a} ${x:-b} ${x+c} ${x:=d} $x ${x:+e}; y=; echo "${y-a}" "${y:-b}" "${y+c}"
CASE
t <<'CASE'
set -- a "b c" d; echo $#; for i; do echo "$i"; done; shift; echo "$1"; echo "${@:2}"; echo "${*: -1}"; set --; echo $#
CASE
t <<'CASE'
set -- a b; echo "x$@y" "$*"; f(){ echo $# "$@"; }; f "$@" ""; f $nope "$nope"
CASE
t <<'CASE'
eval "x='a  b'"; echo "$x"; eval 'f(){ echo $1; }'; f hi; eval; echo $?
CASE
t <<'CASE'
echo -n a; echo -e 'b\tc\x41\0101'; echo -E 'a\tb'; echo -ne 'x\cy'; echo; echo - --
CASE
t <<'CASE'
printf '%05d|%-5s|%5s|%.2f|%x|%o|%c|%%\n' 42 ab cd 3.14159 255 8 xyz; printf '%s %s\n' a b c; printf '%d\n' "'A" 0x10 010; printf '%b' 'a\nb\n'
CASE
t <<'CASE'
printf -v v '%03d' 7; echo $v; printf '%s\n'; printf '%d\n' abc; echo $?; printf '%5.1f|%e\n' 2.25 1234.5; printf '%*d\n' 5 42
CASE
t <<'CASE'
a=5; b=a; echo ${!b}; declare -n r=a; r=6; echo $a; f(){ local -n q=$1; q=7; }; f a; echo $a
CASE
t <<'CASE'
x=1; (x=2; echo $x); echo $x; { x=3; }; echo $x; x=4 | true; echo $x
CASE
t <<'CASE'
echo "a
b" | while read l; do n=$((n+1)); echo "$n$l"; done; echo "[$n]"; while read l; do n=$((n+1)); done < <(printf '1\n2\n'); echo $n
CASE
t <<'CASE'
diff <(echo a) <(echo a) && echo same; echo x > >(cat); sleep 0.1; cat <(echo p) <(echo q)
CASE
t <<'CASE'
touch a.txt b.txt .h; echo *; echo *.txt; echo [ab].txt; echo ?.txt; echo nomatch*; echo "*"; shopt -s nullglob; echo x nomatch*; shopt -s dotglob; echo *; shopt -u dotglob nullglob; set -f; echo *
CASE
t <<'CASE'
mkdir -p d/e; touch d/e/f d/g; shopt -s globstar; echo **/*; echo d/{e,g}; echo {1..5} {a..c} {01..03} x{,y}z {5..1..2}
CASE
t <<'CASE'
x='$y'; y=1; echo "$x" $x; eval echo $x; echo \$x '\n' "\n" "a\"b" 'a'\''b'
CASE
t <<'CASE'
if [ 1 -eq 1 ] && [ a != b ] && [ -d / ] && [ ! -f / ] && [ -n a -a -z "" ]; then echo ok; fi; [ a = a -o b = c ]; echo $?; [ ]; echo $?; [ -z ]; echo $?; [ ! ]; echo $?
CASE
t <<'CASE'
[ a = ]; echo $?; [ 1 -eq a ]; echo $?; [ "(" = "(" ]; echo $?; test; echo $?; [ -f /etc/passwd -a -r /etc/passwd ]; echo $?
CASE
t <<'CASE'
exec 5< <(printf 'l1\nl2\n'); read -u 5 a; read b <&5; echo $a $b; exec 5<&-
CASE
t <<'CASE'
f() { echo "$1"; } ; f "$(echo "nested $(echo "deep")")"; echo "$(echo ')' )" "$(case a in a) echo c;; esac)"
CASE
t <<'CASE'
echo $'a\tb\'c\x41\u3042' $"loc"; echo "é" | wc -c; x=日本語; echo ${#x} ${x:1:1} ${x%語}
CASE
t <<'CASE'
declare -i i=3; i+=4; echo $i; i=2*3; echo $i; declare -u U=abc; echo $U; declare -l L=ABC; echo $L; declare -r R=1; R=2; echo no
CASE
t <<'CASE'
a=(1 2 3 4); unset 'a[1]'; echo ${a[@]} ${#a[@]}; echo ${a[@]:1:2}; echo "${a[*]}"; a+=(9); echo ${a[@]: -1}; echo ${a[-1]}
CASE
t <<'CASE'
a=(b a c); IFS=$'\n' s=($(sort <<<"${a[*]}")); echo "${s[@]}"; unset IFS; echo ${a[@]/a/X}; echo ${a[@]^^}; echo "${a[@]#b}"
CASE
t <<'CASE'
x=5; while ((x--)); do [ $x = 2 ] && break; done; echo $x; let x+=5 y=x*2; echo $x $y; ((z=5,z>3)) && echo big
CASE
t <<'CASE'
f() { while read x; do echo "got $x"; return 5; done; }; echo a | f; echo $?; f <<< b; echo $?
CASE
t <<'CASE'
echo a b c | (read x y; echo "$y"); read -r x <<< "  lead"; echo "[$x]"; IFS= read -r x <<< "  lead"; echo "[$x]"
CASE
t <<'CASE'
sleep 9 & kill -s KILL %1; wait %1; echo $?
CASE
t <<'CASE'
. ./nofile; echo $?; echo 'echo in $1; return 4; echo no' > s; . ./s arg; echo $?; source ./s; echo $?
CASE
t <<'CASE'
set -u; echo ${x:-ok}; echo "${@}"; a=(); echo "${a[@]}"; echo ${#a[@]}; echo $1; echo no
CASE
t <<'CASE'
set -x; x=1; echo $x "a b"; for i in 1; do :; done; set +x; echo done
CASE
t <<'CASE'
echo ${HOME:?}; (echo ${nope?}); echo $?; (echo ${nope:?bad thing}); echo $?
CASE
t <<'CASE'
echo hello > a; cat < a > b; cat b; cat a a >> b; wc -l < b; cat 0< a; echo e 1>&2 2>/dev/null; echo q 2>&1 >/dev/null; : > a; wc -c < a
CASE
t <<'CASE'
echo start; exit 300; echo no
CASE
t <<'CASE'
f(){ exit 7; }; (f); echo $?; x=$(f); echo $?; f | true; echo $?; f; echo no
CASE
t <<'CASE'
x=$(false); echo $?; x=$(exit 5) y=1; echo $?; echo $(false); echo $?; local z=1; echo $?
CASE
t <<'CASE'
f(){ local x=$(false); echo $?; local y; y=$(false); echo $?; }; f
CASE
t <<'CASE'
m["a=b"]=1; echo $?; declare -A m; m["a=b"]=1; m[x y]=2; echo ${m["a=b"]} ${m[x y]}
CASE
t <<'CASE'
a=("[x]=1" b); echo "${a[0]}"; l='[y]=2'; b=($l); echo ${b[0]}; declare -a c=("[z]=3"); echo ${c[0]}
CASE
t <<'CASE'
a=([2]=x y z); echo ${a[2]} ${a[3]} ${a[4]}; a+=(w); echo ${a[5]}; i=1; b=([i+1]=q [0]=p); echo ${b[2]} ${b[0]}
CASE
t <<'CASE'
declare -A m=(k v k2 "v 2"); echo ${m[k]} ${m[k2]}; m+=([z]=9); echo ${#m[@]}; m=([only]=1); echo ${!m[@]}
CASE
t <<'CASE'
f(){ local x; echo ${x-unset}; x=1; local x; echo $x; }; x=o; f; echo $x
CASE
t <<'CASE'
f(){ readonly q=1; }; f; echo $q; f(){ local -r z=1; echo $z; }; f; f; echo ${z-none}
CASE
t <<'CASE'
readonly a; a=(1); echo no
CASE
t <<'CASE'
readonly r=1; r=2 echo hi; echo $?; r=2 /bin/echo ho; f(){ echo $r; }; r=2 f
CASE
t <<'CASE'
export X=1; f(){ local X; X=2; sh -c 'echo $X'; }; f; sh -c 'echo $X'
CASE
t <<'CASE'
f(){ local -a a=(1 2); local -i n=3; n+=1; echo ${a[1]} $n; g; }; g(){ echo ${a[@]} $n; }; f; echo ${a[@]}.$n
CASE
t <<'CASE'
x="1 2 3"; a=($x); echo ${#a[@]}; a=("$x"); echo ${#a[@]}; a=(); echo ${#a[@]}; a[3]=z; echo ${a[3]}
CASE
t <<'CASE'
f(){ local a=$1 b=$a; echo "$b"; }; f "p q"; declare x=1 y=$x; echo $y
CASE
t <<'CASE'
a=(1 2 3); for i in "${!a[@]}"; do echo $i=${a[$i]}; done; echo ${a[@]/2/x}; b=("${a[@]:1}"); echo ${b[@]}; echo $a
CASE
t <<'CASE'
make() { echo "$@"; }; make PREFIX=~/x CC=~root/y --p=~/z a=b=~/c
CASE
t <<'CASE'
x='*'; echo "$x"; y=$x; echo "$y"; export z=$x; echo "$z"; [[ $x == '*' ]] && echo ok; case $x in '*') echo lit;; esac
CASE
t <<'CASE'
f(){ local IFS=,; echo "$*"; }; f a b; echo "$*"; IFS=, read a b <<< "1,2"; echo $a $b; echo "[$IFS]" | od -c | head -1
CASE
t <<'CASE'
f() for i in 1 2; do echo $i; done; f; g() if true; then echo t; fi; g; h() [[ a == a ]]; h; echo $?; k() ((1)); k; echo $?
CASE
t <<'CASE'
function foo { echo $1; }; foo 1; function bar() { echo bar; }; bar; foo-bar() { echo fb; }; foo-bar; a.b() { echo ab; }; a.b
CASE
t <<'CASE'
unset -f nof; echo $?; f(){ :; }; unset f; f 2>/dev/null; echo $?; x=1; unset x y; echo ${x-gone}; readonly z=1; unset z; echo $?
CASE
t <<'CASE'
echo a; exec 2>/dev/null; ls /nope; echo $?; exec echo last; echo no
CASE
t <<'CASE'
exec nope_cmd; echo no
CASE
t <<'CASE'
x=$(exec echo hi); echo $x; (exec sh -c 'exit 4'); echo $?
CASE
t <<'CASE'
echo "$(echo a; echo b >&2)" 2>/dev/null; { echo o; echo e >&2; } 2>&1 | sort; echo $(echo a b   c)
CASE
t <<'CASE'
set -e; x=$(false) || echo c; f(){ return 1; }; if f; then :; fi; f && echo n; ! f; echo k; x=$(false); echo no
CASE
t <<'CASE'
set -e; (false; echo no); echo no2
CASE
t <<'CASE'
set -e; false | true; echo a; true | false; echo b
CASE
t <<'CASE'
set -e; trap 'echo ERR $?' ERR; trap 'echo EXIT $?' EXIT; f() { false; }; f; echo no
CASE
t <<'CASE'
trap 'echo E' ERR; false; true; if false; then :; fi; false || true; echo end
CASE
t <<'CASE'
trap 'exit 3' EXIT; exit 5
CASE
t <<'CASE'
echo {a,b}{1,2} {a,b\,c} {x} {} a{b,c}d{e,f} {1..10..3} {-2..2} {a,{b,c}}; x=1; echo {$x,2} "{a,b}"
CASE
t <<'CASE'
x=foo.tar.gz; echo ${x%.*} ${x%%.*} ${x##*.} ${x#*.} ${x/./-} ${x//./-} ${x/%gz/bz} ${x:0:3} ${x:(-2)} ${x:4:-3}
CASE
t <<'CASE'
x=; echo ${x:=5} $x; echo ${y:-$(echo sub)} ${y:-"a  b"} "${y:-a  b}" "${y:-"q r"}" ${y:+no}z
CASE
t <<'CASE'
x="hello world"; echo ${x@Q} ${x@U} ${x@u}; set -- "a b" c; echo "${@@Q}"
CASE
t <<'CASE'
echo $((5>3 && 2>1)) $((5%3)) $((x=5, x*2)) $x $((-2**2)) $((2**-1)); echo c
CASE
t <<'CASE'
echo $((0x)) ; echo d
CASE
t <<'CASE'
echo $((9#9)); echo d
CASE
t <<'CASE'
i=5; echo $((i--)) $((--i)) $i; echo $(($i-1)) $((i - -1)) $((i--1)); echo d
CASE
t <<'CASE'
[ -t 1 ]; echo $?; [ -s /etc/passwd ]; echo $?; [ /etc -ef /etc/. ]; echo $?; touch a; sleep 0.02; touch b; [ b -nt a ]; echo $?; [ a -ot b ]; echo $?
CASE
t <<'CASE'
test a = a -a b = c; echo $?; test ! a = b; echo $?; test \( a = a \) -a \( b = b \); echo $?; test "" ; echo $?; [ "a" "b" ]; echo $?
CASE
t <<'CASE'
while read -r k v; do echo "$k=>$v"; done <<EOF
a 1
b  2 3
EOF
CASE
t <<'CASE'
read -r a b c <<< "1 2 3 4"; echo "$c"; read -n1 x <<< "abc"; echo $x; echo "a,b" | { IFS=, read -ra v; echo ${#v[@]}; }; read -d : x <<< "p:q"; echo $x
CASE
t <<'CASE'
if false; then echo a; elif true; then echo b; else echo c; fi; if (exit 2); then :; else echo $?; fi
CASE
t <<'CASE'
case "a b" in "a b") echo q;; esac; case x in [a-w]) echo 1;; [!a-w]) echo 2;; esac; case - in [a-]) echo d;; esac; case ] in []]) echo b;; esac
CASE
t <<'CASE'
x='a\nb'; echo "$x"; printf "$x\n"; echo -e "$x"; y=$'q\\n'; echo "$y"; echo 'a\\b' "a\\b" a\\b
CASE
t <<'CASE'
echo one \
two; echo "a\
b"; echo 'a\
b'; # comment
echo x#y # c
CASE
t <<'CASE'
exec 4<<< "in"; cat <&4; exec 4<&-; cat <<< "a
b"; cat <<"E O"
$x
E O
CASE
t <<'CASE'
shift 2>/dev/null; echo $?; set -- 1 2 3; shift 2; echo $1; shift 5; echo $?; set -- -a b; echo $1; set a b; echo $2
CASE
t <<'CASE'
x=1; { x=2; } 2>/dev/null; echo $x; x=5 | cat; for x in 1 2; do :; done; echo $x; for y in; do :; done; echo ${y-u}
CASE
t <<'CASE'
a=(1x 2 ""); echo ${a[0]:-x} ${a[5]:-x} ${a[2]:-e} ${a[2]-e} ${a[0]#1} ${#a[0]} ${a[0]:0:1} ${a[0]/1/2} ${a[0]^^} ${a[0]:+y} ${a[7]:+y}z ${a[7]+q}
CASE
t <<'CASE'
declare -A m=([k]=ab); echo ${m[k]:-x} ${m[z]:-x} ${m[k]#a} ${#m[k]} ${m[k]:0:1} ${m[k]/a/2} ${m[k]^^} ${m[k]:+y}
CASE
t <<'CASE'
a=(aa ba); echo ${a[@]/a/X} ${a[@]//a/X} ${a[@]#a} ${a[@]%a} ${a[@]:0:1} ${a[@]^} ${a[*]:1}; echo "${a[@]:+set}" ${b[@]:+set}n; echo "${b[@]:-none}" "${a[@]:-none}"
CASE
t <<'CASE'
i=1; a=(x y z); echo ${a[i]} ${a[$i]} ${a[i+1]} ${a[$((i-1))]} ${a[-1]} ${a[i]:-d}; b=0; echo ${a[b]}
CASE
t <<'CASE'
set -- p q r; echo ${2:-x} ${5:-x} ${1#p}e ${@:2:1} ${#@} ${#} ${10-none} ${*:2}; echo ${1:0:1} ${1/p/z} ${#1}
CASE
t <<'CASE'
a[0]=x; echo ${a:-d} ${a[@]} ${#a}; unset a; echo ${a[0]:=dflt} ${a[0]}
CASE
t <<'CASE'
x=abc; echo "${x:1}" "${x:${#x}-1}" "${x:0:-1}" "${x: -2:1}" "${x:5}" "[${x:3}]"
CASE
t <<'CASE'
x="a/b/c"; echo "${x//\//-}" "${x##*/}" "${x%/*}" "${x/\/*}" "${x//[ab]/_}" "${x/b\/c/Z}"
CASE
t <<'CASE'
trap 'echo E' ERR; f(){ false; echo in; false; }; f; echo x; (false); y=$(false); echo z
CASE
t <<'CASE'
set -E; trap 'echo E' ERR; f(){ false; echo in; }; f; (false; echo s); echo z
CASE
t <<'CASE'
foo-bar() { echo fb; }; foo-bar; a.b () { echo ab; }; a.b; function x-y { echo xy; }; x-y; _:z(){ echo c; }; _:z
CASE
t <<'CASE'
f(){ :; }; unset f; f 2>/dev/null; echo $?; f=1; f(){ echo fn; }; unset f; echo ${f-u}; f
CASE
t <<'CASE'
IFS=$'\n'; for l in $(printf 'a b\nc d\n'); do echo "[$l]"; done; IFS=' '; set -- $(echo "x  y"); echo $#; IFS=; set -- $(echo "x  y"); echo $#
CASE
t <<'CASE'
IFS=:; x=a::b:; set -- $x; echo $#; for i; do echo "[$i]"; done; x=:a; set -- $x; echo $#; IFS=' :'; x=' a : b '; set -- $x; echo $#
CASE
t <<'CASE'
x=$(cat <<'X'
a "b' $c
X
); echo "$x"; y="$(cat <<X
q $((1+2))
X
)"; echo "$y"
CASE
t <<'CASE'
f(){ cat <<X
in $1
X
}; f a | cat; if true; then cat <<X; fi
body
X
CASE
t <<'CASE'
cat <<X | tr a b
aaa
X
echo after; cat <<X && echo and
q
X
CASE
t <<'CASE'
echo "`echo "a b"`" `echo \`echo n\``; echo "$(echo "$(echo 'x"y')")"
CASE
t <<'CASE'
a=1; a=2 b=3 eval 'echo $a $b'; echo $a ${b-u}; IFS=: read x y <<< a:b; echo "$x $y" "${IFS}" | head -1
CASE
t <<'CASE'
printf '%s\n' a{1..3}b; echo {a..e..2} {10..1..3} {1..3}{a,b}; echo a{,}b; echo {a,b; echo "x{a,b}"; echo \{a,b\}
CASE
t <<'CASE'
local x=1; echo $?; f(){ local; }; f; echo $?
CASE
t <<'CASE'
f(){ local a b=2 c; a=1; echo $a$b${c-u}; }; f; echo ${a-u}${b-u}
CASE
t <<'CASE'
set -- "a b" 'c'; for x in "$@"; do echo "$x"; done; for x in $*; do echo "$x"; done; for x in "$*"; do echo "$x"; done
CASE
t <<'CASE'
f(){ set -- x y; echo $1; }; set -- o; f; echo $1; f 2>&1 > /dev/null; { f; } > /dev/null; echo q
CASE
t <<'CASE'
true && false || echo or; false && echo no; echo $?; true || echo no; ! true || echo neg; (true; false) || echo sub
CASE
t <<'CASE'
x=5; [ $x -gt 3 -a $x -lt 9 ] && echo in; [ ! $x = 5 ] || echo eq; [ -n "$x" ] && [ -z "$y" ] && echo z; test -d /tmp && echo d
CASE
t <<'CASE'
[ -e "$nope" ]; echo $?; [ -n $nope ]; echo $?; [ -n "$nope" ]; echo $?; [ $nope ]; echo $?
CASE
t <<'CASE'
f() { return 3; }; f; x=$?; echo $x; f || y=$?; echo $y; if ! f; then echo $?; fi; f && true; echo $?
CASE
t <<'CASE'
export A=1; (export A=2; sh -c 'echo $A'); sh -c 'echo $A'; A=3 sh -c 'echo $A'; echo $A; env -i sh -c 'echo ${A-none}'
CASE
t <<'CASE'
exec 3>&1; x=$(echo cap; echo side >&3); echo "x=$x"; exec 3>&-; (echo a; echo b >&2) 2>&1 >/dev/null; { echo c >&2; } 2>&1 | cat
CASE
t <<'CASE'
read x y < <(echo 1 2); echo $y; wc -l < <(seq 5); while read a; do s=$((s+a)); done < <(seq 4); echo $s
CASE
t <<'CASE'
x=10; while [ $x -gt 7 ]; do x=$((x-1)); case $x in 8) continue;; esac; echo $x; done; until false; do break; done; echo $?
CASE
t <<'CASE'
echo $(( 1 == 1 ? 2 : 3 )) $(( (2+3)*4 )) $(( 7 / 2 )) $(( 1 << 4 )) $(( 6 & 3 )) $(( ~0 )); a=3; echo $(( a *= 2 )) $a; echo $(( a == 6 && a != 5 ))
CASE
t <<'CASE'
f() { [ "$1" -le 0 ] && return; echo $1; f $(($1-1)); }; f 3; fact(){ if (( $1 <= 1 )); then echo 1; else echo $(( $1 * $(fact $(($1-1))) )); fi; }; fact 5
CASE
t <<'CASE'
set -f; echo *; set +f; set -- *; echo $1; set -o noglob; echo *; set +o noglob; set -v 2>/dev/null; set +v
CASE
t <<'CASE'
trap 'rm -f tmp; echo cleaned' EXIT INT TERM; touch tmp; (exit 2); echo $?; exit 3
CASE
t <<'CASE'
x=$'line1\nline2'; echo "$x" | while IFS= read -r l; do echo "[$l]"; done; echo "${x%%$'\n'*}"; [[ $x == *$'\n'* ]] && echo nl
CASE
t <<'CASE'
a=([3]=x [1]=y); echo ${!a[@]} ${a[3]} ${#a[@]} "${a[@]}"; a+=(z); echo ${!a[@]}; a[10]=q; echo ${#a[@]} ${a[-1]} ${a[-7]}; unset 'a[-1]'; echo ${!a[@]}
CASE
t <<'CASE'
a=(p q r s); unset 'a[1]'; echo ${!a[@]} ${#a[@]} ${a[2]}; for i in "${!a[@]}"; do echo $i=${a[i]}; done; a=("${a[@]}"); echo ${!a[@]}
CASE
t <<'CASE'
a=([2]=c [5]=f [7]=h); echo "${a[@]:2:1}" "${a[@]:3:1}" "${a[@]: -1}" "${a[@]: -3:2}" "${a[@]:0}" "[${a[@]:8}]" "[${a[@]: -9}]"
CASE
t <<'CASE'
a[9999999999]=1; echo ${#a[@]} ${!a[@]}; ((a[5]++)); echo ${a[5]}; unset 'a[@]'; echo ${#a[@]}
CASE
t <<'CASE'
a=(1 2 3); [[ -v a[1] ]] && echo y; unset 'a[1]'; [[ -v a[1] ]] || echo n; [[ -v a[@] ]] && echo all; [[ -v a ]] && echo a; unset 'a[0]'; echo "[$a]" ${a-none}; [[ -v a ]] || echo no0
CASE
t <<'CASE'
f(){ local a=([5]=v); echo ${!a[@]}; }; a=(g); f; echo ${!a[@]} $a; declare -A m; m[x]=1; unset 'm[x]'; echo ${#m[@]}
CASE
t <<'CASE'
printf '%s\n' "${PIPESTATUS[@]}"; false | true | (exit 3); echo "${PIPESTATUS[@]}"; mapfile -t l < <(printf 'a\nb\n'); echo ${!l[@]}; read -a r <<< "x y"; echo ${!r[@]}
CASE
t <<'CASE'
a=(5 6 7); i=0; while [ $i -lt ${#a[@]} ]; do echo ${a[$i]}; i=$((i+1)); done; echo $((a[0]+a[2])) $((a[-1])); x=${a[1]}; echo $x; echo "${a[*]/#/p}" "${a[@]/%/s}"
CASE
t <<'CASE'
f(){ trap "echo E" ERR; false; g; }; g(){ false; :; }; f; echo -; false; g
CASE
t <<'CASE'
trap "echo O" ERR; f(){ trap "echo E" ERR; false; }; f; false
CASE
t <<'CASE'
trap "echo O" ERR; f(){ false; trap - ERR; false; echo x; }; f; false; echo y
CASE
t <<'CASE'
trap "echo O" ERR; f(){ g; false; :; }; g(){ trap "echo G" ERR; false; }; f; echo -; false
CASE
t <<'CASE'
set -E; trap "echo O" ERR; f(){ false; (false); x=$(false); trap - ERR; false; echo x; }; f; false; echo y
CASE
t <<'CASE'
f(){ trap 'echo R' RETURN; echo in; }; f; g(){ echo g; }; g
CASE
t <<'CASE'
set -T; trap 'echo R' RETURN; f(){ echo in; }; f; set +T; f; trap - RETURN; f
CASE
