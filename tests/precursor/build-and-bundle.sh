#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
XOUS_CORE_DIR="${XOUS_CORE_DIR:-$REPO_ROOT/../xous-core}"
XOUS_TARGET="${XOUS_TARGET:-riscv32imac-unknown-xous-elf}"
BUILD_LOG="${BUILD_LOG:-/tmp/xous-build-$(date +%s).log}"
SIGCHAT_EXTRA_FEATURES="${SIGCHAT_EXTRA_FEATURES:-}"
FEATURES="pddb-real,precursor${SIGCHAT_EXTRA_FEATURES:+,$SIGCHAT_EXTRA_FEATURES}"
if [[ -z "${GIT_DESCRIBE:-}" || -z "${GIT_REV:-}" ]]; then
    echo "WARNING: GIT_DESCRIBE or GIT_REV is not set; the image takes another device's version (BUILDING.md)." >&2
fi
GIT_DESCRIBE="${GIT_DESCRIBE:-v0.9.8-791-gc707f9d8}"
GIT_REV="${GIT_REV:-c707f9d8}"
export XOUS_EXTRA_LOCALES="${XOUS_EXTRA_LOCALES:-$REPO_ROOT/locales}"

if [[ ! -d "$XOUS_CORE_DIR" ]]; then
    echo "ERROR: xous-core not found at $XOUS_CORE_DIR" >&2
    echo "Set XOUS_CORE_DIR to your xous-core checkout." >&2
    exit 1
fi

APPS_RS="$XOUS_CORE_DIR/services/gam/src/apps.rs"
if [[ ! -f "$APPS_RS" ]] || ! grep -q '\bAPP_NAME_SIGCHAT\b' "$APPS_RS"; then
    echo "ERROR: $APPS_RS missing or lacks APP_NAME_SIGCHAT." >&2
    echo "  This is required by crates/sigchat/main.rs." >&2
    echo "  Likely cause: xous-core is on a commit whose apps/manifest.json" >&2
    echo "  doesn't register sigchat. Check out the tag that does" >&2
    echo "  (tunnell/xous-core@sigchat-v1.0), or hand-bootstrap apps.rs per" >&2
    echo "  BUILDING.md, \"Create the app list\"." >&2
    exit 1
fi

SIGCHAT_BIN="$REPO_ROOT/target/riscv32imac-unknown-xous-elf/release/sigchat"

echo "==> Building sigchat (release, hardware target)"
echo "    repo:        $REPO_ROOT"
echo "    xous-core:   $XOUS_CORE_DIR"
echo "    target:      $XOUS_TARGET"
echo "    features:    $FEATURES"
echo "    build log:   $BUILD_LOG"
echo

cd "$REPO_ROOT"
cargo build --release \
    --target riscv32imac-unknown-xous-elf \
    -p sigchat \
    --features "$FEATURES" \
    > "$BUILD_LOG" 2>&1 || {
        echo "sigchat build FAILED — see $BUILD_LOG" >&2
        tail -50 "$BUILD_LOG" >&2
        exit 1
    }

if [[ ! -f "$SIGCHAT_BIN" ]]; then
    echo "ERROR: expected sigchat binary not found at $SIGCHAT_BIN" >&2
    echo "Check $BUILD_LOG for build errors." >&2
    exit 1
fi

echo "==> sigchat built: $SIGCHAT_BIN ($(du -h "$SIGCHAT_BIN" | cut -f1))"

echo "==> Bundling kernel image (cargo xtask app-image-xip)"
cd "$XOUS_CORE_DIR"
cargo xtask app-image-xip \
    "sigchat:$SIGCHAT_BIN" \
    --kernel-feature big-heap \
    --git-describe "$GIT_DESCRIBE" \
    --git-rev "$GIT_REV" \
    </dev/null >> "$BUILD_LOG" 2>&1 || {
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

SHA="$(sha256sum "$XOUS_IMG" | cut -d' ' -f1)"
SIZE="$(du -h "$XOUS_IMG" | cut -f1)"
echo
echo "==> Built kernel image:"
echo "    path:    $XOUS_IMG"
echo "    size:    $SIZE"
echo "    sha256:  $SHA"
echo
echo "Next: EXPECT_SHA256=$SHA bash tests/precursor/flash-via-pi.sh"
echo "      (or the same with flash-direct.sh)"
