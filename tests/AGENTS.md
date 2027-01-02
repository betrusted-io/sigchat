# Notes for agents working on the tests

The reasons and the traps that stand nowhere else, for coding agents and
for people who change the scripts. What the tests do is in
[README.md](README.md), [hosted/README.md](hosted/README.md),
[precursor/README.md](precursor/README.md) and the scripts' usage texts.

Rules that hold for every script here:

- Nothing rig-specific is in the repository. Hosts, accounts and PINs
  come from environment variables, and a missing one is an error.
- Never repeat a link address, a PIN, a phone number or raw serial text.
  Count lines or quote a shortened form. `test_link_qr.sh` prints the
  link address, and an error of `test_send_receive.sh` can name a phone
  number, so treat the output of both as private.
- On hardware the only flash command is the one `flash-via-pi.sh` and
  `flash-direct.sh` run. `PDDB.REQFMT` on the serial line, the request to
  format the storage, is a hard stop and is never answered.
- After a stop (exit 5 of `precursor/device-test.sh`) send no key, flash
  nothing and do not remove the stop file. Report it to a person.
- Signal test accounts only. A fresh link uses one of five places for
  linked devices.

## The workflows and `ci/`

The Rust version is pinned as `SIGCHAT_TOOLCHAIN` in `ci.yml` and
`renode-ci.yml`, and in BUILDING.md. Move it only to a version for which
betrusted-io/rust has a release, because `cargo xtask install-toolkit`
needs one for exactly that compiler.

rustfmt has a pin of its own, a dated nightly. It is named in `ci.yml`, in
`ci/run.sh` and in README.md; move the three together.

`renode-ci.yml` builds one image and so runs only `sigchat-smoke`; the
other robot needs an image of its own.

`capability-parity.yml` exists because the server refuses a link with 409
when the new device does not declare a capability that it asks for. The
check should find that before a device does. A new capability that the
server does not require, or one that is gone there, is only a warning, so
nobody is told of it who does not open the run. GitHub runs a schedule only
from the default branch.

What the server requires is decided by `isCapabilityDowngrade` in its
`DeviceController.java`: entries with `preventDowngrade`, except those
marked `ALWAYS_CAPABLE`. `linkDevice` in the same file also asks for
`optionalPhoneNumber`, but only for accounts without a phone number. The
check does not read that file.

People and the workflows both call `ci/run.sh`, so that they cannot drift
apart. No tier runs the hosted tests or the Renode robots. The `deny` tier
fetches the advisory database; with `SIGCHAT_DENY_OFFLINE=1` it uses the
cached copy, which must exist. When `hw-device` ends with a stop, `run.sh`
ends at once with 5 and runs no further tier.

`ci/check_log_ids.py` goes by the names of the arguments in log calls. A
value under another name, or inside a struct printed with `{:?}`, is not
seen.

For the chat library in `../xous-core/libs/chat` it works the other way
round: every value in a log call must be on the list `HARMLESS`, or the
line must begin with one of the texts in `CHAT_TEXT`, which
`log_filter.rs` withholds on the device. When a newer xous-core makes it
fail, look at what the new value holds before you add its name.

## `hosted/`

`drive_link.py` presses these keys:

1. Home opens the system menu; Down and Home pick "Switch to App...".
   Home is the centre key, the only one that selects in a menu of the
   original xous-core.
2. Down passes Shellchat, the first entry of the app list; Home starts
   sigchat.
3. F1 opens "Account and settings", a list of three entries of which "Link
   new account" is the second. Such a list marks an entry on Enter and is
   submitted from its own "Okay" row below the entries: Down, Enter, two
   Downs, Enter. When `account_menu_labels` in `crates/sigchat/main.rs`
   changes, count the Downs again.
4. Enter accepts the default device name, and the worker logs
   `worker: Cmd::LinkDevice received`.

A key sent too early is lost while a dialog is still being drawn. So every
key is checked against `keyboard: injecting key` and every dialog against
the focus change it causes. The app list logs nothing when it opens, and
the system menu logs before it is drawn; the two fixed pauses are for
them. Keys go through XSendEvent, because xdotool was less reliable over
SSH.

`test_link_qr.sh` wants two lines, one from the worker and one from the
app, because only both show that the address went all the way to the
screen. Both are there only with the feature `link-uri-uart`.

`test_send_receive.sh` prints "Phase 2" before "Phase 1", and "Phase 4",
sending, is always skipped: there is no driver that types a message. The
idle phase passes also when the server closed nothing.

## `renode/`

The robots share the machine in `sigchat-ci.resc`, which comes from
xous-core's `emulation/tests/pddb-ci.resc`, not from the interactive
`betrusted.resc`.

- Do not remove the second machine, the EC. Without it the first request
  to the EC takes down the whole Renode process, and the PDDB waits for
  the EC before it mounts.
