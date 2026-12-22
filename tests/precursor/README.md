# tests/precursor — testing sigchat on real hardware

This is the **hardware test path**: build a kernel image, flash
it to a Precursor PVT2 over USB (optionally via a Raspberry Pi
rig), and watch UART for what the device does. It's the slowest
of the testing approaches in [`../README.md`](../README.md)
(~30 min per cycle) but the only one that exercises the rv32 net
stack, the WF200 Wi-Fi chip, the FPGA gateware, real PDDB
encryption, and real RF timing — i.e., everything that doesn't
get exercised on hosted-mode (Linux) or in unit tests.

The instructions below are written so a human or an automated
coding session can follow them end-to-end. **Read the "Brick
prevention" section before running any flash command.**

```
tests/precursor/
├── README.md            ← this file
├── build-and-bundle.sh  ← rebuild sigchat + bundle a kernel image
├── flash-via-pi.sh      ← scp the image to a Pi and run usb_update.py
├── flash-direct.sh      ← flash directly from your build host (no Pi)
├── read_gitrev.py       ← read the ACTIVE SoC gateware version over
│                          USB (pure read; for --git-describe pins)
└── watch-uart.sh        ← tail the captured UART log on the Pi
```

All scripts are environment-variable driven. Defaults are at the
top of each script. None of them write outside their own target
directory or the Pi's `~/xous-flash/` folder.

For the faster testing approaches, see [`../hosted/`](../hosted/)
(Xous emulator on Linux — seconds per cycle) and the unit test
suite (`cargo test --features hosted -p sigchat`,
seconds, no hardware). For everything-from-scratch toolchain
setup, see [`../../BUILDING.md`](../../BUILDING.md).

---

## Brick prevention — read before flashing

A careless flash can require JTAG to recover, which is a
multi-hour user-assisted operation. The rules:

- **NEVER flash gateware (`--soc` / `--factory-reset`) without
  explicit per-invocation user authorization.** Mid-write
  interrupts require JTAG.
- **NEVER flash the loader (`-l`) without explicit per-invocation
  user authorization.** A broken loader cannot be fixed via USB.
- **Default to `-k` (kernel-only).** Kernel-only flashes ARE
  recoverable via USB. Every script in this folder uses `-k`
  and only `-k`. Don't edit them to add `-l` or `--soc`.
- **Verify Precursor is on USB power before flashing.** A flash
  that runs out of power mid-write requires JTAG.
- **Never pipe `usb_update.py` through `head`/`tee`/anything
  that closes stdin.** It needs a stable TTY to drive the
  device. The scripts use `> file 2>&1` redirection (which
  keeps stdin open).
- **Save flash output to a file** (`/tmp/flash-*.log`). The
  flash takes ~25 minutes and the SSH session may drop in the
  meantime — file output survives.
- If the device gets bricked despite precautions, **stop and
  ask** — don't try to recover via JTAG without an explicit
  separate authorization.

---

## What you need

**Always:**
- A working `dev`-branch checkout of this repo (see
  [`../README.md`](../README.md) for branch conventions and
  [`../../BUILDING.md`](../../BUILDING.md) for toolchain setup)
- A xous-core checkout adjacent to this repo (default
  `../xous-core`; override via `XOUS_CORE_DIR`)
- A Precursor PVT2 whose debug USB core is up, so `lsusb` shows
  `1209:5bf0`. That is the normal state of a running device, unlocked
  or not; see "Getting the debug core back" below if it shows
  `1209:3613` instead. If the device can't boot at all: hold the
  left-side button while plugging in USB, or left-side button +
  paperclip reset (the BUILDING.md troubleshooting table)

**For the Pi rig path (recommended):**
- A Raspberry Pi 4B with the betrusted debug HAT, wired to your
  Precursor's USB and UART
- SSH access to the Pi
- `usb_update.py` already copied to `~/xous-flash/` on the Pi
  (one-time setup below)
- A long-running screen session on the Pi capturing UART to
  `~/uart-logs/precursor-uart.log` (one-time setup below)

**For the direct-from-host path:**
- The Precursor connected by USB to your build host
- Permission to talk to USB device `1209:5bf0` (a udev rule is
  the right answer; `sudo` is the short-term escape hatch)

---

## One-time Pi rig setup

Set the SSH target:

```sh
export PI_HOST=pi@<pi-address>      # your Pi's user@host
export PI_FLASH_DIR='~/xous-flash' # Pi-side directory for xous.img + usb_update.py
```

