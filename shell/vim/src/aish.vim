" aish-vim が、動いている vim に送る関数 (main.rs。はじめての vim か、新しくなったときだけ)。答えは JSON の文字列
" 話すほうは 1 秒で待つのをやめるので、答えは g:aish_vim_answers にも残す (あとから取りにくる)
" 外で変わったファイルは読みなおし、スワップがある、Enter を、と聞いて止まらない。書くとき、遅いディスクを待たない
set autoread noswapfile shortmess+=A nofsync
if exists('+messagesopt') | set messagesopt=wait:0,history:500 | endif
" ここでも変えてあるファイルは、読みなおさずに覚えておく (AishVimSync)
augroup aish_vim
  autocmd!
  autocmd FileChangedShell * call AishVimOutside(expand('<afile>:p'))
augroup END
function! AishVimOutside(file)
  let both = getbufvar(a:file, '&modified')
  if both && v:fcs_reason ==# 'conflict' | call add(g:aish_vim_both, a:file) | endif
  let v:fcs_choice = both ? '' : v:fcs_reason ==# 'deleted' ? '' : 'reload'
endfunction
let g:aish_vim_both = []
" 外で変わったファイルを読みなおす。書く前 (a:ex が w など) に、外でもここでも変えたものがあれば、書かない (vim は聞いて止まる)
function! AishVimSync(ex)
  silent! checktime
  let both = filter(uniq(sort(g:aish_vim_both)), {_, f -> getbufvar(f, '&modified')})
  let g:aish_vim_both = both
  if empty(both) || a:ex !~# '^\s*\(w\|wa\|wall\|wq\|wqa\|x\|xa\|up\|update\)!\?\s*$' | return | endif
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
function! AishVim(a)
  let g:aish_vim_busy = 1
  let r = {}
  let seen = []
  try
    call AishVimSync(get(a:a, 'ex', ''))
    if has_key(a:a, 'file')
      call AishVimOpen(a:a.file, get(a:a, 'at', 0))
    endif
    for e in get(a:a, 'edits', [])
      if has_key(e, 'file') | call AishVimOpen(e.file, 0) | endif
      call add(seen, AishVimEdit(e.old, e.new, a:a.pace))
    endfor
    if has_key(a:a, 'ex')
      let r.out = trim(execute(a:a.ex), "\n")
    endif
    if has_key(a:a, 'run')
      call AishVimRun(a:a.run)
    endif
  catch
    let r.error = substitute(v:exception, '^Vim\((\a\+)\)\?:', '', '')
  endtry
  " 見るだけなら描きなおさない (:! で出たものを消してしまう)
  if has_key(a:a, 'edits') || has_key(a:a, 'ex') || has_key(a:a, 'file') || has_key(a:a, 'run') | redraw | endif
  let g:aish_vim_used = [a:a.by, localtime()]
  let r.file = expand('%:p')
  let r.mode = mode(1)
  let r.modified = &modified ? v:true : v:false
  let r.line = line('.')
  let r.col = col('.')
  let r.lines = line('$')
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
" old (ぴったり 1 つあること) を new に。変わった行だけを書くので、u 1 回で戻り、ほかの行のしるしも残る
" 答えは、変わったところとまわり 2 行 (長ければ、頭と終わりだけ)
function! AishVimEdit(old, new, pace)
  " ここで undo を区切る (:help undo-break)。まえに変えたものは、つぎの u で
  let &g:undolevels = &g:undolevels
  let was = getline(1, '$')
  if a:old ==# ''
    if was !=# [''] | throw 'old is empty, but ' . (expand('%') ==# '' ? 'the buffer' : expand('%:t')) . ' is not' | endif
    let text = a:new
  else
    let text = join(was, "\n") . "\n"
    let i = stridx(text, a:old)
    if i < 0 | throw 'old is not in ' . expand('%:t') . AishVimNear(was, a:old) | endif
    let at = [i]
    while stridx(text, a:old, at[-1] + 1) >= 0 && len(at) < 10
      call add(at, stridx(text, a:old, at[-1] + 1))
    endwhile
    if len(at) > 1
      throw 'old is in ' . expand('%:t') . ' more than once: lines ' . join(map(at, {_, x -> count(strpart(text, 0, x), "\n") + 1}), ', ')
    endif
    let text = strpart(text, 0, i) . a:new . strpart(text, i + strlen(a:old))
  endif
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
  if a:pace > 0 | call cursor(min([p + 1, line('$')]), 1) | redraw | sleep 200m | endif
  if gone > both | silent call deletebufline('%', p + both + 1, p + gone) | endif
  for k in range(come)
    if k >= both | call append(p + k, '') | endif
    if a:pace > 0
      call AishVimType(p + k + 1, k < both ? was[p + k] : '', now[p + k], a:pace)
    else
      call setline(p + k + 1, now[p + k])
    endif
  endfor
  if a:pace <= 0 | call cursor(min([p + 1, line('$')]), 1) | endif
  let [a, b] = [max([1, p - 1]), min([line('$'), p + come + 2])]
  let r = {'file': expand('%:p'), 'at': p + 1, 'changed': come, 'from': a, 'text': getline(a, b)}
  if b - a > 16
    let r.text = getline(a, a + 4)
    let r.more = b - 4
    let r.tail = getline(b - 4, b)
  endif
  return r
