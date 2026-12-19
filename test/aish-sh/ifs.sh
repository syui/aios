# IFS で分ける (空白と、空白でない区切り。read -a も)
t() { IFS=$2; for p in $1; do printf '<%s>' "$p"; done; IFS=' 	
'; echo; }
t 'd"x"y""d' '"'
t '"x"' '"'
t 'x""' '"'
t '""' '"'
t 'a::b:' ':'
t ':a' ':'
t ' a  b ' ' '
t ' a : b : ' ' :'
t 'a : : b' ': '
t '::' ':'
t '' ':'
t ':' ':'
v=a:b; IFS=:; set -- x$v"y"$v; printf '[%s]' "$@"; echo; e=; set -- $e$e; echo $#; set -- "$e"$v; printf '[%s]' "$@"; echo; w=:; set -- a$w$w"b"; printf '[%s]' "$@"; set -- $w"b"; printf '[%s]' "$@"; set -- a$w; printf '[%s]' "$@"; echo
IFS=' 
'; v=' a b '; set -- x$v"y"; printf '[%s]' "$@"; set -- "x"$v; printf '[%s]' "$@"; set -- $v$v; printf '[%s]' "$@"; echo
IFS=,; set -- 'p q' r; echo "$*" $*; a=(1,2 3); printf '[%s]' ${a[@]} "${a[*]}"; echo; unset IFS; v=' a	b '; set -- $v; echo $#
read a b c <<< "x  y  z w "; echo "[$a][$b][$c]"; IFS=: read a b c <<< "x::z:w:"; echo "[$a][$b][$c]"; IFS=: read -r a b <<< "x:"; echo "[$a][$b]"; IFS=: read -ra q <<< "a::b:"; echo ${#q[@]}
