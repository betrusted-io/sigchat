# Building sigchat and xas

This repository is one cargo workspace with six crates. Two of them are
binaries:

- `crates/xous-app-signal` builds `xas`, the Signal client with its own UI.
  It is what every test harness in `tests/` builds and bundles.
- `crates/sigchat` builds `sigchat`, the same client rendered through
  xous-core's shared `libs/chat` UI. It compiles and has been run on
  hardware; no harness bundles it yet.

Everything below was run end to end on a fresh Arch Linux box in
September 2026. Where a number is quoted (build time, file size) it is
what that box produced; yours will differ. If a step does not work as
written, the document is wrong: please open an issue.

Two ways to run the result, independently:

1. Hosted mode: the Xous kernel and services run as one Linux process
   with the display in an X11 window. Minutes to first run, no hardware.
2. Hardware: a signed kernel image for a Precursor PVT2, flashed over USB.
   A Raspberry Pi with the betrusted debug HAT is what this document
   assumes for flashing and UART capture.

Renode emulation sits between the two (section "Renode tests").

## Prerequisites

Packages, by distribution:

- Arch: `base-devel git rustup pkgconf protobuf python python-pip libx11
  libxcursor libxkbcommon xdotool xorg-server-xvfb xorg-xset xorg-xdpyinfo
  imagemagick jq openssh rsync screen usbutils curl`. Do not install the
  Arch `rust` package next to rustup.
- Debian/Ubuntu: `build-essential pkg-config protobuf-compiler
  libxkbcommon-dev libx11-6 libxcursor1 xdotool xvfb x11-xserver-utils
  imagemagick jq openssh-client rsync screen usbutils curl` plus rustup
  from rustup.rs.

Why each of the less obvious ones:

- `protoc` (Arch `protobuf`, Debian `protobuf-compiler`): libsignal's
  prost-build scripts need it. Without it the first build stops in
  `libsignal-protocol`'s build script. openssl, clang and cmake are not
  needed: neither lockfile has openssl-sys, bindgen or cmake.
- `libx11` and `libxcursor`: hosted graphics use minifb, which tries
  Wayland first and then dlopens `libX11.so.6` and `libXcursor.so.1` at
  run time. Run hosted commands with `WAYLAND_DISPLAY=` (empty) so it
  falls back to X11; under a native Wayland window, `xdotool` and the
  XSendEvent-based test drivers find nothing.
- `xdotool`, `imagemagick`, `xorg-server-xvfb`: the hosted test drivers
  and screenshots. `screen`, `openssh`, `rsync`, `usbutils`: the Pi rig.
  `jq`, `curl`: resolving the toolchain version (next section).
- Python 3 with `pyusb`, `progressbar2` and `pycryptodome` on whichever
  machine runs `usb_update.py` (the Pi in this document).
- `signal-cli` 0.14.7 or newer, and a JRE, only for the send and receive
  tests. Older releases do not work against the current server; see
  "Send and receive against signal-cli".

Disk: budget 30 GB. The sigchat `target/` alone is about 3 GB after the
hosted build and grows with every feature variant, xous-core's `target/`
adds several more, and the Renode suite leaves a 128 MiB flash scratch
file per robot (1.2 GB for a full run) until you delete them. Hosted mode
also needs a working X11 display: `xdpyinfo | head -3` must print a
vendor line. Over SSH use `ssh -X`; on a headless box use `Xvfb :99`.

## Clone the two repositories side by side

The crate manifests reach xous-core through the relative path
`../../../xous-core` from `crates/*/`, so the two checkouts must be
siblings. Any parent directory works.

```sh
mkdir -p ~/code && cd ~/code
git clone https://github.com/betrusted-io/sigchat.git
git -C sigchat checkout xas
git clone https://github.com/tunnell/xous-core.git
git -C xous-core checkout sigchat-integration
```

`sigchat-integration` is the kernel-side branch: upstream
betrusted-io/xous-core `dev` plus the app registration in
`apps/manifest.json` (both `xas` and `sigchat`), the net, dns and gam
fixes the client needs, and the translation hook described below. Verify
the layout from the sigchat checkout:

```sh
cd ~/code/sigchat
ls ../xous-core/services/gam/Cargo.toml
```

If that file is missing, the very first path dependency cargo loads fails
with `failed to read '.../xous-core/services/gam/Cargo.toml'`.

Do not clone presage, libsignal-service-rs or curve25519-dalek by hand;
they are fetched by cargo at the revisions pinned in the workspace
`[patch]` table (`docs/FORKS.md`).

## Pin the Rust toolchain

The rv32 target `riscv32imac-unknown-xous-elf` is not a rustup component.
Its standard library comes from betrusted-io/rust as a zip that
`cargo xtask install-toolkit` unpacks into the sysroot of the ACTIVE
toolchain, and a zip exists only for the rustc versions that project has
released. Every later `cargo xtask` run compares the unpacked
`RUST_VERSION` against `rustc --version` and exits with "toolchain not
found" when they differ and stdin is not a terminal. So: pick the newest
released version, install exactly that rustc, and pin it in three places.