Copy `usb_update.py` to the Pi once:

```sh
ssh "$PI_HOST" 'mkdir -p ~/xous-flash ~/uart-logs'
scp /path/to/xous-core/tools/usb_update.py "$PI_HOST":"$PI_FLASH_DIR/usb_update.py"
```

Start the long-running UART capture (re-run after Pi reboots):

```sh
ssh "$PI_HOST" 'screen -dmS uart -L -Logfile ~/uart-logs/precursor-uart.log /dev/ttyAMA0 115200,cs8,-ixon,-ixoff'
```

(Some Pi/HAT combinations route UART to `/dev/ttyS0` or
`/dev/serial0` instead — check `dmesg | grep tty` if the log
stays empty.)

### Persistent UART capture across Pi reboots

The `screen` session above dies on every Pi reboot, and the next
`watch-uart.sh` run finds a stale (or missing) log. To make the
capture survive reboots, install a systemd unit on the Pi:

```ini
# /etc/systemd/system/precursor-uart.service
[Unit]
Description=Persistent UART capture for Precursor on /dev/ttyAMA0
After=network.target
[Service]
Type=forking
User=pi
ExecStart=/usr/bin/screen -dmS uart -L \
    -Logfile %h/uart-logs/precursor-uart.log /dev/ttyAMA0 115200,cs8,-ixon,-ixoff
Restart=on-failure
[Install]
WantedBy=multi-user.target
```

Then `sudo systemctl enable --now precursor-uart.service`. After
that, the manual `screen -dmS uart ...` step above is only needed
on rigs without the unit.

Confirm everything:

```sh
ssh "$PI_HOST" 'lsusb | grep 1209 && ls $PI_FLASH_DIR/usb_update.py && screen -ls | grep uart'
```

You should see `1209:5bf0`, the script path, and an attached `uart`
screen session.

---

## Getting the debug core back

`usb_update.py` talks to the debug USB core, `1209:5bf0`. A running
device normally has it, mounted PDDB or not: the USB id does not change
when you unlock. It disappears, showing `1209:3613`, once something
claims the FIDO and keyboard device instead, which is what foregrounding
the vault app or running `usb hid` in shellchat does, and it stays gone
until the next reset. Two ways back, in order of preference:

1. Any completed flash resets the device itself (`Resuming CPU.`,
   `Resetting SOC...`), and it re-enumerates on `1209:5bf0` with no
   pinhole and no hand on the device.
2. From a running, unlocked device, open shellchat and run `pddb sync`,
   waiting for `_|TT|_PDDB.SYNCDONE,_|TE|_`, then `usb debug`, waiting
   for `Connecting debug core; disconnecting USB device core`. `lsusb`
   showed `1209:5bf0` within seconds here, with no reboot. This is the
   demonstrated route: `usb_update.py` halts the CPU itself, so flashing
   a running device is fine.

Do NOT script the main menu item **"Lock device (reboot)"**. Driven
blind over the UART it did not reboot this unit: the console printed
`Ensuring FIDO + kbd device`, nothing rebooted in 120 s, and `lsusb`
flipped to `1209:3613`. The cause was never established.

---

## Running a hardware test (the dev cycle)

Same pattern as the other test approaches in `tests/` — build,
exercise, observe, iterate. Just slower because the "exercise"
step requires a 25-minute flash:

1. **Edit code** on the `dev` branch (see
   [`../README.md`](../README.md) for the branch convention).

2. **Run the cheaper tests first** to fail fast on regressions
   that don't need a flash cycle:
   ```sh
   cargo test --features hosted -p sigchat   # seconds
   bash tests/hosted/test_link_qr.sh                        # ~minutes
   ```

3. **Build and bundle a kernel image** (~3-5 minutes):
   ```sh
   bash tests/precursor/build-and-bundle.sh
   ```
   Output: `<xous-core>/target/riscv32imac-unknown-xous-elf/release/xous.img`.
   Override `XOUS_CORE_DIR` / `XOUS_TARGET` if your layout
   differs.

4. **Flash** (~25 minutes; do not unplug the Precursor):

   With the Pi rig (laptop is free during the flash), and the sha256
   that `build-and-bundle.sh` printed:
   ```sh
   EXPECT_SHA256=<sha256> bash tests/precursor/flash-via-pi.sh
   ```

   Direct from this host (ties up the laptop for the flash):
   ```sh
   bash tests/precursor/flash-direct.sh
   ```

   Both scripts only use `-k` (kernel-only, recoverable). Both
   confirm `1209:5bf0` is visible before doing anything. Both
   redirect output to a `/tmp/flash-*.log` file.

