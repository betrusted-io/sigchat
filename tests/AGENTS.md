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
CI for sigchat, mirroring betrusted-io/xous-core's gates
(build + rustfmt + whitespace) adapted to this repo's layout.

Every job that runs cargo needs the BUILDING.md sibling layout:
this repo and xous-core/ side by side, because the crate manifests
path-dep into ../../../xous-core/... (relative to crates/*/) at
manifest-load time.

The jobs call tests/ci/run.sh: rustfmt runs t0, which includes the
trailing whitespace check, hosted-tests runs t1, rv32-build t3, and
supply-chain installs cargo-deny and runs the deny tier.
SIGCHAT_TOOLCHAIN in the workflow env is the build toolchain pin;
renode-ci.yml repeats it. cargo xtask
install-toolkit needs a betrusted-io/rust release for that exact
rustc; 1.98.1 has one (1.98.1.1) and is the version the rv32 build
was checked with. Move the pin only to a version that has such a
release.

rustfmt has a pin of its own, a dated nightly: SIGCHAT_FMT_TOOLCHAIN
in ci.yml and the default in tests/ci/run.sh. Move the two together.
```

## .github/workflows/renode-ci.yml

```text
Renode CI for sigchat: boots the CANONICAL image (sigchat ELF features
pddb-real,precursor) under the CI-grade tests/renode/sigchat-ci.resc machine
(headless SoC + EC pair, per-run 0xFF flash scratch file) and runs the
smoke robot. Mirrors the proven two-job pattern of
tunnell/xous-core's .github/workflows/pddb-renode-ci.yml: artifact
handoff from a build job to an emulation job and a PINNED portable
Renode. The toolchain is the SIGCHAT_TOOLCHAIN pin of ci.yml, not the
latest betrusted-io/rust release: from cargo 1.100 a build script's
OUT_DIR sits one directory deeper, utralib writes SVD_PATH there, and
xtask app-image-xip stops with NotFound because it reads
target/<triple>/release/build/SVD_PATH.

v1 scope: only sigchat-smoke, the robot that boots the canonical image.
sigchat-pddb-unlock needs its own image bundle (image feature
pddb/smalldb, see the map in tests/renode/run-renode-tests.sh), so it
stays local-only via run-renode-tests.sh for now.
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
Key sequence, for sigchat: Home opens the system menu, Down and Enter
pick "Switch to App...", and one Down passes shellchat (item 0 of the
app list) to sigchat, Enter launches it. F1 opens the "Account and
settings" radio list (account_menu_labels in crates/sigchat/main.rs),
whose second entry is "Link new account". A radio list records the
choice on Enter and submits from its own [ Okay ] row below the six
entries: Down, Enter, five Downs, Enter. That opens the device-name
TextEntry modal, which the calling script accepts under a retry loop
anchored on `worker: Cmd::LinkDevice received`, because a blind Enter
races the modal's render. This sequence was ported from the September
2026 rename branch and has not been run since.
```

## tests/hosted/scan_receive.sh

```text
tests/hosted/scan_receive.sh

Hosted-mode receive test. signal-cli sends a uniquely-marked
message; sigchat's worker should pull it off the WS, decrypt, and
emit `Event::Message` (logged as "sigchat/gam_app: inbound message,
peer <id>").

*** PRECONDITION (hosted mode has no link persistence yet) ***

This script does NOT link sigchat, it assumes sigchat was just linked
in the *previous* run of this same kernel boot, and the worker is
still alive holding a Manager<Registered> in memory.

Practical workflow until hosted-PDDB-persistence lands (TESTING_SIGNAL_CLI.md):
  1. Boot hosted sigchat: cargo xtask run sigchat:.../target/release/sigchat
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
Trimmed to what sigchat's MVP tests actually exercise.
```

## tests/hosted/test_link_qr.sh

```text
Headless hosted-mode regression test: drive sigchat through the link
flow until either Event::LinkUrl is emitted (PASS) or a timeout
fires (FAIL).

Pass criterion: the worker logs `worker/link: URL received from
libsignal: sgnl://linkdevice?...` AND the app logs
`sigchat/gam_app: link URL = sgnl://linkdevice?...`. Both lines mean
the URL was generated and routed all the way to the UI's modal-
open path.

This test does NOT scan the QR (no real phone in headless CI),
so a successful `LinkComplete` is not expected. The test
specifically checks that the QR data made it to the UI; what
happens after (envelope arrival or timeout) is outside scope.

Prerequisites:
- xous-core checkout at $XOUS_CORE_DIR (default: the sibling
  <repo>/../xous-core), the integration branch checked out.
- sigchat binary built for hosted WITH `--features link-uri-uart` at
  target/release/sigchat (default $SIGCHAT_BIN_PATH): the URL log lines
  this test greps are behind that default-off feature (default
  builds log only the URL length, the URL is the link credential
  and would otherwise leak on UART).
  `cargo build --release -p sigchat \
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

Drives the full sigchat lifecycle against `signal-cli` as the test peer:
boot → #14 PDDB-truncate guard → link → receive 5 → idle for one
server-side reauth cycle → post-idle receive proof.

Phases run sequentially; first failure exits with a per-phase code
so a wrapper can attribute the failure to a specific path.

Prerequisites, see tests/hosted/test_env.example. Both
TEST_PEER_NUMBER and TEST_SIGCHAT_NUMBER must be Signal accounts that
signal-cli is registered on (`signal-cli -a $N listDevices` works
for both). The test uses TEST_PEER_NUMBER as the sender and
TEST_SIGCHAT_NUMBER as the primary that approves the sigchat link.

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

Send-from-sigchat (Phase 4 in the design doc) is not yet implemented ,
requires a keystroke driver for the compose UI. Documented inline.
```

## tests/hosted/test_signal_cli_echo.sh

```text
Phase 0: signal-cli bidirectional echo. Catches bad account state
BEFORE we waste cycles on sigchat. Two directions, one marker each,
timed.

See tests/hosted/test_env.example for TEST_PEER_NUMBER (NL peer)
and TEST_SIGCHAT_NUMBER (US primary that sigchat links to as a secondary).
Both must be registered + operational on local signal-cli; see
`signal-cli --output=plain-text listAccounts`.

Exit codes:
  0, both directions PASS (<10 s)
  1, only NL→US PASS
  2, only US→NL PASS
  3, neither direction PASS
  64, setup / prerequisite failure
```

## tests/hosted/test_sigchat_round_trip.py

```text
---------------------------------------------------------------- config
```

## tests/hosted/test_sigchat_round_trip_pcap.py

```text
Drop privileges to $USER after capture starts; that lets us
SIGINT later without sudo. Same pattern as the morning's
tcpdump runs.
```

## tests/precursor/build-and-bundle.sh

```text
Build sigchat + bundle a kernel image for Precursor PVT2 hardware.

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
  1. Refuses an image that is not EXPECT_SHA256 or would reach the PDDB,
     scp's xous.img to the Pi and checks the hash of that copy
  2. Launches `python3 usb_update.py -k xous.img --bounce` on the Pi
     inside a detached screen session, output to $FLASH_LOG, with an
     `echo FLASH_RC=$?` sentinel appended when the flash exits. The
     session takes $PI_FLASH_DIR/flash.lock and checks the hash once
     more; if either fails nothing is flashed and there is no sentinel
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
    alive, the script refuses to start (it does not reap it). Any session
    named sigchat_flash_* or xas_flash_* counts, so a person can hold the
    device with `screen -dmS sigchat_flash_hold sleep 100000`. The check
    runs before the copy and again before the launch.

Env vars (defaults shown):
  PI_HOST=          (required)
  EXPECT_SHA256=    (required)
  PI_FLASH_DIR=~/xous-flash
  XOUS_CORE_DIR=../xous-core
  XOUS_TARGET=riscv32imac-unknown-xous-elf
  FLASH_LOG=$PI_FLASH_DIR/flash-<time>_<pid>.log   (on the Pi; /tmp is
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
      screen -dmS uart -L -Logfile ~/uart-logs/precursor-uart.log /dev/ttyAMA0 115200,cs8,-ixon,-ixoff

Env vars (defaults shown):
  PI_HOST=         (required)
  PI_UART_LOG=~/uart-logs/precursor-uart.log
  FOLLOW=1         (1 = tail -f, 0 = print last 200 lines and exit)
```

## tests/renode/run-renode-tests.sh

```text
Renode test runner wrapper for the sigchat suite.

For each requested robot, builds the sigchat rv32 ELF with the FEATURE
SET THAT ROBOT EXPECTS (see the map below), re-bundles
loader.bin/xous.img into the xous-core checkout ONLY when the (features,
ELF) pair actually changed, then invokes `renode-test` against the
robot. All robots boot the CI-grade tests/renode/sigchat-ci.resc machine
(headless SoC + EC pair, per-run 0xFF flash scratch file, file-backed
UART logs under target/sigchat-ci/). The bundle is sigchat alone, as on the
device.

Usage:
  tests/renode/run-renode-tests.sh                        # sigchat-smoke.robot
  tests/renode/run-renode-tests.sh sigchat-pddb-unlock    # one robot
  tests/renode/run-renode-tests.sh --all                  # both, serially,
                                                          # with a summary
                                                          # table; ends by
                                                          # restoring the
                                                          # canonical image

Feature map (robot -> cargo features for the sigchat ELF):
  sigchat-smoke ............... pddb-real,precursor   (canonical)
  sigchat-pddb-unlock ......... pddb-real,precursor   (canonical)
                                + IMAGE feature pddb/smalldb: an
                                8 MiB PDDB region, so the first-boot
                                format the robot drives takes seconds
                                instead of erasing ~98 MiB. Emulator
                                only: a smalldb image cannot read a
                                full-size PDDB

Environment (defaults shown):
  RENODE=renode-test         , renode-test binary
  RENODE_CI_MODE=YES         , exported; keeps any showAnalyzer-style
                                path headless (sigchat-ci.resc is headless
                                by construction, but CI mode is the
                                right default everywhere)
  XOUS_CORE_DIR=<repo>/../xous-core
                             , xous-core checkout to bundle into and
                                boot; exported so the robots and
                                sigchat-ci.resc resolve the same tree. The
                                bundle regenerates its apps.rs for
                                sigchat alone, so do not point this at
                                a checkout another build is using
  SIGCHAT_FEATURES=<map>         , override the feature map (single-robot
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

The xous-core checkout must hold a services/gam/src/apps.rs that
already names APP_NAME_SIGCHAT before the first bundle (the wrapper
checks it; a fresh clone has none, copy one in or write it as
BUILDING.md shows). A xous-core clone nested inside this repository
does not bundle: cargo in its locales crate finds this workspace's
Cargo.toml and stops with "current package believes it's in a
workspace when it's not". Clone it beside the repository or outside it.
The `usage` function prints lines 2 to 69 of the script, which held
this header before the comments were moved here; it now prints code.
```

## tests/renode/sigchat-ci-common.resource

```text
xous-core checkout that holds the bundled loader.bin/xous.img (and the
emulation/ tree). run-renode-tests.sh exports XOUS_CORE_DIR; the default
is the sibling xous-core checkout (BUILDING.md), matching
sigchat-ci.resc's own $ORIGIN-relative default.
```

## tests/renode/sigchat-ci.resc

```text
CI-grade machine definition for the renode suite (headless SoC + EC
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

## tests/renode/sigchat-pddb-unlock.robot

```text
Virtual-time seconds. pddb-fs.robot budgets 600 for the smalldb
format; the same margin is kept here.
```

## tests/renode/sigchat-smoke.robot

```text
A failed run's emulation snapshot (2 machines + 128 MiB file-backed
flash) is huge and useless for triage; the console/kernel logs under
target/sigchat-ci/ suffice. Overrides the renode-keywords default.

Boot reaches sigchat's own code ("sigchat: starting"), the worker
("sigchat: worker started") and the PDDB password prompt ("Requesting
login password"), with no "PANIC in PID" anywhere in the console log.

It replaces three sigchat robots that asserted the same lines and differed
only in what a pass was meant to prove:
 - sigchat-bulk-write-boot: a canonical build boots far enough that PDDB
   finishes service registration and reaches the password prompt, so
   no ServerNotFound cascade in llio, trng, modals or susres from an
   app that talks to a service before xous-names has it registered.
   "Requesting login password" fires before the first-boot format
   prompt, so reaching it on fresh 0xFF flash needs no key injection.
 - sigchat-selective-sync: the PDDB dirty-set tracking in
   xous-core/services/pddb/src/backend/basis.rs is on the boot path;
   every PDDB-internal sync before mount goes through
   BasisCacheEntry::sync(cleanup=false), so a broken HashSet
   construction or mark_dirty call site wedges boot short of the
   prompt. The n_dicts=1 assertion needs a mounted PDDB and
   `pddb bulk_probe 1` in shellchat on hardware; not covered here.
 - sigchat-instrument-noise: the perf/* log lines compiled into xous-core
   do not crash boot. perf/pddb lines fire only when a client issues an
   opcode after unlock, so they are not asserted; the hardware
   cold-send run covers them.
```

## tests/ci/run.sh

```text
The one entry point for the checks. People, a local timer and the
GitHub workflows are meant to call it so that they cannot drift.
`tests/ci/run.sh` without arguments prints the tiers and the
environment variables. It needs a sibling ../xous-core checkout. Each
step prints one PASS or FAIL line and writes its output to
$SIGCHAT_CI_LOG/<step>.log; a failing step also prints that log, so
a CI job shows why it failed. The exit status is non-zero on any FAIL.
The whitespace step of t0 checks every tracked *.rs, *.toml, *.md,
*.sh, *.py, *.robot, *.resc and *.yml file, so it covers at least what
the trailing-whitespace job of ci.yml used to grep on its own.
The shell-syntax step checks a *.sh file whose first line starts with
#!/bin/sh with `sh -n` (dash on the GitHub runner) and every other
*.sh file, including the sourced tests/hosted/test_helpers.sh, with
`bash -n`.
cargo runs with --locked, so a stale Cargo.lock fails t0. t3 needs the
toolchain the xous toolkit is unpacked in. The deny tier runs
`cargo deny check advisories bans sources` with deny.toml; it fetches
the advisory database, so it needs the network. With
SIGCHAT_DENY_OFFLINE set (to anything) it passes `--offline` and uses
the cached database, which must already exist. When `cargo deny` does
not run at all it prints one SKIP line and does not fail. Not covered
yet: the hosted link test, the Renode robots, hosted send and receive,
hardware beyond the preflight.
```

## tests/precursor/preflight.sh

```text
Read-only check that the rig is in a state where a flash or a test may
start. It sends nothing to the device and writes nothing on the Pi.
One ssh call asks: is the Precursor on USB (1209:5bf0), is the screen
session `uart` alive and its log recent, is no flash session running,
is no stop file in $PI_CI_DIR, does the whole UART log hold no
PDDB.REQFMT and do its last $UART_WINDOW lines hold no panic. After a
PDDB.REQFMT the check fails until a person starts a new log. With
EXPECT_IMG_SHA set, the staged xous.img on the Pi must have that
sha256. UART text is never printed, only counted, because it can hold
key echoes. If the Pi does not answer the script fails and does not
look for it. A stop file is cleared by a person, never by a script.
Environment: PI_HOST (required), PI_UART_LOG, PI_FLASH_DIR, PI_CI_DIR,
EXPECT_IMG_SHA, UART_WINDOW.
```