```sh
rustup default stable
curl -fsSL https://api.github.com/repos/betrusted-io/rust/releases \
    | jq -r '.[].tag_name' | head -5
```

The tags look like `1.98.1.1`: the first three fields are the rustc
version. Take the newest one rustup can install (`1.98.1` in September
2026) and run all of these:

```sh
VER=1.98.1
rustup toolchain install $VER -c rustfmt -c clippy
rustup default $VER
rustup override set $VER --path ~/code/sigchat
rustup override set $VER --path ~/code/xous-core
export RUSTUP_TOOLCHAIN=$VER
```

Why three pins: `rust-toolchain.toml` here says `channel = "stable"` and
a directory override outranks it; `rustup default` covers any other
checkout and keeps `cargo xtask` working in the xous-core checkout, which
carries no `rust-toolchain.toml` of its own; the environment variable
outranks both and is what the scripts and CI use. Then install the
sysroot from the xous-core checkout and verify it:

```sh
cd ~/code/xous-core
cargo xtask install-toolkit --force --no-verify
cat "$(rustc --print sysroot)/lib/rustlib/riscv32imac-unknown-xous-elf/RUST_VERSION"
rustc --version
```

The two versions must be equal. `--force` is honoured only as the third
argument, `--no-verify` is needed on the first run, and the run prints
`Outdated toolchain installed.` once before it downloads. The sysroot
landed if its `lib/` directory now holds a `libstd-*.rlib`.

The `rust-toolchain.toml` in this repo deliberately does not list the
rv32 target: with it listed, rustup tried to add the target on every
cargo invocation, synced the channel over the network each time (about
half a second) and printed `warn: skipping unavailable component
rust-std for target riscv32imac-unknown-xous-elf`.

## Bootstrap gam's apps.rs

`xous-core/services/gam/src/apps.rs` is generated by xtask from
`apps/manifest.json` for exactly the apps named on the xtask command
line, and is gitignored. A standalone `cargo build` of either binary
links `gam::APP_NAME_XAS` (or `gam::APP_NAME_SIGCHAT`) and fails with
`error[E0583]: file not found for module 'apps'` until the file exists.
Write it once by hand, in the shape xtask produces, for the apps you will
bundle (xas plus the two co-resident apps the scripts use):

```sh
cat > ~/code/xous-core/services/gam/src/apps.rs <<'EOF'
#![cfg_attr(rustfmt, rustfmt_skip)]
// This file is auto-generated by xtask/main.rs generate_app_menus()
pub const APP_NAME_XAS: &'static str = "Signal";
pub const APP_NAME_VAULT: &'static str = "Key Vault";
pub const APP_MENU_0_VAULT: &'static str = "Key Vault Submenu 0";
pub const APP_NAME_TRANSIENTDISK: &'static str = "Transient USB disk";

pub const EXPECTED_APP_CONTEXTS: &[&'static str] = &[
    APP_NAME_XAS,
    APP_NAME_VAULT,
    APP_MENU_0_VAULT,
    APP_NAME_TRANSIENTDISK,
];
EOF
```

To build `crates/sigchat` as well, add `APP_NAME_SIGCHAT` (`"signal"`)
and `APP_MENU_0_SIGCHAT` (`"signal Submenu 0"`) and list both in
`EXPECTED_APP_CONTEXTS`. Every `cargo xtask run` or `app-image-xip`
regenerates the file from its own app list, so the extra constants are
gone after a bundle, and a bundle in one checkout will fail a concurrent
`cargo build -p sigchat` in another with `error[E0425]: cannot find value
APP_NAME_SIGCHAT in crate gam`. Never bundle an image whose apps.rs names
an app that is not in the image: GAM waits for every listed context to
register, and `Occupied token slots` on the console is what that looks
like. Letting the bundle step regenerate the file avoids it.

## Translations from this repository

xous-core's `locales` build script collects `i18n.json` files from its
own tree only, and an unknown key in a `t!()` call is a compile error
(`Missing translation`). `crates/sigchat` uses `t!()` with keys from
`locales/i18n.json` in this repo, so the build script has to be told
about it. `.cargo/config.toml` here does that with

```toml
[env]
XOUS_EXTRA_LOCALES = { value = "locales", relative = true }
```

which cargo exports to every build script it runs from this workspace,
including path dependencies. The xous-core side (`locales/build.rs` on
`sigchat-integration`) scans each directory named in that PATH-style
variable exactly like its own tree and does nothing when it is unset.

Two traps:

- The generated table, `xous-core/locales/src/generated.rs`, is written
  in-tree and shared by every workspace that compiles `locales`, and a
  `cargo xtask` run from the xous-core directory does not see this repo's
  `[env]`. Export the variable in that shell too,
  `export XOUS_EXTRA_LOCALES=$HOME/code/sigchat/locales`; it survives
  xtask's own cargo invocations. Putting it in
  `xous-core/.cargo/config.toml` does not work: xtask rewrites that file.
- cargo re-runs the build script when the variable or a scanned directory
  changes, but a file that did not exist on the previous run is not
  watched. After adding a new i18n.json, `touch
  xous-core/locales/build.rs` once.

