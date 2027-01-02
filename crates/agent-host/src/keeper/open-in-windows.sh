#!/bin/sh
# Opens a web address or a file with its program in Windows. Circus gives it to the programs in the terminals of the user
# as BROWSER.
case $1 in
  file://*) target=$(wslpath -w "${1#file://}") || exit ;;
  *://* | mailto:*) target=$1 ;;
  *) target=$(wslpath -w "$1") || exit ;;
esac
exec "$(wslpath -u 'C:\Windows\System32\rundll32.exe')" url.dll,FileProtocolHandler "$target"
