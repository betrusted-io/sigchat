#!/usr/bin/env bash
XOUS_CORE_DIR="${XOUS_CORE_DIR:-$REPO_ROOT/../xous-core}"
XOUS_TARGET="${XOUS_TARGET:-riscv32imac-unknown-xous-elf}"
XOUS_IMG="$XOUS_CORE_DIR/target/$XOUS_TARGET/release/xous.img"
KERNEL_MAX=20967424

if [[ ! "${EXPECT_SHA256:-}" =~ ^[0-9a-f]{64}$ ]]; then
    echo "ERROR: EXPECT_SHA256 must be the full sha256 of the image to flash." >&2
    echo "  tests/precursor/build-and-bundle.sh prints it." >&2
    exit 1
fi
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
