# Notes for agents working on the tests

This file is written for coding agents and is deliberately verbose. The
scripts and robots themselves carry no commentary; what each one is
for, what it needs and what it must never do is recorded here. People
should start with tests/README.md.

Rules that hold for every script here:

- Nothing rig-specific is in the repository. Hosts, accounts and PINs
  come from environment variables, and a missing one is an error.
- Never print a link URI, a PIN, a phone number or raw UART text. Count
  lines or quote a redacted form.
- On hardware the only flash command is the one flash-via-pi.sh runs.
  PDDB.REQFMT on the UART is a hard stop and is never answered.
- Signal test accounts only. A fresh link uses one of five device slots.

What follows is the header each file used to carry, by path.

## .github/workflows/capability-parity.yml

```text
Weekly capability-parity check: Signal-Server DeviceCapability.java vs
the libsignal-service-rs fork rev pinned in Cargo.toml. Spec and
rationale: ignore/research-v0.4/fork-drift.md §5, this catches the
server-adds-a-preventDowngrade-capability class (2026-07 link 409)
before hardware does.

NOTE: GitHub only registers `schedule` triggers from the default
branch, this workflow does nothing on a cron until it lands on main.
`workflow_dispatch` works from any branch that has the file.
```

## .github/workflows/ci.yml

```text
CI for xous-app-signal, mirroring betrusted-io/xous-core's gates
(build + rustfmt + whitespace) adapted to this repo's layout.

Every job that runs cargo needs the BUILDING.md sibling layout:
this repo and xous-core/ side by side, because the crate manifests
path-dep into ../../../xous-core/... (relative to crates/*/) at
manifest-load time.
```

## .github/workflows/renode-ci.yml

```text
Renode CI for xas: boots the CANONICAL image (xas ELF features
pddb-real,precursor) under the CI-grade tests/renode/xas-ci.resc machine
(headless SoC + EC pair, per-run 0xFF flash scratch file) and runs the four
canonical-image robots. Mirrors the proven two-job pattern of
tunnell/xous-core's .github/workflows/pddb-renode-ci.yml: toolchain
resolution against the latest betrusted-io/rust release, artifact handoff
from a build job to an emulation job, and a PINNED portable Renode.

v1 scope: only the four robots that share the canonical feature set
(xas-smoke, xas-bulk-write-boot, xas-selective-sync, xas-instrument-noise).
The three probe robots (xas-pddb-probe, xas-probe, xas-send-batch) each
need their own per-feature ELF variant and image bundle (see the feature
map in tests/renode/run-renode-tests.sh), so they stay local-only via
run-renode-tests.sh for now. Documented follow-up: build the probe
variants as additional artifacts (or a build matrix) and run those legs
with their own SKIP_BUNDLE image downloads.
```

## tests/hosted/drive_compose.py

```text
(dismiss QR modal, or open
the Thread for the focused
contact row, or commit a
transient modal)
```

## tests/hosted/drive_link.py

```text
Step 1: launcher main menu → Apps → xas (Signal).
```

## tests/hosted/scan_receive.sh

```text
tests/hosted/scan_receive.sh

Hosted-mode receive test. signal-cli sends a uniquely-marked
message; xas's worker should pull it off the WS, decrypt, and
emit `Event::Message` (logged as "xas/gam_app: inbound message
from <uuid>").

*** PRECONDITION (hosted mode has no link persistence yet) ***

This script does NOT link xas, it assumes xas was just linked
in the *previous* run of this same kernel boot, and the worker is
still alive holding a Manager<Registered> in memory.

Practical workflow until hosted-PDDB-persistence lands (TESTING_SIGNAL_CLI.md):
  1. Boot hosted xas: cargo xtask run xas:.../target/release/xas
  2. Drive Link, scan QR with the test phone, accept on phone.
  3. While the SAME kernel is still up, run this script in another
     terminal. It will signal-cli send → and watch the kernel's
     stdout log file for the inbound message line.

Args: $1 = path to the kernel's stdout log file (e.g. the file
      cargo xtask is writing to).
      $2 = optional message body (default: "Test").

Exit codes:
  0 = inbound observed in log within timeout
  1 = no inbound seen; signal-cli send may have failed too
  2 = setup failure (env, prerequisites, log file missing)
```

