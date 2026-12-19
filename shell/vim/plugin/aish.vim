" 名前をつけずに起こした vim にも、外から (aish-vim) 届くように。いつ起きたかも (いくつもあるとき、いま開いたものを選ぶ)。
" パッケージ aish-vim が /opt/c/share/vim/vimfiles に置く
let g:aish_vim_born = localtime()
if exists('*remote_startserver') && v:servername ==# '' && has('ttyout')
  " 大文字で (vim --servername は、名前を大文字にしてから探す)
  call remote_startserver('VIM')
endif
