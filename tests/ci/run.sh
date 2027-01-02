#!/bin/sh
set -u

usage() {
    cat <<'TXT'
usage: tests/ci/run.sh <tier>...

  t0            cargo metadata, rustfmt, clippy for the hosted build,
                trailing whitespace, shell syntax,
                account ids and message text in log calls, tests of the
                capability check, of the advisory check for git packages, of
                the script that reads the timing marks and of the device
                scripts
  t1            hosted check and the unit tests of every crate, the tests
                once more with the feature timing-marks
  t3            clippy and release build of the sigchat binary for rv32
  deny          cargo deny check of advisories, bans and sources
                and the advisories for packages that come from git
  hw-preflight  read-only check of the Pi rig (needs PI_HOST)
  hw-device     flash the built image through the Pi and test it on the
                device (needs PI_HOST, PIN_FILE and EXPECT_SHA256)

environment:
  SIGCHAT_TOOLCHAIN      toolchain for cargo (default: the active one)
  SIGCHAT_FMT_TOOLCHAIN  toolchain for rustfmt (default: nightly-2026-09-07)
  SIGCHAT_CI_LOG         directory for step logs (default: target/ci)
  SIGCHAT_DENY_OFFLINE   set to 1 to run deny on the cached advisory database
  SIGCHAT_DEVICE_ARGS    options for hw-device, --no-flash or --talk
TXT
}
cd "$(dirname "$0")/../.." || exit 2
[ $# -gt 0 ] || { usage; exit 2; }
[ -f ../xous-core/Cargo.toml ] || { echo "FAIL setup: no ../xous-core checkout"; exit 2; }

[ -n "${SIGCHAT_TOOLCHAIN:-}" ] && export RUSTUP_TOOLCHAIN="$SIGCHAT_TOOLCHAIN"
fmt_toolchain=${SIGCHAT_FMT_TOOLCHAIN:-nightly-2026-09-07}
log=${SIGCHAT_CI_LOG:-target/ci}
mkdir -p "$log" || exit 2
offline=
[ "${SIGCHAT_DENY_OFFLINE:-0}" = 0 ] || offline=--offline
fail=0

step() {
    name=$1; shift
    if "$@" > "$log/$name.log" 2>&1; then
        echo "PASS $name"
    else
        echo "FAIL $name ($log/$name.log)"; cat "$log/$name.log"; fail=1
    fi
}

sources() { git ls-files -- '*.rs' '*.toml' '*.md' '*.sh' '*.py' '*.robot' '*.resc' '*.yml'; }

whitespace() { ! sources | xargs grep -nE '[[:space:]]+$'; }

shell_syntax() {
    rc=0
    for f in $(git ls-files -- '*.sh'); do
        case $(head -1 "$f") in
            '#!/bin/sh'*) sh -n "$f" || rc=1 ;;
            *) bash -n "$f" || rc=1 ;;
        esac
    done
    return $rc
}

for tier in "$@"; do
    case $tier in
    t0)
        step t0-metadata cargo metadata --locked --format-version 1
        step t0-rustfmt env RUSTUP_TOOLCHAIN="$fmt_toolchain" cargo fmt --check \
            -p xous-signal-worker -p xous-net-bridge \
            -p xous-pddb-ipc -p presage-store-pddb -p sigchat
        step t0-clippy cargo clippy --locked --workspace --all-targets --features hosted \
            -- -D warnings
        step t0-whitespace whitespace
        step t0-shell-syntax shell_syntax
        step t0-log-ids python3 tests/ci/check_log_ids.py
        step t0-capability-check python3 -B tests/ci/test_check_capability_parity.py
        step t0-git-advisories python3 -B tests/ci/test_check_git_advisories.py
        step t0-marks python3 tests/precursor/marks_test.py
        step t0-device-scripts python3 -B tests/ci/test_device_scripts.py
        ;;
    t1)
        step t1-check cargo check --locked --workspace --features hosted
        step t1-test cargo test --locked --workspace --features hosted
        step t1-test-marks cargo test --locked --workspace --features hosted,timing-marks
        ;;
    t3)
        step t3-clippy cargo clippy --locked --release --workspace \
            --target riscv32imac-unknown-xous-elf \
            --features pddb-real,precursor -- -D warnings
        step t3-rv32-sigchat cargo build --locked --release \
            --target riscv32imac-unknown-xous-elf \
            -p sigchat --features pddb-real,precursor
        ;;
    deny)
        if cargo deny --version > /dev/null 2>&1; then
            step deny cargo deny $offline check advisories bans sources
            step deny-git-packages python3 tests/ci/check_git_advisories.py
        else
            echo "SKIP deny: cargo-deny not installed"
        fi
        ;;
    hw-preflight)
        tests/precursor/preflight.sh || fail=1
        ;;
    hw-device)
        tests/precursor/device-test.sh ${SIGCHAT_DEVICE_ARGS:-}
        rc=$?
        [ $rc -ne 5 ] || exit 5
        [ $rc -eq 0 ] || fail=1
        ;;
    *)
        echo "FAIL $tier: unknown tier"; fail=1 ;;
    esac
done
exit $fail
