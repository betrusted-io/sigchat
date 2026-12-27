# Testing sigchat on a Precursor

The scripts here build an image, flash it to a Precursor and test
sigchat on it. This is the slowest way to test, about 30 minutes for each
image, and the only one that includes the device's processor, Wi-Fi chip,
network code and full storage. [tests/README.md](../README.md) describes
the faster ways.

Before you flash anything, read
[Before you flash](../../BUILDING.md#before-you-flash) and
[Flashing](../../BUILDING.md#flashing) in BUILDING.md. If you change the
scripts, read [Brick prevention](#brick-prevention) too.

## The rig

A Raspberry Pi carries the Precursor's debug board and has the Precursor
on one of its USB ports. It flashes the device over USB, records what the
device writes to its serial port, and can type on it through the same
port. Your computer builds the image and drives the Pi over SSH. The one
rig used so far has a Precursor PVT2 and a Raspberry Pi 4B.

Without a Pi you can build and flash, but there is no serial log, and the
device test does not work.

## Setting it up

[BUILDING.md](../../BUILDING.md) goes through it once: the
[two repositories](../../BUILDING.md#clone-the-two-repositories), the
[image](../../BUILDING.md#build-the-device-image), what to check
[before you flash](../../BUILDING.md#before-you-flash), and the
[Raspberry Pi](../../BUILDING.md#through-a-raspberry-pi).

Two things matter more for the device test than for flashing by hand:

- The recording must run with `-ixon` and `-ixoff`, as in BUILDING.md.
  Otherwise one key code can stop the serial line. The test refuses to
  start without them.
- `screen` normally writes its log every 10 seconds, so a script could
  act on an old state. The test tells it to write every second. Do the
  same before you call the smaller scripts by hand:

  ```sh
  ssh "$PI_HOST" 'screen -S uart -X logfile flush 1'
  ```

The recording ends when the Pi restarts. Start it again the same way.

## The scripts

| Script | What it does |
|---|---|
| `build-and-bundle.sh` | builds sigchat and the image, and prints its sha256 |
| `preflight.sh` | looks at the rig and changes nothing |
| `flash-via-pi.sh` | copies the image to the Pi and flashes it from there |
| `flash-direct.sh` | flashes over a USB cable from this computer |
| `image-check.sh` | the checks of hash and size that both flash scripts run first |
| `watch-uart.sh` | shows the serial log, masked with `mask.sh` |
| `device-test.sh` | the whole device test, described below |

`device-test.sh` uses these, which can also be called alone:

| Script | What it does |
|---|---|
| `serial.sh` | reads the serial log: waits for a line, looks for the lines in `stop-patterns.txt` |
| `keys.sh` | sends one key or a short text and waits until the device has logged it |
| `inject.sh` | sends bytes to the device, only while its storage is unlocked |
| `unlock.sh`, `inject-pin.sh` | wait for the password prompt and type the PIN once |
| `messages.sh`, `peer.py` | send and receive messages, with signal-cli as the other side |
| `mask.sh` | hides the PIN, phone numbers and other identifiers in text |

`marks.py` shows where the time of a message goes; its test is
`marks_test.py`. sigchat logs a line `perf/mark: <moment>` at each step
of a message it sends or receives, with the message's time stamp and a
clock in milliseconds. Only an image built with the cargo feature
`timing-marks` writes these lines. To build one for the device, and to
build sigchat with them for hosted mode:

```sh
SIGCHAT_EXTRA_FEATURES=timing-marks bash tests/precursor/build-and-bundle.sh
cargo build --locked --release -p sigchat --features pddb-real,hosted,timing-marks
```

`<line>` is a number that `serial.sh mark` printed before the messages:

```sh
bash tests/precursor/serial.sh since <line> 'perf/mark: ' | python3 tests/precursor/marks.py
```

The first mark of a send is when sigchat takes the Enter key from its
queue. The way of the key to sigchat, and any wait while sigchat is
busy, come before it. A row counts as shown when sigchat has asked for
it to be drawn, not when the drawing is done. The sessions are saved
meanwhile; if that ends first, `saved` is negative.

## The device test

It flashes an image, unlocks the device and exchanges messages with it.

You need, besides the rig:

- A Precursor whose sigchat is linked to an account, as in
  [FAQ.md](../../FAQ.md), and which knows your Wi-Fi network.
- [signal-cli](https://github.com/AsamK/signal-cli) on your computer with
  a second account, the peer. The two accounts must have written to each
  other before, and the device must have accepted the peer's message
  request.
- `tests/hosted/test_env`, made from `test_env.example`, with
  `TEST_PEER_NUMBER` and `TEST_DEVICE_NUMBER`. Git ignores this file.
- A file that holds the device's unlock PIN and nothing else, readable
  only by you. Anyone who can read it and has the device can open its
  storage, so use a test device.
- The preference for automatic backlight left on, as it is at first.
  With it off the main menu has two more entries at its top, and the
  test's keys choose the wrong one.

Then, with the hash that `build-and-bundle.sh` printed:

```sh
export PI_HOST='pi@<pi-address>' PIN_FILE='<file>'
EXPECT_SHA256='<sha256>' bash tests/precursor/device-test.sh
```

| Step | Passes when |
|---|---|
| `preflight` | the image has the hash; the rig is ready; no format request is in the serial log; the peer answers |
| `sync` | the device has written its storage to flash (`pddb sync`); skipped while it is locked |
| `flash` | `flash-via-pi.sh` ends with `FLASH_RC=0` |
| `boot` | the new image, known by its build time, starts and asks for the PIN |
| `unlock` | the storage opens after the PIN was typed once |
| `link` | sigchat has loaded the stored link and is receiving |
| `to-device` | a message from the peer appears in its conversation on the device |
| `from-device` | an answer typed on the device reaches the peer unchanged, and only once |
| `talk` | with `--talk` only: 20 messages, ten each way, arrive unchanged, in time and in order; one extra copy at the peer is allowed in all |

Each step prints one line, and the last lines name the folder with the
logs. The logs are masked, except that they can contain the address of
your Pi. Read them before you give them to anyone.

With `--no-flash` the test leaves out `sync` and `flash` and takes the
image that is running. If you give `EXPECT_SHA256` as well, it must be the
hash of `xous.img` in the flash folder on the Pi, which is the image last
put there for a flash. The `boot` step then fails unless the running image
has the build time of that one. Without `EXPECT_SHA256` the test says that
it does not know which image runs.

| Exit code | Meaning |
|---|---|
| 0 | every step passed |
| 1 | a step failed; the device can be used again |
| 2 | wrong usage |
| 5 | a stop: hands off the device until you have looked |

sigchat sends a message again, with the same timestamp, when the
connection closes during a send, so the peer can get it twice. That is
why `talk` allows one extra copy, counted over all ten messages from the
device, and notes it in the log. A second extra copy fails the test, and
so does any extra copy in `from-device` or, in `talk`, of a message to
the device.

`to-device` works once after each start of the device, because text left
in the input line could otherwise be sent. If a message step fails, look
at the screen and restart the device before you run the test again.

Run one test at a time. A second one on the same clone is refused, and so
is one that starts during a flash, but two started at the same moment
from two clones or two computers mix their keys.

The test never sends F1 or F3, never answers a question on the screen and
never ends a flash. If sigchat asks about the clock, answer on the device.

## After a stop

The test stops, and sends no more keys, when it sees one of these:

- a request to format the storage
- a wrong PIN, or no way to tell whether the PIN was taken
- a flash that failed, or whose end is not known
- a panic, or a restart that nobody asked for
- Ctrl-C, once the flash or the unlock has begun
- an image that does not start, or not the one that was flashed
- sigchat without its link, or refused by Signal's server
- a serial log that can no longer be read

It prints the reason and puts the file `~/ci/stop-device-test` on the Pi.
While that file is there, the test, `inject.sh` and `inject-pin.sh`
refuse to start.

1. Look at the device's screen and at the log
   (`FOLLOW=0 bash tests/precursor/watch-uart.sh`, with `PIN_FILE` set).
2. If the device asks to format its storage, do not confirm. "Okay" is
   selected at first, and it erases everything, the link included. Turn
   to [The way back](#the-way-back).
3. If the end of a flash is not known, run
   `ssh "$PI_HOST" 'screen -ls'`. While a session named `sigchat_flash_`
   is listed that is not a [hold](#holding-the-device), the flash is
   running: wait, and unplug nothing. The log in `~/xous-flash` on the Pi
   ends with `FLASH_RC=0` if it succeeded.
4. After a wrong PIN, correct the file and restart the device. The test
   refuses to go on in the start in which the wrong PIN was typed.
5. When the device is in order, remove the stop file:
   `ssh "$PI_HOST" 'rm ~/ci/stop-device-test'`. After a format request the
   test also needs a new serial log: end the recording, move the log away
   and start it again. After a panic, restart the device; the test
   refuses while the panic is within the last 2000 lines.

## The way back

Keep every image that worked, with its hash. To return to one, copy it
over
`xous-core/target/riscv32imac-unknown-xous-elf/release/xous.img` and run

```sh
EXPECT_SHA256='<its sha256>' bash tests/precursor/flash-via-pi.sh
```

This script does not look at the serial log or the stop file, so it works
after a stop. The flash writes only the image and presses no key, so by
the source it is safe while the device shows the format question. That
has not been tried. An older image helps only as long as the storage has
not been formatted or changed to a newer form.
[Going back](../../BUILDING.md#going-back) in BUILDING.md has more, also
on the stock system.

## Brick prevention

[Flashing](../../BUILDING.md#flashing) in BUILDING.md has the rules for
everyone who flashes. These are for people who change the scripts. The
mistakes they prevent can need a JTAG adapter and an open device to
repair.

- The only flash command is `usb_update.py -k xous.img --bounce`. `-k`
  writes the image and nothing else, and can be repeated over USB if it
  goes wrong. The tool restarts the device at the end; `--bounce` asks
  for that by name.
- Add no other option. `--soc` writes the gateware and `-l` the loader; if
  either is cut short or wrong, USB may no longer be enough.
  `--erase-pddb` and `--factory-new` erase the owner's data.
- No script ends a `sigchat_flash_` session, on a time limit or
  otherwise.
- Keep the checks of hash and size, which both flash scripts take from
  `image-check.sh`. The images of the Renode tests lie at the same path as
  the device image, and one of them has a smaller storage area. An image
  must stay at least 4 KiB under 20 MiB (`KERNEL_MAX` there): one over that
  limit would run into the page before the storage, which Xous uses for
  backups, and a larger one into the storage.
- Do not turn the device off while it deletes data. That can take minutes
  without a line in the log.

If the device does not come back, stop and ask before you try JTAG.

## Holding the device

To keep others, and the scripts, from flashing or typing while you work on
the device, hold it:

```sh
ssh "$PI_HOST" 'screen -dmS sigchat_flash_hold sleep 100000'
```

Any session on the Pi whose name begins with `sigchat_flash_` counts,
and a running flash has such a name too. To release your hold:

```sh
ssh "$PI_HOST" 'screen -S sigchat_flash_hold -X quit'
```

`flash-via-pi.sh` refuses while a hold is there, lists the sessions and
prints the command that ends one. Use it only for a session that you know
is not a flash.

## If a flash is interrupted

An image flash that stops part way leaves the image half written and the
loader, the gateware, the EC firmware and the storage as they were. The
flash log ends in an error such as `usb.core.USBError: [Errno 32] Pipe
error` and `FLASH_RC=1`. On the serial line these lines then come again
and again:

```
Betrusted/Precursor Bootloader v<version>
Signature check passed
Jumping to loader...
```

`Welcome to Xous` never follows, and `lsusb` still shows `1209:5bf0`. The
version in the first line is not that of the loader that BUILDING.md
speaks of: these lines come from a program that runs before it.

Flash the same image again with the same script. That repaired it the one
time it happened here. If the second flash stops at a similar point,
suspect the cable or the hardware, and ask.

## Getting the debug USB device back

Flashing needs the USB id `1209:5bf0`, which a running Precursor normally
has, locked or not. It changes to `1209:3613` when the device acts as a
USB keyboard, for example after `usb hid` in Shellchat. To change it back,
run `pddb sync` and then `usb debug` in Shellchat. The device warns that
its secrets are readable over USB in this mode; it is the mode a flash
needs.

A Precursor that was shut down starts when a charging cable is plugged
in. For one that hangs, Xous's own dialogs say to push a paperclip into
the reset hole in the lower right-hand edge. Neither was needed here.

## Reading the serial log

- The log shows panics with file and line, restarts, and what sigchat
  logs. Wi-Fi faults show only where the code logs them.
- It contains stray binary bytes. Use `grep -a`.
- It also contains every key typed over the serial line, so the PIN is in
  it. Never publish it. `mask.sh` hides what it knows, with `PIN_FILE`
  set; read the result.
- Output ends when the device sleeps. Before a long test, look at the
  auto-sleep duration in the device's preferences; 0 switches it off.
- `console app` and `console kernel` in Shellchat give the same port to
  something else, and the log ends. `console log` brings it back.

## Environment variables

| Variable | Default | Used by |
|---|---|---|
| `PI_HOST` | none | all scripts that use the Pi |
| `EXPECT_SHA256` | none | `flash-via-pi.sh`, `flash-direct.sh`, `device-test.sh` |
| `PIN_FILE` | none | `device-test.sh` and its helpers, `watch-uart.sh`; `/dev/null` tells `watch-uart.sh` that no PIN was typed over the serial line |
| `TEST_ENV` | `tests/hosted/test_env` | `peer.py` |
| `PI_FLASH_DIR` | `~/xous-flash` | folder on the Pi for the image and `usb_update.py` |
| `PI_UART_LOG` | `~/uart-logs/precursor-uart.log` | the serial log on the Pi |
| `PI_CI_DIR` | `~/ci` | folder on the Pi for stop files |
| `UART_WINDOW` | 2000 | `preflight.sh`: how many of the last serial lines it searches for panics |
| `XOUS_CORE_DIR` | `../xous-core` | the xous-core clone |
| `XOUS_TARGET` | `riscv32imac-unknown-xous-elf` | the folder in `target/` that holds the image |
| `XOUS_EXTRA_LOCALES` | `locales/` | `build-and-bundle.sh` |
| `GIT_DESCRIBE`, `GIT_REV` | another device's version, with a warning | `build-and-bundle.sh`; see [Build the device image](../../BUILDING.md#build-the-device-image) |
| `SIGCHAT_EXTRA_FEATURES` | none | `build-and-bundle.sh`: more cargo features for sigchat, separated by commas |
| `BUILD_LOG` | a file in `/tmp` | `build-and-bundle.sh` |
| `FLASH_LOG` | a file in `/tmp`; for `flash-via-pi.sh` one on the Pi, in `PI_FLASH_DIR` | the flash scripts |
| `FLASH_TIMEOUT`, `POLL_INTERVAL` | 2700, 30 | `flash-via-pi.sh`: seconds until it stops watching, while the flash goes on, and between two looks |
| `FOLLOW` | `1` | `watch-uart.sh`; 0 shows the last 200 lines and ends |

The time limits of the device test are listed in
[tests/AGENTS.md](../AGENTS.md).