Check that the generated table has every key. This must print the same
number as there are `sigchat.*` keys in `locales/i18n.json`, 31 at the
time of writing:

```sh
grep -o '"sigchat\.[a-z._]*"' ../xous-core/locales/src/generated.rs \
    | sort -u | wc -l
```

## Hosted mode

Build shell for every command below:

```sh
export RUSTUP_TOOLCHAIN=1.98.1
export XOUS_EXTRA_LOCALES=$HOME/code/sigchat/locales
export WAYLAND_DISPLAY=
```

### Build and unit tests

```sh
cd ~/code/sigchat
cargo build --release -p xous-app-signal --features pddb-real,hosted,link-uri-uart
cargo test --features hosted -p xous-app-signal --bins
cargo test -p presage-store-pddb
cargo test -p xous-net-bridge
cargo check -p sigchat --features hosted
```

The first build fetches the crate index, the pinned git forks and about
330 crates; on a 24-core box it took 72 s, on a laptop expect 5 to 15
minutes. Output: `target/release/xas`, 63,589,168 bytes here (debug info
is kept on purpose). Test counts in September 2026: 46 in xas, 55 in
presage-store-pddb, 9 across xous-net-bridge, in 18, 13 and 23 s.
`link-uri-uart` logs the full provisioning URL, which the link smoke test
greps for; it is default off because that URL is the link credential.

Two builds of this workspace at once share one `target/` lock and
serialise on `Blocking waiting for file lock on build directory`. That is
harmless; give each its own `CARGO_TARGET_DIR` to avoid the wait.

### Run

```sh
cd ~/code/xous-core
export XAS_BYPASS_PREFLIGHT=1
cargo xtask run xas:$HOME/code/sigchat/target/release/xas
```

The first run compiles the hosted kernel and services, 31 s here in a
warm checkout and nothing at all when fully cached. A 336x536 window
titled "Precursor" appears; a scaling compositor may present it much
larger, which matters if you decode the QR from a screenshot.
`XAS_BYPASS_PREFLIGHT` is needed because hosted has no Wi-Fi radio;
without it the app routes "Link device" to its no-internet screen. Put
`--offline` after the cratespec if you use it; xtask stops parsing at the
first `-`.

There is no PDDB password on hosted: the root-keys stub reports the boot
password valid and a blank `tools/pddb-images/hosted.bin` (8 MiB, created
on first run) formats without a dialog. Watch for `starting main loop`,
`xas: store=PDDB (real)`, `xas: worker started` and
`_|TT|_PDDB.MOUNTED,_|TE|_`; all four were up 41 s after launch here. The
store line is logged when the app connects to the PDDB, before the mount
finishes, so it is not proof of a mounted store. To reset the store, stop
the emulator and delete or restore `hosted.bin`.

Several warnings print on every hosted boot and none is a fault: the EC
revision being incompatible with the connection manager, `llio: Time
offsets are not initialized`, the RTC reset doing nothing in hosted mode,
and before a link `worker: load_registered: not registered yet (first
boot)`. Anchor any grep for build failures as `grep -nE '^error(\[|:)'`;
a bare `error` matches expected runtime lines.

The emulator boots into shellchat, not into your app. Keys inside the
window: arrows move, Home (or the backquote key) is the Precursor's menu
key, Enter selects. From there: main menu, Switch to App, Signal.
"Link device" shows a QR code; scanning it from the Signal app on a phone
(Settings, Linked Devices, Link a Device) uses one of the five
linked-device slots on that account, so remove stale entries.

### Link smoke test (no phone needed)

```sh
cd ~/code/sigchat
export DISPLAY=:1 XOUS_CORE_DIR=$HOME/code/xous-core
export XAS_BIN_PATH=$HOME/code/sigchat/target/release/xas
export BOOT_TIMEOUT=600 LINK_TIMEOUT=180 KEEP_LOGS=1
bash tests/hosted/test_link_qr.sh
```

The script boots hosted Xous, drives the launcher and the link screen
with X11 key events, and passes when the provisioning URL reaches the UI.
It printed `PASS: link URL reached the UI.` with rc=0 in 24 s here. The
gate is two log lines, `worker/link: URL received from libsignal:` and
`xas/gam_app: link URL =`, and both exist only in a `link-uri-uart`
build. The script kills every running hosted Xous on entry and on exit.
Exit codes: 0 pass, 2 boot timeout, 3 window not found, 4 URL never
emitted. With `KEEP_LOGS=1` the logs stay in `/tmp/xas-hosted-test.*`;
they contain the link URL, treat them as secrets. `INSPECT_HOLD=<seconds>`
holds the kernel open afterwards so you can scan the QR from a phone. On
a headless box wrap the command in `xvfb-run -a -s "-screen 0 1024x768x24"`.

### Send and receive against signal-cli

