" aish-vim が、動いている vim に送る関数 (main.rs。はじめての vim か、新しくなったときだけ)。答えは JSON の文字列
" 話すほうは 1 秒で待つのをやめるので、答えは g:aish_vim_answers にも残す (あとから取りにくる)
" 外で変わったファイルは読みなおし、スワップがある、Enter を、と聞いて止まらない。書くとき、遅いディスクを待たない
set autoread noswapfile shortmess+=A nofsync
if exists('+messagesopt') | set messagesopt=wait:0,history:500 | endif
" ここでも変えてあるファイルは、読みなおさずに覚えておく (AishVimSync)
augroup aish_vim
  autocmd!
  autocmd FileChangedShell * call AishVimOutside(expand('<afile>:p'))
  autocmd BufWritePost * call AishVimWrote(expand('<afile>:p'))
  autocmd BufReadPost * call AishVimMark(expand('<afile>:p'))
  if exists('##ModeChanged')
    execute "autocmd ModeChanged *:[vV\<C-v>]* let b:aish_vim_tick = b:changedtick"
    execute "autocmd ModeChanged [vV\<C-v>]*:* call AishVimSelected()"
  endif
augroup END
function! AishVimOutside(file)
  let both = getbufvar(a:file, '&modified')
  if both && v:fcs_reason ==# 'conflict' | call add(g:aish_vim_both, a:file) | endif
  let v:fcs_choice = both ? '' : v:fcs_reason ==# 'deleted' ? '' : 'reload'
endfunction
let g:aish_vim_both = []
let g:aish_vim_errors = get(g:, 'aish_vim_errors', [])
let g:aish_vim_checks = get(g:, 'aish_vim_checks', {})
let g:aish_vim_check_n = get(g:, 'aish_vim_check_n', 0)
" 外で変わったファイルを読みなおす。書く前 (a:ex が w など) に、外でもここでも変えたものがあれば、書かない (vim は聞いて止まる)
function! AishVimSync(ex)
  silent! checktime
  let both = filter(uniq(sort(g:aish_vim_both)), {_, f -> getbufvar(f, '&modified')})
  let g:aish_vim_both = both
  if empty(both) || !AishVimWrites(a:ex) | return | endif
  if a:ex =~# '!'
    " w! でも聞くので、外のものを読んでから、ここのものに戻しておく
    for f in both
      let mine = getbufline(f, 1, '$')
      call AishVimOpen(f, 0)
      silent edit!
      silent call deletebufline('%', 1, '$')
      call setline(1, mine)
    endfor
    let g:aish_vim_both = []
  else
    throw both[0] . ' was changed outside too: ex "e!" takes that one (your changes here are lost), "w!" keeps yours'
  endif
endfunction
function! AishVimWrites(ex)
  return a:ex =~# '^\s*\(w\|wa\|wall\|wq\|wqa\|x\|xa\|up\|update\)!\?\s*$'
endfunction
function! AishVim(a)
  let g:aish_vim_busy = 1
  let r = {}
  let seen = []
  if get(a:a, 'pace', 0) > 0 | call AishVimSay('書いている', 'Busy', 0) | endif
  try
    call AishVimSync(get(a:a, 'ex', ''))
    if has_key(a:a, 'file')
      call AishVimOpen(a:a.file, get(a:a, 'at', 0))
    endif
    call AishVimTry(get(a:a, 'edits', []), r)
    let clock = {'at': reltime(), 'ms': 0, 'pace': get(a:a, 'pace', 0)}
    for e in get(a:a, 'edits', [])
      if has_key(e, 'file') | call AishVimOpen(e.file, 0) | endif
      call add(seen, AishVimEdit(e.old, e.new, clock))
      call AishVimGlow(seen[-1].at, seen[-1].changed)
    endfor
    if !empty(seen) | call AishVimSay('直した: ' . len(seen) . ' か所', 'New', 1500) | endif
    if has_key(a:a, 'ex')
      let out = trim(execute(a:a.ex), "\n")
      " 書いたことは、modified がないのでわかる
      if !AishVimWrites(a:a.ex) | let r.out = out | endif
    endif
    if has_key(a:a, 'run')
      call AishVimRun(a:a.run, get(a:a, 'live', v:false))
    endif
  catch
    call AishVimSay('', '', 0)
    let r.error = substitute(v:exception, '^Vim\((\a\+)\)\?:', '', '')
  endtry
  " 見るだけなら描きなおさない (:! で出たものを消してしまう)
  if has_key(a:a, 'edits') || has_key(a:a, 'ex') || has_key(a:a, 'file') || has_key(a:a, 'run') | redraw | endif
  let g:aish_vim_used = [a:a.by, localtime()]
  " さいごに終わった確かめの番号、動いている確かめがあるか、run (0 まだ、1 終わった、2 動いている)
  let r.check = [g:aish_vim_check_n, empty(filter(values(g:aish_vim_checks), 'v:val.running')) ? v:false : v:true,
        \ !exists('g:aish_vim_run') ? 0 : g:aish_vim_run.running ? 2 : 1]
  let r.file = expand('%:p')
  let r.mode = mode(1)
  let r.modified = &modified ? v:true : v:false
  let r.line = line('.')
  let r.col = col('.')
  let r.lines = line('$')
  let chosen = AishVimChosen(has_key(a:a, 'keys'))
  if !empty(chosen) | let r.selected = chosen | endif
  if !empty(seen)
    let r.parts = seen
  else
    let from = get(a:a, 'from', line('w0'))
    let r.parts = [{'file': r.file, 'from': from, 'text': getline(from, get(a:a, 'to', line('w$')))}]
  endif
  let r = json_encode(r)
  let g:aish_vim_answers = [[a:a.id, r]] + get(g:, 'aish_vim_answers', [])[: 2]
  unlet g:aish_vim_busy
  return r