5. **Watch UART** (in another terminal, during or after the
   flash):
   ```sh
   bash tests/precursor/watch-uart.sh
   ```
   The script tails `~/uart-logs/precursor-uart.log` on the Pi.
   Set `FOLLOW=0` for a one-shot last-200-lines snapshot.

6. **On the device:** unlock PDDB → join Wi-Fi (shellchat:
   `wlan off` → `wlan on` → `ssid scan`; first time on a network
   also `wlan setssid <ssid>` → `wlan setpass <pass>` → `wlan save`;
   then `wlan status` until Connected; 2.4 GHz networks only — see
   the first-time setup in BUILDING.md) → open sigchat → exercise the
   feature you're
   testing.

7. **Analyze the UART log.** If reproducing a bug, diff against
   a known-good baseline (see "Capturing a baseline" below). If
   iterating, loop back to step 1.

---

## If a flash is interrupted

A kernel-only flash that stops part way leaves the kernel region half
written and everything else intact: the loader, the gateware, the EC,
the boot flags, the debug USB core and the PDDB. The erase finishes
long before the write, so only the region a `-k` flash rewrites is
damaged.

What it looks like. The flash log ends in a libusb traceback,
`usb.core.USBError: [Errno 32] Pipe error`, and the script reports
`FLASH_RC=1`. On the UART the loader then loops:

```
Betrusted/Precursor Bootloader v0.2.3
Signature check passed
Jumping to loader...
```

with no `Welcome to Xous` after it, and `lsusb` still shows
`1209:5bf0`. A loader whose signature check passes while the kernel
never starts is the signature of a half-written kernel; it is not a
loader or gateware problem, and it does not need JTAG.

The recovery is to reflash **the same image** with the same
kernel-only command. That is the whole fix, and it worked here: the
second write crossed the percentage where the first one died and ran
to `FLASH_RC=0`. Never reach for a different image, and never for `-l`
or `--soc`. If a second write fails at a similar percentage, that is a
cable or hardware problem rather than a retryable stall: stop and ask.

---

## Capturing a baseline

Before debugging a broken case, capture a "boots cleanly, sigchat
not opened" UART log. Future runs can diff against it:

```sh
bash tests/precursor/build-and-bundle.sh
EXPECT_SHA256=<sha256> bash tests/precursor/flash-via-pi.sh
# Let Precursor boot to launcher; don't open sigchat. Wait ~10s.
ssh "$PI_HOST" 'cp ~/uart-logs/precursor-uart.log ~/uart-logs/baseline.log'

# Later:
ssh "$PI_HOST" 'diff ~/uart-logs/baseline.log ~/uart-logs/precursor-uart.log'
```

---

## What you can and can't see from UART

This is a UART-based test rig, not a JTAG/GDB debugger. Plan
your test design around what UART can show.

**You CAN:**

- Reproduce a bug, capture UART, analyze it
- Identify panic locations from `panicked at file:line` lines
- Identify watchdog resets (loader banner appearing without a
  preceding panic)
- Trace protocol state from `log::info!` calls in sigchat
- Compare across runs (baseline vs broken)

**You CANNOT:**

- Set breakpoints or step through code (that's JTAG/GDB —
  separate session, separate authorization)
- Modify the running kernel (UART is read-only)
- Test changes without rebuilding and reflashing
- See output from before the kernel started running (loader
  output yes; pre-loader FPGA gateware no)
- See WF200 SPI traffic or smoltcp internal queues without
  explicit instrumentation in the source

---

## Gotchas

- **UART output stops if Precursor sleeps/suspends.** Disable
  auto-suspend in shellchat before long test sessions:
  `susres autosuspend off`.

- **The serial mux is exclusive:** `gdbserver` in shellchat
  routes logs to the debug header, but it's the same UART GDB
  would use. You can't have GDB and live logging at the same
  time.

- **WF200 errors don't auto-log.** They surface as smoltcp /
  `std::io` errors in sigchat only if the code path explicitly
  logs them. If a Wi-Fi-related test isn't surfacing what you
  expect, add `log::info!` calls and re-flash.