## tests/hosted/test_helpers.sh

```text
Shared shell helpers for hosted-mode signal-cli tests.
Source from other tests/hosted/*.sh scripts; do not run directly.

Adapted from ~/workdir/xous-signal-client/tools/test-helpers.sh.
Trimmed to what xas's MVP tests actually exercise.
```

## tests/hosted/test_link_qr.sh

```text
Headless hosted-mode regression test: drive xas through the link
flow until either Event::LinkUrl is emitted (PASS) or a timeout
fires (FAIL).

Pass criterion: the worker logs `worker/link: URL received from
libsignal: sgnl://linkdevice?...` AND gam_app logs
`xas/gam_app: link URL = sgnl://linkdevice?...`. Both lines mean
the URL was generated and routed all the way to the UI's modal-
open path.

This test does NOT scan the QR (no real phone in headless CI),
so a successful `LinkComplete` is not expected. The test
specifically checks that the QR data made it to the UI; what
happens after (envelope arrival or timeout) is outside scope.

Prerequisites:
- xous-core checkout at $XOUS_CORE_DIR (default: the sibling
  <repo>/../xous-core), the integration branch checked out.
- xas binary built for hosted WITH `--features link-uri-uart` at
  target/release/xas (default $XAS_BIN_PATH): the URL log lines
  this test greps are behind that default-off feature (default
  builds log only the URL length, the URL is the link credential
  and would otherwise leak on UART).
  `cargo build --release -p xous-app-signal \
    --features pddb-real,hosted,link-uri-uart`
- X11 display reachable as $DISPLAY (default localhost:10.0;
  the test launches Xous with this DISPLAY exported and uses
  XSendEvent via Python ctypes for keystroke injection).
- python3 + libX11.so.6 available.

Exit codes:
  0, pass
  1, generic failure
  2, Xous never finished booting
  3, could not find Precursor X11 window
  4, link URL never emitted within $LINK_TIMEOUT seconds
```

## tests/hosted/test_send_receive.sh

```text
Hosted-mode send/receive integration test.

Drives the full xas lifecycle against `signal-cli` as the test peer:
boot → #14 PDDB-truncate guard → link → receive 5 → idle for one
server-side reauth cycle → post-idle receive proof.

Phases run sequentially; first failure exits with a per-phase code
so a wrapper can attribute the failure to a specific path.

Prerequisites, see tests/hosted/test_env.example. Both
TEST_PEER_NUMBER and TEST_XAS_NUMBER must be Signal accounts that
signal-cli is registered on (`signal-cli -a $N listDevices` works
for both). The test uses TEST_PEER_NUMBER as the sender and
TEST_XAS_NUMBER as the primary that approves the xas link.

Exit codes:
  0, all phases passed
  1, generic / setup failure
  2, #14 PDDB-truncate regression
  3, link flow failed (URL never emitted, or signal-cli addDevice
      errored, or no LinkComplete within timeout)
  4, receive failed (fewer than RECEIVE_COUNT messages surfaced)
  5, Stage I idle path broke (indefinite 403 loop without
      SignalAuthExpired emit)
  6, post-idle receive proof failed

Send-from-xas (Phase 4 in the design doc) is not yet implemented , 
requires a keystroke driver for the compose UI. Documented inline.
```

## tests/hosted/test_signal_cli_echo.sh

```text
Phase 0: signal-cli bidirectional echo. Catches bad account state
BEFORE we waste cycles on xas. Two directions, one marker each,
timed.

