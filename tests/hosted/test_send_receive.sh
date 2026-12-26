#!/usr/bin/env bash

set -u
set -o pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=test_helpers.sh
source "$SCRIPT_DIR/test_helpers.sh"

XOUS_CORE_DIR="${XOUS_CORE_DIR:-$(sigchat_repo_root)/../xous-core}"
SIGCHAT_BIN_PATH="${SIGCHAT_BIN_PATH:-$(sigchat_repo_root)/target/release/sigchat}"
export DISPLAY="${DISPLAY:-localhost:10.0}"
BOOT_TIMEOUT="${BOOT_TIMEOUT:-180}"
LINK_TIMEOUT="${LINK_TIMEOUT:-90}"
RECEIVE_TIMEOUT_PER_MSG="${RECEIVE_TIMEOUT_PER_MSG:-30}"
RECEIVE_COUNT="${RECEIVE_COUNT:-5}"
IDLE_DURATION="${IDLE_DURATION:-420}"
PDDB_TRUNCATE_TIMEOUT="${PDDB_TRUNCATE_TIMEOUT:-180}"

LOG_DIR="$(mktemp -d -t sigchat-send-receive.XXXXXX)"
KERNEL_LOG="$LOG_DIR/xous-kernel.log"
SIGNAL_CLI_LOG="$LOG_DIR/signal-cli.log"
SUMMARY="$LOG_DIR/summary.txt"
LINK_ATTEMPTED=0
APP_PID=""

record_phase() {
    local name="$1" status="$2" detail="$3"
    printf '%s\t%s\t%s\n' "$name" "$status" "$detail" >> "$SUMMARY"
}

cleanup() {
    local rc=$?
    [ -z "$APP_PID" ] || sigchat_stop_group "$APP_PID"
    if [ "${KEEP_LOGS:-0}" = "1" ]; then
        echo "Logs preserved: $LOG_DIR" >&2
        printf '%s\n' "--- summary ---" "$(cat "$SUMMARY" 2>/dev/null || echo '(empty)')" >&2
    else
        rm -rf "$LOG_DIR"
    fi
    if [ "$LINK_ATTEMPTED" -eq 1 ] \
            && ! sigchat_remove_added_device "$TEST_SIGCHAT_NUMBER" "$DEVICES_BEFORE" \
            && [ "$rc" -eq 0 ]; then
        exit 1
    fi
}
trap cleanup EXIT

echo "==> tests/hosted/test_send_receive.sh"
echo "    XOUS_CORE_DIR=$XOUS_CORE_DIR"
echo "    SIGCHAT_BIN_PATH=$SIGCHAT_BIN_PATH"
echo "    DISPLAY=$DISPLAY"
echo "    LOG_DIR=$LOG_DIR"

if ! sigchat_load_env; then
    echo "ERROR: tests/hosted/test_env not found (copy from test_env.example)" >&2
    exit 1
fi
sigchat_require_env TEST_PEER_NUMBER TEST_SIGCHAT_NUMBER || exit 1
sigchat_require_cmd signal-cli || exit 1
sigchat_require_cmd xdotool || exit 1
sigchat_require_cmd python3 || exit 1

if [ ! -x "$SIGCHAT_BIN_PATH" ]; then
    echo "ERROR: sigchat binary not found at $SIGCHAT_BIN_PATH" >&2
    exit 1
fi
if ! xset q >/dev/null 2>&1; then
    echo "ERROR: X server not reachable on $DISPLAY" >&2
    exit 1
fi
sigchat_require_no_window || exit 1

if ! signal-cli -a "$TEST_PEER_NUMBER" listDevices >/dev/null 2>&1; then
    echo "ERROR: signal-cli not registered on TEST_PEER_NUMBER=$TEST_PEER_NUMBER" >&2
    exit 1
fi
if ! DEVICES_BEFORE="$(sigchat_other_devices "$TEST_SIGCHAT_NUMBER")"; then
    echo "ERROR: signal-cli not registered on TEST_SIGCHAT_NUMBER=$TEST_SIGCHAT_NUMBER" >&2
    echo "       (need signal-cli to play 'primary' so addDevice can approve sigchat's link)" >&2
    exit 1