- Left out on purpose: debug servers, socket terminals and analyzers,
  whose fixed ports would make parallel jobs collide; and the flash file
  `renode.bin` that xous-core keeps between runs, because old state in it
  made the boot hang.
- Each run gets a new flash file filled with 0xFF. A file that Renode
  makes itself is filled with zeros and stalls the PDDB.
- The robots' time limits are in virtual seconds, but `Test Timeout` and
  `ROBOT_TIMEOUT_SECS` count real time.
- `CREATE_SNAPSHOT_ON_FAIL` is off because a snapshot of two machines and
  128 MiB of flash is large and does not help. Read the logs.

"Requesting login password" comes before the question whether to format,
so `sigchat-smoke` needs no key.

`run-renode-tests.sh`:

- It builds sigchat once and uses that program in every image. Bundling
  writes generated sources of xous-core again, so cargo would otherwise build
  it anew for each robot.
- It bundles in every run, unless `SKIP_BUNDLE=1`. An image kept from an
  earlier run could hold an old kernel. `SKIP_BUNDLE=1` does not check that
  the image fits the robot.
- `sigchat-pddb-unlock` needs the image feature `pddb/smalldb`, or the
  format would erase the full storage area. Such an image cannot read a
  storage of full size, so it must never reach a device. Only `--all` puts
  an image of the usual size back at the end.
- Bundling writes `services/gam/src/apps.rs` in the xous-core clone again.
  Do not point `XOUS_CORE_DIR` at a clone that another build is using.
- A xous-core clone inside this repository does not bundle: cargo finds
  this workspace's `Cargo.toml` and stops with "current package believes
  it's in a workspace when it's not".

## `precursor/`: flashing and looking

`flash-via-pi.sh`:

- The flash runs on the Pi in a detached `screen` session under `nohup`, so
  a lost connection cannot cut it short. That is safe because
  `usb_update.py` asks nothing on standard input with `-k`.
- Each run copies the image under a name of its own,
  `xous.img.<time>_<pid>`. The session takes `flash.lock`, renames the copy
  to `xous.img` and checks the hash once more. If one of these fails,
  nothing is flashed and the log has no `FLASH_RC` line. So two runs at
  once cannot mix their images.
- It never ends a flash session, neither at `FLASH_TIMEOUT` nor when the Pi
  does not answer. A flash that is cut short leaves a device that does not
  start.
- It looks for sessions named `sigchat_flash_*` before the copy and again
  before the launch. `xas_flash_*`, an older name, counts too.
- The log is not in `/tmp` on the Pi, because that is lost at a restart.

`flash-direct.sh` makes the same checks of hash and size, but it runs the
flash in the terminal: closing that, or a sleeping computer, can cut it
short.

`preflight.sh` sends nothing to the device and writes nothing on the Pi.
It counts serial lines and never prints them, because they can hold typed
keys. After a `PDDB.REQFMT` it fails until a person starts a new log; for
panics it looks only at the last `UART_WINDOW` lines. If the Pi does not
answer, it fails and does not look for it.

`watch-uart.sh` prints the log through `mask.sh`, which knows only the
forms in which the system logs private things today, not new ones.

## `precursor/`: the device test

The device holds a link to a Signal account that is lost if the storage is
formatted, and Enter confirms the format. That is why the test is built as
it is.

Rules that no change may weaken:

- The PIN is typed once, and only at an open prompt of the boot under
  test. A wrong PIN is a stop, not a second try.
- Every key waits for its echo. A missing echo ends the step; nothing is
  sent twice, and no Enter follows.
- A line in `stop-patterns.txt` ends everything. It wins over the line
  that was waited for, also when it came later in the same read.
- Every look is as old as the last write of the log, so the test tells
  `screen` to write it every second.
- A log that cannot be read is never taken for "nothing found". Before the
  flash or the PIN it is a failure, after that a stop.
- Nothing here ends a flash session. At `T_FLASH`, or at Ctrl-C, only the
  script on this side ends, and the outcome is "not known": a stop.
- The script takes no way back by itself. A person flashes the old image.

Where the steps look:

- A new boot is the first "Signature check passed" after the mark taken
  before the flash, then "Built on" with the build time found in the
  image. Stop patterns count from that boot: before the flash halts it,
  the old image may still write, and a half written image prints
  "Signature check passed" again and again.
- The middle lines of the boot come in no fixed order.
- The image must hold exactly one build time in the form "Tue, 22 Dec 2026
  10:00:00 +0100", or the test refuses it.
- `sync` types only when sigchat is known to be behind Shellchat: the last
  `ChatOp::GamChangeFocus` has no "Event Focus" after it. Otherwise "pddb
  sync" could go to a conversation.
- `to-device` opens the newest conversation, which is the peer's because it
  has just written. If somebody else wrote in between, the message is not
  in the conversation that opens, and nothing is typed.