See tests/hosted/test_env.example for TEST_PEER_NUMBER (NL peer)
and TEST_XAS_NUMBER (US primary that xas links to as a secondary).
Both must be registered + operational on local signal-cli; see
`signal-cli --output=plain-text listAccounts`.

Exit codes:
  0, both directions PASS (<10 s)
  1, only NL→US PASS
  2, only US→NL PASS
  3, neither direction PASS
  64, setup / prerequisite failure
```

## tests/hosted/test_xas_round_trip.py

```text
---------------------------------------------------------------- config
```

## tests/hosted/test_xas_round_trip_pcap.py

```text
Drop privileges to $USER after capture starts; that lets us
SIGINT later without sudo. Same pattern as the morning's
tcpdump runs.
```

## tests/precursor/build-and-bundle.sh

```text
Build xas + bundle a kernel image for Precursor PVT2 hardware.

Output: <xous-core>/target/<target>/release/xous.img

Env vars (defaults shown):
  XOUS_CORE_DIR=../xous-core
  XOUS_TARGET=riscv32imac-unknown-xous-elf
  BUILD_LOG=/tmp/xous-build-$(date +%s).log

Safe to re-run; cargo will skip unchanged crates.
```

## tests/precursor/flash-direct.sh

```text
Flash a built xous.img to a Precursor PVT2 directly from this host
(no Raspberry Pi). Use this when you don't have the Pi rig.

Prerequisites:
  - Precursor in loader window connected via USB to THIS host
  - lsusb shows 1209:5bf0
  - bash tests/precursor/build-and-bundle.sh has produced xous.img
  - You have permission to talk to USB device 1209:5bf0
    (a udev rule is the right long-term answer; sudo is the
     short-term escape hatch)

SAFETY:
  - Kernel-only flash (-k). Recoverable via USB if anything goes wrong.
    Do not edit this script to add -l or --soc/--factory-reset
    without reading tests/precursor/README.md "Brick prevention" first.
  - This ties up your laptop for ~25 minutes. The Pi-rig variant
    (flash-via-pi.sh) frees the laptop during the flash.

Env vars (defaults shown):
  XOUS_CORE_DIR=../xous-core
  XOUS_TARGET=riscv32imac-unknown-xous-elf
  FLASH_LOG=/tmp/flash-$(date +%s).log
```

## tests/precursor/flash-via-pi.sh

```text
Flash a built xous.img to a Precursor PVT2 via a Raspberry Pi rig.

The Pi-side flash runs DETACHED (screen + nohup), so a dropped SSH
connection cannot HUP a mid-write flash. This pattern was verified on
hardware 2026-07-31: 22.5 min kernel-only flash, launch connection
closed immediately, polled to completion, FLASH_RC=0, device booted.
(usb_update.py's -k path never reads stdin, its input() prompts are
only on the --enable-boot-wipe/--soc/--factory-new paths, so running
it under nohup with stdin on /dev/null is safe.)

Prerequisites:
  - PI_HOST set (e.g., pi@10.0.0.42)
  - usb_update.py already copied to $PI_FLASH_DIR on the Pi (see
    tests/precursor/README.md "One-time Pi rig setup")
  - screen installed on the Pi (apt-get install screen)
  - Precursor in the loader window: lsusb on the Pi shows 1209:5bf0
  - bash tests/precursor/build-and-bundle.sh has produced xous.img

This script:
  1. scp's xous.img to the Pi
  2. Launches `python3 usb_update.py -k xous.img --bounce` on the Pi
     inside a detached screen session, output to $FLASH_LOG, with an
     `echo FLASH_RC=$?` sentinel appended when the flash exits
  3. Polls session liveness + log tail every $POLL_INTERVAL seconds
  4. Recovers the exit status from the FLASH_RC sentinel

