#!/usr/bin/env bash
# usage: PI_HOST=pi@<pi-address> PIN_FILE=<file> EXPECT_SHA256=<sha256> \
#            bash tests/precursor/device-test.sh [--no-flash] [--talk]
#   --no-flash  test the image that is running; EXPECT_SHA256 may then be left out
#   --talk      also hold the conversation of conversation.txt
# exit: 0 every step passed, 1 a step failed and the device can be used again, 2 wrong usage,
#   5 a stop: hands off the device until a person has looked (README.md, "After a stop")
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$here/../.." && pwd)"
XOUS_CORE_DIR="${XOUS_CORE_DIR:-$REPO_ROOT/../xous-core}"
XOUS_TARGET="${XOUS_TARGET:-riscv32imac-unknown-xous-elf}"
XOUS_IMG="$XOUS_CORE_DIR/target/$XOUS_TARGET/release/xous.img"
PI_CI_DIR="${PI_CI_DIR:-~/ci}"
PI_FLASH_DIR="${PI_FLASH_DIR:-~/xous-flash}"
BUILD_TIME='[A-Z][a-z]{2}, [0-9]{1,2} [A-Z][a-z]{2} [0-9]{4} [0-9:]{8} [+-][0-9]{4}'
T_LOG_GROWS="${T_LOG_GROWS:-120}"
T_SYNC_FOCUS="${T_SYNC_FOCUS:-3}"
T_SYNC="${T_SYNC:-60}"
T_FLASH="${T_FLASH:-3000}"
T_BOOT="${T_BOOT:-180}"
T_UNLOCK="${T_UNLOCK:-420}"
T_LINK="${T_LINK:-300}"

usage() { echo "device-test: $*; see the top of device-test.sh" >&2; exit 2; }

FLASH=1 TALK=0
for option in "$@"; do
    case $option in
        --no-flash) FLASH=0 ;;
        --talk) TALK=1 ;;
        *) usage "unknown option $option" ;;
    esac
done
[ -n "${PI_HOST:-}" ] || usage "PI_HOST is not set"
[ -f "${PIN_FILE:-}" ] && [ -r "$PIN_FILE" ] && [ -s "$PIN_FILE" ] || usage "PIN_FILE does not name a file with the PIN"
unset EXPECT_IMG_SHA STOP_FROM STOP_BOOTS
if [ -n "${EXPECT_SHA256:-}" ] || ((FLASH)); then
    [[ ${EXPECT_SHA256:-} =~ ^[0-9a-f]{64}$ ]] || usage "EXPECT_SHA256 is not a full sha256"
fi
exec 9<"${BASH_SOURCE[0]}"
flock -n 9 || usage "another device test is running"
exec </dev/null

OUT_DIR="$(mktemp -d "${TMPDIR:-/tmp}/device-test.XXXXXX")" || usage "cannot make a folder for the logs"
TOKEN="v$(date +%d%H%M%S)"
export PI_HOST PIN_FILE XOUS_CORE_DIR XOUS_TARGET PI_CI_DIR OUT_DIR TOKEN
exec 3>&1

if ((FLASH)); then STEPS=(preflight sync flash boot unlock link); else STEPS=(preflight boot unlock link); fi
STEPS+=(to-device from-device)
((!TALK)) || STEPS+=(talk)
STEP='' LOG='' RESULT=''
TOUCHED=0

now() { read -r NOW _ </proc/uptime; NOW=${NOW%%.*}; }
pi() { timeout -k 5 60 ssh -o ConnectTimeout=10 -o ServerAliveInterval=5 "$PI_HOST" "$1" 2>/dev/null; }
serial() { "$here/serial.sh" "$@"; }