- A question of sigchat about the clock ends the test: the key that answers
  it would also confirm a format.

`flash-via-pi.sh` can end with 1 for a refusal, a lost connection and a
failed flash alike, so its output decides. Without "Launching detached"
nothing was flashed (exit 1); everything else but success is a stop.

A stop writes `stop-device-test` in `PI_CI_DIR` on the Pi. `preflight.sh`,
`inject.sh` and `inject-pin.sh` refuse while a file `stop*` is there;
`inject-pin.sh --state` still answers. `flash-via-pi.sh` does not look at
it, so that a person can go back to an older image.

The lock on the script itself keeps two tests on one clone apart. It does
not see a test started from another clone or computer.

Time limits in seconds, from the environment. `T_FLASH` must be longer
than `FLASH_TIMEOUT` of `flash-via-pi.sh`:

```text
T_LOG_GROWS=120  T_SYNC_FOCUS=3  T_SYNC=60  T_FLASH=3000  T_BOOT=180
T_UNLOCK=420  T_LINK=300  T_ECHO=15
PROMPT_TIMEOUT=180  FOCUS_DELAY=5  RESULT_TIMEOUT=180  POLL=2
T_TO_DEVICE=420  T_INBOUND=120  T_FOCUS=10  T_RENDER=15
T_FROM_DEVICE=600  T_SENDING=15  T_SENT=240  T_PEER=240
T_TALK=3300  T_TALK_TO_DEVICE=120  T_TALK_TO_PEER=240  T_TALK_SETTLE=120
```

### `serial.sh` and `stop-patterns.txt`

A small Python program runs on the Pi and reads the whole log for each
look. Message texts and names are cut there, so they never leave the Pi;
what comes back goes through `mask.sh`. A message text is kept only if it
holds `TOKEN`. A mark is a number of whole lines; half a line counts for
stop patterns only.

When sigchat changes a log line that is matched in `stop-patterns.txt`,
`device-test.sh` or `messages.sh`, change both together. The column "could
the previous image help" only chooses the advice that `device-test.sh`
prints.

### `keys.sh` and `inject.sh`

`keys.sh` knows MENU, DOWN, SELECT, ENTER and TEXT and nothing else, so F1,
whose menu holds "Wipe and quit", F3, Up, Left and Right cannot be sent.

MENU and SELECT send the same byte sequence, that of the centre key. With
an app in front it opens the main menu, and in an open menu it chooses the
marked item; the first one is "sleep". Only the first case logs
`allow_mainmenu: true`. The steps here always choose twice, "Switch to
App..." and then the app. So `serial.sh` takes a menu for open from that
line until two more centre keys, and also when a centre key was sent and
the line did not come. MENU and TEXT are refused while a menu may be open,
SELECT when none is known to be open. Enter does not count, because it
selects only on a kernel that has the change for it. A menu opened by hand
is not seen.

`inject.sh` looks on the Pi in the same call that sends, because the look
of `keys.sh` is a second or two old. It escapes `^`, `\` and `$`, because
`stuff` of `screen` turns `^Q` and `\021` into control bytes and replaces
`$NAME`. It refuses the bytes of F1 and F3; F3 is also XOFF, which can stop
the serial line.

### `unlock.sh` and `inject-pin.sh`

The PIN goes from its file to ssh on standard input, and on the Pi into a
file in `/dev/shm` and a register of `screen`; both are cleared. It is in
no argument list. If the local side is killed, the PIN may still be typed.

The prompt counts only if "Requesting login password" comes before
`ROOTKEY.BOOTPW` in the same boot, with no key since: the root key service
prints that marker for other callers too. `<log>.typed` on the Pi holds the
last prompt that was typed at, and a lock on the log keeps two runs apart,
so one prompt gets the PIN once. A panic or a restart closes the prompt
until the next request for a password.

### `messages.sh`, `peer.py` and `conversation.txt`

`peer.py` keeps one signal-cli in JSON-RPC mode, so no number is in an
argument list. It can only list accounts, subscribe, and send from the peer
to the device.

`messages.sh` types only while the peer's conversation is known to be in
front, and looks again before Enter. The coprocess is not called PEER,
because bash would then set and unset `PEER_PID`, which the script uses
itself.

`from-device` allows no extra copy. `talk` allows one, for one lost
connection, if it has the same timestamp; it counts copies, not messages.
Two timestamps for one line fail, and so does any double on the device.

In `conversation.txt`, "after <s>" waits until the lines before have
arrived and then <s> seconds; "now" sends at once. The peer's lines must
differ in length, because the log can show only the length of a text.
Letters are a-z, digits and `. , ? !`.

If the timestamp or the token of a message happens to hold the digits of
the PIN, `mask.sh` hides them and a message step fails although the message
went through, about once in a thousand messages with a PIN of four digits.