endfunction
" old がなかったとき: いちばん長い行に似た行があれば、そこの番号と中身 (字下げや空白だけのちがいに気づくように)
function! AishVimNear(was, old)
  let Flat = {_, l -> substitute(l, '\s\+', '', 'g')}
  let want = sort(map(split(a:old, "\n"), Flat), {a, b -> strlen(b) - strlen(a)})
  if empty(want) || want[0] ==# '' | return '' | endif
  let i = index(map(copy(a:was), Flat), want[0])
  return i < 0 ? '' : '. Nearest, line ' . (i + 1) . ': ' . a:was[i]
endfunction
" n 行目の was を now に: ちがうところだけ消して、1 文字ずつ打って見せる
function! AishVimType(n, was, now, pace)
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
    redraw
    execute 'sleep' a:pace . 'm'
  endfor
endfunction
" ---- run: コマンドを下の窓で動かす ----
" g:aish_vim_run: cmd、out (行の並び)、running、status、ms、errors
function! AishVimRun(cmd)
  call AishVimStop()
  call AishVimSync('wa')
  " 変えたものを、みな書いてから
  silent! wall
  for b in getbufinfo({'bufmodified': 1})
    if b.name !=# '' && getbufvar(b.bufnr, '&buftype') ==# '' | throw 'could not write ' . b.name | endif
  endfor
  call AishVimUnmark()
  let r = {'cmd': a:cmd, 'at': reltime(), 'out': [], 'shown': 0, 'tick': 0, 'running': v:true, 'closed': 0, 'errors': []}
  let g:aish_vim_run = r
  call AishVimRunWindow()
  let r.job = job_start(['/bin/sh', '-c', a:cmd], {'in_io': 'null', 'err_io': 'out', 'env': {'NO_COLOR': '1'},
        \ 'out_cb': {_, l -> AishVimOut(r, l)}, 'close_cb': {_ -> AishVimEnd(r, 'closed', 1)}, 'exit_cb': {_, s -> AishVimEnd(r, 'status', s)}})
endfunction
function! AishVimRunWindow()
  let me = win_getid()
  let b = bufadd('aish://run')
  if empty(win_findbuf(b)) || bufwinid(b) < 0
    execute 'silent botright' max([5, &lines / 3]) . 'split'
    execute 'buffer' b
    setlocal buftype=nofile bufhidden=hide noswapfile nobuflisted nonumber norelativenumber nocursorline nolist signcolumn=no winfixheight
    let &l:statusline = '%{AishVimState()}'
    call win_gotoid(me)
  endif
  silent call deletebufline(b, 1, '$')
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
  let a:r.running = v:false
  let a:r.ms = float2nr(reltimefloat(reltime(a:r.at)) * 1000)
  if a:r isnot get(g:, 'aish_vim_run', {}) | return | endif
  if a:r.tick | call timer_stop(a:r.tick) | endif
  call AishVimShow(a:r)
  call AishVimMark(a:r)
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
function! AishVimMark(r)
  let items = getqflist({'lines': AishVimCds(a:r.cmd) + a:r.out, 'efm': AishVimForm()}).items
  call filter(items, {_, i -> i.valid && i.lnum > 0 && i.bufnr > 0 && filereadable(bufname(i.bufnr)) && (a:r.status != 0 || i.type =~? '[ew]')})
  call setqflist([], ' ', {'items': items, 'title': a:r.cmd})
  if empty(prop_type_get('AishVimError')) | call prop_type_add('AishVimError', {'highlight': 'ErrorMsg'}) | endif
  for i in items[: 99]
    let text = trim(split(i.text . ' ', "\n")[0])
    call add(a:r.errors, fnamemodify(bufname(i.bufnr), ':.') . ':' . i.lnum . (i.col > 0 ? ':' . i.col : '') . ': ' . (i.type ==? 'w' ? 'warning: ' : '') . text)
    if bufloaded(i.bufnr) && i.lnum <= getbufinfo(i.bufnr)[0].linecount
      call prop_add(i.lnum, 0, {'bufnr': i.bufnr, 'type': 'AishVimError', 'text': ' ' . text . ' ', 'text_align': 'after', 'text_padding_left': 2})
    endif
  endfor
  if a:r.status != 0 && !empty(items)
    let bad = get(filter(copy(items), {_, i -> i.type !=? 'w'}), 0, items[0])
    call AishVimOpen(fnamemodify(bufname(bad.bufnr), ':p'), bad.lnum)
    if bad.col > 0 | call cursor(bad.lnum, bad.col) | endif
    let a:r.at_error = 1
  endif
endfunction
function! AishVimUnmark()
  if empty(prop_type_get('AishVimError')) | return | endif
  for b in getbufinfo({'bufloaded': 1})
    silent! call prop_remove({'type': 'AishVimError', 'bufnr': b.bufnr, 'all': v:true})
  endfor
endfunction
function! AishVimStop()
  let r = get(g:, 'aish_vim_run', {})
  if get(r, 'running') && has_key(r, 'job') | call job_stop(r.job, 'kill') | endif
endfunction
" run の様子。しくじった場所に移っていれば、そのまわりも
function! AishVimRan()
  let r = copy(get(g:, 'aish_vim_run', {}))
  let more = has_key(r, 'at_error') ? {'file': expand('%:p'), 'line': line('.'), 'col': col('.'),
        \ 'parts': [{'file': expand('%:p'), 'from': max([1, line('.') - 4]), 'text': getline(max([1, line('.') - 4]), line('.') + 4)}]} : {}
  return json_encode(extend(filter(r, {k, _ -> index(['cmd', 'out', 'running', 'status', 'ms', 'errors'], k) >= 0}), more))
endfunction
