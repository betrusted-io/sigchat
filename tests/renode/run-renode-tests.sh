#!/usr/bin/env bash

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"
xous_core_dir="${XOUS_CORE_DIR:-$repo_root/../xous-core}"
git_describe="${GIT_DESCRIBE:-v0.9.21-0-g0000000}"
git_rev="${GIT_REV:-g0000000}"
robot_timeout="${ROBOT_TIMEOUT_SECS:-900}"
renode_bin="${RENODE:-renode-test}"

export RENODE_CI_MODE="${RENODE_CI_MODE:-YES}"
export XOUS_CORE_DIR="$xous_core_dir"

canonical_features="pddb-real,precursor"

all_robots=(
    sigchat-smoke.robot
    xas-pddb-probe.robot
    xas-probe.robot
    xas-send-batch.robot
    xas-echo.robot
    sigchat-pddb-unlock.robot
)

features_for() {
    case "$1" in
        sigchat-smoke.robot|sigchat-pddb-unlock.robot)
            echo "$canonical_features" ;;
        xas-pddb-probe.robot)  echo "precursor,probe-pddb" ;;
        xas-probe.robot)       echo "precursor,probe-flow" ;;
        xas-send-batch.robot)  echo "precursor,probe-send-batch" ;;
        xas-echo.robot)        echo "precursor,probe-echo" ;;
        *)                     echo "" ;;
    esac
}

image_features_for() {
    case "$1" in
        xas-echo.robot)         echo "net/renode-minimal" ;;
        sigchat-pddb-unlock.robot)  echo "pddb/smalldb" ;;
        *)                      echo "" ;;
    esac
}

app_for() {
    case "$1" in
        xas-pddb-probe.robot|xas-probe.robot|\
        xas-send-batch.robot|xas-echo.robot)
            echo "xas" ;;
        *)  echo "sigchat" ;;
    esac
}

usage() {
    sed -n '2,69p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

all_mode=0
robots=()
for arg in "$@"; do
    case "$arg" in
        --all)      all_mode=1 ;;
        -h|--help)  usage; exit 0 ;;
        -*)         echo "error: unknown option: $arg" >&2; exit 2 ;;
        *)          robots+=("$arg") ;;
    esac
done

if [ "$all_mode" = "1" ]; then
    if [ "${#robots[@]}" -gt 0 ]; then
        echo "error: --all takes no robot arguments" >&2
        exit 2
    fi
    robots=("${all_robots[@]}")
    if [ -n "${XAS_FEATURES:-}" ]; then
        echo "warning: XAS_FEATURES is ignored under --all (per-robot map applies)" >&2
        unset XAS_FEATURES
    fi
fi
[ "${#robots[@]}" -gt 0 ] || robots=(sigchat-smoke.robot)

for i in "${!robots[@]}"; do
    r="${robots[$i]}"
    [[ "$r" == *.robot ]] || r="$r.robot"
    robots[$i]="$r"
    if [ ! -f "$script_dir/$r" ]; then
        echo "error: Robot script not found: $script_dir/$r" >&2
        exit 2
    fi
done

if ! command -v "$renode_bin" >/dev/null 2>&1; then
    echo "error: $renode_bin not on PATH (override with RENODE=...)" >&2
    exit 2
fi
if [ ! -d "$xous_core_dir" ]; then
    echo "error: xous-core not found at $xous_core_dir" >&2
    echo "  Set XOUS_CORE_DIR, or clone xous-core next to this repo per BUILDING.md." >&2
    exit 2
fi

image_dir="$xous_core_dir/target/riscv32imac-unknown-xous-elf/release"
stamp="$xous_core_dir/target/xas-ci-bundle.stamp"

ensure_image() {
    local features="$1" image_features="${2:-}" app="${3:-sigchat}"
    local package="$app" apps=()
    if [ "$app" = xas ]; then
        package=xous-app-signal
        apps=(vault transientdisk)
    fi
    local elf="$repo_root/target/riscv32imac-unknown-xous-elf/release/$app"
    local app_const="APP_NAME_${app^^}"
    if [ "${SKIP_BUNDLE:-0}" = "1" ]; then
        echo "==> SKIP_BUNDLE=1: booting the existing xous.img as-is (expected features: $features — NOT verified)"
        return 0
    fi
    echo "==> building $app (rv32, --features $features)"
    ( cd "$repo_root" && cargo build --target riscv32imac-unknown-xous-elf --release \
        -p "$package" --features "$features" )
    local sig
    sig="app-image-xip $app $features [$image_features] $(sha256sum "$elf" | awk '{print $1}')"
    if [ -f "$stamp" ] && [ "$(cat "$stamp")" = "$sig" ] \
        && [ -f "$image_dir/xous.img" ] && [ -f "$image_dir/loader.bin" ]; then
        echo "==> image already bundled for [$features]; skipping re-bundle"
        return 0
    fi
    local apps_rs="$xous_core_dir/services/gam/src/apps.rs"
    if [ ! -f "$apps_rs" ] || ! grep -q "\b$app_const\b" "$apps_rs"; then
        echo "error: $apps_rs missing or lacks $app_const." >&2
        echo "  xous-core is likely on a branch whose apps/manifest.json doesn't" >&2
        echo "  register $app. Use a branch that does." >&2
        exit 2
    fi
    echo "==> bundling xous.img (XIP) into $xous_core_dir (features: $features; image features: ${image_features:-none})"
    local extra_args=()
    local f
    for f in $image_features; do
        extra_args+=(--feature "$f")
    done
    ( cd "$xous_core_dir" && cargo xtask app-image-xip \
        "$app:$elf" \
        "${apps[@]}" \
        --kernel-feature big-heap \
        "${extra_args[@]}" \
        --git-describe "$git_describe" \
        --git-rev "$git_rev" )
    printf '%s' "$sig" > "$stamp"
}

overall_rc=0
summary=()

run_robot() {
    local robot="$1" rc=0 t0 t1 verdict
    local results_dir="$script_dir/renode-results/${robot%.robot}"
    echo "==> $renode_bin $robot (wall cap: ${robot_timeout}s)"
    t0=$(date +%s)
    ( cd "$script_dir" && timeout -k 30 "$robot_timeout" \
        "$renode_bin" -r "$results_dir" "$robot" ) || rc=$?
    t1=$(date +%s)
    if [ "$rc" -eq 0 ]; then
        verdict="PASS"
    elif [ "$rc" -eq 124 ] || [ "$rc" -eq 137 ]; then
        verdict="TIMEOUT"
        overall_rc=1
    else
        verdict="FAIL(rc=$rc)"
        overall_rc=1
    fi
    summary+=("$(printf '%-28s %-12s %6ds' "$robot" "$verdict" "$((t1 - t0))")")
}

for robot in "${robots[@]}"; do
    features="${XAS_FEATURES:-$(features_for "$robot")}"
    if [ -z "$features" ]; then
        echo "warning: no feature mapping for $robot; using canonical [$canonical_features]" >&2
        features="$canonical_features"
    fi
    ensure_image "$features" "$(image_features_for "$robot")" "$(app_for "$robot")"
    run_robot "$robot"
done

if [ "$all_mode" = "1" ] && [ "${SKIP_BUNDLE:-0}" != "1" ]; then
    echo "==> restoring canonical image bundle"
    ensure_image "$canonical_features" ""
fi

echo
echo "==== renode suite summary ===="
printf '%s\n' "${summary[@]}"
echo "=============================="
exit "$overall_rc"