fi
if [ -n "$DEVICES_BEFORE" ] && [ "${ALLOW_OTHER_LINKED_DEVICES:-0}" != "1" ]; then
    echo "ERROR: TEST_SIGCHAT_NUMBER has linked devices this test did not add:" $DEVICES_BEFORE >&2
    echo "       ALLOW_OTHER_LINKED_DEVICES=1 runs anyway and leaves them linked." >&2
    exit 1
fi

echo
echo "==> Phase 2: PDDB put-truncate guard (refs #14)"

(
    cd "$XOUS_CORE_DIR" || exit 1
    exec setsid env SIGCHAT_PDDB_TRUNCATE_TEST=1 ${XOUS_RUN:-cargo xtask run} "sigchat:$SIGCHAT_BIN_PATH" \
        >"$LOG_DIR/phase2-kernel.log" 2>&1
) &
PHASE2_PID=$!
APP_PID=$PHASE2_PID

WAIT=0
while [ $WAIT -lt $PDDB_TRUNCATE_TIMEOUT ]; do
    if grep -qE "SIGCHAT_PDDB_TRUNCATE_TEST: (Pass|Fail|Error)" \
            "$LOG_DIR/phase2-kernel.log" 2>/dev/null; then
        break
    fi
    sleep 2
    WAIT=$((WAIT + 2))
done

PHASE2_LINE="$(grep -oE 'SIGCHAT_PDDB_TRUNCATE_TEST: [^$]*' \
    "$LOG_DIR/phase2-kernel.log" 2>/dev/null | head -1)"

sigchat_stop_group "$PHASE2_PID"
wait "$PHASE2_PID" 2>/dev/null || true
APP_PID=""

if [ -z "$PHASE2_LINE" ]; then
    echo "FAIL: Phase 2 — SIGCHAT_PDDB_TRUNCATE_TEST did not emit a result within ${PDDB_TRUNCATE_TIMEOUT}s" >&2
    record_phase "Phase 2 (#14)" "FAIL" "no result emitted"
    exit 2
fi
echo "    $PHASE2_LINE"
if [[ "$PHASE2_LINE" != *"Pass"* ]]; then
    echo "FAIL: Phase 2 — PDDB truncate test did not pass (refs #14)" >&2
    record_phase "Phase 2 (#14)" "FAIL" "$PHASE2_LINE"
    exit 2
fi
record_phase "Phase 2 (#14)" "PASS" "$PHASE2_LINE"

echo
echo "==> Phase 1: boot + automated link"

PDDB_HOSTED_BIN="${PDDB_HOSTED_BIN:-$XOUS_CORE_DIR/tools/pddb-images/hosted.bin}"
PDDB_BACKUP_BIN="${PDDB_BACKUP_BIN:-$XOUS_CORE_DIR/tools/pddb-images/hosted_backup.bin}"
if [ "${WIPE_PDDB:-1}" = "1" ]; then
    if [ -f "$PDDB_BACKUP_BIN" ]; then
        echo "    restoring PDDB from $PDDB_BACKUP_BIN"
        cp "$PDDB_BACKUP_BIN" "$PDDB_HOSTED_BIN"
    else
        echo "    wiping $PDDB_HOSTED_BIN (no backup; fresh bootstrap)"
        rm -f "$PDDB_HOSTED_BIN"
    fi
fi

(
    cd "$XOUS_CORE_DIR" || exit 1
    exec setsid ${XOUS_RUN:-cargo xtask run} "sigchat:$SIGCHAT_BIN_PATH" >"$KERNEL_LOG" 2>&1
) &
XOUS_BG_PID=$!
APP_PID=$XOUS_BG_PID
echo "    Xous bg PID=$XOUS_BG_PID"

echo "    waiting up to ${BOOT_TIMEOUT}s for boot"
WAIT=0
while [ $WAIT -lt $BOOT_TIMEOUT ]; do
    if grep -q "starting main loop" "$KERNEL_LOG" 2>/dev/null; then
        echo "    boot at t=${WAIT}s"
        break
    fi
    sleep 2
    WAIT=$((WAIT + 2))
done
if ! grep -q "starting main loop" "$KERNEL_LOG" 2>/dev/null; then
    echo "FAIL: Phase 1 — Xous never booted within ${BOOT_TIMEOUT}s" >&2
    record_phase "Phase 1 (link)" "FAIL" "no boot"
    exit 3
fi

