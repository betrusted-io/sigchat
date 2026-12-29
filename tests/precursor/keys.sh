#!/usr/bin/env bash
# usage: STOP_FROM=<line> keys.sh MENU | DOWN | SELECT | ENTER | TEXT <a-z0-9 .,?! up to 80>
# Sends one key, or one text, and waits for its echo. Nothing is ever sent twice.
# STOP_FROM is the mark after which a stop pattern forbids every key (serial.sh).
# Exit: 0 sent and echoed; 1 refused, or no right echo: send nothing more in this step;
#   2 the serial log could not be read, or bad usage; 3 a stop pattern, printed.
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
T_ECHO="${T_ECHO:-15}"
fault() { echo "keys: $*" >&2; exit 2; }

text_re='^[a-z0-9 .,?!]{1,80}$'
[ -n "${STOP_FROM:-}" ] || fault "STOP_FROM is not set"
word="${1:-}" text=''
case "$word $#" in
    'MENU 1' | 'DOWN 1' | 'SELECT 1' | 'ENTER 1') ;;
    'TEXT 2') LC_ALL=C; [[ $2 =~ $text_re ]] || fault "not a text that may be sent"; text=$2 ;;
    *) fault "usage: MENU, DOWN, SELECT, ENTER or TEXT <text>" ;;
esac

# send <bytes> <echoed code>...
send() {
    local bytes=$1 mark rc
    shift
    mark=$("$here/serial.sh" check ${menu:+"$menu"})
    rc=$?
    if [ "$rc" -ne 0 ]; then echo "$mark"; echo "$word not sent"; exit "$rc"; fi
    timeout -k 5 45 "$here/inject.sh" "$bytes" || { echo "$word: refused, or not known whether it was sent"; exit 1; }
    "$here/serial.sh" echo "$mark" "$T_ECHO" "$@"
    rc=$?
    [ "$rc" -eq 0 ] || { echo "$word: no right echo"; exit "$rc"; }
    if [ "$word" = MENU ]; then
        "$here/serial.sh" wait "$mark" "$T_ECHO" 'allow_mainmenu: true' || { rc=$?; echo "MENU: no menu"; exit "$rc"; }
    fi
}

menu=''
case $word in
    MENU) menu=menu; send $'\e[1~' 2234 ;;
    DOWN) send $'\e[B' 2193 ;;
    SELECT) menu=select; send $'\e[1~' 2234 ;;
    ENTER) send $'\r' d ;;
    TEXT)
        menu=menu
        while [ -n "$text" ]; do
            piece=${text:0:9} text=${text:9} codes=()
            for ((i = 0; i < ${#piece}; i++)); do codes+=("$(printf '%x' "'${piece:i:1}")"); done
            send "$piece" "${codes[@]}"
        done ;;
esac
exit 0
