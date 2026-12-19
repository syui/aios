# 引数と配列のぜんぶ ($@ $* ${@:2} ${a[@]...}): 語の分かれ方と、要素のないとき
p() { printf '[%s]' "$@"; echo " $#"; }
f() { p "a \"x\" by "$@".
b"; p x$@y; p x$*y; p "x"$@; p $@"y"; p x${@}y; p x${*}y; p "x$@y"; p "x$*y"; p "x${@}y"; p "x${*}y"; p $@$@; p "$@$@"; p $@ z; p a$@; }
f; f no; f 'p q' r; f ''; f '' a; f a ''; f 'm n' '' o; f ' a ' ' b'; f 'host*' b
set -- 'p q' r ''; a=$@; p "$a"; a=$*; p "$a"; a="$@"; p "$a"; a="$*"; p "$a"; a=x$@y; p "$a"
IFS=:; set -- a:b 'c d' e; p $@; p $*; p x${@}y; p "$*"; p "$@"; a=$*; p "$a"; a=$@; p "$a"; a="$*"; p "$a"; p "x$*y"
IFS=; p $@; p $*; p "$*"; p x$@y; IFS=' 	
'
unset IFS; p $@; p "$*"
for i in x$@y; do echo "<$i>"; done
case "$*" in 'a:b c d e') echo c1;; esac; case $* in 'a:b c d e') echo c2;; esac; case x$@y in 'xa:b c d ey') echo c3;; esac

IFS=' 	
'
set --; p "${@}"; p "$@"; p ${@}; p "${*}"; p x"${@}"; set -- 1 2; p "${@}"; p "${@:1}" "${@:2}x"; p ${@:1}y
a=(1 '2 3' ''); p x${a[@]}y; p x${a[*]}y; p "x${a[@]}y"; b=${a[@]}; p "$b"; b=${a[*]}; p "$b"; a=(); p "${a[@]}"; p x"${a[@]}"
IFS=,; a=(1 '2 3' 4); b=${a[@]}; p "$b"; b=${a[*]}; p "$b"; b="${a[*]}"; p "$b"; p ${a[*]}
p() { printf '[%s]' "$@"; echo " $#"; }
t() { p "${@:2}"; p "${@:1:2}"; p "${@: -1}"; p "${@: -2:1}"; p "${@:9}"; p "x${@:2}y"; p ${@:2}; p "${*:2}"; p "${@:$#}"; p "${@::1}x"; p "${@:1:0}"
  p "${@/a/b}"; p "${@#a}"; p "${@%b}"; p "${@^^}"; p "${@@Q}"; p "${@:-d}"; p "${@-d}"; p "${@:+s}"; p "${@+"$@"}"; p ${@+"$@"}; p "${#@}" "${#*}"; p "${*/a/b}"; }
t 'a b' c 'ab ab'; t; t ''; t '' a; t 'x*'
shift_all() { while [ $# -gt 0 ]; do p "$@"; shift; done; }; shift_all 1 '' 3
a=(); p "${a[@]}"; p "${a[@]}" z; p "x${a[@]}"; p "${a[*]}"; p ${a[@]}; p "${a[@]-d}"; p "${a[@]+"${a[@]}"}"; p ${a[@]+"${a[@]}"}; p "${a[@]:-d e}"; p "${a[@]:1}"
a=('1 2' '' 3); p "${a[@]+"${a[@]}"}"; p ${a[@]+"${a[@]}"}; p "${a[@]:-d}"; p "${a[@]:1}"; p "${a[@]: -1}"; p "${a[@]: -9}"; p "${a[@]::2}"; p "${a[@]:1:1}x"; p "${a[*]:0:2}"; p "${a[@]/#/-}"; p "${a[@]%2}"; p "${#a[@]}" "${#a}" "${a[-1]}" "${a[1]}"
declare -A m; m[k]='v w'; p "${m[@]}"; p ${m[@]}; p "${!m[@]}"; p "${#m[@]}"; p "${m[@]+y}"; p "${m[k]}"
x=s; p "${x[@]}"; p "${x[*]}z"; p "${u[@]}"; p "${u[@]-n}"
set -u; b=(); p "${b[@]}"; set --; p "$@"; p "${@}"
args=(-a "b c"); cmd=(p "${args[@]}" "${b[@]}" end); "${cmd[@]}"
args+=("d e"); p "${args[@]}"; c=("${args[@]:1}"); p "${c[@]}"; y=${args[@]:1}; p "$y"; for i in "${args[@]}"; do echo "<$i>"; done
(p "${@?none}") 2>/dev/null; echo "rc $?"
set --; n() { echo "$1: $(p "${@:2}")"; }
echo 1; p "${@/a/b}"; echo 2; p "${@#a}"; echo 3; p "${@:-d}"; echo 4; p "${@:+s}"; echo 5; p "${@+"$@"}"; echo 6; p "${@+s}"; echo 7; p "${1+s}"; echo 8; p "${u+s}" ; echo 9; p "${*+s}"; echo 10; p "${*}"; a=(); echo 11; p "${a[@]+x}"; echo 12; p "${a[@]+"${a[@]}"}"; echo 13; p "${a[*]+x}"; echo 14; p "${a[@]:+x}"; echo 15; p "${*:1}"; echo 16; p "${a[*]:0}"; echo 17; p "${a[*]/a/b}"; echo 18; p "${*/a/b}"