say() { printf '%s\n' "$*" >&3; printf '%s\n' "$*" >>"$LOG"; }
not_run() {
    local name seen=0
    for name in "${STEPS[@]}"; do
        ((!seen)) || say "NOT RUN $name"
        [ "$name" != "$STEP" ] || seen=1
    done
    say "logs: $OUT_DIR"
}
fail() {
    trap '' INT TERM HUP
    say "FAIL $STEP: $*"
    not_run
    exit 1
}
# stop <kind> <could the previous image help: yes|no> <reason>
stop() {
    trap '' INT TERM HUP
    say "STOP $STEP: $1: $3"
    pi "mkdir -p $PI_CI_DIR && : > $PI_CI_DIR/stop-device-test" ||
        say "The stop file on the Pi could not be written."
    not_run
    say "Hands off the device until you have looked at its screen and at the serial log."
    say "If it asks to format the storage, never confirm: that erases everything, the link to Signal too."
    if [ "$1" = flash ]; then
        say "Do not unplug or restart it while a sigchat_flash_ session is on the Pi: the flash may be running."
    fi
    if [ "$2" = yes ]; then
        say "The way back is the previous image: copy it over $XOUS_IMG and run"
        say "  EXPECT_SHA256=<its sha256> bash tests/precursor/flash-via-pi.sh"
    else
        say "Do not flash another image before you know the cause."
    fi
    say "What to do next: tests/precursor/README.md, \"After a stop\"."
    exit 5
}
# Before the flash or the PIN a fault of the rig is a failure, after it a stop.
rig() {
    ((!TOUCHED)) || stop rig no "$*"
    fail "$*"
}
interrupted() {
    ((!TOUCHED)) || stop interrupted no "the test was ended; a flash on the Pi goes on"
    fail "the test was ended"
}

stop_seen() {
    local kind way line text
    read -r _ kind way line text <<<"$1"
    [[ $kind =~ ^[a-z]+$ && $way =~ ^(yes|no)$ ]] || stop rig no "serial.sh reported a stop that is not understood"
    stop "$kind" "$way" "line $line of the serial log: $text"
}

# await <from line> <until, uptime> <kind> <could the previous image help> <pattern>   sets AT
await() {
    local out rc left
    now
    left=$(($2 - NOW))
    out=$(serial wait "$1" $((left > 0 ? left : 0)) "$5")
    rc=$?
    printf '%s\n' "$out"
    case $rc in
        0) AT=${out%% *} ;;
        1) stop "$3" "$4" "not seen in time: $5" ;;
        3) stop_seen "$out" ;;
        *) rig "the serial log cannot be read" ;;
    esac
    [[ $AT =~ ^[0-9]+$ ]] || rig "no line number from serial.sh"
}

no_clock_question() {
    local answer seen
    answer=$(serial clock 2>&1)
    case $? in
        0) return ;;
        1) ;;
        *) rig "the serial log cannot be read" ;;
    esac
    seen=$(serial check 2>/dev/null)
    [ $? -ne 3 ] || stop_seen "$seen"
    fail "${answer#serial: }"
}

boot_state() {
    local boot
    boot=$(serial boot) || { echo unknown; return; }
    "$here/inject-pin.sh" --state "$boot" || echo unknown
}

one_build_time() {
    [ -n "$BUILT_ON" ] && [[ $BUILT_ON != *$'\n'* ]] || fail "the image does not hold exactly one build time"
}

image_ok() {
    [ -f "$XOUS_IMG" ] || fail "no image at $XOUS_IMG"
    [ "$(sha256sum -- "$XOUS_IMG" | cut -d' ' -f1)" = "$EXPECT_SHA256" ] || fail "hash mismatch: $XOUS_IMG is not EXPECT_SHA256"
    BUILT_ON=$(LC_ALL=C grep -aoE "$BUILD_TIME" "$XOUS_IMG" | sort -u)
    one_build_time
}

capture_ok() {
    local sessions lines want='/dev/[A-Za-z0-9]+ [0-9]+(,[a-z0-9-]+)*$'
    sessions=$(pi 'screen -ls 2>&1; true') || fail "the screen sessions cannot be listed"
    [ "$(grep -cE '^[[:space:]]+[0-9]+[.]uart[[:space:]]' <<<"$sessions")" -eq 1 ] || fail "need exactly one screen session named uart"
    lines=$(pi "pgrep -a -f 'SCREEN.*uart'" | grep -E '^[0-9]+ SCREEN .*[[:space:]]uart[[:space:]]')
    [[ $lines != *$'\n'* && $lines =~ $want && $lines, == *,-ixon,* && $lines, == *,-ixoff,* ]] ||
        fail "the uart session does not run once with -ixon and -ixoff: ${lines:-no process}"
    pi 'screen -S uart -X logfile flush 1' || fail "the uart session cannot be told to write its log every second"
}