WIN_HEX="$(sigchat_find_window)"
if [ -z "$WIN_HEX" ]; then
    echo "FAIL: Phase 1 — Precursor X11 window not found" >&2
    record_phase "Phase 1 (link)" "FAIL" "no X11 window"
    exit 3
fi

echo "    driving keystrokes to sigchat"
python3 "$SCRIPT_DIR/drive_link.py" "$WIN_HEX" "$KERNEL_LOG" >"$LOG_DIR/drive.log" 2>&1
DRIVE_EC=$?
if [ $DRIVE_EC -ne 0 ]; then
    echo "FAIL: Phase 1 — keystroke driver returned $DRIVE_EC" >&2
    tail -1 "$LOG_DIR/drive.log" >&2
    record_phase "Phase 1 (link)" "FAIL" "drive_link exit $DRIVE_EC"
    exit 3
fi

echo "    waiting up to ${LINK_TIMEOUT}s for link URL emission"
WAIT=0
LINK_URL=""
while [ $WAIT -lt $LINK_TIMEOUT ]; do
    LINK_URL="$(grep -oE 'sgnl://linkdevice\?[^ ]+' "$KERNEL_LOG" 2>/dev/null | head -1)"
    if [ -n "$LINK_URL" ]; then
        echo "    link URL emitted at t=${WAIT}s"
        break
    fi
    sleep 1
    WAIT=$((WAIT + 1))
done
if [ -z "$LINK_URL" ]; then
    echo "FAIL: Phase 1 — link URL never emitted within ${LINK_TIMEOUT}s" >&2
    record_phase "Phase 1 (link)" "FAIL" "no URL"
    exit 3
fi

LINK_URL="${LINK_URL//&amp;/&}"

echo "    approving link via signal-cli addDevice"
if ! DEVICES_BEFORE="$(sigchat_other_devices "$TEST_SIGCHAT_NUMBER")"; then
    echo "FAIL: Phase 1: could not list linked devices before addDevice" >&2
    record_phase "Phase 1 (link)" "FAIL" "listDevices failed"
    exit 3
fi
LINK_ATTEMPTED=1
if ! signal-cli -a "$TEST_SIGCHAT_NUMBER" addDevice --uri "$LINK_URL" \
        >>"$SIGNAL_CLI_LOG" 2>&1; then
    echo "FAIL: Phase 1 — signal-cli addDevice rejected the URL" >&2
    tail -5 "$SIGNAL_CLI_LOG" >&2
    record_phase "Phase 1 (link)" "FAIL" "addDevice failed"
    exit 3
fi

echo "    waiting up to ${LINK_TIMEOUT}s for LinkComplete"
WAIT=0
while [ $WAIT -lt $LINK_TIMEOUT ]; do
    if grep -q "sigchat/gam_app: LinkComplete" "$KERNEL_LOG" 2>/dev/null; then
        echo "    LinkComplete at t=${WAIT}s"
        break
    fi
    sleep 1
    WAIT=$((WAIT + 1))
done
if ! grep -q "sigchat/gam_app: LinkComplete" "$KERNEL_LOG" 2>/dev/null; then
    echo "FAIL: Phase 1 — LinkComplete never logged within ${LINK_TIMEOUT}s" >&2
    record_phase "Phase 1 (link)" "FAIL" "no LinkComplete"
    exit 3
fi
record_phase "Phase 1 (link)" "PASS" "linked"

PHASE3_START_LINE="$(wc -l < "$KERNEL_LOG")"

echo
echo "==> Phase 3: receive $RECEIVE_COUNT messages from signal-cli"