`tests/hosted/test_signal_cli_echo.sh`, `test_send_receive.sh` and
`test_xas_round_trip.py` need `signal-cli` with two registered test
accounts (`TEST_XAS_NUMBER`, the primary the device links into, and
`TEST_PEER_NUMBER`, the remote peer) in `tests/hosted/test_env`
(gitignored; copy `test_env.example`). Registration needs two phone
numbers, SMS codes and a captcha; it is a human step and is not covered
here. Run the echo script first: it fails fast on bad account state.

Use signal-cli 0.14.7 or newer, and the plain JVM tarball rather than the
Linux-native one. On 0.14.3 every `receive` here returned rc=2 with a
`NullPointerException` out of `getSender()`, and sending to a number
failed with a 404 from the directory lookup. Both went away on 0.14.7,
and the account databases migrated forward with no manual step.

## Renode tests

Renode is pinned to one portable build; distribution packages differ in
peripheral behaviour. Install it without root:

```sh
mkdir -p ~/tools && cd ~/tools
curl -fL -o renode.tar.gz https://dl.antmicro.com/projects/renode/builds/renode-1.16.1+20260417git9d55b4e69.linux-portable-dotnet.tar.gz
mkdir -p renode_portable && tar -xzf renode.tar.gz --strip-components=1 -C renode_portable
python -m venv ~/.venvs/renode
~/.venvs/renode/bin/pip install -r ~/tools/renode_portable/tests/requirements.txt
export PATH=$HOME/.venvs/renode/bin:$HOME/tools/renode_portable:$PATH
renode --version
```

Expect `Renode v1.16.1.4559` with `build: 9d55b4e6-202604170227` (the
build id is the pin). The venv must come first on PATH so `renode-test`
picks up robotframework 6.1. If Renode aborts on ICU, export
`DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1`; it was not needed here.

```sh
cd ~/code/sigchat
export XOUS_CORE_DIR=$HOME/code/xous-core
bash tests/renode/run-renode-tests.sh          # xas-smoke only
bash tests/renode/run-renode-tests.sh --all    # every robot, summary table
```

For each robot the wrapper builds the rv32 `xas` with that robot's
feature set, re-bundles `xous.img` into `$XOUS_CORE_DIR` only when the
(features, image features, ELF) triple changed, and runs `renode-test`
under a wall-clock cap. The feature map is in the script header. Do not
let `CARGO_TARGET_DIR` reach `cargo xtask`: xtask reads and writes
`<project root>/target` unconditionally, so an override silently mixes a
fresh app with stale service binaries.

One `--all` run here: rc=0 in 13 min 21 s, every robot passing on its
first try. The wall seconds are the wrapper's own, per robot:

| robot | result | wall | xas features | image features |
|---|---|---|---|---|
| `xas-smoke` | PASS | 25 s | `pddb-real,precursor` | none |
| `xas-bulk-write-boot` | PASS | 28 s | `pddb-real,precursor` | none |
| `xas-selective-sync` | PASS | 27 s | `pddb-real,precursor` | none |
| `xas-instrument-noise` | PASS | 29 s | `pddb-real,precursor` | none |
| `xas-pddb-probe` | PASS | 22 s | `precursor,probe-pddb` | none |
| `xas-probe` | PASS | 34 s | `precursor,probe-flow` | none |
| `xas-send-batch` | PASS | 36 s | `precursor,probe-send-batch` | none |
| `xas-echo` | PASS | 27 s | `precursor,probe-echo` | `net/renode-minimal` |
| `xas-pddb-unlock` | PASS | 105 s | `pddb-real,precursor` | `pddb/smalldb` |

Each robot leaves a 128 MiB `target/xas-ci/<robot>-flash.bin`; delete
them when done. Console logs stay in `target/xas-ci/<robot>-console.log`
and are the first stop for triage.

`xas-pddb-unlock.robot` is the only robot that drives a first boot all
the way to a mounted PDDB. It answers the format prompt, types the CI
keyrom PIN, and waits for `Erasing the PDDB region`, `PDDB mount
operation finished successfully` and `_|TT|_PDDB.MOUNTED,_|TE|_`, then
audits the console log for `xas: store=PDDB (real)` and for the absence
of `PANIC in PID`. Its image carries `pddb/smalldb`, an 8 MiB PDDB
region, so the format takes seconds instead of erasing the full region;
that image is for the emulator only, because a smalldb kernel cannot read
a full-size PDDB. Not covered: xas after the mount, a wrong PIN, a warm
boot of the formatted flash, and the hardware injection path.

Two ways of pressing the arrows were tried here, and only one is
reliable. The scan matrix form that `xous-core/emulation/tests/pddb-fs.robot`
uses (`Press` and `Release` on the keyboard matrix) answered the format
radio correctly once and wrongly twice in three runs; one failure logged
`PDDB format aborted by user`, meaning a Down was lost and the Enter
submitted Cancel. The keyboard service emits a character on key up and
its interrupt handler rewrites the sampled matrix on every edge, so a
press and a release that both land between two service updates cancel
out, and scan-matrix keys are not echoed, so there is nothing to retry
on. The form that works is the escape sequences the keyboard service
parses on its injection path, `ESC [ A` and `ESC [ B`, written a byte at
a time into the keyboard peripheral. Each arrow echoes as an
`injecting key` line carrying 2191 or 2193, so the robot waits for the
echo and re-sends the answer once if the next prompt does not follow. The
sequence Up three times, Enter, Down twice, Enter is state independent,
and passed three runs out of three at 97, 99 and 105 s.

