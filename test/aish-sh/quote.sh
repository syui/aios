# クォートの要る文字をさがす書き方 (libtool) と printf %q
fp() {
  r=$2
  while true; do
    case $r in
      *[\\\`\"\$]*)
        case $bk$r in
          :*|*[\[\*\?]*) r=sed; break ;;
        esac
        o=$IFS
        for c in '\' '`' '"' '$'; do
          set start "" ""
          r=dummy"$c$r$c"dummy
          IFS=$c
          for p in $r; do
            case $1 in
            quote) r="$r$3$2"; set quote "$p" "\\$c" ;;
            start) set first "" ""; r= ;;
            first) set quote "$p" "" ;;
            esac
          done
        done
        IFS=$o
        ;;
      *) ;;
    esac
    break
  done
  u=$r
  case $r in
    *[\[\~\#\^\&\*\(\)\{\}\|\;\<\>\?\'\ \	]*|*]*|"") r=\"$r\" ;;
  esac
}
bk=false; fp false '-DP="jq 1.8.1"'; echo "1 $r"
IFS=" 	
"; fp false '-DP="jq 1.8.1"'; echo "2 $r"
g() { fp "$1" "$2"; echo "3 $r"; }; g false '-DP="jq 1.8.1"'
a='-DV="a b 1.2"'
case $a in *[\[\~\#\^\&\*\(\)\{\}\|\;\<\>\?\'\ \	]*|*]*|"") echo 1 y;; *) echo 1 n;; esac
case 'a b' in *[\ ]*) echo 2 y;; *) echo 2 n;; esac
case 'a b' in *[\'\ \	]*) echo 3 y;; *) echo 3 n;; esac
case 'a]b' in *]*) echo 4 y;; *) echo 4 n;; esac
case 'ab' in *[\[\~\#\^\&\*\(\)\{\}\|\;\<\>\?\'\ \	]*|*]*|"") echo 5 y;; *) echo 5 n;; esac
case 'a"b' in *[\\\`\"\$]*) echo 6 y;; *) echo 6 n;; esac
printf -v x %q 'a b"c'; echo "7 $x"
test xyes = `(x=; printf -v x %q yes; echo x"$x") 2>/dev/null` && echo 8
printf -v x %q '~'; echo "9 $x"; printf '%q\n' "it's" '~a' 'a~' '$x' '' 'a	b' '-DV="a b 1.2"' 'a=b,c:d/e@f%g+h' 'é' '#a' 'a#' '{a,b}' '!x' '^' '[a]'
f() { IFS='"'; for p in $1; do echo "10 <$p>"; done; IFS=' 	
'; }; f 'dummy"-DV="a b"dummy'
IFS=\\; for p in 'a\b'; do echo "11 $p"; done; x='a\b'; for p in $x; do echo "12 <$p>"; done; IFS=' '
set start "" ""; echo "13 $1 $#"
for c in '\' '`' '"' '$'; do echo "14 $c"; done
printf '%q ' 'a=~b' 'x:~y' '~' '#' 'a #'; echo
