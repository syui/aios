" 名前をつけずに起こした vim にも、外から (aish-vim) 届くように。パッケージ aish-vim が /opt/c/share/vim/vimfiles に置く
if exists('*remote_startserver') && v:servername ==# '' && has('ttyout')
  call remote_startserver('vim')
endif
