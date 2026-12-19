# ${x-word} ${x+word} の中のクォート。${1+"$@"} は autoconf の書き方
p() { printf '[%s]' "$@"; echo " $#"; }
set -- 'a b' c ''
p ${1+"$@"}; p "${1+"$@"}"; p x${1+"$@"}y; p ${9+"$@"}; p ${9-"$@"}; p "${9-$@}"; p ${9-$@}; p "${9:-x "$1" y}"
p ${u-a b}; p "${u-a b}"; p ${u-"a b"}; p ${u-'a b'}; p "${u-'a b'}"; p ${u-a\ b}; p "${u-a\}b}"; p ${u:-}; p ${u:-""}; p "${u:-}"
p ${1+x "$1" y}; p ${1:+"q"}z; p ${u-$1}; p "${u-$1}"; p ${u-`echo "m n"`}; p ${u-"$(echo "m  n")"}
y=${u-a b}; p "$y"; y=${u-"a  b"}; p "$y"; y="${u-"a  b"}"; p "$y"; p ${y+"$y"}
IFS=:; p ${u-a:b}; p ${u-"a:b"}; IFS=' 
'; HOME=/h; p ${u-~}; p "${u-~}"; p ${u-~/x}
cd /etc; p ${u-host*s}; p "${u-host*s}"; p ${u-"host*s"}
set --; p ${1+"$@"}; p "${1+"$@"}"; p a ${u-"$@"} b; p "$@"; p ${1-none}
: ${v=a b}; p "$v"; p ${w="c  d"}; p "$w"; p ${w=z}; p ${#w} ${w%d} "${w%"d"}" "${w#c*}"
case 'a b' in ${u-"a b"}) echo m1;; esac; case ab in ${u-a*}) echo m2;; esac; case 'a*' in ${u-"a*"}) echo m3;; esac
for i in ${u-1 2 "3 4"}; do echo "<$i>"; done
cat <<E1
${u-"a  b"} ${u-'q'} ${v+"$v"} "${u-x}" ${u-\}}
E1
