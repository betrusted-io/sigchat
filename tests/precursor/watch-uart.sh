#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PI_UART_LOG="${PI_UART_LOG:-~/uart-logs/precursor-uart.log}"
FOLLOW="${FOLLOW:-1}"

if [[ -z "${PI_HOST:-}" ]]; then
    echo "ERROR: PI_HOST not set." >&2
    echo "  export PI_HOST='pi@<pi-address>'" >&2
    exit 1
fi

if ! "$here/mask.sh" </dev/null; then
    echo "ERROR: the log can hold the unlock PIN and is shown only with the PIN hidden." >&2
    echo "  export PIN_FILE='<file that holds the PIN>'" >&2
    echo "  or PIN_FILE=/dev/null if no PIN was ever typed over the serial line" >&2
    exit 1
fi

if ! ssh "$PI_HOST" 'screen -ls | grep -q "\.uart"'; then
    echo "WARNING: no screen session named 'uart' on $PI_HOST." >&2
    echo "  Start one with:" >&2
    echo "    ssh $PI_HOST 'mkdir -p ~/uart-logs && chmod 700 ~/uart-logs && screen -dmS uart -L -Logfile ~/uart-logs/precursor-uart.log /dev/ttyAMA0 115200,cs8,-ixon,-ixoff'" >&2
    echo "  Continuing — will tail the log file if it exists." >&2
fi

if ! ssh "$PI_HOST" "test -f $PI_UART_LOG"; then
    echo "ERROR: $PI_UART_LOG does not exist on $PI_HOST." >&2
    echo "  The screen session is probably not writing to where this script expects." >&2
    echo "  Override with:  PI_UART_LOG=/some/other/path bash tests/precursor/watch-uart.sh" >&2
    exit 1
fi

if [[ "$FOLLOW" == "1" ]]; then
    echo "==> tailing $PI_HOST:$PI_UART_LOG (Ctrl-C to stop)"
    ssh "$PI_HOST" "tail -F $PI_UART_LOG" | "$here/mask.sh"
else
    echo "==> last 200 lines of $PI_HOST:$PI_UART_LOG"
    ssh "$PI_HOST" "tail -200 $PI_UART_LOG" | "$here/mask.sh"
fi