## Hardware

### Build the rv32 binary and bundle the image

```sh
cd ~/code/sigchat
cargo build --release --target riscv32imac-unknown-xous-elf \
    -p xous-app-signal --features pddb-real,precursor
```

Output `target/riscv32imac-unknown-xous-elf/release/xas`, 60,414,120
bytes here in 70 s (about 10 minutes cold on a laptop). Almost all of
that is debug info; only the allocated sections reach the image, about
5.4 MB. Then bundle from the xous-core checkout, with the SoC version
pins read from YOUR device:

```sh
cd ~/code/xous-core
cargo xtask app-image-xip \
    xas:$HOME/code/sigchat/target/riscv32imac-unknown-xous-elf/release/xas \
    vault transientdisk \
    --kernel-feature big-heap --gdb-stub \
    --git-describe v0.9.14-0-gd6be7b4 --git-rev d6be7b4
```

Output `target/riscv32imac-unknown-xous-elf/release/xous.img` (13,045,800
bytes here in 65 s, plus `loader.bin` beside it, which you never flash).
To read the pins off your own device, copy
`tests/precursor/read_gitrev.py` next to `usb_update.py` on the machine
holding the USB cable and run `python3 read_gitrev.py`; it prints
`Suggested pins: GIT_DESCRIBE=... GIT_REV=...` with pure USB reads.

Three parts of that command line are not optional:

- `app-image-xip`, not `app-image`. XIP leaves `.text` and `.rodata` in
  flash; the all-in-RAM bundle does not fit the Precursor's 16 MiB and
  reboot-loops on an out-of-memory panic, under Renode as well.
- `--kernel-feature big-heap` raises the per-process heap cap from
  512 kB to 12 MiB. Without it the Signal stack dies during linking with
  `PANIC in PID <n>: memory allocation of 1792 bytes failed`; a good
  image logs `Heap limit kept at: 12582912` at boot. An app can also
  lower a cap the kernel already granted, so read the `(file:line)`
  suffix on that line to see which process printed it.
- `--git-describe` and `--git-rev`, because a fork checkout usually has
  no reachable tag for `git describe` to find.

`--gdb-stub` keeps the kernel GDB stub on the secondary UART and does not
affect console key injection on Precursor.
`tests/precursor/build-and-bundle.sh` does both steps; set `GIT_DESCRIBE`
and `GIT_REV` in its environment.

`xous.img` is not byte-reproducible: two bundles of identical inputs
minutes apart differed in 67 of 12,329,000 bytes here, three of them the
build timestamp the xtask bakes in and the other 64 the signature that
changes with it. Compare sizes and `loader.bin`, not hashes.

### Pi rig, one time

