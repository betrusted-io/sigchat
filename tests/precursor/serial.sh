#!/usr/bin/env bash
# usage: serial.sh mark                              prints the number of whole lines in the serial log
#        serial.sh wait <line> <seconds> <pattern>   prints "<line number> <masked line>"
#        serial.sh since <line> [pattern]            prints the masked lines, 0 also when there is none
#        serial.sh check [menu|select]               prints the mark; 1 when no key may be sent (with menu: also
#                                                    when a menu opened by an earlier key may still be open;
#                                                    with select: also when none is known to be open)
#        serial.sh echo <line> <seconds> <hex>...    0 when the keys logged after <line> are exactly these,
#                                                    1 at once when another key is among them
#        serial.sh behind                            0 when sigchat is known not to be in front
#        serial.sh clock                             1 when sigchat asks about the clock, or shows its notice
#        serial.sh boot [<line>]                     prints the mark before the last boot in the log, or before
#                                                    the last boot that began before <line>
# <line> is a mark: only later lines count. Patterns are Python's.
# Environment: PI_HOST and PIN_FILE (required), PI_UART_LOG; TOKEN keeps message texts that hold it;
#   STOP_FROM=<line> makes wait, check and echo look for stop patterns after that line.
# Exit: 0 yes, 1 no or at the cap, 2 the log could not be read or masked (or bad usage),
#   3 a stop pattern: prints "STOP <kind> <way back yes|no> <line number> <masked line>".
#   A stop pattern wins over anything else in the same read.
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bad() { echo "serial: $*" >&2; exit 2; }
number() { [[ $1 =~ ^(0|[1-9][0-9]{0,8})$ ]] || bad "not a number: $1"; }

mode="${1:-}"; line=0 seconds=0 pattern='' codes=''
case "$mode $#" in
    'mark 1' | 'check 1' | 'behind 1' | 'clock 1' | 'boot 1') ;;
    'boot 2') line=$2; number "$line"; [ "$line" -gt 0 ] || bad "usage" ;;
    'check 2') [[ $2 =~ ^(menu|select)$ ]] || bad "usage"; mode=check-$2 ;;
    'since 2' | 'since 3') line=$2 pattern="${3:-}" ;;
    'wait 4') line=$2 seconds=$3 pattern=$4; [ -n "$pattern" ] || bad "empty pattern" ;;
    echo\ *) [ $# -ge 4 ] || bad "usage"; line=$2 seconds=$3; shift 3; codes="$*" ;;
    *) bad "usage: see the top of serial.sh" ;;
esac
number "$line"; number "$seconds"
stop_from="${STOP_FROM:-}"
[ -z "$stop_from" ] || number "$stop_from"
number "${STOP_BOOTS:-1}"
case "$mode" in
    check*) [ -n "$stop_from" ] || bad "STOP_FROM is not set" ;;
    mark | since | behind | clock | boot) stop_from='' ;;
esac
[ -n "${PI_HOST:-}" ] || bad "PI_HOST is not set"
PI_UART_LOG="${PI_UART_LOG:-~/uart-logs/precursor-uart.log}"

request=$(python3 -I - "$here/stop-patterns.txt" "$mode" "$line" "$pattern" "$codes" "$stop_from" "${STOP_BOOTS:-1}" "${TOKEN:-}" <<'PY'
import base64, json, re, sys
path, mode, line, pattern, codes, stop_from, boots, token = sys.argv[1:]
stops = []
for row in open(path):
    if row.strip() and not row.startswith("#"):
        count, kind, back, regex = row.rstrip("\n").split(" ", 3)
        count = int(boots) + 1 if count == "boots+1" else int(count)
        if count < 1 or back not in ("yes", "no"):
            sys.exit("bad row: " + row)
        re.compile(regex)
        stops.append([count, kind, back, regex])
if not stops:
    sys.exit("no stop patterns")
re.compile(pattern)
print(base64.b64encode(json.dumps({
    "mode": mode, "line": int(line), "pattern": pattern, "codes": codes.split(), "token": token,
    "stop_from": int(stop_from) if stop_from else None, "stops": stops}).encode()).decode())
PY
) || bad "cannot prepare the request"