endfunction
" ソースの窓で file を開いて at 行目へ (動かしたものの窓には開かない)
function! AishVimOpen(file, at)
  if &buftype !=# '' || &previewwindow
    let w = filter(range(1, winnr('$')), {_, n -> getbufvar(winbufnr(n), '&buftype') ==# ''})
    if empty(w) | topleft new | else | execute w[0] . 'wincmd w' | endif
  endif
  if expand('%:p') !=# fnamemodify(a:file, ':p') | execute 'drop' fnameescape(a:file) | endif
  if a:at > 0
    call cursor(a:at, 1)
    normal! ^zz
  endif
endfunction
" edits を、先に写しの上でためす (ぜんぶか、なにもしないか)。だめなら r.bad に何番目か。ぴったりのところがないときは、そのときの
" 中身を r.lost に (main.rs が、字下げのちがいや ... で探して、もう 1 度)
function! AishVimTry(edits, r)
  let [b, text] = [bufnr(), {}]
  for n in range(len(a:edits))
    let [e, a:r.bad] = [a:edits[n], n]
    if has_key(e, 'file')
      let b = bufadd(e.file)
      call bufload(b)
    endif
    let name = bufname(b) ==# '' ? 'the buffer' : fnamemodify(bufname(b), ':.')
    let t = has_key(text, b) ? text[b] : join(getbufline(b, 1, '$'), "\n") . "\n"
    let i = e.old ==# '' ? 0 : stridx(t, e.old)
    if e.old ==# ''
      if t !=# "\n" | throw 'old is empty, but ' . name . ' is not' | endif
      let t = ''
    elseif i < 0
      let a:r.lost = strlen(t) < 4000000 ? t : ''
      throw 'old is not in ' . name
    endif
    let at = [i]
    while e.old !=# '' && stridx(t, e.old, at[-1] + 1) >= 0 && len(at) < 10
      call add(at, stridx(t, e.old, at[-1] + 1))
    endwhile
    if len(at) > 1 | throw 'old is in ' . name . ' more than once: lines ' . join(map(at, {_, x -> count(strpart(t, 0, x), "\n") + 1}), ', ') | endif
    let t = strpart(t, 0, i) . e.new . strpart(t, i + strlen(e.old))
    let text[b] = t =~# '\n$' ? t : t . "\n"
  endfor
  if has_key(a:r, 'bad') | unlet a:r.bad | endif
endfunction
" old (ぴったり 1 つあることは AishVimTry が見た) を new に。変わった行だけを書くので、u 1 回で戻り、ほかの行のしるしも残る
" 答えは、変わったところとまわり 2 行 (長ければ、頭と終わりだけ)
function! AishVimEdit(old, new, clock)
  " ここで undo を区切る (:help undo-break)。まえに変えたものは、つぎの u で
  let &g:undolevels = &g:undolevels
  let was = getline(1, '$')
  let text = a:old ==# '' ? '' : join(was, "\n") . "\n"
  let i = a:old ==# '' ? 0 : stridx(text, a:old)
  let text = strpart(text, 0, i) . a:new . strpart(text, i + strlen(a:old))
  let now = split(text, "\n", 1)
  if len(now) > 1 && now[-1] ==# '' | call remove(now, -1) | endif
  let most = min([len(was), len(now)])
  let p = 0
  while p < most && was[p] ==# now[p] | let p += 1 | endwhile
  let s = 0
  while s < most - p && was[-1 - s] ==# now[-1 - s] | let s += 1 | endwhile
  let gone = len(was) - s - p
  let come = len(now) - s - p
  let both = min([gone, come])
  if a:clock.pace > 0 | call cursor(min([p + 1, line('$')]), 1) | call AishVimTick(a:clock, 200) | endif
  if gone > both | silent call deletebufline('%', p + both + 1, p + gone) | endif
  for k in range(come)
    if k >= both | call append(p + k, '') | endif
    if a:clock.pace > 0
      call AishVimType(p + k + 1, k < both ? was[p + k] : '', now[p + k], a:clock)
    else
      call setline(p + k + 1, now[p + k])
    endif
  endfor
  if a:clock.pace <= 0 | call cursor(min([p + 1, line('$')]), 1) | endif
  let [a, b] = [max([1, p - 1]), min([line('$'), p + come + 2])]
  let r = {'file': expand('%:p'), 'at': p + 1, 'changed': come, 'from': a, 'text': getline(a, b)}
  if b - a > 16
    let r.text = getline(a, a + 4)
    let r.more = b - 4
    let r.tail = getline(b - 4, b)
  endif
  return r
endfunction
" 打って見せるときの時計を ms 進めて、その時刻まで見せておく。描くのがおそい機械 (録画や GPU で重いときも) で遅れていれば、
" 描かずに先へ (main.rs の待つ時間をこえないように)
function! AishVimTick(clock, ms)
  let a:clock.ms += a:ms
  if AishVimLeft(a:clock) < 0 | return | endif
  redraw
  let left = AishVimLeft(a:clock)
  if left > 0 | execute 'sleep' left . 'm' | endif
endfunction
function! AishVimLeft(clock)
  return a:clock.ms - float2nr(reltimefloat(reltime(a:clock.at)) * 1000)
endfunction
" n 行目の was を now に: ちがうところだけ消して、1 文字ずつ打って見せる
function! AishVimType(n, was, now, clock)
  let a = split(a:was, '\zs')
  let b = split(a:now, '\zs')
  let most = min([len(a), len(b)])
  let p = 0
  while p < most && a[p] ==# b[p] | let p += 1 | endwhile
  let s = 0
  while s < most - p && a[-1 - s] ==# b[-1 - s] | let s += 1 | endwhile
  " 字下げは一度に (打っているところだけを見せる)
  let p = max([p, min([strchars(matchstr(a:now, '^\s*')), len(b) - s])])
  let tail = join(b[len(b) - s :], '')
  if p >= len(b) - s | call setline(a:n, a:now) | endif
  for k in range(p, len(b) - s)
    let head = k > 0 ? join(b[: k - 1], '') : ''
    call setline(a:n, head . tail)
    call cursor(a:n, strlen(head) + 1)
    call AishVimTick(a:clock, a:clock.pace)
  endfor
endfunction
" ---- 見ている人のために ----
" 変えた行を、少しのあいだ光らせる
function! AishVimGlow(at, count)
  if a:count < 1 | return | endif
  call prop_add(a:at, 1, {'type': AishVimColor('New'), 'end_lnum': a:at + a:count - 1, 'end_col': strlen(getline(a:at + a:count - 1)) + 1})
  if exists('g:aish_vim_glow') | call timer_stop(g:aish_vim_glow) | endif
  let g:aish_vim_glow = timer_start(1500, {_ -> AishVimDim()})
endfunction
function! AishVimDim()
  for b in getbufinfo({'bufloaded': 1}) | silent! call prop_remove({'type': 'AishVimNew', 'bufnr': b.bufnr, 'all': v:true}) | endfor
endfunction
" AishVimNew (直したところ、よし)、AishVimError、AishVimWarning、AishVimBusy の色と、text prop の種類
" vim は、端末が暗いか明るいかを知らないことがあるので、字も地も決めておく
function! AishVimColor(what)
  let name = 'AishVim' . a:what
  if !hlexists(name)
    execute 'highlight default' name {'New': 'ctermfg=15 ctermbg=28 guifg=#ffffff guibg=#1e6b2e', 'Error': 'ctermfg=15 ctermbg=124 guifg=#ffffff guibg=#a01818',
          \ 'Warning': 'ctermfg=16 ctermbg=178 guifg=#000000 guibg=#d0a020', 'Busy': 'ctermfg=15 ctermbg=240 guifg=#ffffff guibg=#585858'}[a:what]
  endif
  if empty(prop_type_get(name)) | call prop_type_add(name, {'highlight': name}) | endif
  return name
endfunction
" 右上のすみに、いましていることを (ms のあいだ。0 なら、つぎに言うまで)
function! AishVimSay(text, what, ms)
  if exists('g:aish_vim_say') | call popup_close(g:aish_vim_say) | endif
  if a:text ==# '' | return | endif
  let g:aish_vim_say = popup_create(' ' . a:text . ' ', extend({'line': 1, 'col': &columns, 'pos': 'topright', 'wrap': 0, 'highlight': AishVimColor(a:what)}, a:ms > 0 ? {'time': a:ms} : {}))
endfunction
" 実演 (demo.rs) のために: file ('' なら、いまのもの) の中身と、さいごに動かしたものの出力
function! AishVimText(file)
  let b = a:file ==# '' ? bufnr() : bufadd(a:file)
  call bufload(b)
  return json_encode({'file': bufname(b) ==# '' ? '' : fnamemodify(bufname(b), ':p'), 'text': join(getbufline(b, 1, '$'), "\n") . "\n",
        \ 'ran': join(get(get(g:, 'aish_vim_run', {}), 'out', [])[-99 :], "\n")})
endfunction
" file を開いて、from 行目 (0 なら動かない) から to 行目までが見えるように (はみ出していれば、まんなかに)。from 行目の col は、端末のどこか
function! AishVimSpot(file, from, col, to)
  if a:file !=# '' | call AishVimOpen(a:file, 0) | endif
  let at = {'row': 0, 'col': 0}
  if a:from > 0
    call cursor(a:from, a:col)
    silent! normal! zv
    if a:from < line('w0') || a:to > line('w$')
      call winrestview({'topline': max([1, a:from - max([0, (winheight(0) - (a:to - a:from + 1)) / 2])])})
    endif
    redraw
    let at = screenpos(0, a:from, a:col)
  else
    redraw
  endif
  return json_encode({'row': at.row, 'col': at.col, 'lines': &lines, 'columns': &columns, 'last': line('w$'), 'pid': getpid()})
endfunction
" 人が選んだところ: 選んでいるあいだは、いつも。やめたあとなら、そこを変えていなければ、1 度だけ
function! AishVimSelected()
  " 選びはじめたときの番号と (d などは、消してからここに来る)
  let g:aish_vim_selected = {'buf': bufnr(), 'tick': get(b:, 'aish_vim_tick'), 'kind': visualmode()}
endfunction
function! AishVimChosen(mine)
  if mode() =~# "^[vV\<C-v>]"
    let [a, b, kind] = [getpos('v'), getpos('.'), mode()]
  else
    let was = get(g:, 'aish_vim_selected', {})
    let g:aish_vim_selected = {}
    if empty(was) || a:mine || was.buf != bufnr() || was.tick != b:changedtick | return {} | endif
    let [a, b, kind] = [getpos("'<"), getpos("'>"), was.kind]
  endif
  if !exists('*getregion') || a[1] == 0 | return {} | endif
  let text = getregion(a, b, {'type': kind})
  let [a, b] = sort([a[1], b[1]], 'n')
  return {'lines': a == b ? a : a . '-' . b, 'text': join(text[: 99], "\n") . (len(text) > 100 ? "\n..." : '')}
endfunction
" ---- run: コマンドを下の窓で動かす ----
" g:aish_vim_run: cmd、out (行の並び)、running、status、ms、errors。live で動かしたものなら buf (端末の窓のバッファ) も
function! AishVimRun(cmd, live)
  call AishVimStop()
  call AishVimSync('wa')
  " 変えたものを、みな書いてから
  silent! wall
  for b in getbufinfo({'bufmodified': 1})
    if b.name !=# '' && getbufvar(b.bufnr, '&buftype') ==# '' | throw 'could not write ' . b.name | endif
  endfor
  " ビルドするものなら、うしろの確かめはやめる (同じことをするので。cargo は、終わるのを待ってしまう)
  if a:cmd =~# '\<\(cargo\|rustc\|make\|ninja\|cc\|gcc\|clang\|go\)\>' | call AishVimCheckStop() | endif
  let g:aish_vim_errors = []
  call AishVimMarks()
  let r = {'cmd': a:cmd, 'at': reltime(), 'out': [], 'shown': 0, 'tick': 0, 'running': v:true, 'closed': 0, 'errors': []}
  let g:aish_vim_run = r
  call AishVimLiveClose()
  if a:live | return AishVimLive(r) | endif
  call AishVimRunWindow()
  let r.job = job_start(['/bin/sh', '-c', a:cmd], {'in_io': 'null', 'err_io': 'out', 'env': {'NO_COLOR': '1'},
        \ 'out_cb': {_, l -> AishVimOut(r, l)}, 'close_cb': {_ -> AishVimEnd(r, 'closed', 1)}, 'exit_cb': {_, s -> AishVimEnd(r, 'status', s)}})
endfunction
function! AishVimRunWindow()
  let me = win_getid()
  let b = bufadd('aish://run')
  if empty(win_findbuf(b)) || bufwinid(b) < 0
    execute 'silent botright' max([5, &lines / 3]) . 'split'
    execute 'silent buffer' b
    setlocal buftype=nofile bufhidden=hide noswapfile nobuflisted nonumber norelativenumber nocursorline nolist signcolumn=no winfixheight
    let &l:statusline = '%{AishVimState()}'
    call win_gotoid(me)
  endif
  silent call deletebufline(b, 1, '$')
endfunction
" 動く絵や、色のあるものは、本物の端末の窓で: ソースの右の半分 (せまければ、下の半分)。終わっても、つぎに動かすまで、そのまま見せておく
function! AishVimLive(r)
  if !has('terminal')
    let a:r.running = v:false
    throw 'live: this vim has no +terminal'
  endif
  let me = win_getid()
  call AishVimRunClose()
  execute 'silent' &columns >= 80 ? 'botright vertical ' . (&columns / 2) : 'botright ' . (&lines / 2) 'split'
  let a:r.buf = term_start(['/bin/sh', '-c', a:r.cmd], {'curwin': 1, 'norestore': 1, 'term_name': 'aish://live', 'term_kill': 'kill',
        \ 'close_cb': {_ -> AishVimEnd(a:r, 'closed', 1)}, 'exit_cb': {_, s -> AishVimEnd(a:r, 'status', s)}})
  let a:r.job = term_getjob(a:r.buf)
  setlocal nobuflisted bufhidden=wipe nonumber norelativenumber nocursorline nolist signcolumn=no
  let &l:statusline = '%{AishVimState()}'
  call win_gotoid(me)
endfunction
function! AishVimRunClose()
  for w in win_findbuf(bufnr('aish://run')) | call win_execute(w, 'silent! close') | endfor
endfunction
function! AishVimLiveClose()
  for b in filter(range(1, bufnr('$')), {_, b -> bufname(b) =~# '^aish://live'}) | execute 'silent! bwipeout!' b | endfor
endfunction
" 端末の窓に、いま見えているもの (終わっていれば、上に流れたものも)。頭と終わりのからの行は、なしで
function! AishVimScreen(buf)
  let all = term_getstatus(a:buf) =~# 'running' ? map(range(1, term_getsize(a:buf)[0]), {_, n -> term_getline(a:buf, n)}) : getbufline(a:buf, 1, '$')
  call map(all, {_, l -> substitute(l, '\s\+$', '', '')})
  while !empty(all) && all[-1] ==# '' | call remove(all, -1) | endwhile
  while !empty(all) && all[0] ==# '' | call remove(all, 0) | endwhile
  return all
endfunction
function! AishVimState()
  let r = get(g:, 'aish_vim_run', {})
  if empty(r) | return '' | endif
  return ' $ ' . r.cmd . (r.running ? '  ...' : '  [' . r.status . ']  ' . printf('%.1f s', r.ms / 1000.0))
endfunction
" 出た行をためて、40 ms ごとにまとめて見せる
function! AishVimOut(r, line)
  call add(a:r.out, substitute(a:line, '\e\[[0-9;?]*[ -/]*[@-~]\|\r$', '', 'g'))
  if !a:r.tick | let a:r.tick = timer_start(40, {_ -> AishVimShow(a:r)}) | endif
endfunction
function! AishVimShow(r)
  let a:r.tick = 0
  if a:r isnot get(g:, 'aish_vim_run', {}) | return | endif
  let b = bufnr('aish://run')
  " 画面には新しい 500 行まで
  let from = max([a:r.shown, len(a:r.out) - 500])
  silent call setbufline(b, a:r.shown == 0 ? 1 : len(getbufline(b, 1, '$')) + 1, a:r.out[from :])
  let a:r.shown = len(a:r.out)
  for w in win_findbuf(b) | call win_execute(w, 'normal! G0') | endfor
  redraw
endfunction
" 終わりは、プロセスが終わって、出口も閉じたとき (うしろに残ったものが出口を持ったままなら、0.3 秒だけ待つ)
function! AishVimEnd(r, what, value)
  let a:r[a:what] = a:value
  if !has_key(a:r, 'status') || !a:r.running | return | endif
  if !a:r.closed
    call timer_start(300, {_ -> AishVimEnd(a:r, 'closed', 1)})
    return
  endif
  if has_key(a:r, 'buf') && bufexists(a:r.buf)
    " 窓の中身がバッファに入るのは、この呼びだしのすぐあと
    if !has_key(a:r, 'settled')
      let a:r.settled = 1
      call timer_start(10, {_ -> AishVimEnd(a:r, 'closed', 1)})
      return
    endif
    let a:r.out = AishVimScreen(a:r.buf)
  endif
  let a:r.running = v:false
  let a:r.ms = float2nr(reltimefloat(reltime(a:r.at)) * 1000)
  if has_key(a:r, 'key') | return AishVimCheckEnd(a:r) | endif
  if a:r isnot get(g:, 'aish_vim_run', {}) | return | endif
  if a:r.tick | call timer_stop(a:r.tick) | endif
  if !has_key(a:r, 'buf') | call AishVimShow(a:r) | endif
  call AishVimRunErrors(a:r)
  redrawstatus!
  redraw
endfunction
" エラーの行の形。ないファイルの名前になったものは AishVimMark が落とす
function! AishVimForm()
  return join(['%Daish: cd %f', '%-Gerror: aborting due to %.%#', '%-Gerror: could not compile %.%#', '%-G%.%# warning%.%# emitted',
        \ '%Eerror[E%n]: %m', '%Eerror: %m', '%Wwarning: %m', '%C %#--> %f:%l:%c',
        \ '%Ethread %.%# panicked at %f:%l:%c:', '%Z%m',
        \ '%-G%f:%l:%c: note: %.%#', '%f:%l:%c: %trror: %m', '%f:%l:%c: %tarning: %m', '%f:%l:%c: %m',
        \ '%E  File "%f"\, line %l%.%#', '%f: line %l: %m', '%*\w: %f: line %l: %m', '%*\w: %f:%l: %m', '%*[ 	]%f:%l: %m', '%f:%l: %m'], ',')
endfunction
" コマンドの中の cd (cd DIR && cargo build) の行き先を順に。エラーのパスは、そこから見たものなので (%D)
function! AishVimCds(cmd)
  let [to, dir] = [[], getcwd()]
  for c in split(a:cmd, '[;&|()\n]\+')
    let d = matchstr(trim(c), '^cd\s\+[''"]\=\zs[^''"$`]\+')
    if d ==# '' | continue | endif
    let dir = simplify(d =~# '^[/~]' ? fnamemodify(d, ':p') : dir . '/' . d)
    call add(to, 'aish: cd ' . dir)
  endfor
  return to
endfunction
" 出たものから場所のある行を拾って、quickfix とソースの行の終わりに。しくじっていれば、はじめのところへ移る
function! AishVimRunErrors(r)
  let items = AishVimItems(AishVimCds(a:r.cmd) + a:r.out)
  call filter(items, {_, i -> a:r.status != 0 || i.type =~? '[ew]'})
  call setqflist([], ' ', {'items': items, 'title': a:r.cmd})
  let g:aish_vim_errors = map(copy(items), {_, i -> {'file': AishVimPath(i.bufnr), 'line': i.lnum, 'text': AishVimFirst(i.text), 'warning': i.type ==? 'w'}})
  call AishVimMarks()
  for i in items[: 99]
    call add(a:r.errors, AishVimPlace(AishVimPath(i.bufnr), i.lnum, i.col) . (i.type ==? 'w' ? 'warning: ' : '') . AishVimFirst(i.text))
  endfor
  if a:r.status != 0 && !empty(items)
    let bad = get(filter(copy(items), {_, i -> i.type !=? 'w'}), 0, items[0])
    call AishVimOpen(AishVimPath(bad.bufnr), bad.lnum)
    if bad.col > 0 | call cursor(bad.lnum, bad.col) | endif
    let a:r.at_error = 1
  endif
endfunction
function! AishVimItems(lines)
  return filter(getqflist({'lines': a:lines, 'efm': AishVimForm()}).items, {_, i -> i.valid && i.lnum > 0 && i.bufnr > 0 && filereadable(bufname(i.bufnr))})
endfunction
function! AishVimPath(buf)
  return fnamemodify(bufname(a:buf), ':p')
endfunction
function! AishVimFirst(text)
  return trim(split(a:text . ' ', "\n")[0])
endfunction
function! AishVimPlace(file, line, col)
  return fnamemodify(a:file, ':.') . ':' . a:line . (a:col > 0 ? ':' . a:col : '') . ': '
endfunction
" 行の終わりに見せるもの: g:aish_vim_errors (file、line、text、warning) を、開いているファイルに (あとから開けば、そのとき)
function! AishVimMarks()
  for b in getbufinfo({'bufloaded': 1}) | call AishVimMark(b.name) | endfor
endfunction
function! AishVimMark(file)
  let b = bufnr(a:file)
  if a:file ==# '' || b < 0 || getbufvar(b, '&buftype') !=# '' | return | endif
  for what in ['Error', 'Warning'] | silent! call prop_remove({'type': AishVimColor(what), 'bufnr': b, 'all': v:true}) | endfor
  let last = getbufinfo(b)[0].linecount
  let wide = get(get(getwininfo(bufwinid(b)), 0, {}), 'width', 80) - get(get(getwininfo(bufwinid(b)), 0, {}), 'textoff', 0)
  for e in filter(copy(g:aish_vim_errors), {_, e -> e.file ==# a:file && e.line <= last})[: 99]
    let line = getbufline(b, e.line)[0]
    let p = {'bufnr': b, 'type': e.warning ? 'AishVimWarning' : 'AishVimError', 'text': ' ' . e.text . ' '}
    " 行の終わりに入らなければ、すぐ下に (字下げをそろえて、折りかえして)
    if strdisplaywidth(line) + strdisplaywidth(p.text) + 2 <= wide
      call extend(p, {'text_align': 'after', 'text_padding_left': 2})
    else
      call extend(p, {'text_align': 'below', 'text_wrap': 'wrap', 'text_padding_left': strdisplaywidth(matchstr(line, '^\s*'))})
    endif
    call prop_add(e.line, 0, p)
  endfor
endfunction
function! AishVimStop()
  let r = get(g:, 'aish_vim_run', {})
  if get(r, 'running') && has_key(r, 'job') | call job_stop(r.job, 'kill') | endif
  return {}
endfunction
" run の様子。しくじった場所に移っていれば、そのまわりも
function! AishVimRan()
  let r = copy(get(g:, 'aish_vim_run', {}))
  if get(r, 'running') && has_key(r, 'buf') && bufexists(r.buf) | let r.out = AishVimScreen(r.buf) | endif
  let more = has_key(r, 'at_error') ? {'file': expand('%:p'), 'line': line('.'), 'col': col('.'),
        \ 'parts': [{'file': expand('%:p'), 'from': max([1, line('.') - 4]), 'text': getline(max([1, line('.') - 4]), line('.') + 4)}]} : {}
  return json_encode(extend(filter(r, {k, _ -> index(['cmd', 'out', 'running', 'status', 'ms', 'errors'], k) >= 0}), more))
endfunction
" ---- 保存したら、うしろで確かめる ----
" g:aish_vim_check: 0 なら、しない。文字なら、そのコマンドを、vim のいまのディレクトリで (エラーの行の形は run と同じ)
" g:aish_vim_checks: 確かめるもの (クレートか、ファイル) ごとに、いちばん新しい 1 つ: dir、cmd、running、status、ms、errors、bad、note、
" n (終わった順の番号 g:aish_vim_check_n)
function! AishVimWrote(file)
  let c = getbufvar(a:file, '&buftype') ==# '' ? AishVimChecker(a:file) : {}
  if empty(c) | return | endif
  " 1 つのコマンドで、なにもかも確かめるなら、ほかのものの結果はもう古い
  if type(get(g:, 'aish_vim_check', 1)) == v:t_string | call AishVimCheckStop() | endif
  if has_key(g:aish_vim_checks, c.key) | call AishVimCheckKill(g:aish_vim_checks[c.key]) | endif
  let g:aish_vim_checks[c.key] = extend(c, {'running': v:true, 'n': 0, 'out': [], 'err': [], 'closed': 0})
  " はじめるのは、vim の手があいてから (:wa でいくつも書いても 1 回)
  call timer_start(0, {_ -> AishVimCheckStart(c)})
endfunction
function! AishVimCheckKill(c)
  if a:c.running && has_key(a:c, 'job') | call job_stop(a:c.job, 'kill') | endif
endfunction
function! AishVimCheckStop()
  for c in values(g:aish_vim_checks) | call AishVimCheckKill(c) | endfor
  let g:aish_vim_checks = {}
  call AishVimSay('', '', 0)
endfunction
" なにで確かめるか。道具がなければ {} (なにもしない)
function! AishVimChecker(file)
  let my = get(g:, 'aish_vim_check', 1)
  if type(my) == v:t_string | return {'key': my, 'dir': getcwd(), 'cmd': ['/bin/sh', '-c', my]} | endif
  if empty(my) | return {} | endif
  let dir = fnamemodify(a:file, ':h')
  let ext = fnamemodify(a:file, ':e')
  if ext ==# 'rs' || fnamemodify(a:file, ':t') ==# 'Cargo.toml'
    let crate = AishVimAbove(dir, 'Cargo.toml')
    if crate !=# ''
      " JSON の中のパスはワークスペースの根から見たものなので、その場所を先に 1 行。テストがあれば、テストも
      let cmd = 'cargo locate-project --workspace --message-format plain && { grep -rqsE "^ *#\[(cfg\(test\)|test)\]" src tests && t=--tests || t=; exec cargo check --message-format=json $t; }'
      return !executable('cargo') ? {} : {'key': crate, 'dir': crate, 'rustc': 1, 'cmd': ['/bin/sh', '-c', cmd]}
    endif
    let kind = match(getbufline(a:file, 1, '$'), '^\s*\(pub \)\?\(async \)\?fn main\>') < 0 ? ['--crate-type=lib'] : []
    return !executable('rustc') ? {} : {'key': a:file, 'dir': dir, 'rustc': 1,
          \ 'cmd': ['rustc', '--edition=2024', '--error-format=json', '--emit=metadata', '--out-dir=' . fnamemodify(tempname(), ':h')] + kind + [a:file]}
  elseif ext =~# '^\(c\|cc\|cpp\|cxx\)$'
    let cc = get(filter(ext ==# 'c' ? ['cc', 'gcc', 'clang', 'zig'] : ['c++', 'g++', 'clang++', 'zig'], {_, x -> executable(x)}), 0, '')
    if cc ==# '' | return {} | endif
    if AishVimZig(cc)
      " zig は、-fsyntax-only だけだと、作っていないものを片づけようとして転ぶ
      let cmd = (cc ==# 'zig' ? ['zig', ext ==# 'c' ? 'cc' : 'c++'] : [cc]) + ['-c', '-o', fnamemodify(tempname(), ':h') . '/check.o']
    else
      " aios の /usr/include はからなので (doc/pkg.md の NoExtract)、musl のヘッダーで
      let cmd = [ext ==# 'c' && !filereadable('/usr/include/stdio.h') && executable('musl-gcc') ? 'musl-gcc' : cc, '-fsyntax-only']
    endif
    " -I や -D は、上のディレクトリの compile_flags.txt に 1 行 1 つ (clangd と同じ)
    let top = AishVimAbove(dir, 'compile_flags.txt')
    let flags = top ==# '' ? [] : filter(readfile(top . '/compile_flags.txt'), {_, l -> l =~# '\S'})
    return {'key': a:file, 'dir': top ==# '' ? dir : top, 'cmd': cmd + ['-Wall'] + flags + [a:file]}
  elseif ext ==# 'go'
    return !executable('go') ? {} : {'key': dir, 'dir': dir, 'cmd': ['go', 'vet', '.']}
  elseif ext ==# 'py'
    let py = "import sys\nf = sys.argv[1]\ntry: compile(open(f, 'rb').read(), f, 'exec')\nexcept SyntaxError as e: sys.exit('%s:%s:%s: error: %s' % (f, e.lineno, e.offset, e.msg))"
    return !executable('python3') ? {} : {'key': a:file, 'dir': dir, 'cmd': ['python3', '-c', py, a:file]}
  elseif ext ==# 'sh'
    let sh = matchstr(get(getbufline(a:file, 1), 0, ''), '^#!.*\<\zs\(ba\|da\|z\|k\)sh\>')
    return {'key': a:file, 'dir': dir, 'cmd': [executable(sh) ? sh : '/bin/sh', '-n', a:file]}
  endif
  return {}
endfunction
" zig か、zig を呼ぶだけの台本か (aios の base-devel の cc は、そう)
function! AishVimZig(cc)
  let p = exepath(a:cc)
  return p =~# '/zig$' || (getfsize(p) < 10000 && join(readfile(p, '', 60)) =~# '/zig ')
endfunction
" dir から上に、name のあるディレクトリ
function! AishVimAbove(dir, name)
  let d = a:dir
  while !filereadable(d . '/' . a:name)
    if d ==# fnamemodify(d, ':h') | return '' | endif
    let d = fnamemodify(d, ':h')
  endwhile
  return d
endfunction
function! AishVimCheckStart(c)
  let c = a:c
  if c isnot get(g:aish_vim_checks, c.key, {}) | return | endif
  let c.at = reltime()
  " すぐ終わるものは、言わない
  call timer_start(300, {_ -> c.running && c is get(g:aish_vim_checks, c.key, {}) ? AishVimSay('確かめている', 'Busy', 0) : 0})
  let c.job = job_start(c.cmd, {'in_io': 'null', 'cwd': c.dir, 'env': {'NO_COLOR': '1', 'LC_ALL': 'C.UTF-8'},
        \ 'out_cb': {_, l -> add(c.out, l)}, 'err_cb': {_, l -> add(c.err, l)},
        \ 'close_cb': {_ -> AishVimEnd(c, 'closed', 1)}, 'exit_cb': {_, s -> AishVimEnd(c, 'status', s)}})
endfunction
" 終わったら、見つかったものを行の終わりと quickfix に (カーソルは動かさない)。errors は AI むけ: エラーと、まだ言っていない
" 開いているファイルの warning
function! AishVimCheckEnd(c)
  let c = a:c
  if c isnot get(g:aish_vim_checks, c.key, {}) | return | endif
  let c.items = has_key(c, 'rustc') ? AishVimRustc(c) : AishVimPlain(c)
  let g:aish_vim_check_n += 1
  let c.n = g:aish_vim_check_n
  " ヘッダーが見つからないのは、コードのまちがいでなく、-I を知らないだけ
  let lost = filter(copy(c.items), {_, i -> !has_key(c, 'rustc') && i.text =~# 'No such file or directory\|file not found'})
  if !empty(lost)
    let c.note = 'not checked: ' . AishVimFirst(lost[0].text) . ' (-I and -D go in compile_flags.txt, one a line)'
    let c.items = []
  endif
  let told = get(g:, 'aish_vim_told', {})
  let g:aish_vim_told = told
  let [c.errors, c.bad, room] = [[], 0, 3000]
  for i in filter(copy(c.items), '!v:val.warning') + filter(copy(c.items), 'v:val.warning')
    let c.bad += !i.warning
    let line = AishVimPlace(i.file, i.line, i.col) . i.head
    if i.warning
      if has_key(told, i.file . i.text) || !bufloaded(i.file) | continue | endif
      let told[i.file . i.text] = 1
    endif
    let room -= strlen(line . i.more)
    if len(c.errors) < 20 | call add(c.errors, line . (room > 0 ? i.more : '')) | endif
  endfor
  " 場所の言えないもの (Cargo.toml が読めない、など) は、標準エラーをそのまま
  if c.status != 0 && c.bad == 0 && !has_key(c, 'note')
    let c.note = 'failed: ' . strpart(join(filter(c.err + (has_key(c, 'rustc') ? [] : c.out), {_, l -> l =~# '\S'}), "\n"), 0, 1500)
  endif
  let g:aish_vim_errors = []
  for x in values(g:aish_vim_checks) | let g:aish_vim_errors += get(x, 'items', []) | endfor
  call AishVimMarks()
  let title = 'check'
  let list = map(copy(g:aish_vim_errors), {_, i -> {'filename': i.file, 'lnum': i.line, 'col': i.col, 'text': i.text, 'type': i.warning ? 'W' : 'E'}})
  let mine = getqflist({'title': 1}).title ==# title
  if mine || !empty(list) | call setqflist([], mine ? 'r' : ' ', {'items': list, 'title': title}) | endif
  let [c.out, c.err] = [[], []]
  if empty(filter(values(g:aish_vim_checks), 'v:val.running'))
    let bad = 0
    for x in values(g:aish_vim_checks) | let bad += get(x, 'bad', 0) | endfor
    if bad > 0 || !has_key(c, 'note') | call AishVimSay(bad > 0 ? 'まちがい: ' . bad : 'よし', bad > 0 ? 'Error' : 'New', bad > 0 ? 3000 : 1500) | else | call AishVimSay('', '', 0) | endif
  endif
  redraw
endfunction
" rustc の診断の JSON (cargo なら message の中) から: file、line、col、text (1 行)、head (error[E0308]: ...)、more (rustc の見せる絵)、warning
function! AishVimRustc(c)
  let [root, items, seen] = [a:c.dir, [], {}]
  for l in a:c.out + a:c.err
    if l[0] !=# '{'
      if l =~# '^/.*/Cargo\.toml$' | let root = fnamemodify(l, ':h') | endif
      continue
    endif
    try
      let m = json_decode(l)
    catch
      continue
    endtry
    if type(get(m, 'message')) == v:t_dict | let m = m.message | endif
    let at = get(filter(copy(get(m, 'spans', [])), {_, s -> s.is_primary}), 0, {})
    if empty(at) || m.level !~# '^\(error\|warning\)' | continue | endif
    let label = type(at.label) == v:t_string ? ': ' . at.label : ''
    let Full = {f -> f[0] ==# '/' ? f : root . '/' . f}
    " ほかのマクロの中なら、それを呼んだところ
    while !filereadable(Full(at.file_name)) && type(at.expansion) == v:t_dict | let at = at.expansion.span | endwhile
    let code = type(m.code) == v:t_dict && m.code.code =~# '^E\d' ? '[' . m.code.code . ']' : ''
    let i = {'file': resolve(Full(at.file_name)), 'line': at.line_start, 'col': at.column_start, 'text': AishVimFirst(m.message . label),
          \ 'head': m.level . code . ': ' . m.message, 'warning': m.level ==# 'warning',
          \ 'more': "\n" . join(filter(split(get(m, 'rendered', ''), "\n")[1 :], {_, l -> l !~# '^ *\(|\|--> .*\)\?\s*$'}), "\n")}
    " クレートとそのテストで、同じものが 2 度出る
    let key = i.file . i.line . ':' . i.col . i.text
    if !has_key(seen, key) | call add(items, i) | endif
    let seen[key] = 1
  endfor
  return items
endfunction
" run と同じ形の行から。more は、その行のソース
function! AishVimPlain(c)
  let out = map(a:c.out + a:c.err, {_, l -> substitute(l, '^vet: ', '', '')})
  return map(AishVimItems(['aish: cd ' . a:c.dir] + out), {_, i -> {'file': AishVimPath(i.bufnr), 'line': i.lnum, 'col': i.col, 'text': AishVimFirst(i.text),
        \ 'head': (i.type ==? 'w' ? 'warning: ' : 'error: ') . AishVimFirst(i.text), 'warning': i.type ==? 'w',
        \ 'more': "\n" . i.lnum . ' | ' . get(readfile(AishVimPath(i.bufnr), '', i.lnum), i.lnum - 1, '')}})
endfunction
" n 番よりあとに終わったもの (まだ動いていれば、それだけ)
function! AishVimChecked(n)
  let new = sort(filter(values(g:aish_vim_checks), {_, c -> c.running || c.n > a:n}), {a, b -> a.n - b.n})
  if !empty(filter(copy(new), 'v:val.running')) | return json_encode({'running': v:true}) | endif
  let r = {'n': g:aish_vim_check_n, 'some': len(new), 'bad': 0, 'errors': [], 'notes': [], 'ms': 0}
  for c in new
    let r.bad += c.bad
    let r.errors += c.errors
    let r.ms += c.ms
    if has_key(c, 'note') | call add(r.notes, c.note) | endif
  endfor
  return json_encode(r)
endfunction
