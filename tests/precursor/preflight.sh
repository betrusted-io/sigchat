#!/usr/bin/env bash
set -uo pipefail

PI_UART_LOG="${PI_UART_LOG:-~/uart-logs/precursor-uart.log}"
PI_FLASH_DIR="${PI_FLASH_DIR:-~/xous-flash}"
PI_CI_DIR="${PI_CI_DIR:-~/ci}"
UART_WINDOW="${UART_WINDOW:-2000}"

if [[ -z "${PI_HOST:-}" ]]; then
    echo "FAIL setup: PI_HOST not set" >&2
    exit 2
fi

state=$(ssh -o ConnectTimeout=10 "$PI_HOST" "
    echo usb=\$(lsusb | grep -c '1209:5bf0')
    echo uart=\$(screen -ls 2>/dev/null | grep -c '\.uart')
    echo flashing=\$(screen -ls 2>/dev/null | grep -cE '\.(sigchat|xas)_flash_')
    echo stop=\$(ls $PI_CI_DIR/stop* 2>/dev/null | wc -l)
    echo reqfmt=\$(test -f $PI_UART_LOG && test -r $PI_UART_LOG && tr -d '\0' < $PI_UART_LOG | grep -ac 'PDDB.REQFMT')
    echo panic=\$(tail -n $UART_WINDOW $PI_UART_LOG 2>/dev/null | grep -ci 'panicked at')
    echo age=\$(( \$(date +%s) - \$(stat -c %Y $PI_UART_LOG 2>/dev/null || echo 0) ))
    echo sha=\$(sha256sum $PI_FLASH_DIR/xous.img 2>/dev/null | cut -d' ' -f1)
" 2>/dev/null) || { echo "FAIL pi-reachable: no answer from the Pi; not looking for it"; exit 1; }
echo "PASS pi-reachable"

get() { sed -n "s/^$1=//p" <<<"$state"; }
fail=0
check() {
    if eval "$2"; then echo "PASS $1"; else echo "FAIL $1: $3"; fail=1; fi
}

check device-on-usb   '[[ $(get usb) -ge 1 ]]'      "no 1209:5bf0 on the Pi's USB"
check uart-capture    '[[ $(get uart) -ge 1 ]]'     "no screen session named uart"
check no-flash-running '[[ $(get flashing) == 0 ]]'  "a sigchat_flash_ or xas_flash_ session is alive"
check no-stop-file    '[[ $(get stop) == 0 ]]'      "a stop file is present; a person clears it"
check no-reqfmt       '[[ $(get reqfmt) == 0 ]]'    "PDDB.REQFMT in the UART log, or no readable log: hard stop, never answer it"
check no-panic        '[[ $(get panic) == 0 ]]'     "$(get panic) panic lines in the last $UART_WINDOW UART lines"
check uart-alive      '[[ $(get age) -lt 3600 ]]'   "UART log last written $(get age) s ago"
if [[ -n "${EXPECT_IMG_SHA:-}" ]]; then
    check staged-image '[[ $(get sha) == "$EXPECT_IMG_SHA" ]]' "staged xous.img is not the expected image"
fi
exit $fail