declare -a RECEIVE_LATENCIES_MS=()
PHASE3_PASS=0
for i in $(seq 1 "$RECEIVE_COUNT"); do
    MSG_BODY="test_send_receive phase3 msg#$i $(date +%s%N)"
    SEND_START_MS=$(date +%s%3N)
    if ! signal-cli -a "$TEST_PEER_NUMBER" send -m "$MSG_BODY" "$TEST_SIGCHAT_NUMBER" \
            >>"$SIGNAL_CLI_LOG" 2>&1; then
        echo "FAIL: Phase 3 msg #$i — signal-cli send rejected" >&2
        record_phase "Phase 3 (recv)" "FAIL" "send failed at msg #$i"
        exit 4
    fi
    WAIT=0
    SEEN=0
    while [ $WAIT -lt "$RECEIVE_TIMEOUT_PER_MSG" ]; do
        COUNT=$(tail -n +"$PHASE3_START_LINE" "$KERNEL_LOG" 2>/dev/null \
                | grep -c "sigchat/gam_app: inbound message")
        if [ "$COUNT" -ge "$i" ]; then
            RECV_MS=$(date +%s%3N)
            RECEIVE_LATENCIES_MS+=("$((RECV_MS - SEND_START_MS))")
            SEEN=1
            break
        fi
        sleep 1
        WAIT=$((WAIT + 1))
    done
    if [ "$SEEN" -eq 0 ]; then
        echo "FAIL: Phase 3 msg #$i — never surfaced within ${RECEIVE_TIMEOUT_PER_MSG}s" >&2
        record_phase "Phase 3 (recv)" "FAIL" "msg #$i timeout"
        exit 4
    fi
done

PHASE3_MEDIAN_MS=$(printf '%s\n' "${RECEIVE_LATENCIES_MS[@]}" \
    | sort -n | awk 'BEGIN{c=0} {a[c++]=$1} END{print a[int(c/2)]}')
echo "    received $RECEIVE_COUNT/$RECEIVE_COUNT (median ${PHASE3_MEDIAN_MS} ms)"
PHASE3_PASS=1
record_phase "Phase 3 (recv)" "PASS" "$RECEIVE_COUNT/$RECEIVE_COUNT, median=${PHASE3_MEDIAN_MS}ms"

echo
echo "==> Phase 4: send-from-sigchat — DEFERRED (no compose driver yet)"
record_phase "Phase 4 (send)" "SKIP" "compose driver TBD"

echo
echo "==> Phase 5: idle ${IDLE_DURATION}s, watch for code=4401 + Stage I"

PHASE5_START_LINE="$(wc -l < "$KERNEL_LOG")"
sleep "$IDLE_DURATION"

IDLE_SLICE="$LOG_DIR/idle-slice.log"
tail -n +"$PHASE5_START_LINE" "$KERNEL_LOG" > "$IDLE_SLICE"

CODE_4401="$(grep -c 'websocket closed code=4401' "$IDLE_SLICE" || true)"
CODE_4409="$(grep -c 'websocket closed code=4409' "$IDLE_SLICE" || true)"
CODE_1001="$(grep -c 'websocket closed code=1001' "$IDLE_SLICE" || true)"
SETTLING="$(grep -c 'prev_close=Some(4401).*extra_delay_ms=10000' "$IDLE_SLICE" || true)"
AUTH_EXPIRED="$(grep -c 'Event::SignalAuthExpired' "$IDLE_SLICE" || true)"
LOOP_403="$(grep -c 'receive_messages err.*403 on the signed-in websocket' "$IDLE_SLICE" || true)"

echo "    code=4401 closes: $CODE_4401"
echo "    code=4409 closes: $CODE_4409"
echo "    code=1001 closes: $CODE_1001"
echo "    Stage I settling-delay log lines: $SETTLING"
echo "    refused-device handshakes: $LOOP_403"
echo "    SignalAuthExpired emits: $AUTH_EXPIRED"

PHASE5_PASS=1
if [ "$CODE_4401" -gt 0 ]; then
    LAST_4401_LINE_REL=$(grep -n 'websocket closed code=4401' "$IDLE_SLICE" | tail -1 | cut -d: -f1)
    POST_4401_OK=$(tail -n +"$LAST_4401_LINE_REL" "$IDLE_SLICE" \
                   | grep -c 'receive_messages OK' || true)
    if [ "$POST_4401_OK" -eq 0 ] && [ "$AUTH_EXPIRED" -eq 0 ]; then
        echo "FAIL: Phase 5 — 4401 fired but no recovery (no receive_messages OK and no SignalAuthExpired)" >&2
        PHASE5_PASS=0
    fi
fi

if [ "$PHASE5_PASS" -eq 1 ]; then
    record_phase "Phase 5 (idle)" "PASS" \
        "4401=$CODE_4401 4409=$CODE_4409 1001=$CODE_1001 stage1-recovered"
else
    record_phase "Phase 5 (idle)" "FAIL" \
        "4401=$CODE_4401 no-recovery"
    exit 5
