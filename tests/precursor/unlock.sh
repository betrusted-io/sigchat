#!/usr/bin/env bash
# Wait for the boot password prompt, type the PIN once, wait for the result.
#   PI_HOST=pi@<pi-address> unlock.sh <start-line> <pin-file>
# <start-line>: length of the serial log before the boot (serial.sh mark or boot).
# With STOP_FROM=<line> the PIN is not typed either after a stop pattern (serial.sh).
# Exit: 0 mounted, 1 wrong PIN, 2 usage, 3 the device asks to reformat,
# 4 PIN not typed, 5 PIN typed or perhaps typed, result unknown.
# After 1, 3 or 5: send no key, do not run this again, look at the device.
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
start="${1:-}"; pin_file="${2:-}"
[[ $# -eq 2 && "$start" =~ ^[0-9]+$ ]] || { echo "usage: $0 <start-line> <pin-file>" >&2; exit 2; }
[ -s "$pin_file" ] || { echo "no PIN file at $pin_file" >&2; exit 2; }
export PIN_FILE="$pin_file"
PROMPT_TIMEOUT="${PROMPT_TIMEOUT:-180}"
FOCUS_DELAY="${FOCUS_DELAY:-5}"
RESULT_TIMEOUT="${RESULT_TIMEOUT:-180}"
POLL="${POLL:-2}"

say() { printf '%s %s\n' "$(date -Is)" "$*"; }
read_state() { state="$("$here/inject-pin.sh" --state "$start")" || state=unreadable
    [[ "$state" =~ ^(waiting|prompt|typed|mounted|badpw|reqfmt|shortlog)$ ]] || state=unreadable; }
stop_if_final() {
    case "$state" in
        mounted) say "PDDB.MOUNTED: $1"; exit 0 ;;
        badpw) say "PDDB.BADPW: wrong PIN, stop, send no key"; exit 1 ;;
        reqfmt) say "PDDB.REQFMT: the device asks to reformat, stop, send no key"; exit 3 ;;
    esac
}

end=$((SECONDS + PROMPT_TIMEOUT))
while :; do
    read_state
    stop_if_final "already unlocked, PIN not typed"
    case "$state" in
        prompt) break ;;
        typed) say "keys were already typed at this prompt, PIN not typed"; exit 4 ;;
        shortlog) say "the log is shorter than line $start, PIN not typed"; exit 4 ;;
    esac
    [ "$SECONDS" -lt "$end" ] || { say "no prompt within ${PROMPT_TIMEOUT}s (state: $state), PIN not typed"; exit 4; }
    sleep "$POLL"
done

say "ROOTKEY.BOOTPW: typing the PIN once in ${FOCUS_DELAY}s"
sleep "$FOCUS_DELAY"
if [ -n "${STOP_FROM:-}" ] && ! seen="$("$here/serial.sh" check)"; then
    say "PIN not typed: ${seen:-the serial log allows no key}"
    rc=3
else
    "$here/inject-pin.sh" "$start" "$pin_file"
    rc=$?
fi
if [ "$rc" -eq 2 ] || [ "$rc" -eq 3 ]; then
    read_state
    stop_if_final "unlocked meanwhile, PIN not typed"
    exit 4
fi

end=$((SECONDS + RESULT_TIMEOUT))
while :; do
    read_state
    stop_if_final "unlocked"
    [ "$SECONDS" -lt "$end" ] || { say "no result within ${RESULT_TIMEOUT}s (state: $state), send no key"; exit 5; }
    sleep "$POLL"
done
