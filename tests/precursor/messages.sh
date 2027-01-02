#!/usr/bin/env bash
# usage: PI_HOST=pi@<pi-address> PIN_FILE=<file> STOP_FROM=<line> TOKEN=v<8 digits> OUT_DIR=<folder> \
#            messages.sh to-device|from-device|talk
#   to-device one message to the device, from-device one from it, talk the conversation of conversation.txt.
#   The last two need a passed to-device with the same OUT_DIR, in the same boot. STOP_FROM is the mark that
#   serial.sh and keys.sh need. TOKEN begins every message. to-device refuses when sigchat has drawn a
#   conversation since the last boot. A stop prints the line "STOP <kind> ..." of serial.sh.
# exit: 0 pass, 1 fail, 2 the serial log could not be read, 3 a stop pattern, 4 the step's cap,
#   5 wrong usage or a fault of the peer
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

T_TO_DEVICE="${T_TO_DEVICE:-420}"
T_INBOUND="${T_INBOUND:-120}"
T_FOCUS="${T_FOCUS:-10}"
T_RENDER="${T_RENDER:-15}"
T_FROM_DEVICE="${T_FROM_DEVICE:-600}"
T_SENDING="${T_SENDING:-15}"
T_SENT="${T_SENT:-300}"
T_PEER="${T_PEER:-240}"
T_TALK="${T_TALK:-3300}"
T_TALK_TO_DEVICE="${T_TALK_TO_DEVICE:-120}"
T_TALK_TO_PEER="${T_TALK_TO_PEER:-240}"
T_TALK_SETTLE="${T_TALK_SETTLE:-120}"
INJECTED='injecting key '
FOCUS='allow_mainmenu: true|ChatOp::GamChangeFocus|chat::ui: Event (Focus|F[1-4])'
NEVER='sigchat/mark: ts=never'
PEER_PID=
RECORDING=0

end() {
    local code=$1
    shift
    if [ "$RECORDING" -eq 1 ]; then
        RECORDING=0
        gather "$code"
        write_table || echo "messages: cannot write conversation.tsv" >&2
    fi
    [ -z "$*" ] || echo "$STEP: $*"
    peer_stop
    exit "$code"
}
fault() { echo "messages: $*" >&2; RECORDING=0; peer_stop; exit 5; }

_now() { read -r NOW _ </proc/uptime && NOW=${NOW%%.*} || fault "cannot read /proc/uptime"; }
_ms() { read -r MS _ </proc/uptime && MS=${MS/./}0 || fault "cannot read /proc/uptime"; }
left() { _now; LEFT=$((DEADLINE - NOW)); }
within_cap() { left; [ "$LEFT" -gt 0 ] || end 4 "the cap is reached"; }

serial_failed() {
    case $1 in
        2) end 2 "the serial log could not be read" ;;
        3) [ -z "$2" ] || echo "$2"; end 3 "a stop pattern was seen" ;;
        *) fault "serial.sh ended with $1" ;;
    esac
}
mark() {
    MARK=$("$here/serial.sh" mark)
    local rc=$?
    [ "$rc" -eq 0 ] || serial_failed "$rc" "$MARK"
    [[ $MARK =~ ^[0-9]+$ ]] || end 2 "no length of the serial log"
}
# 0 seen, 1 not seen in time
wait_for() {
    local seconds=$2 rc
    within_cap
    [ "$seconds" -ge 1 ] || seconds=1
    [ "$seconds" -le "$LEFT" ] || seconds=$LEFT
    SEEN=$("$here/serial.sh" wait "$1" "$seconds" "$3")
    rc=$?
    [ "$rc" -le 1 ] || serial_failed "$rc" "$SEEN"
    [ "$rc" -eq 0 ] || within_cap
    return "$rc"
}
since() {
    local rc
    FOUND=$("$here/serial.sh" since "$1" "$2")
    rc=$?
    [ "$rc" -eq 0 ] || { [ "$rc" -eq 1 ] && [ -z "$FOUND" ]; } || serial_failed "$rc" "$FOUND"
}
watch() { ! wait_for "$START" "$1" "$NEVER" || fault "the pattern that is never written was seen"; }
key() {
    local rc
    within_cap
    "$here/keys.sh" "$@"
    rc=$?
    case $rc in
        0) ;;
        2 | 3) serial_failed "$rc" "" ;;
        *) return 1 ;;
    esac
}

