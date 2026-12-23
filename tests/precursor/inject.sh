#!/usr/bin/env bash
# Send raw key bytes to the device through the Pi's `uart` screen session.
#   PI_HOST=pi@<pi-address> PIN_FILE=<file> inject.sh <bytes>    for example $'\r' for Enter
# Refuses unless the last boot, panic or storage line in the serial log says that the storage is mounted:
# a key at any other moment can format it. Never send the PIN with this script.
# Exit: 0 sent, 2 usage, 3 refused and nothing sent, anything else: not known whether it was sent.
set -uo pipefail
[[ $# -eq 1 && -n "$1" ]] || { echo "usage: $0 <bytes>" >&2; exit 2; }
if [[ "$1" == *[$'\x11\x13']* ]]; then echo "refused, nothing sent: F1 or F3" >&2; exit 3; fi
[ -n "${PI_HOST:-}" ] || { echo "PI_HOST is not set" >&2; exit 2; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PI_UART_LOG="${PI_UART_LOG:-~/uart-logs/precursor-uart.log}"
PI_CI_DIR="${PI_CI_DIR:-~/ci}"
literal="${1//\\/\\\\}"; literal="${literal//^/\\^}"; literal="${literal//\$/\\044}"
b64="$(printf '%s' "$literal" | base64 -w0)"
printf '%s inject %q\n' "$(date -Is)" "$1" | "$here/mask.sh" || { echo "refused, nothing sent: masking failed" >&2; exit 3; }
remote=$(cat <<'REMOTE'
refuse() { echo "refused, nothing sent: $1" >&2; exit 3; }
screen -ls | grep -qE '[.](sigchat|xas)_flash_' && refuse "a flash or hold session exists"
ls "$2"/stop* >/dev/null 2>&1 && refuse "there was a stop; a person looks and removes $2/stop*"
[ -r "$1" ] || refuse "cannot read the UART log"
last=$(tr -d '\000' < "$1" | LC_ALL=C grep -aoE 'Signature check passed|PANIC in PID|panicked at|xous_ticktimer: Built on|pddb: Requesting login password|PDDB[.](BADPW|REQFMT|MOUNTED)' | tail -n 1)
[ "$last" = PDDB.MOUNTED ] || refuse "the storage is not unlocked (last line: ${last:-none})"
python3 -c 'import sys,subprocess,base64; subprocess.run(["screen","-S","uart","-X","stuff",base64.b64decode(sys.argv[1]).decode("latin1")],check=True)' "$3"
REMOTE
)
ssh "$PI_HOST" "bash -c $(printf '%q' "$remote") _ $PI_UART_LOG $PI_CI_DIR $b64" 2>&1 | grep -v 'post-quantum\|store now\|openssh.com/pq' | "$here/mask.sh"
exit "${PIPESTATUS[0]}"