On the Pi (`pi@<pi-address>`, Raspberry Pi OS, the betrusted debug HAT on
the header, the Precursor's USB-C on a Pi USB port), then one scp from
the build host:

```sh
mkdir -p ~/xous-flash ~/uart-logs
python3 -c "import usb.core, progressbar.bar, Crypto.Cipher"   # must succeed
screen -dmS uart -L -Logfile ~/uart-logs/precursor-uart.log /dev/ttyAMA0 115200

scp ~/code/xous-core/tools/usb_update.py ~/code/sigchat/tests/precursor/read_gitrev.py pi@<pi-address>:~/xous-flash/
```

The `uart` screen session is the UART capture and, on this branch, also
the way to type on the device (section "Typing over the UART").
`tests/precursor/watch-uart.sh` tails its log and exits 1 if the log file
is absent on the Pi. If you override `PI_UART_LOG`, quote the tilde or
give an absolute Pi path: an unquoted `~` expands on the build host. The
capture is one continuous log, so every earlier boot's markers read
exactly like the current one; anchor on the newest `Built on` line.

### The debug USB core

`usb_update.py` talks to the Precursor's debug USB core, which
`ssh pi@<pi-address> 'lsusb | grep 1209'` shows as `1209:5bf0`. That is
the normal state at the password prompt, after the PDDB is mounted, and
while apps run: the USB id does not change when you unlock. It goes away
only when something claims the FIDO and keyboard device instead, which
shows as `1209:3613`; foregrounding the vault app or running `usb hid` in
shellchat does that, until the next reset. Two ways back:

1. After any completed flash the device resets itself: `usb_update.py`
   prints `Resuming CPU.` and `Resetting SOC...`, and the unit
   re-enumerates on `1209:5bf0` with no pinhole and no hand on it.
2. From a running, unlocked device, shellchat `pddb sync` (wait for
   `_|TT|_PDDB.SYNCDONE,_|TE|_`) then `usb debug` (wait for `Connecting
   debug core; disconnecting USB device core`) brings it back within
   seconds with no reboot. `usb_update.py` halts the CPU itself, so a
   running device is a fine starting point.

The main menu item "Lock device (reboot)" did not reboot this unit when
driven blind over the UART: the console printed `Ensuring FIDO + kbd
device` instead, no reboot happened in 120 s, and `lsusb` flipped to
`1209:3613`. The cause was not established, so do not script that route.

### Flash (kernel only)

Read `tests/precursor/README.md`, section "Brick prevention", first. The
scripts only ever run `usb_update.py -k xous.img --bounce`: a kernel-only
flash is recoverable over USB, loader or gateware flashes are not.

```sh
cd ~/code/sigchat
export PI_HOST=pi@<pi-address> XOUS_CORE_DIR=$HOME/code/xous-core
bash tests/precursor/flash-via-pi.sh
```

The script copies the image, starts the flash in a detached screen
session on the Pi so a dropped SSH cannot interrupt it, polls every 30 s
and never kills it. Four flashes finished `FLASH_RC=0` here: erase about
55 s, and usb_update.py's own `Elapsed Time` for the write between 20 min
36 s and 24 min 11 s, the longest run 25 min 26 s end to end. Budget 30
minutes. The device is deliberately halted for the whole write
(`Halting CPU.` before the first write, unhalted only at the end), so a
silent UART, a frozen screen and an unchanging `lsusb` for 25 minutes are
normal and not a hang. Never interrupt a flash; if one is interrupted
anyway, the recovery is in `tests/precursor/README.md`.

In a second terminal, `PI_HOST=pi@<pi-address> bash
tests/precursor/watch-uart.sh`. If the build host can reach the Precursor
over USB itself, `tests/precursor/flash-direct.sh` runs the same
kernel-only flash without a Pi; you lose the continuous UART capture.

Proof that the device booted your image is the `INFO:xous_ticktimer:
Built on <timestamp>` line with today's date; `Welcome to Xous <version>`
only echoes `--git-describe`, and prints twice per boot on this unit.
Expect, in order: `Signature check passed`, `Welcome to Xous`,
`Built on`, `Note: character injection via console UART is enabled.`,
`Requesting login password`, `_|TT|_ROOTKEY.BOOTPW,_|TE|_`. The boot
takes a few seconds, so a per-marker wait started after the flash can
miss all of them: read the tail of the log and take the last occurrence
of each. If you ever see `_|TT|_PDDB.REQFMT,_|TE|_`, the kernel cannot
read the existing PDDB and answering Okay reformats it: stop and
investigate, never confirm.

### Typing over the UART

On Precursor the console UART's receive side is forwarded into the
keyboard service, and the boot log says so (`Note: character injection
via console UART is enabled.`). The keyboard's `debuginject` feature is
on by default and `--gdb-stub` does not gate this path. With the `uart`
screen session above the Pi can type:

```sh
ssh pi@<pi-address> "screen -S uart -X stuff \$'<PIN>\r'"     # a PIN and Enter
ssh pi@<pi-address> "screen -S uart -X stuff \$'\e[1~'"       # the menu key
ssh pi@<pi-address> "screen -S uart -X stuff \$'\e[B'"        # down
```

Every delivered key echoes as `injecting key '<c>'(<hex>)`, which is how
a script confirms delivery. What was exercised on this rig:

| sent | hex in the echo | key |
|---|---|---|
| `$'\e[1~'` | 2234 | the centre menu key |
| `$'\e[B'` | 2193 | down |
| `$'\e[C'` | 2192 | right |
| `$'\r'` | d | Enter |
| `$'\x08'`, `$'\x7f'` | 8 | backspace |
| `$'\x11'`, `$'\x12'` | 11, 12 | F1, F2 |
| a printable byte | its own code | that character |

`$'\e[A'` (up) and `$'\e[D'` (left) exist on the same path and were used
under Renode, not on hardware. Nothing else is recognised: `\e[H`, `\eOA`
and `\e[2~` are errors, and `\n` is ignored everywhere, so Enter is `\r`.

What this rig verified over the UART, with no hands on the device:
unlocking the PDDB with the PIN five times, each confirmed by one echo
per PIN character plus one for the Enter and ending in
`_|TT|_PDDB.MOUNTED,_|TE|_` 13 to 42 s after the send; opening the main
menu (`allow_mainmenu: true`) and walking it into shellchat and into the
app; typing text, with the echo count matching the character count every
time, for shellchat commands and for a message body; driving the F1
account dialog through the whole link ceremony; and reading the
provisioning URL off the UART, which is there only in a `link-uri-uart`
build.

Practical rules that came out of that:

- Gam radio lists submit only on the `[ Okay ]` row at `items.len()`.
  Enter on an item row records the choice and looks like nothing
  happened. To commit item N of an M-item list: N downs, Enter, then
  M minus N downs, Enter.
- Menu positions are image specific: read the order from the generated
  app menu for the image you built. Selecting the vault app is what takes
  the debug USB core away.
- Match the echo on its hex code, not on the glyph, and keep single
  quotes out of the pattern: both break the quoting on the way to the
  device and time out although the echo arrived. Do not chain a keystroke
  with its echo wait using `&&`: a send that looked normal returned
  non-zero once, the wait never ran, and the PIN may have been typed
  twice.
- Echo counts are not proof of an effect. After the menu key require
  `allow_mainmenu: true`; after raising an app require its focus and
  redraw lines; abort on `Ensuring FIDO`. Physical key presses print
  nothing, so a quiet log does not mean nobody touched the device.
- Two modals in the link ceremony block the app's whole main loop until
  dismissed: the QR notification and the success banner. Six minutes and
  then three minutes of app silence here were both this, with the worker
  still logging normally; one `\r` drained each within a second.
- Do not use "Wipe and quit" or any menu item that quits an app: it takes
  the shared text input service down with it and only a reboot brings
  typing back.

Anything typed this way, including the PIN, is echoed into the UART log
in clear text, and with `link-uri-uart` so is the provisioning URL. Use
this on a test unit with a throwaway PIN only.

### First-time setup on the device (after flash)

1. Unlock the PDDB: enter your PIN at the prompt. A wrong PIN gives
   `_|TT|_PDDB.BADPW,_|TE|_` and a Yes/No radio; the third consecutive
   failure reboots the device, so retry at most once.
2. Wi-Fi, from shellchat (launcher, Switch to App, shellchat), in this
   order: `wlan off`, `wlan on`, `ssid scan`, `wlan setssid <ssid>`,
   `wlan setpass <passphrase>`, `wlan save`, `wlan status` until
   Connected, `net ping 1.1.1.1`. Only 2.4 GHz networks are visible.
   Until credentials are stored the connection manager repeats
   `No SSID candidates visible` even while the scan finds access points,
   and the app fails with `tls connect: DNS failure`. Once saved, later
   boots join by themselves about 20 s after the mount.
3. Set the clock: main menu, Preferences, Set Timezone (accept the
   network time sync), then Set Time if needed. Until then every TLS
   connection fails with `invalid peer certificate: NotValidYet`.
4. Open the app: main menu, Switch to App, Signal.
5. Link: "Link device" shows a QR code; scan it from the phone. The URL
   is valid for about a minute and linking takes 1 to 4 minutes after the
   scan, so do not power-cycle. Five linked devices is the account limit;
   a full account fails after the scan with HTTP 409 on
   `PUT /v1/devices/link`.
6. Receive first, then send: the first send after linking can take
   minutes (prekey provisioning). Messages sent before the link completed
   never appear on the device.

Xous does not respawn a panicked process, so treat any `PANIC in PID`
line on the UART as a failure, not as something it recovers from.

## The sigchat binary

`crates/sigchat` compiles for hosted (`cargo check -p sigchat --features
hosted`, with the extra apps.rs constants above) and is registered in
`apps/manifest.json` as `sigchat`. No harness bundles it yet; to try it,
add `sigchat:$HOME/code/sigchat/target/release/sigchat` to a `cargo xtask
run` and remember the apps.rs rule: an image that lists an app it does
not contain waits forever for that app to register.

## Troubleshooting

| Symptom (verbatim) | Cause | Fix |
|---|---|---|
| `error: rustup could not choose a version of cargo to run, because one wasn't specified explicitly, and no default is configured` | rustup has no default toolchain; xous-core has no rust-toolchain file | `rustup default <ver>` (toolchain section) |
| `error: pathspec 'xas' did not match any file(s) known to git` | the fork you cloned names the branch differently | check `git branch -r` and check out the branch that carries `crates/sigchat` |
| `warn: skipping unavailable component rust-std for target riscv32imac-unknown-xous-elf` on every cargo command | a `rust-toolchain.toml` listing the rv32 target | remove the `targets` line; the sysroot comes from `install-toolkit` |
| `Outdated toolchain installed.` then an exit from `cargo xtask` when stdin is not a terminal | `RUST_VERSION` in the sysroot differs from `rustc --version` | pin rustc to the toolkit version and run `cargo xtask install-toolkit --force --no-verify` |
| `error[E0583]: file not found for module 'apps'` | `services/gam/src/apps.rs` not bootstrapped | apps.rs section |
| `error[E0425]: cannot find value APP_NAME_SIGCHAT in crate gam` (or `APP_MENU_0_SIGCHAT`) | apps.rs does not list sigchat, because an xtask run regenerated it for xas only | re-add the two constants; do not bundle in one checkout while building sigchat in another |
| `error: Missing translation` at a `t!()` call site | xous-core's locales build did not scan this repo | translations section; `touch ../xous-core/locales/build.rs` and rebuild |
| `Cannot parse locale file: Error("trailing comma", ...)` | invalid JSON in an i18n.json | `python3 -c 'import json;json.load(open("locales/i18n.json"))'` finds the line |
| `failed to read '.../xous-core/services/gam/Cargo.toml'` | xous-core is not a sibling of this repo | clone section |
| `Blocking waiting for file lock on build directory` | two builds of this workspace at once | harmless, wait, or give one its own `CARGO_TARGET_DIR` |
| hosted window never appears, `xdotool search --name Precursor` empty | minifb opened a Wayland window | `export WAYLAND_DISPLAY=` and restart |
| `Failed creating new xdo instance.` | nothing is listening on `$DISPLAY`; a leftover socket in `/tmp/.X11-unix` proves nothing | `ss -lx` for the real listener, restore the X server, relaunch the emulator |
| `import: missing an image filename '<file>' @ error/import.c/ImportImageCommand/1291.` | ImageMagick 7 does not accept the `import` form used here, in any variant | `magick x:root <file>` or `magick "x:$WIN" <file>` |
| `thread '<name>' panicked at ... threading.rs: unable to get new TID, got response: Error(ThreadNotAvailable)`, then `receive failed 20 times; restart xas to retry` | the hosted emulator ran out of thread ids and every network thread spawned after that dies at birth | restart the emulator; back the PDDB image up first, and expect the conversation list to come back empty |
| signal-cli `receive` returns rc=2 with `java.lang.NullPointerException: Cannot invoke "...SignalServiceContent.getSender()" because "content" is null`, or a send fails with `Unable to check if users are registered: HTTP error: 404 Not Found` | signal-cli 0.14.3 against the current Signal server | upgrade to 0.14.7 or newer; the account databases migrate forward on their own |
| `thread 'main' panicked at services/ime-plugin-api/src/lib.rs:144:64: \|API: set_input operation failure: ServerNotFound`, then no app takes focus although keys still echo | an app quit (for instance "Wipe and quit") destroyed the chat UI's own predictor server while the input frontend still held a connection to it | reboot the device; do not use menu items that quit an app |
| `Occupied token slots` on the console and the launcher never settles | apps.rs lists an app that is not in the image | let the bundle step regenerate apps.rs |
| `lsusb \| grep 1209` shows `1209:3613`, not `1209:5bf0` | something claimed the FIDO and keyboard device (vault foregrounded, or `usb hid`) | shellchat `pddb sync` then `usb debug`, or reset the device |
| `lsusb \| grep 1209` shows nothing | the device is off, or a power-only cable | hold the left-side button while plugging in USB, release after 2 s |
| `usb_update.py` permission denied | udev rule missing (build host only; the Pi user is in plugdev) | add `SUBSYSTEM=="usb", ATTR{idVendor}=="1209", ATTR{idProduct}=="5bf0", TAG+="uaccess"` in a file that sorts before `73-seat-late.rules` |
| `usb.core.USBError: [Errno 32] Pipe error` mid-write, then `FLASH_RC=1`; afterwards the console loops `Betrusted/Precursor Bootloader`, `Signature check passed`, `Jumping to loader...` and never reaches `Welcome to Xous` | the kernel write was interrupted, so the kernel region is half written; the loader, gateware, EC and PDDB are intact | reflash the SAME image with the same kernel-only command; a second failure at a similar percentage is a cable or hardware problem, not a retry |
| `ERROR: <path> does not exist on <host>.` from `watch-uart.sh` | an unquoted `~` in `PI_UART_LOG` expanded on the build host | quote the tilde, or give an absolute Pi path |
| `_\|TT\|_PDDB.REQFMT,_\|TE\|_` on hardware | the kernel cannot read the existing PDDB | stop; do not answer Okay |
| `_\|TT\|_PDDB.BADPW,_\|TE\|_` | wrong PIN | the Yes/No radio re-prompts; the third consecutive failure reboots the device |
| `PANIC in PID <n>: memory allocation of 1792 bytes failed` while linking | the image lacks `--kernel-feature big-heap`, or the app lowered a cap the kernel had already granted | rebundle with `--kernel-feature big-heap`; a good boot logs `Heap limit kept at: 12582912` |
| `invalid peer certificate: NotValidYet` | device clock unset | first-time setup, step 3 |
| `HTTP 409` on `PUT /v1/devices/link` after the QR scan | five linked devices already | remove stale entries on the phone |
| `Ensuring FIDO + kbd device` where a reboot was expected | a menu item was driven blind and something else took focus | do not trust echo counts alone; see "Typing over the UART" |
| Renode: `Couldn't allocate new page: OutOfMemory` then a reboot loop | `app-image` instead of `app-image-xip` | use `app-image-xip` |
| Renode: `error: xous-core not found at ...` | `XOUS_CORE_DIR` unset and no sibling checkout | export `XOUS_CORE_DIR` |

## Verifying your build matches this document

```sh
cd ~/code/sigchat
git rev-parse HEAD
rustc --version            # 1.98.1 or the version you pinned
grep -A2 'name = "libsignal-service"' Cargo.lock
grep -A2 'name = "presage"' Cargo.lock
grep -A2 'name = "curve25519-dalek"' Cargo.lock
git -C ../xous-core branch --show-current             # sigchat-integration
grep -F '"xas":' ../xous-core/apps/manifest.json      # 1 hit
grep -c 'pub const APP_NAME_XAS' ../xous-core/services/gam/src/apps.rs   # 1
```

A hardware image is about 13 MB (13,045,800 bytes here on 2026-09-07 for
the three-app xas image, 12,329,000 for a sigchat-only one); the exact
bytes differ per build because the build timestamp is embedded. Hosted
builds produce no `xous.img`, only `target/release/xas`.
