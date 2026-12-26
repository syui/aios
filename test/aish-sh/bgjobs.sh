# うしろで動かした子は、終わったら、wait がなくてもひきとる (ゾンビを残さない)。ステータスは、あとの wait が知っている
z() { ps -axo ppid=,stat= | awk -v p=$$ '$1 == p && $2 ~ /^Z/ { n++ } END { print n + 0 }'; }
i=0
while [ $i -lt 30 ]; do true & i=$((i + 1)); done
sleep 1
echo "1 $(z)"
(exit 7) & a=$!
(exit 8) & b=$!
sleep 0.5
echo "2 $(z)"
wait $a; echo "3 $?"
wait $b; echo "4 $?"
# 多くても、みなのステータスがわかる
p=
i=0
while [ $i -lt 150 ]; do (exit $((i % 5))) & p="$p $!"; i=$((i + 1)); done
sleep 0.5
n=0
for q in $p; do wait $q; n=$((n + $?)); done
echo "5 $n"
# wait -n は、終わったものを 1 つずつ
wait; echo "6 $?"
(exit 3) & sleep 0.3; (exit 4) & sleep 0.3; wait -n; r=$?; wait -n; echo "7 $((r + $?))"
kill %9 2>/dev/null; echo "8 $?"
# パイプラインと、コマンド置換のあいだに終わったもの
(exit 5) | (exit 6) & c=$!
x=$(sleep 0.3; echo sub)
echo "9 $x $(z)"
wait $c; echo "10 $?"
