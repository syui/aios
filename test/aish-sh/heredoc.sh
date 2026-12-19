# ヒアドキュメントの中と、"..." の中の $( ) と ` `
v="a b"; q='s/a/X/'
cat <<E1
1 x='`echo "$v" | sed "$q"`'
2 x='$(echo "$v" | sed "$q")'
3 "`echo "$v"`" "$(echo "$v")"
4 `echo \"q\"` `echo "\$v"` `echo '$v'`
5 \`no\` \$v \\ \" "
6 ${v+"q"} ${v:-"$q"} ${none-"d e"}
E1
echo '7' "`echo "$v" | sed "$q"`"
echo "8 `echo \"$v\"` `echo \"\$v\"`"
x='$(y)'; eval "z='`echo "$v" | sed "$q"`'"; echo "9 $z"
cat <<E1
10 `sed "s/a/'/" <<E2
a"b
E2
`
E1
set -- p "q r"
cat <<E1
11 $@ "$@" $* $# ${1} "${2}" it's "x
12 a\
b \`x\` \a \' $((1+2)) $(( (2) * 3 )) $[4+1]
13 $(cat <<E2
in "$v" `echo "n $v"`
E2
)
14 ${v/a/"Z"} ${v#"a "} ${#v} ${v%b}"
15 $(echo ")" '"') $(case x in x) echo "c d";; esac)
E1
n() { cat; }; n <<-E1 | tr a-z A-Z
	tab "$v"
	E1
cat <<'E1'
16 $v `x` \$ "
E1
echo "17 `echo "\"x\"" \"y\"`" `echo "\"x\"" \"y\"`
echo "18 `echo '\$v' "\\$v" \\\\`"
: ${u:=`echo "d  e"`}; echo "19 $u"
while read -r l; do echo "20 [$l]"; done <<E1
$v "$v"
`printf '%s\n' "x y" z`
E1