peer_start() {
    trap : PIPE
    coproc PEER_CO { exec python3 "$here/peer.py"; }
    PEER_PID=$!
    exec {PEER_OUT}<&"${PEER_CO[0]:-}" {PEER_IN}>&"${PEER_CO[1]:-}" || { PEER_PID=; fault "the peer did not start"; }
    within_cap
    peer_read "$LEFT"
    [ "$ANSWER" = ready ] || fault "the peer is not ready"
}
peer_read() { IFS= read -r -t "$1" ANSWER <&"$PEER_OUT" || fault "the peer does not answer"; }
peer_ask() { printf '%s\n' "$1" >&"$PEER_IN" || fault "the peer is gone"; }
peer_send() {
    peer_ask "send $1"
    peer_read 150
    [[ $ANSWER =~ ^sent\ ts=([0-9]{13})$ ]] || return 1
    SENT=${BASH_REMATCH[1]}
}
peer_expect() {
    local seconds=$2
    within_cap
    [ "$seconds" -ge 1 ] || seconds=1
    [ "$seconds" -le "$LEFT" ] || seconds=$LEFT
    peer_ask "expect $1 $seconds"
    peer_read $((seconds + 30))
    [[ $ANSWER =~ ^got\ ts=[0-9]+\ copies=([0-9]+)\ device=([0-9]+)\ text=(.*)$ ]] || { within_cap; return 1; }
    COPIES=${BASH_REMATCH[1]} FROM=${BASH_REMATCH[2]} TEXT=${BASH_REMATCH[3]}
}
peer_stop() {
    [ -n "$PEER_PID" ] || return 0
    local pid=$PEER_PID
    PEER_PID=
    { echo quit >&"$PEER_IN"; } 2>/dev/null
    for _ in {1..350}; do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
    kill "$pid" 2>/dev/null
    wait "$pid" 2>/dev/null
}
trap peer_stop EXIT
trap 'trap "" INT TERM HUP; exit 5' INT TERM HUP

