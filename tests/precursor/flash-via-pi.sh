#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
XOUS_CORE_DIR="${XOUS_CORE_DIR:-$REPO_ROOT/../xous-core}"
XOUS_TARGET="${XOUS_TARGET:-riscv32imac-unknown-xous-elf}"
PI_FLASH_DIR="${PI_FLASH_DIR:-~/xous-flash}"
STAMP="$(date +%s)_$$"
FLASH_LOG="${FLASH_LOG:-$PI_FLASH_DIR/flash-$STAMP.log}"
FLASH_TIMEOUT="${FLASH_TIMEOUT:-2700}"
POLL_INTERVAL="${POLL_INTERVAL:-30}"
SESSION="sigchat_flash_$STAMP"
KERNEL_MAX=20967424
SSH_LIMITS=(-o ConnectTimeout=10 -o ServerAliveInterval=5)

refuse_if_held() {
    local sessions held
    if ! sessions="$(ssh "$PI_HOST" 'screen -ls 2>&1; true')" \
            || ! grep -qE '^(There (is a|are) screens? on|No Sockets found)' <<<"$sessions"; then
        echo "ERROR: could not list the screen sessions on the Pi." >&2
        exit 1
    fi
    held="$(grep -E '\.(sigchat|xas)_flash_' <<<"$sessions")" || return 0
    echo "ERROR: a flash session or a hold is alive on the Pi:" >&2
    echo "$held" >&2
    echo "  If (and only if) you are certain it is not a live flash, end it with:" >&2
    echo "    ssh $PI_HOST 'screen -S <name> -X quit'" >&2
    exit 1
}

lost() {
    echo "ERROR: lost the connection to the Pi $1." >&2
    echo "  Do not unplug or restart the Precursor or the Pi. Look again with:" >&2
    echo "  ssh $PI_HOST 'screen -ls; grep -ao FLASH_RC=[0-9]* $FLASH_LOG | tail -1'" >&2
    exit 1
}

if [[ -z "${PI_HOST:-}" ]]; then
    echo "ERROR: PI_HOST not set." >&2
    echo "  export PI_HOST='pi@<pi-address>'" >&2
    exit 1
fi
if [[ ! "${EXPECT_SHA256:-}" =~ ^[0-9a-f]{64}$ ]]; then
    echo "ERROR: EXPECT_SHA256 must be the full sha256 of the image to flash." >&2
    echo "  tests/precursor/build-and-bundle.sh prints it." >&2
    exit 1
fi

XOUS_IMG="$XOUS_CORE_DIR/target/$XOUS_TARGET/release/xous.img"
if [[ ! -f "$XOUS_IMG" ]]; then
    echo "ERROR: $XOUS_IMG not found. Run tests/precursor/build-and-bundle.sh first." >&2
    exit 1
fi
IMG_BYTES="$(stat -c %s "$XOUS_IMG")"
if (( IMG_BYTES >= KERNEL_MAX )); then
    echo "ERROR: image size $IMG_BYTES is not below $KERNEL_MAX bytes; it would run into the PDDB." >&2
    exit 1
fi
IMG_SHA="$(sha256sum "$XOUS_IMG" | cut -d' ' -f1)"
if [[ "$IMG_SHA" != "$EXPECT_SHA256" ]]; then
    echo "ERROR: hash mismatch: $XOUS_IMG is $IMG_SHA, not EXPECT_SHA256." >&2
    exit 1
fi

echo "==> The flash halts the device. If its storage is unlocked, run 'pddb sync' in"
echo "    Shellchat first, or what it has not saved yet is lost."
echo "==> Checking Precursor visibility on $PI_HOST"
if ! ssh "$PI_HOST" 'lsusb | grep -q "1209:5bf0"'; then
    echo "ERROR: Precursor not seen as 1209:5bf0 on the Pi." >&2
    echo "  - Check the device is on. If lsusb shows 1209:3613, run 'pddb sync' and" >&2
    echo "    then 'usb debug' in Shellchat" >&2
    echo "  - Check USB cable is data-capable, not power-only" >&2
    echo "  - Check it's plugged into the Pi, not the laptop" >&2
    exit 1
fi
echo "    OK — 1209:5bf0 present"

echo "==> Checking screen + usb_update.py on $PI_HOST"
if ! ssh "$PI_HOST" 'command -v screen >/dev/null'; then
    echo "ERROR: screen not installed on the Pi (sudo apt-get install screen)." >&2
    exit 1
fi
if ! ssh "$PI_HOST" "test -f $PI_FLASH_DIR/usb_update.py"; then
    echo "ERROR: $PI_FLASH_DIR/usb_update.py not found on Pi." >&2
    echo "  Copy it once with:" >&2
    echo "    scp $XOUS_CORE_DIR/tools/usb_update.py $PI_HOST:$PI_FLASH_DIR/" >&2
    exit 1
fi
echo "    OK"

echo "==> Checking for live flash sessions on the Pi"
ssh "$PI_HOST" 'screen -wipe >/dev/null 2>&1 || true'
refuse_if_held
echo "    OK — none"

