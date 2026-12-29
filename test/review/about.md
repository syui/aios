# test/review: aish の review が読む、aios の決まり

aish の道具 `review` (aish-git。shell/git/src/review.rs、doc/aish.md) は、変えたところを、書いた人とは別の Claude に見てもらう。
ここの紙は、そのとき渡すもの。aios を作る AI が、同じまちがいを 2 度しないための、覚え書きでもある。

| 紙 | だれが読むか |
|---|---|
| rules/*.md | みな。はじめの行の `paths:` (下にあるか、同じファイル) か `symbols:` (差分の中の名前) が当たるときだけ |
| look/*.md | 1 枚に 1 人。flow (流れ)、lock (ロックと競争)、harm (まわりへの害) |
| judge.md | 出てきた候補を確かめて、まちがいを落とし、重さを決める人 |

書くのは、ソースか doc で確かめた決まりだけ。1 行に 1 つ、どこを見れば確かめられるかをつける。CI がもう見ているもの
(test/kernel-json.py、test/lockless.py、test/framesize.py) は書かない。

育てかた: まちがった指摘が出たら judge.md に。見のがしたバグがあれば、そのバグでなく、もとの決まりを rules/ に。
決まりを足したら、昔のバグの入った commit をもう一度見せて、見つけられるかをくらべる (`review commit=COMMIT`)。写しに git の
歴史はないので、あとの直しは見えない。