do_preflight() {
    local lines
    ((!FLASH)) || image_ok
    lines=$(serial since 0 'PDDB[.]REQFMT') || fail "the serial log cannot be read"
    [ -z "$lines" ] || stop storage yes "a format request is in the serial log"
    if ((!FLASH)) && [ -n "${EXPECT_SHA256:-}" ]; then export EXPECT_IMG_SHA=$EXPECT_SHA256; fi
    timeout --foreground -k 5 180 bash "$here/preflight.sh" 2>&1 || fail "preflight.sh found a fault"
    if [ -n "${EXPECT_IMG_SHA:-}" ]; then
        BUILT_ON=$(pi "LC_ALL=C grep -aoE '$BUILD_TIME' $PI_FLASH_DIR/xous.img" | sort -u)
        one_build_time
    fi
    capture_ok
    START=$(serial mark) || fail "the serial log cannot be read"
    if [ "$(boot_state)" != prompt ]; then
        serial wait "$START" "$T_LOG_GROWS" . >/dev/null || fail "the serial log does not grow"
    fi
    echo quit | python3 "$here/peer.py" || fail "the peer is not ready"
}

sync_key() {
    local out rc
    out=$("$here/keys.sh" "$@")
    rc=$?
    printf '%s\n' "$out"
    case $rc in
        0) ;;
        2) fail "the serial log cannot be read" ;;
        3) stop_seen "$(grep '^STOP ' <<<"$out")" ;;
        *) no_clock_question; fail "a key had no right echo" ;;
    esac
}
behind() {
    serial behind
    case $? in
        0) ;;
        2) fail "the serial log cannot be read" ;;
        *) fail "sigchat may be in front, $1" ;;
    esac
}
do_sync() {
    local out rc mark
    export STOP_FROM=$START STOP_BOOTS=0
    case $(boot_state) in
        prompt) RESULT="SKIP sync: the storage is not mounted"; return ;;
        mounted) ;;
        *) fail "whether the storage is mounted is not known" ;;
    esac
    no_clock_question
    sync_key MENU
    sync_key DOWN
    sync_key SELECT
    sync_key SELECT
    sleep "$T_SYNC_FOCUS"
    behind "nothing is typed"
    sync_key TEXT 'pddb sync'
    behind "no Enter"
    mark=$(serial mark) || fail "the serial log cannot be read"
    sync_key ENTER
    out=$(serial wait "$mark" "$T_SYNC" 'PDDB[.]SYNCDONE')
    rc=$?
    printf '%s\n' "$out"
    case $rc in
        0) ;;
        2) fail "the serial log cannot be read" ;;
        3) stop_seen "$out" ;;
        *) fail "no answer to pddb sync" ;;
    esac
}

do_flash() {
    local out=$OUT_DIR/flash-via-pi.log rc failed
    unset STOP_FROM STOP_BOOTS
    MARK=$(serial mark) && [[ $MARK =~ ^[1-9][0-9]*$ ]] || fail "no mark in the serial log, no flash"
    TOUCHED=1
    timeout --foreground -k 5 "$T_FLASH" bash "$here/flash-via-pi.sh" >"$out" 2>&1
    rc=$?
    cat "$out"
    grep -q 'Launching detached' "$out" || fail "nothing was flashed: $(grep -m1 '^ERROR' "$out" || echo "see $out")"
    [ "$rc" -ne 0 ] || ! grep -q 'Flash complete (FLASH_RC=0)' "$out" || return 0
    if failed=$(grep -oE -m1 'Flash FAILED \(usb_update.py exit [0-9]{1,3}' "$out"); then
        stop flash yes "usb_update.py ended with ${failed##* }"
    fi
    stop flash no "the outcome of the flash is not known; it may still be running"
}

