# $( ) の終わり: case、コメント、ヒアドキュメント、かっこの入ったクォート
echo $(echo a # it's a ) comment
echo b)
echo "$(cat <<EOF
it's ) "open {a,b}
EOF
)" end
x=$(cat <<'EOF'
don't ) $(
EOF
echo after)
echo "$x"
echo $(cat <<-E
	tab ) x
	E
) done
echo $(
case x in
  # a comment with )
  x) echo in ;;
  *) echo out ;;
esac
) done
echo $(( 1 +
 (2 << 1) )) done
