#!/bin/sh
# One entry point for the checks: people, a local timer and the GitHub
# workflows all call this, so they cannot drift.
#
#   tests/ci/run.sh <tier>...     tiers: t0 t1 t3
#
# t0  rustfmt, trailing whitespace, shell syntax, cargo metadata
# t1  hosted check and the unit tests of every crate
# t3  rv32 release build of both binaries
#
# Needs a sibling ../xous-core checkout (BUILDING.md). Environment:
#   SIGCHAT_TOOLCHAIN  toolchain for cargo (default: the active one);
#                      t3 needs the one the xous toolkit is unpacked in
#   SIGCHAT_FMT_TOOLCHAIN  toolchain for rustfmt (default: nightly)
#   SIGCHAT_CI_LOG     directory for one log per step (default: target/ci)
# Prints one PASS/FAIL line per step and exits non-zero on any FAIL.
set -u
cd "$(dirname "$0")/../.." || exit 2
[ $# -gt 0 ] || { sed -n '2,15p' "$0"; exit 2; }
[ -f ../xous-core/Cargo.toml ] || { echo "FAIL setup: no ../xous-core checkout"; exit 2; }

[ -n "${SIGCHAT_TOOLCHAIN:-}" ] && export RUSTUP_TOOLCHAIN="$SIGCHAT_TOOLCHAIN"
fmt_toolchain=${SIGCHAT_FMT_TOOLCHAIN:-nightly}
log=${SIGCHAT_CI_LOG:-target/ci}
mkdir -p "$log" || exit 2
fail=0

step() {
    name=$1; shift
    if "$@" > "$log/$name.log" 2>&1; then
        echo "PASS $name"
    else
        echo "FAIL $name ($log/$name.log)"; fail=1
    fi
}

sources() { git ls-files -- '*.rs' '*.toml' '*.sh' '*.py' '*.robot' '*.resc' '*.yml'; }

whitespace() { ! sources | xargs grep -nE '[[:space:]]+$'; }

shell_syntax() {
    rc=0
    for f in $(git ls-files -- '*.sh'); do
        case $(head -1 "$f") in
            *bash*) bash -n "$f" || rc=1 ;;
            *) sh -n "$f" || rc=1 ;;
        esac
    done
    return $rc
}

for tier in "$@"; do
    case $tier in
    t0)
        step t0-metadata cargo metadata --locked --format-version 1
        step t0-rustfmt env RUSTUP_TOOLCHAIN="$fmt_toolchain" cargo fmt --check \
            -p xous-app-signal -p xous-signal-worker -p xous-net-bridge \
            -p xous-pddb-ipc -p presage-store-pddb
        step t0-whitespace whitespace
        step t0-shell-syntax shell_syntax
        ;;
    t1)
        step t1-check cargo check --locked --workspace --features hosted
        step t1-test cargo test --locked --workspace --features hosted
        ;;
    t3)
        for bin in xous-app-signal sigchat; do
            step "t3-rv32-$bin" cargo build --locked --release \
                --target riscv32imac-unknown-xous-elf \
                -p "$bin" --features pddb-real,precursor
        done
        ;;
    *)
        echo "FAIL $tier: unknown tier"; fail=1 ;;
    esac
done
exit $fail
