#!/usr/bin/env bash

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=test_helpers.sh
source "$SCRIPT_DIR/test_helpers.sh"

KERNEL_LOG="${1:-}"
MESSAGE_TEXT="${2:-Test}"

if [[ -z "$KERNEL_LOG" ]]; then
    echo "usage: scan_receive.sh <kernel-log-path> [message-text]" >&2
    exit 2
fi
if [[ ! -f "$KERNEL_LOG" ]]; then
    echo "Kernel log not found: $KERNEL_LOG" >&2
    echo "Pass the file cargo xtask run is writing to." >&2
    exit 2
fi

if ! sigchat_load_env; then
    echo "tests/hosted/test_env not found." >&2
    echo "Copy test_env.example -> test_env and configure." >&2
    exit 2
fi

sigchat_require_env TEST_PEER_NUMBER TEST_SIGCHAT_NUMBER || exit 2
sigchat_require_cmd signal-cli || exit 2

echo "=== Topology check ==="
if ! sigchat_verify_linked_device "$TEST_PEER_NUMBER" "signal-cli"; then
    echo "Topology check failed." >&2
    exit 2
fi
echo ""

echo "=== Waiting for sigchat receive loop to be up ==="
WAIT=0
while (( WAIT < 60 )); do
    if grep -q "manager_task — receive_messages OK" "$KERNEL_LOG" 2>/dev/null; then
        echo "  Receive stream open at t=${WAIT}s"
        break
    fi
    sleep 2
    WAIT=$((WAIT + 2))
done
if ! grep -q "manager_task — receive_messages OK" "$KERNEL_LOG" 2>/dev/null; then
    echo "ERROR: worker never reached receive_messages OK." >&2
    echo "  Did you link sigchat yet? Hosted mode currently doesn't" >&2
    echo "  persist link state across boots — re-link via the GAM" >&2
    echo "  menu in this same kernel before running this script." >&2
    exit 2
fi
echo ""

TS=$(date +%s)
MARKER="${MESSAGE_TEXT} [recv-${TS}]"

echo "=== Clearing signal-cli session for $TEST_SIGCHAT_NUMBER ==="
sigchat_clear_signal_cli_sessions "$TEST_PEER_NUMBER" "$TEST_SIGCHAT_NUMBER" || true
echo ""

LOG_OFFSET=$(wc -c < "$KERNEL_LOG")

echo "=== Sending marker via signal-cli ==="
echo "$ signal-cli -a $TEST_PEER_NUMBER send -m '$MARKER' $TEST_SIGCHAT_NUMBER"
if ! signal-cli -a "$TEST_PEER_NUMBER" send -m "$MARKER" "$TEST_SIGCHAT_NUMBER"; then
    echo "ERROR: signal-cli send failed" >&2
    exit 1
fi
echo ""

echo "=== Watching kernel log for inbound (90s timeout) ==="
WAIT=0
FOUND=""
while (( WAIT < 90 )); do
    FOUND="$(tail -c +"$((LOG_OFFSET + 1))" "$KERNEL_LOG" 2>/dev/null \
        | grep -F "inbound message from" | head -1 || true)"
    if [[ -n "$FOUND" ]]; then
        break
    fi
    sleep 5
    WAIT=$((WAIT + 5))
done

if [[ -z "$FOUND" ]]; then
    echo "RESULT: FAIL (no inbound message log line in 90s)"
    echo ""
    echo "Last 10 worker/manager_task lines:"
    grep -E "worker:|manager_task" "$KERNEL_LOG" | tail -10
    exit 1
fi

echo "=== Match found ==="
echo "$FOUND"
echo ""
echo "RESULT: PASS"
exit 0
