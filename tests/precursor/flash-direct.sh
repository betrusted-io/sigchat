#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
FLASH_LOG="${FLASH_LOG:-/tmp/flash-$(date +%s).log}"

. "$REPO_ROOT/tests/precursor/image-check.sh"
USB_UPDATE="$XOUS_CORE_DIR/tools/usb_update.py"

if [[ ! -f "$USB_UPDATE" ]]; then
    echo "ERROR: $USB_UPDATE not found." >&2
    echo "Set XOUS_CORE_DIR to your xous-core checkout." >&2
    exit 1
fi

echo "==> The flash halts the device. If its storage is unlocked, run 'pddb sync' in"
echo "    Shellchat first, or what it has not saved yet is lost."
echo "==> Checking Precursor visibility on this host"
if ! lsusb | grep -q "1209:5bf0"; then
    echo "ERROR: Precursor not seen as 1209:5bf0." >&2
    echo "  - Check the device is on. If lsusb shows 1209:3613, run 'pddb sync' and" >&2
    echo "    then 'usb debug' in Shellchat" >&2
    echo "  - Check USB cable is data-capable" >&2
    exit 1
fi
echo "    OK — 1209:5bf0 present"

echo "==> Flashing kernel-only (-k --bounce)"
echo "    image: $XOUS_IMG"
echo "    log:   $FLASH_LOG"
echo "    expect about 18 minutes; do not unplug the Precursor"
echo

RC=0
python3 "$USB_UPDATE" -k "$XOUS_IMG" --bounce > "$FLASH_LOG" 2>&1 || RC=$?

echo "==> Flash command exited with code $RC"
echo "    Last 30 lines of flash log:"
tail -30 "$FLASH_LOG"

if [[ $RC -ne 0 ]]; then
    echo
    echo "Flash FAILED. Full log: $FLASH_LOG" >&2
    exit $RC
fi

echo
echo "==> Flash complete. Precursor should reboot into the new kernel."