echo "==> scp'ing xous.img to $PI_HOST:$PI_FLASH_DIR/"
COPY="xous.img.$STAMP"
trap 'ssh "${SSH_LIMITS[@]}" "$PI_HOST" "rm -f $PI_FLASH_DIR/$COPY" || true' EXIT
scp "$XOUS_IMG" "$PI_HOST:$PI_FLASH_DIR/$COPY"
PI_SHA="$(ssh "$PI_HOST" "sha256sum $PI_FLASH_DIR/$COPY" | cut -d' ' -f1)" || true
if [[ "$PI_SHA" != "$EXPECT_SHA256" ]]; then
    echo "ERROR: hash mismatch: the Pi's copy is '${PI_SHA}', not EXPECT_SHA256. Nothing was flashed." >&2
    exit 1
fi
refuse_if_held

echo "==> Launching detached kernel-only flash (-k --bounce)"
echo "    session:   $SESSION"
echo "    log on Pi: $FLASH_LOG"
echo "    expect about 18 minutes; do not unplug the Precursor"
echo
CHECK="echo $EXPECT_SHA256 \\*xous.img | sha256sum -c > $FLASH_LOG 2>&1"
FLASH="nohup python3 usb_update.py -k xous.img --bounce > $FLASH_LOG 2>&1; echo FLASH_RC=\$? >> $FLASH_LOG"
RC=0
ssh "${SSH_LIMITS[@]}" "$PI_HOST" ": > $FLASH_LOG && screen -dmS $SESSION flock -n $PI_FLASH_DIR/flash.lock bash -c 'cd $PI_FLASH_DIR && mv -f $COPY xous.img && $CHECK && { $FLASH; }'" || RC=$?
(( RC != 255 )) || lost "at the launch; the flash may be running"
if (( RC != 0 )); then
    echo "ERROR: flash session failed to start (the launch ended with $RC)." >&2
    exit 1
fi

RC=0
ssh "${SSH_LIMITS[@]}" "$PI_HOST" "screen -ls | grep -q '\.$SESSION' || grep -aq 'FLASH_RC=' $FLASH_LOG 2>/dev/null" || RC=$?
(( RC != 255 )) || lost "after the launch; the flash may be running"
if (( RC != 0 )); then
    echo "ERROR: flash session failed to start (no session, no log sentinel)." >&2
    exit 1
fi

POLL_START="$(date +%s)"
ELAPSED=0
MISS=0
while (( ELAPSED < FLASH_TIMEOUT )); do
    if OUT=$(ssh "${SSH_LIMITS[@]}" "$PI_HOST" "screen -ls 2>/dev/null; echo '---'; tail -c 300 $FLASH_LOG 2>/dev/null | tr -d '\0' | tail -c 120" 2>/dev/null); then
        MISS=0
        printf '    [%4ds] %s\n' "$ELAPSED" "$(echo "$OUT" | tail -1)"
        if ! grep -q "\.$SESSION" <<<"$OUT"; then
            break
        fi
    else
        MISS=$((MISS + 1))
        echo "    [${ELAPSED}s] SSH poll failed ($MISS consecutive) — flash continues on the Pi"
        if (( MISS >= 10 )); then
            echo "ERROR: Pi unreachable for $((MISS * POLL_INTERVAL))s. The flash is still" >&2
            echo "running Pi-side. Re-check later with:" >&2
            echo "  ssh $PI_HOST 'screen -ls; grep -ao FLASH_RC=[0-9]* $FLASH_LOG | tail -1'" >&2
            exit 1
        fi
    fi
    sleep "$POLL_INTERVAL"
    ELAPSED=$(( $(date +%s) - POLL_START ))
done

if (( ELAPSED >= FLASH_TIMEOUT )); then
    echo "ERROR: flash still running after ${FLASH_TIMEOUT}s. NOT killing it —" >&2
    echo "interrupting a mid-write flash is brick-adjacent. Inspect with:" >&2
    echo "  ssh $PI_HOST 'screen -ls; tail -30 $FLASH_LOG'" >&2
    exit 1
fi

RC_LINE="$(ssh "${SSH_LIMITS[@]}" "$PI_HOST" "grep -ao 'FLASH_RC=[0-9]*' $FLASH_LOG | tail -1")" ||
    lost "after the flash session ended; its result is not known"
echo
echo "==> Flash session ended. Last 30 lines of flash log:"
ssh "${SSH_LIMITS[@]}" "$PI_HOST" "tail -30 $FLASH_LOG | tr -d '\0'" || echo "    (could not be read)"

if [[ -z "$RC_LINE" ]]; then
    echo "ERROR: no FLASH_RC sentinel in $FLASH_LOG — flash outcome unknown." >&2
    echo "  Inspect: ssh $PI_HOST 'cat $FLASH_LOG'" >&2
    exit 1
fi
RC="${RC_LINE#FLASH_RC=}"
if [[ "$RC" != "0" ]]; then
    echo "Flash FAILED (usb_update.py exit $RC). Full log:" >&2
    echo "  ssh $PI_HOST 'cat $FLASH_LOG'" >&2
    exit "$RC"
fi

echo
echo "==> Flash complete (FLASH_RC=0). Precursor reboots into the new kernel."
echo "    Watch UART:  PIN_FILE=<file> bash tests/precursor/watch-uart.sh"
