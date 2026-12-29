// aios の Firefox の既定の設定 (/opt/c/lib/firefox/defaults/pref/aios-storage.js)。about:config で変えられる
//
// 履歴、Cookie、localStorage、IndexedDB などを書くたびに、ディスクに書き終わるまで待つことをしない (storage-sync-pref.patch。
// Android の Firefox の既定と同じ)。小さな書きこみのおそいディスク (USB メモリ、SD) では 1 回に何秒もかかり、localStorage を
// 使うページは、保存する場所の用意が終わるまで 1 分ほど白いままで、閉じるときも同じだけ待った。
// 書くのはカーネルが、あとで。電源が急に切れると、さいごの数秒のぶんがなくなるか、そのデータベースがこわれて作りなおしになる
// ことがある。パスワードと鍵 (logins.db、key4.db) はこれに入らず、いつも書き終わるまで待つ。
// もとのように待つなら true に
pref("storage.sqlite.sync.enabled", false);
