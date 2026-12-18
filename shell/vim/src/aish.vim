" aish-vim が呼ぶたびに、動いている vim に送る関数 (main.rs)。答えは JSON の文字列
" 話すほうは 1 秒で待つのをやめるので、答えは g:aish_vim_answers にも残す (あとから取りにくる)
function! AishVim(a)
  let g:aish_vim_busy = 1
  let r = {}
  try
    if has_key(a:a, 'file')
      execute 'drop' fnameescape(a:a.file)
    endif
    if has_key(a:a, 'old')
      let r.changed = AishVimEdit(a:a.old, a:a.new, a:a.pace)
    endif
    if has_key(a:a, 'ex')
      let r.out = trim(execute(a:a.ex), "\n")
    endif
  catch
    let r.error = substitute(v:exception, '^Vim\((\a\+)\)\?:', '', '')
  endtry
  " 見るだけなら描きなおさない (:! で出たものを消してしまう)
  if has_key(a:a, 'old') || has_key(a:a, 'ex') || has_key(a:a, 'file') | redraw | endif
  let r.file = expand('%:p')
  let r.mode = mode(1)
  let r.modified = &modified ? v:true : v:false
  let r.line = line('.')
  let r.col = col('.')
  let r.lines = line('$')
  let r.from = get(a:a, 'from', line('w0'))
  let r.text = getline(r.from, get(a:a, 'to', line('w$')))
  let r = json_encode(r)
  let g:aish_vim_answers = [[a:a.id, r]] + get(g:, 'aish_vim_answers', [])[: 2]
  unlet g:aish_vim_busy
  return r
endfunction
" old (ぴったり 1 つあること) を new に。変わった行だけを書くので、u 1 回で戻り、ほかの行のしるしも残る
function! AishVimEdit(old, new, pace)
  " ここで undo を区切る (:help undo-break)。まえに変えたものは、つぎの u で
  let &g:undolevels = &g:undolevels
  let was = getline(1, '$')
  if a:old ==# ''
    if was !=# [''] | throw 'old is empty, but the buffer is not' | endif
    let text = a:new
  else
    let text = join(was, "\n") . "\n"
    let i = stridx(text, a:old)
    if i < 0 | throw 'old is not in the buffer' | endif
    if stridx(text, a:old, i + 1) >= 0 | throw 'old is in the buffer more than once' | endif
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
  return come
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
  for k in range(p, len(b) - s)
    let head = k > 0 ? join(b[: k - 1], '') : ''
    call setline(a:n, head . tail)
    call cursor(a:n, strlen(head) + 1)
    redraw
    execute 'sleep' a:pace . 'm'
  endfor
endfunction
