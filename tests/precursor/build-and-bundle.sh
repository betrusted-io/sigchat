#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
XOUS_CORE_DIR="${XOUS_CORE_DIR:-$REPO_ROOT/../xous-core}"
XOUS_TARGET="${XOUS_TARGET:-riscv32imac-unknown-xous-elf}"
BUILD_LOG="${BUILD_LOG:-/tmp/xous-build-$(date +%s).log}"
GIT_DESCRIBE="${GIT_DESCRIBE:-v0.9.8-791-gc707f9d8}"
GIT_REV="${GIT_REV:-c707f9d8}"

if [[ ! -d "$XOUS_CORE_DIR" ]]; then
    echo "ERROR: xous-core not found at $XOUS_CORE_DIR" >&2
    echo "Set XOUS_CORE_DIR to your xous-core checkout." >&2
    exit 1
fi

APPS_RS="$XOUS_CORE_DIR/services/gam/src/apps.rs"
if [[ ! -f "$APPS_RS" ]] || ! grep -q '\bAPP_NAME_XAS\b' "$APPS_RS"; then
    echo "ERROR: $APPS_RS missing or lacks APP_NAME_XAS." >&2
    echo "  This is required by crates/xous-app-signal/src/gam_app.rs." >&2
    echo "  Likely cause: xous-core is on a branch whose apps/manifest.json" >&2
    echo "  doesn't register xas (e.g. dev). Switch to a branch that does" >&2
    echo "  (tunnell/xous-core@xas-integration), or hand-bootstrap apps.rs per" >&2
    echo "  BUILDING.md §2.1." >&2
    exit 1
fi

XAS_BIN="$REPO_ROOT/target/riscv32imac-unknown-xous-elf/release/xas"

echo "==> Building xas (release, hardware target)"
echo "    repo:        $REPO_ROOT"
echo "    xous-core:   $XOUS_CORE_DIR"
echo "    target:      $XOUS_TARGET"
echo "    build log:   $BUILD_LOG"
echo

cd "$REPO_ROOT"
cargo build --release \
    --target riscv32imac-unknown-xous-elf \
    -p xous-app-signal \
    --features pddb-real,precursor \
    > "$BUILD_LOG" 2>&1 || {
        echo "xas build FAILED — see $BUILD_LOG" >&2
        tail -50 "$BUILD_LOG" >&2
        exit 1
    }

if [[ ! -f "$XAS_BIN" ]]; then
    echo "ERROR: expected xas binary not found at $XAS_BIN" >&2
    echo "Check $BUILD_LOG for build errors." >&2
    exit 1
fi

echo "==> xas built: $XAS_BIN ($(du -h "$XAS_BIN" | cut -f1))"

echo "==> Bundling kernel image (cargo xtask app-image-xip)"
cd "$XOUS_CORE_DIR"
cargo xtask app-image-xip \
    "xas:$XAS_BIN" \
    vault \
    transientdisk \
    --kernel-feature big-heap \
    --gdb-stub \
    --git-describe "$GIT_DESCRIBE" \
    --git-rev "$GIT_REV" \
    >> "$BUILD_LOG" 2>&1 || {
        echo "image bundling FAILED — see $BUILD_LOG" >&2
        tail -50 "$BUILD_LOG" >&2
        exit 1
    }

XOUS_IMG="$XOUS_CORE_DIR/target/$XOUS_TARGET/release/xous.img"
if [[ ! -f "$XOUS_IMG" ]]; then
    echo "ERROR: expected xous.img not found at $XOUS_IMG" >&2
    echo "Check XOUS_TARGET (currently '$XOUS_TARGET')." >&2
    exit 1
fi

SHA="$(sha256sum "$XOUS_IMG" | cut -c1-12)"
SIZE="$(du -h "$XOUS_IMG" | cut -f1)"
echo
echo "==> Built kernel image:"
echo "    path:    $XOUS_IMG"
echo "    size:    $SIZE"
echo "    sha256:  ${SHA}…"
echo
echo "Next: bash tests/precursor/flash-via-pi.sh   (or flash-direct.sh)"
