# Building and installing sigchat

sigchat runs on Xous, the Precursor's operating system, and is built
into one image with it. This page goes from an empty Linux machine to
sigchat on a Precursor. You can stop half way:
[hosted mode](#hosted-mode) runs Xous and sigchat in a window on your
computer and needs no device. Read the [README](README.md) first for
what sigchat can do and how far to trust it.

The steps up to "Build the device image" were followed in an empty home
directory on Arch Linux, and the image they gave ran on a Precursor of
the hardware revision PVT2, flashed through a Raspberry Pi. Not tried so
far: the Debian package list, a flash directly over USB, linking on a
Precursor with this version (the test device kept an earlier link;
linking was tested in hosted mode), setting up Wi-Fi from the keyboard,
and the return to the stock system.

If you only want sigchat on your Precursor, read these sections in order:
[What you need](#what-you-need),
[Clone the two repositories](#clone-the-two-repositories),
[Pin the Rust toolchain](#pin-the-rust-toolchain),
[Create the app list](#create-the-app-list), and then everything from
[Build the device image](#build-the-device-image) to
[First boot](#first-boot). Skip the unit tests, hosted mode and Renode:
the script for the device image builds its own sigchat and uses nothing
from them. Read [Going back](#going-back) before you flash.

If you have no Precursor and want to try sigchat on your computer, read
these sections in order: [What you need](#what-you-need) (the first item
and the packages),
[Clone the two repositories](#clone-the-two-repositories),
[Pin the Rust toolchain](#pin-the-rust-toolchain),
[Create the app list](#create-the-app-list),
[Build and unit tests](#build-and-unit-tests) and
[Hosted mode](#hosted-mode), and stop there. Nothing in them touches a
device.

## Words on this page

- Loader: the program that starts the Xous kernel.
- Gateware: the configuration of the Precursor's main chip, an FPGA. It
  makes the processor that Xous runs on.
- EC: the embedded controller, a second processor in the Precursor. Wi-Fi
  goes through it.
- PDDB: the Precursor's encrypted storage. A basis is a part of it with
  a key of its own; the system basis is the one your unlock PIN opens.
- JTAG: a way to write to the chips directly, with an adapter wired to
  the opened device. It is the last resort when USB no longer helps.
- PVT2: the hardware revision of the one Precursor used in the tests.

## What you need

- A Linux computer with about 30 GB of free disk, of which everything on
  this page except Renode took 17 GB, and for hosted mode an X11 display.
  XWayland will do.
- For the device: a Precursor, a phone with Signal on it, a 2.4 GHz
  Wi-Fi network, and a Raspberry Pi with the Precursor debug board or
  only a USB data cable. [Flashing](#flashing) compares the two.

Packages, to install with `sudo pacman -S --needed` or `sudo apt install`:

- Arch: `base-devel git rustup pkgconf protobuf python libx11 libxcursor
  libxkbcommon xdotool xorg-xset curl openssh usbutils`. Do not install
  the `rust` package next to rustup.
- Debian and Ubuntu: `build-essential git pkg-config protobuf-compiler
  python3 python3-dev python3-venv libx11-6 libxcursor1
  libxkbcommon-dev xdotool x11-xserver-utils curl openssh-client
  usbutils`, and rustup from [rustup.rs](https://rustup.rs).

`protobuf` provides `protoc`, without which the Signal libraries do not
build. `xdotool` and `xset` are only for the scripts in `tests/hosted`.

## Clone the two repositories

```sh
mkdir -p ~/code && cd ~/code
git clone https://github.com/betrusted-io/sigchat.git
git clone https://github.com/tunnell/xous-core.git
git -C xous-core checkout sigchat-v1.0
```

The second is a fork of xous-core, at the tag that this version of
sigchat is built and tested against; the original will not do, and
[docs/FORKS.md](docs/FORKS.md) says why. sigchat finds it by a relative
path, so the two clones must lie side by side. The other changed
libraries are fetched by cargo.

Your home folder must have a short path; one like `/home/name` is fine.
cargo keeps the sources of the libraries there, in `~/.cargo`, and the
log service of Xous stops for good at a message from a source file whose
path is longer than 128 bytes. With a home folder of 58 characters hosted
mode started; with 59 it hung at its start, and an image built there
restarted again and again in Renode. Stay well below that, because other
libraries have longer paths and may log later. If you cannot, set
`CARGO_HOME` to a folder with a short path in every shell you build in;
that cured the hang. The folder of the clones seems to matter less:
hosted mode started from clones in a folder of 80 characters. Renode and
the device image were not tried from there, so keep both paths short.

## Pin the Rust toolchain

```sh
rustup toolchain install 1.98.1 --profile minimal --component clippy
rustup override set 1.98.1 --path ~/code/sigchat
rustup override set 1.98.1 --path ~/code/xous-core
cd ~/code/xous-core
cargo xtask install-toolkit --force --no-verify
cat "$(rustc --print sysroot)/lib/rustlib/riscv32imac-unknown-xous-elf/RUST_VERSION"
```

The last line must print 1.98.1. Use that version exactly: the
Precursor's target, `riscv32imac-unknown-xous-elf`, is not part of
rustup. Its standard library, here called the Xous library, comes from
[betrusted-io/rust](https://github.com/betrusted-io/rust/releases), and
each release of it fits one compiler version. Hosted mode needs it too.

- The overrides are needed because `rust-toolchain.toml` asks for the
  current stable version. A variable `RUSTUP_TOOLCHAIN` in your shell
  wins over them.
- `--no-verify` skips a comparison of some of xous-core's own crates
  with their copies on crates.io. It has nothing to do with the library.
- These messages do no harm: "Outdated toolchain installed." from the
  installer on a new machine, and in the builds on this page "unused
  manifest key `lints.cargo`", a list of warnings that name `i18n.json`
  files, and "Local package does not match the published source" for
  `utralib`.
- If a build fails and you ask for help, say which release of the
  library was installed. The installer prints the address it downloads
  from.

## Create the app list

xous-core generates a list of the apps in an image, and sigchat does not
compile without it. The first time, write it by hand:

```sh
cat > ~/code/xous-core/services/gam/src/apps.rs <<'END'
pub const APP_NAME_SIGCHAT: &'static str = "signal";
pub const APP_MENU_0_SIGCHAT: &'static str = "signal Submenu 0";

pub const EXPECTED_APP_CONTEXTS: &[&'static str] = &[
    APP_NAME_SIGCHAT,
    APP_MENU_0_SIGCHAT,
];
END
```

Every later step that builds an image writes the file again, with the
same content. If you build an image without sigchat in this clone, the
list changes and sigchat stops compiling; write it again.

## Build and unit tests

The first of the two `cargo` commands runs the unit tests. Leave it out
if you only want to run sigchat.

```sh
cd ~/code/sigchat
cargo test --locked --workspace --features hosted
cargo build --locked --release -p sigchat --features pddb-real,hosted
```

The first build downloads a few hundred crates. The second command alone
takes a little over a minute on a 24-core computer; expect several
minutes on a laptop. It makes the program, `target/release/sigchat`. The
unit tests need no device, account or display;
[tests/README.md](tests/README.md) describes the other tests.

If you change the code, run clippy too. CI does, and any warning fails it:

```sh
cargo clippy --locked --workspace --all-targets --features hosted -- -D warnings
```

## Hosted mode

In hosted mode Xous and sigchat run as ordinary Linux programs:

```sh
export XOUS_EXTRA_LOCALES=$HOME/code/sigchat/locales
cd ~/code/xous-core
WAYLAND_DISPLAY= cargo xtask run sigchat:$HOME/code/sigchat/target/release/sigchat
```

The first start also compiles Xous, which took a minute and a half on a
24-core computer with the crates already downloaded. Then a window named
"Precursor" opens and shows Shellchat, the system's command line. The
Home key or the backquote key stands for the Precursor's centre key and
opens the main menu, the arrow keys move and Enter selects; F1 to F4
stand for the Precursor's four function keys, just below its screen.
Choose "Switch to App...", then "sigchat". Hosted mode does not ask for
an unlock PIN, and its warnings about time offsets and about the version
of the EC are normal. Ctrl-C in the terminal ends it. The terminal shows
the log, and in hosted mode the log holds every key you type and, when
you link, the link address, the text inside the QR code. Do not post it.

`XOUS_EXTRA_LOCALES` tells xous-core where sigchat's screen texts are.
You need it whenever you run `cargo xtask` yourself; the scripts under
`tests/renode` and `tests/precursor` set it. The start works without it,
but the next build of sigchat then fails with "Missing translation". The
empty `WAYLAND_DISPLAY` makes the window an X11 window, which the scripts
in `tests/hosted` need.

### Looking around without an account

You need no Signal account and no phone for this. Open sigchat as above.

1. The first screen shows "(not linked)". Enter leads to the
   conversation list, which says "No conversations yet."
2. F4 shows the help: several dialogs, one after the other, and any key
   closes each. The code in the last one opens the FAQ on the web. It is
   not the code for linking.
3. F1 shows the menu "Account and settings". To leave it without
   changing anything, move down to "Okay" and press Enter. That opens
   "Profile info", which says "(not loaded)".
4. Ctrl-C in the terminal stops everything. The Escape key closes the
   window at once, so do not use it to leave a dialog. The rest of Xous
   then still runs in the terminal, until you press Ctrl-C there.

### Linking in hosted mode

Linking works as on the device, uses your real account and needs the
computer's network; see [FAQ.md](FAQ.md#first-use). The account's keys
are then in
`xous-core/tools/pddb-images/hosted.bin`, unprotected. To start again
with an empty store, stop the program, delete that file, and remove the
linked device on your phone.

## Renode

Renode emulates the Precursor's processor and runs the same kind of
image as the device. The two tests here start the system and do not use
the network. They give a log and a pass or fail, and never show sigchat's
screen; to see sigchat, use [hosted mode](#hosted-mode). Nothing later on
this page depends on them.

Use this exact build of Renode, because others can behave differently:

```sh
mkdir -p ~/tools/renode_portable && cd ~/tools
curl -fL -o renode.tar.gz https://dl.antmicro.com/projects/renode/builds/renode-1.16.1+20260417git9d55b4e69.linux-portable-dotnet.tar.gz
tar -xzf renode.tar.gz --strip-components=1 -C renode_portable
python3 -m venv ~/.venvs/renode
~/.venvs/renode/bin/pip install -r renode_portable/tests/requirements.txt
```

Then:

```sh
export PATH=$HOME/.venvs/renode/bin:$HOME/tools/renode_portable:$PATH
cd ~/code/sigchat
bash tests/renode/run-renode-tests.sh --all
```

The script builds sigchat and two images, starts each, and then builds
the first image again. The first test ends when Xous asks for the unlock
PIN; the second also formats the emulated storage and unlocks it.
[tests/README.md](tests/README.md#renode) says more, and where the logs are.

These images are for the emulator only. The script writes them to the
same place as the image for the device, and one of them has a storage
area that does not fit a device's storage. So after a Renode run, always
build the device image again before you flash.

## Build the device image

The image carries a version string. The builds that ran on a device used
the version of that device's gateware; what another string does has not
been tested. To see yours, run `ver soc` in Shellchat on the Precursor.
Shellchat is the system's command line. The device shows it after a
start; from another app, press the centre key and choose "Switch to
App...", then "Shellchat".

The image also carries the time of its build, and the clock check accepts
no time before it. If your shell sets `SOURCE_DATE_EPOCH`, that is taken
as the time of the build, so unset it.

On the PC, with your own version in place of the two placeholders:

```sh
cd ~/code/sigchat
export GIT_DESCRIBE='<version>' GIT_REV='<revision>'
bash tests/precursor/build-and-bundle.sh
```

`<revision>` is the part of the version after the `g`. For a device that
shows `v0.9.14-0-gd6be7b4c`, the two are `v0.9.14-0-gd6be7b4c` and
`d6be7b4c`. If you leave both variables out, the script warns you and
uses the version of another device. The build cannot check that the
version is your device's.

The script prints the path, the size and the sha256 of the image,
`xous.img`, which should have about 12 MB. Note the sha256; the flash
script asks for it. Two builds of the same source have different hashes,
because the image contains the time of the build and a signature. Keep a
copy of every image that works, with its hash: you cannot read the
present one back from the device with these scripts.

### What the image contains and replaces

It contains the Xous kernel, the system's services (storage, network,
display, keyboard, USB and others), Shellchat and sigchat. It has no
other apps, so the vault, the Precursor's password manager, is missing
while it is installed.

Flashing it replaces the kernel, all services and all apps. It does not
write to the loader that starts the kernel, the gateware, the EC
firmware, or the PDDB, which holds your data.

## Before you flash

Two warnings first:

- **Set the root password before you flash**, as the first step below
  says. By the source, a device without one may install a waiting gateware
  update by itself when it first starts the new image, and that must not
  be interrupted.
- **Do not confirm a request to format the storage** after the restart
  if the device was set up before. That erases everything;
  [First boot](#first-boot) says what to do instead.

Then:

- Set up the device's passwords under the stock system, Xous as its own
  project releases it, if you have not done so. Its main menu has "Setup
  passwords...", which asks for the root password, the one that
  authorises system updates. The other password is the unlock PIN, which
  you choose when Xous then formats the storage and enter at every
  start.
- [Back up the device](https://github.com/betrusted-io/betrusted-wiki/wiki/Backups).
  By the source, the main menu offers this only once the root password is
  set.
- Check the versions. Nobody has established the oldest ones that work.
  The one device used so far had gateware v0.9.14 and EC firmware
  v0.9.15-1. By the source, Wi-Fi needs EC firmware v0.9.6 or later
  (`ver ec` in Shellchat), and the loader must be from January 2024 or
  later. The loader shows its version on the screen at start; the one in
  this source calls itself v0.9.6.
- Connect the Precursor to USB power with a data cable, not one that
  carries only power, and leave it there. `lsusb`, on the computer or Pi
  that it is plugged into, must show `1209:5bf0`. If it shows
  `1209:3613`, run `pddb sync` and then `usb debug` in Shellchat.
  The device answers "USB connected to Debug core, secrets readable!":
  in this mode whoever holds the USB cable can read the device's memory,
  and it is the mode a flash needs.

"By the source" means read in the source and not seen on a device.

## Flashing

There are two ways. Both write only the image, and in both the device
stands still, with a frozen screen, for the 18 minutes or so it takes.

Some mistakes here can only be repaired with a JTAG adapter and an open
device, so:

- Flash only with the two scripts below, and add no option to their
  flashing command. They write the image and nothing else. Other options
  of the same tool write the gateware or the loader, or erase your data.
- Flash only the image that `build-and-bundle.sh` made last, and give
  the script its hash. Both scripts refuse a file with another hash.
- If the device is running and its storage is unlocked, run `pddb sync`
  in Shellchat right before you start the script. The flash halts the
  device, and what it has not saved by then is lost. The scripts print a
  reminder but do not wait for you.
- Keep the Precursor on USB power, and do not unplug or restart it, or
  the Pi, until the script has ended. Do not interrupt a flash.

- Through a Raspberry Pi. This is the complete way, and its script did
  every flash so far. It checks the image before and after copying, a
  lost connection does not stop the flash, and the Pi records the
  Precursor's serial output.
- Directly over USB. No run of this script is on record, and there is
  no serial output to look at when something goes wrong.

### Through a Raspberry Pi

The Pi needs the debug board, the Precursor on one of its USB ports,
`screen`, and an SSH key of yours. The one used so far ran Raspberry Pi
OS 11.

The debug board sits on the Pi's 40-pin header and connects to the
Precursor's debug connector, which is inside the case. The README of
[betrusted-scripts](https://github.com/betrusted-io/betrusted-scripts)
and the wiki page linked under [Going back](#going-back) show how to
open the case and fit the cable; this page does not. Switch the Pi's
serial port on with `raspi-config`: the serial login shell off, the
serial hardware on. Install `screen` on the Pi.

Set it up once. On the PC, acting on the Raspberry Pi:

```sh
export PI_HOST='pi@<pi-address>'
ssh "$PI_HOST" 'mkdir -p ~/xous-flash ~/uart-logs && chmod 700 ~/uart-logs'
scp ~/code/xous-core/tools/usb_update.py "$PI_HOST":xous-flash/
ssh "$PI_HOST" 'python3 -m pip install pyusb progressbar2 pycryptodome'
ssh "$PI_HOST" 'python3 -c "import usb.core, progressbar.bar, Crypto.Cipher"'
ssh "$PI_HOST" 'screen -dmS uart -L -Logfile ~/uart-logs/precursor-uart.log /dev/ttyAMA0 115200,cs8,-ixon,-ixoff'
```

The packages must be there for the plain `python3` of the Pi, not in a
virtual environment; the command with `import usb.core` tests that, and
must print nothing. Raspberry Pi OS 12 and later refuse this
`pip install`. There `python3 -m pip install --break-system-packages
pyusb progressbar2 pycryptodome` should do; it has not been tried. The
`screen` command starts the recording and has to be repeated when the Pi
restarts. If the log stays empty, the serial port may have another name,
such as `/dev/ttyS0`. The log holds what is typed over the serial line,
an unlock PIN included if you ever type one that way, which is why its
folder is closed to other users of the Pi.

Then flash, with the hash that the build printed. On the PC, acting on the
Raspberry Pi:

```sh
cd ~/code/sigchat
EXPECT_SHA256='<sha256>' bash tests/precursor/flash-via-pi.sh
```

It ends with "Flash complete (FLASH_RC=0)". Meanwhile, or afterwards,
`PIN_FILE=/dev/null bash tests/precursor/watch-uart.sh` shows the serial
output. If an unlock PIN was ever typed over the serial line, name a file
that holds it instead of `/dev/null`, and the script hides the PIN. Read
the output before you give it to anyone.

### Directly over USB

First allow your user to talk to the device. On the PC; writing the file
needs root, hence `sudo`:

```sh
echo 'SUBSYSTEM=="usb", ATTR{idVendor}=="1209", ATTR{idProduct}=="5bf0", TAG+="uaccess"' | sudo tee /etc/udev/rules.d/70-precursor.rules
sudo udevadm control --reload
```

Unplug the device and plug it in again. If the script's log says later
that access was denied, this rule is not in effect.

Then flash, with the hash that the build printed. On the PC:

```sh
python3 -m venv ~/.venvs/precursor
. ~/.venvs/precursor/bin/activate
pip install pyusb progressbar2 pycryptodome
cd ~/code/sigchat
EXPECT_SHA256='<sha256>' bash tests/precursor/flash-direct.sh
```

The script names its log file in `/tmp` and then shows nothing new for
about 18 minutes. Leave the terminal open and keep the computer from
going to sleep: a closed terminal or a sleeping computer can cut the
flash short. To follow the log, in a second terminal on the PC, with the
name that the script printed:

```sh
tail -f /tmp/flash-<number>.log
```

What the log shows during a flash has not been tried. A log that stands
still does not mean that the flash has stopped.

The flash succeeded only if the script ends with "Flash complete". A line
of the script that begins with ERROR means that nothing was flashed.

### If the flash fails

Without a serial line, the script's last line and its log tell you how it
went. After "Flash FAILED", look in the log. If it holds an error but no
line "Programming kernel image", nothing was written: cure the error and
start again. Otherwise take it that the flash broke off.

These scripts write only the image. A flash of it that stopped half way
leaves a device that does not start, but the loader still works, so flash
the same image again in the same way. This has happened once, through the
Pi, and the second flash repaired it.
[tests/precursor/README.md](tests/precursor/README.md#if-a-flash-is-interrupted)
has the details. If the second flash fails too, or the device does not
come back, stop and ask in an
[issue](https://github.com/betrusted-io/sigchat/issues) before you try
JTAG.

The loader and the gateware are different. The updater for the stock
system writes them too, and if that write is interrupted, repairing the
device can need a JTAG adapter.

## First boot

The device restarts by itself after the flash.

1. The loader checks the image's signature. By the source it shows
   "DEVELOPER KEY DETECTED", because your image is signed with the
   public developer key of xous-core and not with a key of your own.
2. Enter your unlock PIN, the one you used before. After three wrong
   ones the device restarts, or goes to sleep if it is not on USB power.
3. To make sure that the new image is running, enter `ver xous` in
   Shellchat. It shows the version string and the time of the build. On
   the serial line, look for `Built on`.

If a device that was set up before says "The PDDB needs to be
cryptographically formatted", stop. It means that the new system cannot
read your storage. "Okay" is selected at first, and it erases
everything. Do not confirm it, and leave the device on power. Go
[back](#going-back): to an earlier image of yours if you have one,
otherwise to the stock system. This has not happened in the flashes so
far.

### Wi-Fi

If the network was saved before, the device joins it by itself.
Otherwise, on the Precursor in Shellchat:

```text
wlan off
wlan on
ssid scan
wlan setssid <name>
wlan setpass <password>
wlan save
wlan status
```

Repeat the last one until it says that you are connected, then try
`net ping` with the address of your router, which `wlan status` shows
as `gtwy`. The Precursor sees only 2.4 GHz networks. The main menu has
"WiFi settings" under Preferences as well; that way has not been tried
here.

### Start sigchat and link it

Press the centre key for the main menu, choose "Switch to App...", then
"sigchat". [First use](FAQ.md#first-use) in FAQ.md goes on from here:
the question about the clock that may come up, linking to your account,
and the first message.

## Going back

To an image you built earlier: copy it over `xous.img` under
`xous-core/target/riscv32imac-unknown-xous-elf/release/` and flash it
like a new one. This has been done with earlier, unreleased builds, and
the account was still linked. It has not been tried on a device from
this version, whose kernel is newer; in the Renode emulator such an
earlier image still opened the storage and found the link.

To the stock system: follow
[Updating your device](https://github.com/betrusted-io/betrusted-wiki/wiki/Updating-Your-Device)
in the Precursor wiki. That updater writes the loader, the gateware and
the EC firmware as well as the kernel, so do not interrupt it. This has
not been tried from a sigchat build. sigchat's data stays in the PDDB,
so use "Wipe and quit" in sigchat first if you want it gone, and remove
the linked device on your phone.

## Troubleshooting

| What you see | What to do |
|---|---|
| `failed to read '.../xous-core/.../Cargo.toml'` | The two clones are not side by side. |
| `pathspec 'sigchat-v1.0' did not match` | Your xous-core is older than the tag or a clone of the original. Run `git -C ~/code/xous-core fetch https://github.com/tunnell/xous-core.git tag sigchat-v1.0`. |
| `file not found for module 'apps'`, or `cannot find value APP_NAME_SIGCHAT` | Write the [app list](#create-the-app-list) again. |
| `Version upgrade`, `Toolchain ... not found`, or `Outdated toolchain installed` anywhere but in the first run of the installer | The compiler and the Xous library do not match. Repeat [Pin the Rust toolchain](#pin-the-rust-toolchain). |
| `can't find crate for 'core'` or `'std'`, for the target `riscv32imac-unknown-xous-elf` | The Xous library is not installed for this compiler. Repeat [Pin the Rust toolchain](#pin-the-rust-toolchain). |
| `Missing translation` | Set `XOUS_EXTRA_LOCALES` as under [Hosted mode](#hosted-mode), run `touch ~/code/xous-core/locales/build.rs` and build again. |
| Hosted mode hangs at the start and the log stops, or an image restarts again and again in Renode | The path of your home folder may be [too long](#clone-the-two-repositories). |
| Hosted mode, after hours: `ThreadNotAvailable`, then "no connection to Signal, still trying" | The emulator has run out of threads. Start it again. |
| Renode stops with an error about ICU | `export DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1` |
| `lsusb` does not show the Precursor at all | It is off, or the cable carries only power. A Precursor that was shut down starts when a charging cable is plugged in. For one that hangs, Xous's own dialogs say to push a paperclip into the reset hole in the lower right-hand edge. Neither was needed here. |
| `status code 403` from `api.github.com` while the Xous library is installed | GitHub limits requests that come without a login. Wait an hour, or set `GITHUB_TOKEN` to a token of yours, and repeat the command. |
| `memory allocation of ... bytes failed` while linking | The image was built without `--kernel-feature big-heap`. Use `build-and-bundle.sh`. |
| `invalid peer certificate: NotValidYet` | The device's clock is wrong. See [Why does sigchat ask "Change the clock?"](FAQ.md#why-does-sigchat-ask-change-the-clock) |

If a step on this page does not work as written, please open an
[issue](https://github.com/betrusted-io/sigchat/issues).