SAFETY:
  - ONLY -k (kernel-only). Kernel-only is recoverable via USB. Never
    edit this script to add -l or --soc/--factory-reset without
    reading tests/precursor/README.md "Brick prevention" first.
  - The flash takes ~25 minutes. Don't unplug the Precursor.
  - This script NEVER kills a flash session, not on timeout, not on
    poll failure. Interrupting a mid-write flash leaves the device
    unbootable until reflashed. If a previous flash session is still
    alive, the script refuses to start (it does not reap it).

Env vars (defaults shown):
  PI_HOST=          (required)
  PI_FLASH_DIR=~/xous-flash
  XOUS_CORE_DIR=../xous-core
  XOUS_TARGET=riscv32imac-unknown-xous-elf
  FLASH_LOG=$PI_FLASH_DIR/flash-$(date +%s).log   (on the Pi; /tmp is
                    tmpfs on Raspberry Pi OS, logs there die on reboot)
  FLASH_TIMEOUT=2700   seconds to poll before giving up (flash keeps
                       running on the Pi regardless)
  POLL_INTERVAL=30
```

## tests/precursor/watch-uart.sh

```text
Tail the UART log captured by a long-running screen session on the Pi.

Prerequisites:
  - PI_HOST set
  - A screen session named 'uart' already running on the Pi against
    the UART tty (e.g., /dev/ttyAMA0) writing to $PI_UART_LOG.
    Set this up once on the Pi:
      mkdir -p ~/uart-logs
      screen -dmS uart -L -Logfile ~/uart-logs/precursor-uart.log /dev/ttyAMA0 115200

Env vars (defaults shown):
  PI_HOST=         (required)
  PI_UART_LOG=~/uart-logs/precursor-uart.log
  FOLLOW=1         (1 = tail -f, 0 = print last 200 lines and exit)
```

## tests/renode/run-renode-tests.sh

```text
Renode test runner wrapper for the xas suite.

For each requested robot, builds the xas rv32 ELF with the FEATURE SET
THAT ROBOT EXPECTS (see the map below), re-bundles loader.bin/xous.img
into the xous-core checkout ONLY when the (features, ELF) pair actually
changed, then invokes `renode-test` against the robot. All robots boot
the CI-grade tests/renode/xas-ci.resc machine (headless SoC + EC pair,
per-run 0xFF flash scratch file, file-backed UART logs under
target/xas-ci/).

Usage:
  tests/renode/run-renode-tests.sh                    # xas-smoke.robot
  tests/renode/run-renode-tests.sh xas-probe.robot    # one robot
  tests/renode/run-renode-tests.sh xas-smoke xas-probe
  tests/renode/run-renode-tests.sh --all              # all 9, serially,
                                                      # with a summary
                                                      # table; ends by
                                                      # restoring the
                                                      # canonical image

Feature map (robot -> cargo features for the xas ELF):
  xas-smoke / xas-bulk-write-boot / xas-selective-sync /
  xas-instrument-noise ........ pddb-real,precursor   (canonical)
  xas-pddb-probe .............. precursor,probe-pddb
  xas-probe ................... precursor,probe-flow
  xas-send-batch .............. precursor,probe-send-batch
  xas-echo .................... precursor,probe-echo
                                + IMAGE feature net/renode-minimal:
                                the kernel tree must be xous-core
                                branch xas-integration-net (or any
                                branch whose net service has that
                                feature; the bundle fails loudly
                                otherwise)
  xas-pddb-unlock ............. pddb-real,precursor   (canonical)
                                + IMAGE feature pddb/smalldb: an
                                8 MiB PDDB region, so the first-boot
                                format the robot drives takes seconds
                                instead of erasing ~98 MiB. Emulator
                                only: a smalldb image cannot read a
                                full-size PDDB