in_front() {
    since "$FOCUS_FROM" "$FOCUS"
    [[ ${FOUND##*$'\n'} == *'Event Focus'* ]] || return 1
    since "$OPENED_FROM" 'sigchat/render: '
    awk -v thread="sigchat/render: thread uuid=$THREAD " -v shown=" ts=$SHOWN " '
        index($0, thread) && index($0, shown) { opened = 1 }
        opened && !index($0, thread) { other = 1 }
        END { exit !(opened && !other) }' <<<"$FOUND"
}

# 0 sent, with N its timestamp; 1 not sent, with WHY; no key may follow a 1
device_send() {
    local from
    in_front || { WHY="the peer's conversation is not in front"; return 1; }
    mark
    from=$MARK
    key TEXT "$1" || { WHY="a key was not echoed"; return 1; }
    since "$from" "$INJECTED"
    [ "$(grep -c "$INJECTED" <<<"$FOUND")" -eq "${#1}" ] || { WHY="other keys among the text"; return 1; }
    in_front || { WHY="the peer's conversation left the front"; return 1; }
    _now
    _ms
    ENTERED=$NOW ENTERED_AT=$MS
    key ENTER || { WHY="Enter was not echoed"; return 1; }
    wait_for "$from" "$T_SENDING" 'sigchat/mark: ts=[0-9]+ peer=[^ ]+ status=sending' ||
        { WHY="the device did not begin to send"; return 1; }
    [[ $SEEN =~ mark:\ ts=([0-9]{13})\  ]] || { WHY="no timestamp of the message"; return 1; }
    N=${BASH_REMATCH[1]}
    FROM_LINE=$from
}

to_device() {
    local text="$TOKEN to device" menu home
    rm -f "$STATE" || fault "cannot remove $STATE"
    fresh_boot
    peer_start
    mark
    START=$MARK
    peer_send "$text" || end 5 "the peer could not send"
    wait_for "$START" "$T_INBOUND" "gam_app: inbound message,.* group=(true|false)( ts=$SENT\\b|(?! ts=))" || end 1 "the message did not arrive"
    watch 2
    not_pending

    key MENU && key DOWN && key SELECT && key DOWN || end 1 "a menu key was not echoed"
    mark
    menu=$MARK
    key SELECT || end 1 "a menu key was not echoed"
    wait_for "$menu" "$T_FOCUS" 'chat::ui: Event Focus' || end 1 "sigchat did not come to the front"

    mark
    home=$MARK
    key ENTER || end 1 "Enter was not echoed"
    wait_for "$home" "$T_RENDER" 'sigchat/render: overview' || end 1 "the list of conversations did not open"

    mark
    key ENTER || end 1 "Enter was not echoed"
    wait_for "$MARK" "$T_RENDER" "sigchat/render: thread uuid=[^ ]+ ts=$SENT (.*text=\"$text\"|dir=in .*text=<${#text} bytes>)" ||
        end 1 "the message is not in the conversation that opened"
    [[ $SEEN =~ thread\ uuid=([^ ]+)\  ]] || fault "no conversation in the line of serial.sh"
    FOCUS_FROM=$menu OPENED_FROM=$MARK THREAD=${BASH_REMATCH[1]} SHOWN=$SENT
    not_pending
    in_front || end 1 "the peer's conversation is not in front"
    printf '%s %s %s %s\n' "$FOCUS_FROM" "$OPENED_FROM" "$THREAD" "$SHOWN" >"$STATE" || fault "cannot write $STATE"
    end 0 "the device shows the peer's message"
}
# Enter would send what an earlier run left in the input line.
fresh_boot() {
    local boot rc
    boot=$("$here/serial.sh" boot)
    rc=$?
    [ "$rc" -ne 1 ] || end 1 "no boot in the serial log"
    [ "$rc" -eq 0 ] || serial_failed "$rc" "$boot"
    since "$boot" '/render: '
    [ -z "$FOUND" ] || end 1 "sigchat has been in use since the last boot"
}
not_pending() {
    since "$START" 'sigchat/msgreq: .*state=pending'
    [ -z "$FOUND" ] || end 1 "a message request is waiting; the peer may not be accepted"
}

from_device() {
    local text="$TOKEN from device"
    peer_start
    device_send "$text" || end 1 "$WHY"
    wait_for "$FROM_LINE" "$T_SENT" "sigchat/mark: ts=$N peer=[^ ]+ status=(sent|not-sent|not-confirmed)" ||
        end 1 "the device did not report it sent"
    [[ $SEEN != *status=not-* ]] || end 1 "the device reports it ${SEEN##*status=}"
    peer_expect "$N" "$T_PEER" || end 1 "the peer did not get it"
    START=$FROM_LINE
    watch 2
    peer_expect "$N" 1 || fault "the peer lost a message"
    [ "$TEXT" = "$text" ] || end 1 "the text was changed"
    [ "$FROM" -ne 1 ] || end 1 "it came from device 1"
    since "$FROM_LINE" "sigchat/mark: ts=$N peer=[^ ]+ status=delivered"
    FOUND="delivered mark: $([ -n "$FOUND" ] && echo yes || echo no)"
    [ "$COPIES" -eq 1 ] || end 1 "1 of 1 messages from the device reached the peer more than once: $COPIES copies; $FOUND"
    end 0 "the peer got it once; $FOUND"
}

read_conversation() {
    local line LC_ALL=C
    local -A sizes=()
    SIDE=() WHEN=() BODY=()
    while IFS= read -r line || [ -n "$line" ]; do
        [[ $line =~ ^(peer|device)\ +(after\ +([0-9]{1,3})|now)\ +([a-z0-9.,?!][a-z0-9 .,?!]{0,65})$ && $line != *' ' ]] ||
            fault "conversation.txt: not understood: $line"
        SIDE+=("${BASH_REMATCH[1]}")
        WHEN+=("${BASH_REMATCH[3]:-now}")
        printf -v line '%s %02d %s' "$TOKEN" "${#SIDE[@]}" "${BASH_REMATCH[4]}"
        BODY+=("$line")
        if [ "${SIDE[-1]}" = peer ]; then
            [ -z "${sizes[${#line}]:-}" ] || fault "conversation.txt: two lines of the peer have one length"
            sizes[${#line}]=1
        fi
    done <"$here/conversation.txt" || fault "cannot read conversation.txt"
    COUNT=${#SIDE[@]}
    ((COUNT >= 1 && COUNT <= 99)) && [ "${WHEN[0]}" != now ] || fault "conversation.txt: bad number of lines or first line"
}

wait_arrivals() {
    local i bound
    for i in ${OUTSTANDING[@]+"${OUTSTANDING[@]}"}; do
        _now
        if [ "${SIDE[i]}" = peer ]; then
            bound=$((T_TALK_TO_DEVICE - (NOW - BEGUN[i])))
            if wait_for "$START" "$bound" "sigchat/render: thread uuid=[^ ]+ ts=${TS[i]} "; then
                _now
                [ $((NOW - BEGUN[i])) -gt "$T_TALK_TO_DEVICE" ] || INTIME[i]=1
                _ms
                ARRIVED[i]=$MS
            fi
        else
            bound=$((T_TALK_TO_PEER - (NOW - BEGUN[i])))
            peer_expect "${TS[i]}" "$bound" || :
        fi
    done
    OUTSTANDING=()
}

talk() {
    local i why=
    declare -ga TS=() ACTED=() BEGUN=() ARRIVED=() INTIME=()
    OUTSTANDING=() NOTES=()
    read_conversation
    peer_start
    mark
    START=$MARK
    RECORDING=1
    for ((i = 0; i < COUNT; i++)); do
        if [ "${WHEN[i]}" != now ]; then
            wait_arrivals
            [ "${WHEN[i]}" -eq 0 ] || watch "${WHEN[i]}"
        fi
        within_cap
        _now
        _ms
        BEGUN[$i]=$NOW ACTED[$i]=$MS
        if [ "${SIDE[i]}" = peer ]; then
            watch 1
            peer_send "${BODY[i]}" || end 5 "line $((i + 1)): the peer could not send"
            TS[$i]=$SENT
        else
            device_send "${BODY[i]}" || end 1 "line $((i + 1)): $WHY"
            TS[$i]=$N BEGUN[$i]=$ENTERED ACTED[$i]=$ENTERED_AT
        fi
        OUTSTANDING+=("$i")
    done
    wait_arrivals
    watch "$T_TALK_SETTLE"
    RECORDING=0
    gather 0
    write_table || fault "cannot write conversation.tsv"
    [ "$PEER_TOLD" -eq 1 ] || fault "the peer is gone"
    [ ${#NOTES[@]} -eq 0 ] || printf 'talk: %s\n' "${NOTES[@]}"
    [ "$GATHERED" -eq 1 ] || end 2 "the serial log could not be read at the end"
    [ "$BAD" -eq 0 ] || why="$BAD of $COUNT lines failed, or a message was marked not-sent or not-confirmed; "
    [ "$EXTRA" -le 1 ] || why+="$DOUBLED of $FROM_DEVICE messages from the device reached the peer more than once; "
    [ -z "$why" ] || end 1 "${why}see conversation.tsv"
    end 0 "$COUNT of $COUNT lines delivered in order"
}

# Runs after a stop too, so it reads only and never calls end.
gather() {
    local code=$1 rc line
    GATHERED=1 DEVICE_LINES= PEER_LINES=()
    if [ "$code" -ne 2 ]; then
        DEVICE_LINES=$("$here/serial.sh" since "$START" 'sigchat/render: thread |sigchat/mark: |gam_app: inbound message')
        rc=$?
        [ "$rc" -eq 0 ] || { [ "$rc" -eq 1 ] && [ -z "$DEVICE_LINES" ]; } || GATHERED=0
    else
        GATHERED=0
    fi
    PEER_TOLD=0
    { printf 'log\n' >&"$PEER_IN"; } 2>/dev/null || return
    while IFS= read -r -t 30 line <&"$PEER_OUT"; do
        [ "$line" != end ] || { PEER_TOLD=1; return; }
        PEER_LINES+=("$line")
    done
}

iso() { date -d "@$((($1 + WALL) / 1000))" -Is; }
seconds_of() { printf '%d.%d' $(($1 / 1000)) $(($1 % 1000 / 100)); }

write_table() {
    local i nn line size inbound=0 known=0 verdict seen_ts copies order spent when last arrived text
    local -A shown=() shown_text=() first=() bytes=() stamped=() line_of=() got=() got_text=() got_at=() got_from=() spent_on=()
    local -a sorted
    BAD=0 DOUBLED=0 EXTRA=0 FROM_DEVICE=0
    for i in "${!TS[@]}"; do [ "${SIDE[i]}" != peer ] || line_of[${TS[i]}]=$i; done
    _ms
    WALL=$(($(date +%s%3N) - MS))
    while IFS= read -r line; do
        if [[ $line =~ gam_app:\ inbound\ message,.*\(([0-9]+)\ bytes\)\ group=(true|false)(\ ts=([0-9]{13}))? ]]; then
            inbound=$((inbound + 1))
            size=${BASH_REMATCH[1]}
            if [ "${BASH_REMATCH[2]}" = true ]; then :
            elif [ -n "${BASH_REMATCH[4]}" ]; then stamped[${BASH_REMATCH[4]}]=$((${stamped[${BASH_REMATCH[4]}]:-0} + 1))
            else bytes[$size]=$((${bytes[$size]:-0} + 1))
            fi
        elif [[ $line =~ render:\ thread\ .*\ ts=([0-9]{13})\ dir=in\ .*text=\<([0-9]+)\ bytes\> ]]; then
            i=${line_of[${BASH_REMATCH[1]}]:-}
            [ -n "$i" ] || continue
            printf -v nn '%02d' $((i + 1))
            [ -n "${first[device$nn]:-}" ] || first[device$nn]=$((${#first[@]} + 1))
            shown[$nn]=${BASH_REMATCH[1]}
            shown_text[$nn]="<${BASH_REMATCH[2]} bytes>"
            [ "${BASH_REMATCH[2]}" -ne "${#BODY[i]}" ] || shown_text[$nn]=${BODY[i]}
        elif [[ $line =~ render:\ thread\ .*\ ts=([0-9]{13})\ .*text=\"($TOKEN\ ([0-9]{2})\ .*)\"\ footer= ]]; then
            nn=${BASH_REMATCH[3]}
            [ -n "${first[device$nn]:-}" ] || first[device$nn]=$((${#first[@]} + 1))
            [[ " ${shown[$nn]:-} " == *" ${BASH_REMATCH[1]} "* ]] || shown[$nn]="${shown[$nn]:-}${shown[$nn]:+ }${BASH_REMATCH[1]}"
            shown_text[$nn]=${BASH_REMATCH[2]}
        elif [[ $line == *'sigchat/mark: '*'status=not-'* ]]; then
            BAD=$((BAD + 1))
            NOTES+=("the device marked a message not-sent or not-confirmed")
        fi
    done <<<"$DEVICE_LINES"
    for line in ${PEER_LINES[@]+"${PEER_LINES[@]}"}; do
        [[ $line =~ ^msg\ ts=([0-9]+)\ device=([0-9]+)\ at=([0-9]+)\ text=($TOKEN\ ([0-9]{2})\ .*)$ ]] || continue
        nn=${BASH_REMATCH[5]}
        got[$nn]="${got[$nn]:-}${got[$nn]:+ }${BASH_REMATCH[1]}"
        [ -z "${first[peer$nn]:-}" ] || continue
        first[peer$nn]=$((${#first[@]} + 1))
        got_from[$nn]=${BASH_REMATCH[2]} got_at[$nn]=${BASH_REMATCH[3]} got_text[$nn]=${BASH_REMATCH[4]}
    done

    {
        printf 'nn\tside\tpause\tacted\tts\tarrived\tseconds\tcopies\tin_order\tverdict\n'
        for ((i = 0; i < COUNT; i++)); do
            printf -v nn '%02d' $((i + 1))
            seen_ts='' copies=0 order=- spent=- when=- arrived=- text=''
            if [ "${SIDE[i]}" = peer ]; then
                line=device$nn
                read -r -a sorted <<<"${shown[$nn]:-}"
                seen_ts=${sorted[0]:-}
                size=${stamped[${TS[$i]:-none}]:-${bytes[${#BODY[i]}]:-0}}
                known=$((known + size))
                copies=$((size == 0 || size > ${#sorted[@]} ? size : ${#sorted[@]}))
                text=${shown_text[$nn]:-}
                when=${ARRIVED[$i]:-}
            else
                line=peer$nn
                read -r -a sorted <<<"${got[$nn]:-}"
                seen_ts=${sorted[0]:-}
                copies=${#sorted[@]}
                text=${got_text[$nn]:-}
                when=${got_at[$nn]:-}
                FROM_DEVICE=$((FROM_DEVICE + 1))
                [ "$copies" -le 1 ] || { DOUBLED=$((DOUBLED + 1)); EXTRA=$((EXTRA + copies - 1)); NOTES+=("line $nn reached the peer $copies times"); }
            fi
            if [ -n "${first[$line]:-}" ]; then
                order=yes
                for last in "${!first[@]}"; do
                    [[ ${last%??} != "${line%??}" || 10#${last: -2} -le 10#$nn ]] || [ "${first[$last]}" -gt "${first[$line]}" ] || order=no
                    [[ ${last%??} != "${line%??}" || 10#${last: -2} -ge 10#$nn ]] || [ "${first[$last]}" -lt "${first[$line]}" ] || order=no
                done
            fi
            if [ -n "$when" ]; then
                spent=$((when - ACTED[$i]))
                [ "${SIDE[i]}" = peer ] || [ "$spent" -gt $((T_TALK_TO_PEER * 1000)) ] || INTIME[i]=1
                spent_on[${SIDE[i]}]+="$spent"$'\n'
                arrived=$(iso "$when")
                spent=$(seconds_of "$spent")
            fi
            if [ -z "${TS[$i]:-}" ]; then verdict=not-sent
            elif [ -z "$seen_ts" ]; then verdict=missing
            elif [ "$text" != "${BODY[i]}" ]; then verdict=changed
            elif [ "$copies" -eq 0 ]; then verdict=uncounted
            elif [ "$copies" -ne 1 ] && { [ "${SIDE[i]}" = peer ] || [ "$(printf '%s\n' "${sorted[@]}" | sort -u | wc -l)" -ne 1 ]; }; then verdict=repeated
            elif [ "$seen_ts" != "${TS[$i]}" ]; then verdict=timestamp
            elif [ "${SIDE[i]}" = device ] && [ "${got_from[$nn]}" -eq 1 ]; then verdict=device-1
            elif [ -z "${INTIME[$i]:-}" ]; then verdict=late
            elif [ "$order" != yes ]; then verdict=order
            else verdict=ok
            fi
            [ "$verdict" = ok ] || BAD=$((BAD + 1))
            printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$nn" "${SIDE[i]}" "${WHEN[i]}" \
                "$([ -n "${ACTED[$i]:-}" ] && iso "${ACTED[$i]}" || echo -)" "${TS[$i]:--}" "$arrived" "$spent" "$copies" "$order" "$verdict"
        done
        for line in peer device; do
            mapfile -t sorted < <(printf '%s' "${spent_on[$line]:-}" | sort -n)
            [ ${#sorted[@]} -gt 0 ] || continue
            printf '# from the %s: median %s s, longest %s s, of %d\n' "$line" \
                "$(seconds_of "${sorted[(${#sorted[@]} - 1) / 2]}")" "$(seconds_of "${sorted[-1]}")" ${#sorted[@]}
        done
        if [ "$inbound" -gt "$known" ]; then
            NOTES+=("$((inbound - known)) inbound lines are not the peer's; counted by timestamp and length")
        fi
        for line in ${NOTES[@]+"${NOTES[@]}"}; do printf '# %s\n' "$line"; done
        [ "$GATHERED" -eq 1 ] || printf '# the serial log could not be read at the end\n'
        [ "$PEER_TOLD" -eq 1 ] || printf '# the peer did not answer at the end\n'
    } >"$OUT_DIR/conversation.tsv"
}

[ $# -eq 1 ] && [[ $1 =~ ^(to-device|from-device|talk)$ ]] || fault "usage: see the top of messages.sh"
STEP=$1
[ -n "${PI_HOST:-}" ] && [ -s "${PIN_FILE:-}" ] || fault "PI_HOST or PIN_FILE is not set"
[[ ${TOKEN:-} =~ ^v[0-9]{8}$ ]] || fault "TOKEN is not v and 8 digits"
[[ ${STOP_FROM:-} =~ ^[0-9]+$ ]] || fault "STOP_FROM is not a line number"
[ -d "${OUT_DIR:-}" ] && [ -w "$OUT_DIR" ] || fault "OUT_DIR is not a folder to write in"
export PI_HOST PIN_FILE TOKEN STOP_FROM
STATE="$OUT_DIR/messages.state"
case $STEP in
    to-device) CAP=$T_TO_DEVICE ;;
    from-device) CAP=$T_FROM_DEVICE ;;
    talk) CAP=$T_TALK ;;
esac
_now
DEADLINE=$((NOW + CAP))
if [ "$STEP" != to-device ]; then
    [ -r "$STATE" ] && read -r FOCUS_FROM OPENED_FROM THREAD SHOWN <"$STATE" &&
        [[ $FOCUS_FROM$OPENED_FROM$SHOWN =~ ^[0-9]+$ && -n $THREAD ]] || fault "$STEP needs a passed to-device in $OUT_DIR"
fi
"${STEP//-/_}"
