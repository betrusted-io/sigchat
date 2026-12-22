#!/usr/bin/env bash

set -u
set -o pipefail

# shellcheck source=test_helpers.sh
source "$(dirname "${BASH_SOURCE[0]}")/test_helpers.sh"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
XOUS_CORE_DIR="${XOUS_CORE_DIR:-$REPO_ROOT/../xous-core}"
SIGCHAT_BIN_PATH="${SIGCHAT_BIN_PATH:-$REPO_ROOT/target/release/sigchat}"
export DISPLAY="${DISPLAY:-localhost:10.0}"
LINK_TIMEOUT="${LINK_TIMEOUT:-90}"
BOOT_TIMEOUT="${BOOT_TIMEOUT:-180}"

LOG_DIR="$(mktemp -d -t sigchat-hosted-test.XXXXXX)"
KERNEL_LOG="$LOG_DIR/xous-kernel.log"
DRIVE_LOG="$LOG_DIR/drive.log"

XOUS_BG_PID=""
cleanup() {
    [ -z "$XOUS_BG_PID" ] || sigchat_stop_group "$XOUS_BG_PID"
    if [ "${KEEP_LOGS:-0}" = "1" ]; then
        echo "Logs preserved: $LOG_DIR" >&2
    else
        rm -rf "$LOG_DIR"
    fi
}
trap cleanup EXIT

echo "==> tests/hosted/test_link_qr.sh"
echo "    XOUS_CORE_DIR=$XOUS_CORE_DIR"
echo "    SIGCHAT_BIN_PATH=$SIGCHAT_BIN_PATH"
echo "    DISPLAY=$DISPLAY"
echo "    LOG_DIR=$LOG_DIR"

if [ ! -x "$SIGCHAT_BIN_PATH" ]; then
    echo "ERROR: sigchat binary not found at $SIGCHAT_BIN_PATH" >&2
    exit 1
fi
if ! xset q >/dev/null 2>&1; then
    echo "ERROR: X server not reachable on $DISPLAY" >&2
    exit 1
fi
sigchat_require_no_window || exit 1

PDDB_HOSTED_BIN="${PDDB_HOSTED_BIN:-$XOUS_CORE_DIR/tools/pddb-images/hosted.bin}"
PDDB_BACKUP_BIN="${PDDB_BACKUP_BIN:-$XOUS_CORE_DIR/tools/pddb-images/hosted_backup.bin}"
if [ "${WIPE_PDDB:-1}" = "1" ] && [ -f "$PDDB_BACKUP_BIN" ]; then
    echo "==> restoring PDDB from backup ($PDDB_BACKUP_BIN -> $PDDB_HOSTED_BIN)"
    cp "$PDDB_BACKUP_BIN" "$PDDB_HOSTED_BIN"
fi

echo "==> launching hosted Xous"
(
    cd "$XOUS_CORE_DIR" || exit 1
    exec setsid ${XOUS_RUN:-cargo xtask run} "sigchat:$SIGCHAT_BIN_PATH" >"$KERNEL_LOG" 2>&1
) &
XOUS_BG_PID=$!

echo "    Xous bg PID=$XOUS_BG_PID"

echo "==> waiting up to ${BOOT_TIMEOUT}s for Xous boot"
WAIT=0
while [ $WAIT -lt $BOOT_TIMEOUT ]; do
    if grep -q "starting main loop" "$KERNEL_LOG" 2>/dev/null; then
        echo "    boot signal seen at t=${WAIT}s"
        break
    fi
    sleep 2
    WAIT=$((WAIT + 2))
done
if ! grep -q "starting main loop" "$KERNEL_LOG" 2>/dev/null; then
    echo "ERROR: Xous never booted within ${BOOT_TIMEOUT}s" >&2
    tail -20 "$KERNEL_LOG" >&2
    exit 2
fi

sleep 4

WIN_HEX="$(xdotool search --name "Precursor" 2>/dev/null | head -1)"
if [ -z "$WIN_HEX" ]; then
    echo "ERROR: Precursor X11 window not found" >&2
    exit 3
fi
echo "==> Precursor window=$WIN_HEX"

echo "==> driving keystrokes to sigchat"
python3 "$(dirname "$0")/drive_link.py" "$WIN_HEX" >"$DRIVE_LOG" 2>&1
DRIVE_EC=$?
echo "    drive exit code=$DRIVE_EC"
if [ $DRIVE_EC -ne 0 ]; then
    echo "ERROR: keystroke driver failed" >&2
    cat "$DRIVE_LOG" >&2
    exit 1
fi

echo "==> retry-Enter until 'Cmd::LinkDevice received'"
ACCEPT_DEADLINE=$((SECONDS + 60))
ACCEPTED=0
while [ $SECONDS -lt $ACCEPT_DEADLINE ]; do
    if grep -q "worker: Cmd::LinkDevice received" "$KERNEL_LOG" 2>/dev/null; then
        ACCEPTED=1
        break
    fi
    python3 "$(dirname "$0")/drive_link.py" "$WIN_HEX" --press-enter >>"$DRIVE_LOG" 2>&1 || true
    sleep 3
done
if [ $ACCEPTED -ne 1 ]; then
    echo "ERROR: device-name modal never accepted ('Cmd::LinkDevice received' not in log)" >&2
    exit 4
fi
echo "    device-name modal accepted"

echo "==> waiting up to ${LINK_TIMEOUT}s for link URL emission"
WAIT=0
SAW_WORKER=0
SAW_GAMAPP=0
while [ $WAIT -lt $LINK_TIMEOUT ]; do
    if grep -q "worker/link: URL received from libsignal:" "$KERNEL_LOG" 2>/dev/null; then
        SAW_WORKER=1
    fi
    if grep -q "sigchat/gam_app: link URL = sgnl://linkdevice" "$KERNEL_LOG" 2>/dev/null; then
        SAW_GAMAPP=1
    fi
    if [ $SAW_WORKER -eq 1 ] && [ $SAW_GAMAPP -eq 1 ]; then
        break
    fi
    sleep 1
    WAIT=$((WAIT + 1))
done

echo
echo "==> result"
echo "    worker URL log: $SAW_WORKER (expect 1)"
echo "    gam_app URL log: $SAW_GAMAPP (expect 1)"
echo
echo "==> link-related lines in kernel log:"
grep -E "worker/link|gam_app: link URL|gam_app: starting|generating qrcode|provisioning|LinkUrl|LinkComplete|LinkError|Sink closed" "$KERNEL_LOG" || echo "(no link lines found)"

RESULT_RC=4
if [ $SAW_WORKER -eq 1 ] && [ $SAW_GAMAPP -eq 1 ]; then
    echo
    echo "PASS: link URL reached the UI."
    RESULT_RC=0
else
    echo
    echo "FAIL: link URL did not reach the UI within ${LINK_TIMEOUT}s." >&2
    if grep -q "link URL received (" "$KERNEL_LOG" 2>/dev/null; then
        echo "HINT: found the redacted-form line — rebuild the sigchat binary with --features link-uri-uart." >&2
    fi
    echo "(set KEEP_LOGS=1 to keep $LOG_DIR for triage)"
fi

if [ -n "${INSPECT_HOLD:-}" ]; then
    echo
    echo "==> holding kernel up for ${INSPECT_HOLD}s (INSPECT_HOLD set) — Ctrl-C to exit"
    sleep "$INSPECT_HOLD"
fi

exit "$RESULT_RC"