Environment (defaults shown):
  RENODE=renode-test         , renode-test binary
  RENODE_CI_MODE=YES         , exported; keeps any showAnalyzer-style
                                path headless (xas-ci.resc is headless
                                by construction, but CI mode is the
                                right default everywhere)
  XOUS_CORE_DIR=<repo>/../xous-core
                             , xous-core checkout to bundle into and
                                boot; exported so the robots and
                                xas-ci.resc resolve the same tree
  XAS_FEATURES=<map>         , override the feature map (single-robot
                                runs only; ignored with a warning under
                                --all, which needs per-robot features)
  GIT_DESCRIBE / GIT_REV     , passed to xtask so xous-sign-image
                                doesn't fail on `git describe` in a
                                tag-less fork checkout
  SKIP_BUNDLE=1              , boot the existing xous.img as-is (no
                                ELF build, no bundle; only safe when
                                the bundled image already matches the
                                robot's expected features)
  ROBOT_TIMEOUT_SECS=900     , hard WALL-clock cap per robot (final
                                backstop via timeout(1); each robot
                                additionally carries a 10-minute robot
                                `Test Timeout`)
  RUSTUP_TOOLCHAIN           , honored if set (hosts whose stable
                                rustc has a stale rv32 sysroot need a
                                pinned toolchain for ALL rv32 builds)
```

## tests/renode/xas-bulk-write-boot.robot

```text
xas process starts (means xas's own boot is OK)
```

## tests/renode/xas-ci-common.resource

```text
xous-core checkout that holds the bundled loader.bin/xous.img (and the
emulation/ tree). run-renode-tests.sh exports XOUS_CORE_DIR; the default
is the sibling xous-core checkout (BUILDING.md), matching
xas-ci.resc's own $ORIGIN-relative default.
```

## tests/renode/xas-ci.resc

```text
CI-grade machine definition for the xas renode suite (headless SoC + EC
pair). Derived from xous-core's emulation/tests/pddb-ci.resc, the
upstream CI pattern validated by the pddb-fs suite, NOT from the
interactive-dev emulation/betrusted.resc.

The EC machine is MANDATORY: without it the SoC's first COM transaction
null-derefs in ComConnector and takes down the whole Renode process, and
the PDDB mount path spin-waits on EC readiness. Do not remove it.

Deliberately absent vs. betrusted.resc: gdb servers, socket terminals and
analyzers (no fixed listen ports -> parallel CI jobs cannot collide;
headless by construction, no RENODE_CI_MODE dependency for the display),
and the persistent tools/pddb-images/renode.bin flash backing (cross-run
state pollution, the empirically confirmed cause of the boot-gate hangs;
see scratch-notes/renode-battery-2026-07-25.md).
```

## tests/renode/xas-echo.robot

```text
Boot + 4 echo cases; each case's socket I/O is bounded on-target at
20 s per call. Virtual seconds, so generous is cheap.
```

## tests/renode/xas-instrument-noise.robot

```text
Boot reaches xas + PDDB password prompt: same regression-guard
assertion as `xas-bulk-write-boot.robot`. If any of the perf/*
log lines panics on rv32 (e.g. format-string mismatch, missing
import), boot wedges short of this line.

Performance-instrumentation smoke test.

Confirms that the `perf/...` log lines compiled into xas + xous-core
fire during boot AND don't crash the kernel/app. Specifically, this
proves the PDDB-side instrumentation reaches the `Requesting login
password` line (so all the per-opcode timing logs in main.rs, basis.rs,
hw.rs survived rv32 compilation and execution).

We don't assert on `perf/pddb:` lines here because the PDDB-side perf
logs only fire when a CLIENT issues an opcode (WriteKey, DeleteKey,
etc.). Before the user unlocks PDDB, no writes happen, so no perf/pddb
lines appear; perf/net: lines fire only on the active network path. The
value of this test is the "didn't crash before the password prompt"
assertion. Real perf-line coverage comes from the hardware cold-send
run.

Run via:    tests/renode/run-renode-tests.sh xas-instrument-noise.robot
(canonical pddb-real,precursor ELF; the wrapper builds/bundles it.)
```

## tests/renode/xas-pddb-probe.robot

```text
Probe banner, confirms the feature flag took effect.
```

## tests/renode/xas-pddb-unlock.robot

```text
Virtual-time seconds. pddb-fs.robot budgets 600 for the smalldb
format; the same margin is kept here.
```

## tests/renode/xas-probe.robot

```text
Probe budget: 3 connects x 10 s timeout each on top of boot; virtual
seconds, so generous is cheap.
```

## tests/renode/xas-selective-sync.robot

```text
The dirty-set tracking is on the boot critical path, every
PDDB-internal sync that fires before mount goes through the
selective `BasisCacheEntry::sync(cleanup=false)` code path. If the
dirty-set HashSet broke construction or any mark_dirty call site
panics, boot wedges short of the password prompt.

Selective-dict-sync boot-regression test.

What this verifies (locally, in Renode): boot survives the dirty-set
tracking in `xous-core/services/pddb/src/backend/basis.rs`. Reaching
`Requesting login password` proves:
 - `BasisCacheEntry::sync` compiled with the dirty-set field and
   selective code path,
 - none of the mutation sites (key_update, key_remove, key_list_remove,
   dict_add, dict_remove, dict_delete) tripped a compile- or
   runtime-error on the `mark_dirty`/`mark_clean` calls,
 - the basis-init path through `BasisCacheEntry::mount` populates
   `dirty_dicts: HashSet::new()` cleanly.

What this DOES NOT verify (hardware-only): the `n_dicts=1` assertion , 
that needs a mounted PDDB plus `pddb bulk_probe 1` in shellchat. On
hardware, the maintainer flashes this build, unlocks PDDB, runs
`pddb bulk_probe 1`, and greps the UART log for:

    perf/pddb: BasisCacheEntry::sync entry basis=".System"
      n_dicts=1 dirty_set_size=1 total_dicts=22 cleanup=false

Run via:    tests/renode/run-renode-tests.sh xas-selective-sync.robot
(canonical pddb-real,precursor ELF; the wrapper builds/bundles it.)
```

## tests/renode/xas-smoke.robot

```text
A failed run's emulation snapshot (2 machines + 128 MiB file-backed
flash) is huge and useless for triage; the console/kernel logs under
target/xas-ci/ suffice. Overrides the renode-keywords default.
```

## tests/ci/run.sh

```text
The one entry point for the checks. People, a local timer and the
GitHub workflows are meant to call it so that they cannot drift.
`tests/ci/run.sh` without arguments prints the tiers and the
environment variables. It needs a sibling ../xous-core checkout. Each
step prints one PASS or FAIL line and writes its output to
$SIGCHAT_CI_LOG/<step>.log; the exit status is non-zero on any FAIL.
cargo runs with --locked, so a stale Cargo.lock fails t0. t3 needs the
toolchain the xous toolkit is unpacked in. Not covered yet: the hosted
link test, the Renode robots, hosted send and receive, hardware beyond
the preflight.
```

## tests/precursor/preflight.sh

```text
Read-only check that the rig is in a state where a flash or a test may
start. It sends nothing to the device and writes nothing on the Pi. One
ssh call asks: is the Precursor on USB (1209:5bf0), is the screen
session `uart` alive and its log recent, is no flash session running,
is no stop file in $PI_CI_DIR, and do the last $UART_WINDOW lines of the
UART log hold no PDDB.REQFMT and no panic. With EXPECT_IMG_SHA set, the
staged xous.img on the Pi must have that sha256. UART text is never
printed, only counted, because it can hold key echoes. If the Pi does
not answer the script fails and does not look for it. A stop file is
cleared by a person, never by a script.
Environment: PI_HOST (required), PI_UART_LOG, PI_FLASH_DIR, PI_CI_DIR,
EXPECT_IMG_SHA, UART_WINDOW.
```
