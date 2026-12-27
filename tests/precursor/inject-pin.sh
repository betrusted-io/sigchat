#!/usr/bin/env bash
# Type the PDDB PIN and Enter into the device, only while it asks for it.
#   PI_HOST=pi@<pi-address> inject-pin.sh <start-line> <pin-file>   type it once
#   PI_HOST=pi@<pi-address> inject-pin.sh --state <start-line>      type nothing, print the state
# <start-line> is a line number of the Pi's serial log (serial.sh mark or boot);
# only later lines count. States: waiting, prompt, typed, mounted, badpw,
# reqfmt, shortlog. Exit: 0 done, 2 usage, 3 refused and nothing typed,
# anything else: not known whether the PIN was typed, do not repeat.
# <log>.typed on the Pi names the last prompt typed at; one prompt gets the PIN once.
set +x
set -uo pipefail
usage() { echo "usage: $0 <start-line> <pin-file> | --state <start-line>" >&2; exit 2; }
[ $# -eq 2 ] || usage
if [ "$1" = "--state" ]; then
    mode=state start="$2" pin=""
else
    mode=type start="$1"
    [ -f "$2" ] && [ -r "$2" ] && [ -s "$2" ] || { echo "no PIN file at $2" >&2; exit 2; }
    pin="$(cat "$2")"; pin="${pin%$'\r'}"
    printable() { local LC_ALL=C; [[ "$pin" =~ ^[\ -~]+$ ]]; }
    printable || { echo "$2 is not one line of plain characters, nothing typed" >&2; exit 2; }
    export PIN_FILE="$2"
fi
[[ "$start" =~ ^[0-9]+$ ]] || usage
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[ -n "${PI_HOST:-}" ] || { echo "PI_HOST is not set" >&2; exit 2; }
PI_UART_LOG="${PI_UART_LOG:-~/uart-logs/precursor-uart.log}"
PI_CI_DIR="${PI_CI_DIR:-~/ci}"

remote=$(cat <<'REMOTE'
set -uo pipefail
mode=$1 start=$2 log=$3 ci=$4
refuse() { echo "refused, nothing typed: $1" >&2; exit 3; }
[ -r "$log" ] || refuse "cannot read the UART log"
state() {
    [ "$(wc -l < "$log")" -ge "$start" ] || { echo shortlog; return; }
    tail -n +"$((start + 1))" "$log" | tr -d '\000' | LC_ALL=C awk '
        BEGIN { s = "waiting" }
        index($0, "PDDB.REQFMT") { reqfmt = 1 }
        index($0, "PDDB.BADPW") { badpw = 1 }
        (index($0, "Signature check passed") || index($0, "PANIC in PID") || index($0, "panicked at")) && s != "mounted" { s = "waiting"; asked = 0 }
        index($0, "xous_ticktimer: Built on") { s = "waiting"; asked = 0 }
        index($0, "pddb: Requesting login password") && s != "mounted" { asked = 1 }
        index($0, "_|TT|_ROOTKEY.BOOTPW,_|TE|_") { s = asked ? "prompt" : "waiting"; asked = 0 }
        index($0, "injecting key") && s == "prompt" { s = "typed" }
        index($0, "_|TT|_PDDB.MOUNTED,_|TE|_") { s = "mounted" }
        END { print (reqfmt ? "reqfmt" : (badpw ? "badpw" : s)) }'
}
if [ "$mode" = state ]; then state; exit; fi

sessions=$(screen -ls)
grep -qE '[.](sigchat|xas)_flash_' <<< "$sessions" && refuse "a flash or hold session exists"
ls "$ci"/stop* >/dev/null 2>&1 && refuse "there was a stop; a person looks and removes $ci/stop*"
uart=$(awk '$1 ~ /^[0-9]+[.]uart$/ { print $1 }' <<< "$sessions")
[ "$(grep -c . <<< "$uart")" -eq 1 ] || refuse "need exactly one screen session named uart"
exec 9< "$log"
flock -n 9 || refuse "another run is typing the PIN"
umask 077
tmp=$(mktemp -p /dev/shm) || refuse "no temporary file"
trap 'rm -f "$tmp"' EXIT
{ tr -d '\r\n'; printf '\r'; } > "$tmp"
[ "$(wc -c < "$tmp")" -gt 1 ] || refuse "no PIN arrived"
now=$(state)
[ "$now" = prompt ] || refuse "the device does not ask for the PIN (state: $now)"
line=$(grep -an 'ROOTKEY.BOOTPW' "$log" | tail -n 1 | cut -d: -f1)
asked="$line $(head -n "$line" "$log" | sha256sum | cut -d' ' -f1)"
[ "$(cat "$log.typed" 2>/dev/null)" != "$asked" ] || refuse "the PIN was already typed at this prompt"
printf '%s\n' "$asked" > "$log.typed" || refuse "cannot record that the PIN is typed"
trap 'rm -f "$tmp"; screen -S "$uart" -X register P x' EXIT
screen -S "$uart" -X readreg P "$tmp" || exit 4
screen -S "$uart" -X paste P || exit 4
# -X does not wait for the session to act; -Q does, so the file outlives its use.
screen -S "$uart" -Q title > /dev/null || sleep 2
screen -S "$uart" -X register P x || exit 4
# Keep the lock until the log shows the keys, or a second run would see the same prompt.
for _ in {1..10}; do [ "$(state)" = prompt ] || break; sleep 1; done
REMOTE
)
printf '%s' "$pin" | ssh -o ConnectTimeout=10 -o ServerAliveInterval=5 "$PI_HOST" "bash -c $(printf '%q' "$remote") _ $mode $start $PI_UART_LOG $PI_CI_DIR" \
    2> >(grep -v 'post-quantum\|store now\|openssh.com/pq' | "$here/mask.sh" >&2)
rc=${PIPESTATUS[1]}
[ "$mode" = state ] || printf '%s inject <PIN>\\r rc=%d\n' "$(date -Is)" "$rc"
exit "$rc"