reader=$(cat <<'PY'
import base64, json, re, sys
a = json.loads(base64.b64decode(sys.argv[2]))
with open(sys.argv[1], "rb") as handle:
    text = handle.read().replace(b"\0", b"").decode("utf-8", "replace")
lines = text.split("\n")
partial = lines.pop()
size = len(lines)
if size < max(a["line"], a["stop_from"] or 0):
    sys.exit("the log is shorter than the mark")
LEVEL = re.compile(r"(INFO|WARN|ERR|DBG|TRCE|UNKNOWN)\s*:")
QUOTED = re.compile(r'\b(line2|header|text|snippet|name|device|device_name)="')

def cut(rows):
    inside = False
    for row in rows:
        if inside and not LEVEL.match(row):
            yield "<cut>"
            continue
        inside = False
        found = QUOTED.search(row)
        if found:
            body = row[found.start():]
            kept = a["token"] and found.group(1) in ("header", "text") and "line2=" not in body and re.search(r"\b%s\b" % re.escape(a["token"]), body)
            closed = re.search(r'" \([^()]*:\d+\)\s*$', body)
            inside = not closed
            if kept and closed:
                row = re.sub(r'\bheader=".*?" text="', 'header="<cut>" text="', row)
            else:
                row = row[:found.start()] + '%s="<cut>"' % found.group(1)
        yield row

def answer(word, number=0, row="", *extra):
    print(word, number, *extra)
    print(row)
    sys.exit()

def shown(i):
    return list(cut((lines + [partial])[max(0, i - 50):i + 1]))[-1]

def keys(first):
    return [m.group(1) for r in lines[first:] for m in [re.search(r"\binjecting key '.*'\(([0-9a-f]+)\)", r)] if m]

def last(pattern, first=0, end=None):
    return max((i for i in range(first, size if end is None else end) if re.search(pattern, lines[i])), default=-1)

if a["stop_from"] is not None:
    hits = []
    for count, kind, back, regex in a["stops"]:
        found = [i for i in range(a["stop_from"], size) if re.search(regex, lines[i])]
        if re.search(regex, partial):
            found.append(size)
        if len(found) >= count:
            hits.append((found[count - 1], kind, back))
    if hits:
        i, kind, back = min(hits, key=lambda h: h[0])
        answer("STOP", i + 1, shown(i), kind, back)

mode = a["mode"]
if mode == "mark":
    answer("YES", size)
if mode == "since":
    print("LINES", 0)
    wanted = re.compile(a["pattern"])
    rows = lines[a["line"]:] + ([partial] if partial else [])
    for row, safe in zip(rows, cut(rows)):
        if wanted.search(row):
            print(safe)
    sys.exit()
if mode == "wait":
    for i in range(a["line"], size):
        if re.search(a["pattern"], lines[i]):
            answer("YES", i + 1, shown(i))
    answer("NO")
if mode == "echo":
    seen = keys(a["line"])
    if seen == a["codes"]:
        answer("YES", size)
    answer("NO" if seen == a["codes"][:len(seen)] else "NEVER")
boot = last("Signature check passed", 0, a["line"] - 1 if mode == "boot" and a["line"] else None)
if mode == "boot":
    answer("YES", boot) if boot >= 0 else answer("NO")
if mode == "behind":
    changed = last(r"\bChatOp::GamChangeFocus\b", max(boot, 0))
    front = last(r"\bchat::ui: Event Focus\b", max(boot, 0))
    answer("YES" if boot >= 0 and (changed > front or changed == front == -1) else "NO")
asked = last("sigchat/clock: question open", max(boot, 0))
clock = asked > last("sigchat/clock: question answered", max(boot, 0)) or (
    last("sigchat/clock: set from unset", max(boot, 0)) > last(r"\binjecting key '", max(boot, 0)))
if mode == "clock":
    answer("NO", 0, "sigchat asks about the clock; a person answers on the device") if clock else answer("YES")
if mode in ("check", "check-menu", "check-select"):
    if clock:
        answer("NO", 0, "sigchat asks about the clock; a person answers on the device")
    if last("Ensuring FIDO", a["stop_from"]) >= 0:
        answer("NO", 0, "a wrong menu item was chosen")
    selects, key = 0, ""
    for row in lines[max(boot, 0):]:
        found = re.search(r"\binjecting key '.*'\(([0-9a-f]+)\)", row)
        if found:
            key = found.group(1)
            if key == "2234":
                selects = selects - 1 if selects > 0 else -1
        elif key == "2234" and "allow_mainmenu: true" in row:
            selects = 2
    if mode == "check-menu" and selects != 0:
        answer("NO", 0, "a menu may still be open")
    if mode == "check-select" and selects < 1:
        answer("NO", 0, "no menu is known to be open")
    answer("YES", size)
sys.exit("unknown mode")
PY
)

read_once() {
    raw=$(timeout -k 5 45 ssh -o ConnectTimeout=10 -o ServerAliveInterval=5 "$PI_HOST" \
        "python3 - $PI_UART_LOG $request" 2>/dev/null <<<"$reader") || return 1
    head=${raw%%$'\n'*}
    rest=''; [ "$raw" = "$head" ] || rest=${raw#*$'\n'}
    [[ $head =~ ^((YES|NO|NEVER|LINES)\ [0-9]+|STOP\ [0-9]+\ [a-z]+\ (yes|no))$ ]]
}
read -r now _ </proc/uptime; end=$((${now%%.*} + seconds))
failed=0
while :; do
    if read_once; then
        failed=0
        rest=$("$here/mask.sh" <<<"$rest") || bad "masking failed"
        read -r word at kind back <<<"$head"
        case "$word $mode" in
            STOP*) echo "STOP $kind $back $at $rest"; exit 3 ;;
            'YES wait') echo "$at $rest"; exit 0 ;;
            'YES echo' | 'YES behind' | 'YES clock') exit 0 ;;
            YES*) echo "$at"; exit 0 ;;
            LINES*) [ -z "$rest" ] || printf '%s\n' "$rest"; exit 0 ;;
            NEVER*) exit 1 ;;
            'NO wait' | 'NO echo') ;;
            NO*) [ -z "$rest" ] || echo "serial: $rest" >&2; exit 1 ;;
        esac
    else
        failed=$((failed + 1))
        [ "$failed" -lt 3 ] || bad "cannot read the serial log"
    fi
    read -r now _ </proc/uptime
    if [ "$failed" -eq 0 ] && [ "${now%%.*}" -ge "$end" ]; then exit 1; fi
    sleep "${POLL:-2}"
done