- **Pi heat:** the Pi 4B under sustained load can throttle on
  long sessions — `ssh "$PI_HOST" 'vcgencmd measure_temp'` to
  check.

- **iSerial can be empty in loader mode.** The
  `lsusb -v | grep iSerial` trick in BUILDING.md ("Build the rv32
  binary and bundle the image") returns nothing on some PVT2
  units. `python3 tests/precursor/read_gitrev.py` (run on the host
  that has the USB connection) reads the active gateware version
  over USB without touching flash — use it to pick the
  `GIT_DESCRIBE`/`GIT_REV` pins.

- **Fresh devices can self-update gateware on first boot.** If the
  device's root keys are uninitialized AND a valid newer gateware
  image is staged (e.g. by `precursorupdater`), the status service
  applies the SoC update automatically on boot
  (`try_nokey_soc_update`) — a gateware write triggered by merely
  booting the kernel you just flashed. Probe the staging area
  before flashing a factory-fresh device if that would surprise
  you.

- **`--bounce` is currently a no-op flag** in `usb_update.py`: the
  parser accepts it but nothing reads it — the device resets after
  every completed invocation regardless. Keep passing it (all
  recipes here do) in case the tool later gates the reset on it.

- **UART capture logs contain binary junk** (stray NULs/garbage
  bytes from the reset transient), so plain `grep` may decide the
  log is a binary file and print nothing (or just "binary file
  matches"). Use `grep -a` when filtering captured UART logs.

- **A long PDDB delete looks exactly like a hang.** `delete_dict`
  overwrites every freed page and rewrites page-table entries through
  the `mbbb` shuffle; the per-key work logs at `trace`/`debug`, so
  after the handful of `erasing dk page` lines the UART goes silent
  for the rest of the operation. Budget ~25 flash sector ops per
  17 KiB record (~100 ms each on PVT2) before calling it dead, and
  never power-cycle a device mid-wipe.

- **Read the flash timing off the progress bar, not off the poll
  labels.** `flash-via-pi.sh` prints an `[Ns]` label per poll, and it
  used to count `POLL_INTERVAL` per loop rather than reading the clock,
  so it read `[ 150s] FLASH_RC=0` for a flash that took 25 minutes. It
  is real wall clock now, but a single ssh poll can still block for
  many minutes, so a 25-minute flash may print only a handful of lines.
  The authoritative timing is `usb_update.py`'s own `Elapsed Time` in
  the progress lines.

- **Stale screen session:** if a script crashes and leaves a
  broken `uart` screen session, kill it manually:
  ```sh
  ssh "$PI_HOST" 'screen -S uart -X quit'
  ```
  Then re-run the screen-session command from "One-time Pi rig
  setup" above.

---

## Environment variables

| Var | Default | Purpose |
|---|---|---|
| `PI_HOST` | (required for `flash-via-pi.sh` / `watch-uart.sh`) | `user@host` for SSH/SCP |
| `EXPECT_SHA256` | (required for `flash-via-pi.sh`) | sha256 of the image to flash; the local file and the Pi's copy must both match |
| `PI_FLASH_DIR` | `~/xous-flash` | Pi-side directory for `xous.img` + `usb_update.py` |
| `PI_UART_LOG` | `~/uart-logs/precursor-uart.log` | Pi-side path of the UART log |
| `XOUS_CORE_DIR` | `../xous-core` | Path to your xous-core checkout |
| `XOUS_TARGET` | `riscv32imac-unknown-xous-elf` | cargo target dir the bundled `xous.img` lands in |
| `XOUS_EXTRA_LOCALES` | `locales/` of this repo | `build-and-bundle.sh`: translation directories |
| `BUILD_LOG` | `/tmp/xous-build-$(date +%s).log` | Build stdout/stderr |
| `FLASH_LOG` | `/tmp/flash-$(date +%s).log` | Flash stdout/stderr (Pi-side for `flash-via-pi.sh`) |
| `FOLLOW` | `1` | `watch-uart.sh`: 1 = `tail -F`, 0 = last 200 lines |

(`precursor-c809403e` is the legacy `XOUS_TARGET` name from when
xous-core used JSON target specs. Cargo writes the image under the
`riscv32imac-unknown-xous-elf` triple; all scripts in this folder
default to that. Update any wrapper scripts still exporting the
old name.)

Override at the call site:

```sh
PI_HOST=pi@<pi-address> EXPECT_SHA256=<sha256> bash tests/precursor/flash-via-pi.sh
```