fi

echo
echo "==> Phase 6: post-idle receive proof"
PHASE6_START_LINE="$(wc -l < "$KERNEL_LOG")"
PHASE6_BODY="test_send_receive phase6 $(date +%s%N)"
if ! signal-cli -a "$TEST_PEER_NUMBER" send -m "$PHASE6_BODY" "$TEST_SIGCHAT_NUMBER" \
        >>"$SIGNAL_CLI_LOG" 2>&1; then
    echo "FAIL: Phase 6 — signal-cli send rejected" >&2
    record_phase "Phase 6 (post-idle)" "FAIL" "send rejected"
    exit 6
fi
WAIT=0
SEEN=0
while [ $WAIT -lt "$RECEIVE_TIMEOUT_PER_MSG" ]; do
    COUNT=$(tail -n +"$PHASE6_START_LINE" "$KERNEL_LOG" 2>/dev/null \
            | grep -c "sigchat/gam_app: inbound message")
    if [ "$COUNT" -ge 1 ]; then
        SEEN=1
        break
    fi
    sleep 1
    WAIT=$((WAIT + 1))
done
if [ "$SEEN" -eq 0 ]; then
    echo "FAIL: Phase 6 — post-idle inbound never surfaced within ${RECEIVE_TIMEOUT_PER_MSG}s" >&2
    record_phase "Phase 6 (post-idle)" "FAIL" "no inbound after idle"
    exit 6
fi
record_phase "Phase 6 (post-idle)" "PASS" "surfaced within ${WAIT}s"

echo
echo "==> Phase 7: delete the message request, then receive again"

fail_phase7() {
    echo "FAIL: Phase 7: $1" >&2
    record_phase "Phase 7 (request)" "FAIL" "$1"
    exit 7
}

press() {
    local key
    for key in "$@"; do
        xdotool key --window "$WIN_HEX" "$key" 2>/dev/null
        sleep 1
    done
}

wait_after_line() {
    local start="$1" pattern="$2" i
    for ((i = 0; i < RECEIVE_TIMEOUT_PER_MSG; i++)); do
        tail -n +"$((start + 1))" "$KERNEL_LOG" | grep -aE "$pattern" >/dev/null && return 0
        sleep 1
    done
    return 1
}

wait_after_line 0 'sigchat/msgreq: .* state=pending cause=inbound' \
    || fail_phase7 "the peer's messages made no request"

PHASE7_START_LINE="$(wc -l < "$KERNEL_LOG")"
# The first F2 closes the code of the link if it is still shown.
press F2 F2 Up Right
press Down Down Return Down Return
wait_after_line "$PHASE7_START_LINE" 'sigchat/msgreq: .* state=rejected' \
    || fail_phase7 "the keys deleted no request"
# sigchat logs state=rejected last, after any failure of the delete. A PddbBackend::delete
# line alone proves nothing: it is written for a failed delete too.
DELETE_LINES="$(tail -n +"$((PHASE7_START_LINE + 1))" "$KERNEL_LOG" | sed '/state=rejected/q')"
if grep -a 'not all deleted' <<<"$DELETE_LINES" >&2; then
    fail_phase7 "sigchat could not delete all records of the sender"
fi
for dict in signal.profile_keys signal.contacts; do
    grep -aqF "PddbBackend::delete dict=\"$dict\"" <<<"$DELETE_LINES" \
        || fail_phase7 "no delete of the sender's record in $dict"
done

PHASE7_START_LINE="$(wc -l < "$KERNEL_LOG")"
if ! signal-cli -a "$TEST_PEER_NUMBER" send -m "test_send_receive phase7 $(date +%s%N)" \
        "$TEST_SIGCHAT_NUMBER" >>"$SIGNAL_CLI_LOG" 2>&1; then
    fail_phase7 "send rejected"
fi
wait_after_line "$PHASE7_START_LINE" 'sigchat/msgreq: .* state=pending cause=inbound buffered=1 ' \
    || fail_phase7 "the next message made no new request"
record_phase "Phase 7 (request)" "PASS" "deleted, and the next message made a new one"

echo
echo "==> SUMMARY"
column -t -s $'\t' "$SUMMARY"
echo
echo "PASS: linking, receiving and deleting a request. Sending was not tested."
exit 0