do_boot() {
    local until built out
    now
    until=$((NOW + T_BOOT))
    built=$(sed 's/[][\\.*^$+?(){}|]/\\&/g' <<<"${BUILT_ON:-}")
    if ((FLASH)); then
        await "$MARK" "$until" boot yes 'Signature check passed'
        await "$AT" "$until" boot yes "Built on $built( \\(|\\s*\$)"
        BOOT_LINE=$AT
        STOP_FROM=$(serial boot "$AT") && [[ $STOP_FROM =~ ^[0-9]+$ ]] && ((STOP_FROM >= MARK)) ||
            stop rig no "the start of the new boot was not found"
        export STOP_FROM
        await "$STOP_FROM" "$until" boot yes 'Welcome to Xous'
        await "$STOP_FROM" "$until" boot yes 'character injection via console UART is enabled'
        await "$STOP_FROM" "$until" boot yes 'ROOTKEY[.]BOOTPW'
    else
        STOP_FROM=$(serial boot) && [[ $STOP_FROM =~ ^[0-9]+$ ]] || fail "no boot in the serial log"
        export STOP_FROM
        await "$STOP_FROM" "$until" boot no 'xous_ticktimer: Built on '
        BOOT_LINE=$AT
        if [ -z "${EXPECT_SHA256:-}" ]; then
            say "Which image runs is not known: EXPECT_SHA256 is not set."
            return
        fi
        out=$(serial wait "$STOP_FROM" 0 "xous_ticktimer: Built on $built( \\(|\\s*\$)")
        case $? in
            0) ;;
            1) fail "the image that runs does not have the build time of the one that EXPECT_SHA256 names" ;;
            3) stop_seen "$out" ;;
            *) rig "the serial log cannot be read" ;;
        esac
    fi
}

do_unlock() {
    local rc answer
    answer=$(serial check)
    rc=$?
    case $rc in
        0) ;;
        1) no_clock_question; fail "a wrong menu item was chosen earlier in this boot" ;;
        3) stop_seen "$answer" ;;
        *) rig "the serial log cannot be read, the PIN was not typed" ;;
    esac
    TOUCHED=1
    timeout --foreground -k 5 "$T_UNLOCK" "$here/unlock.sh" "$STOP_FROM" "$PIN_FILE"
    rc=$?
    case $rc in
        0) return ;;
        1) stop unlock no "wrong PIN; it is never typed again" ;;
        3) stop storage yes "the device asks to format its storage" ;;
    esac
    answer=$(serial check)
    [ $? -ne 3 ] || stop_seen "$answer"
    case $rc in
        4)
            answer=$("$here/inject-pin.sh" --state "$STOP_FROM") || answer=unknown
            [ "$answer" != waiting ] || stop unlock yes "no PIN prompt came"
            stop unlock no "the PIN was not typed, state: $answer" ;;
        *) stop unlock no "whether the PIN was typed or taken is not known" ;;
    esac
}

do_link() {
    local until
    now
    until=$((NOW + T_LINK))
    await "$BOOT_LINE" "$until" link no 'store=PDDB \(real\)'
    await "$BOOT_LINE" "$until" link no 'load_registered OK'
    await "$BOOT_LINE" "$until" link no '\bsigchat/gam_app: LinkComplete'
    await "$BOOT_LINE" "$until" link no '\bsigchat/gam_app: receive loop established'
}

message() {
    local rc seen
    no_clock_question
    "$here/messages.sh" "$1"
    rc=$?
    [ "$rc" -ne 2 ] || stop rig no "the serial log cannot be read"
    seen=$(serial check)
    case $? in
        0 | 1) ;;
        3) stop_seen "$seen" ;;
        *) stop rig no "the serial log cannot be read" ;;
    esac
    [ "$rc" -ne 3 ] || stop rig no "messages.sh saw a stop that is gone"
    [ "$rc" -ne 0 ] || return 0
    [ "$rc" -ne 4 ] || fail "out of time"
    no_clock_question
    fail "$(grep -E "^($1|messages|peer): " "$LOG" | tail -n 1)"
}
do_to_device() { message to-device; }
do_from_device() { message from-device; }
do_talk() { message talk; }

trap interrupted INT TERM HUP
LOG=$OUT_DIR/preflight.log
for STEP in "${STEPS[@]}"; do
    LOG=$OUT_DIR/$STEP.log RESULT=''
    now
    begun=$NOW
    "do_${STEP//-/_}" >>"$LOG" 2>&1
    now
    say "${RESULT:-PASS $STEP ($((NOW - begun)) s)}"
done
say "logs: $OUT_DIR"
