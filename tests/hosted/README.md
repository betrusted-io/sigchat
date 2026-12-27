# Hosted tests

In hosted mode Xous, its services and sigchat run as Linux programs, with
the Precursor's screen in a window. The scripts here start it, press keys
in that window and read the log.
[BUILDING.md](../../BUILDING.md#hosted-mode) explains how to build and
run hosted mode by hand, and [tests/README.md](../README.md#hosted-mode)
what it can and cannot show.

| Script | What it does | Signal accounts |
|---|---|---|
| `test_link_qr.sh` | Asks for a link and checks that the link address reaches the screen. Links nothing. | none |
| `test_signal_cli_echo.sh` | Checks the two test accounts with each other, without sigchat. | two |
| `test_send_receive.sh` | Links sigchat, receives messages and deletes a message request. Despite its name it sends none from sigchat. | two |

`drive_link.py` presses the keys up to the request for a link address,
the default device name included, and checks each step in the log.
`test_helpers.sh` holds functions that the shell scripts share.

## Before you run them

- Follow BUILDING.md as far as a working hosted run. In the shell for the
  tests, export `XOUS_EXTRA_LOCALES` as it says there, and
  `WAYLAND_DISPLAY=` with nothing after the equals sign: the scripts find
  the window and send keys through X11.
- `xset q` must succeed, and `xdotool` and `python3` must be installed.
- Build sigchat with the feature that writes the link address, the text
  inside the QR code, to the log, where the tests read it:

  ```sh
  cargo build --locked --release -p sigchat --features pddb-real,hosted,link-uri-uart
  ```

  After a link test, build again without `link-uri-uart` before you link
  an account of your own;
  [docs/ARCHITECTURE.md](../../docs/ARCHITECTURE.md#the-serial-log) says
  why. A hosted run prints the address in any case, so keep its output to
  yourself.

- Close any window named "Precursor". The tests refuse to start while one
  is open, because their keys could land in it.

The link address is a credential, and the output can also contain phone
numbers. Do not post it. Logs go to a directory under `/tmp`, which is
deleted at the end unless `KEEP_LOGS=1` is set.

### Your hosted storage

Hosted mode keeps its storage in `tools/pddb-images/hosted.bin` in the
xous-core checkout. If you linked a hosted sigchat by hand, that file
holds its keys, and two of the tests can overwrite or delete it.

What they do depends on `hosted_backup.bin`, a storage file that you can
put in the same folder as the starting state for the tests, for example a
copy of a `hosted.bin` that was never linked. No script makes or changes
that file, so if you have not made one, the last column applies to you:

| Test | `hosted_backup.bin` is in the same folder | There is no backup |
|---|---|---|
| `test_link_qr.sh` | copies it over `hosted.bin` | uses `hosted.bin` as it is, and fails if it is linked |
| `test_send_receive.sh` | copies it over `hosted.bin` | deletes `hosted.bin` |
| `test_signal_cli_echo.sh` | leaves `hosted.bin` alone | leaves it alone |

What was in `hosted.bin` is then gone, and nothing puts it back. The
account itself is not harmed, but your phone still lists the lost device
under Linked devices; remove it there. To keep the file, copy it to
another folder first.

`WIPE_PDDB=0` turns the copying and the deleting off. The tests then run
on `hosted.bin` as it is and write to it, and they cannot link if it is
linked already.

## The link test

```sh
bash tests/hosted/test_link_qr.sh
```

It needs the network but no Signal account. It starts sigchat, picks
"Link new account" and passes when the link address has come from
Signal's server and reached the screen.

| Exit code | Meaning |
|---|---|
| 0 | passed |
| 1 | the binary or the display is missing, a "Precursor" window is already open, or sigchat did not answer the keys as expected, for example because it is already linked |
| 2 | Xous did not start within `BOOT_TIMEOUT` seconds |
| 3 | the window was not found |
| 4 | the link address did not reach the screen, or sigchat was built without `link-uri-uart` |

The first run also compiles Xous, so give it more time, for example
`BOOT_TIMEOUT=600`. With `INSPECT_HOLD=900` the window stays open for 900
seconds after the result, so that you can scan the code with a phone and
watch the rest. That does link the account.

## Tests with Signal accounts

These need [signal-cli](https://github.com/AsamK/signal-cli) and two
Signal accounts made for testing. Use version 0.14.7 or newer; with
0.14.3 every `receive` ended in an error. Copy `test_env.example` to
`test_env`, which git ignores, and fill in the first two numbers. The
third, `TEST_DEVICE_NUMBER`, is only for the
[device test](../precursor/README.md#the-device-test).

- `TEST_SIGCHAT_NUMBER`, the account sigchat is linked to. signal-cli has
  to be its primary device, because the test approves the link with it.
- `TEST_PEER_NUMBER`, the account that writes to it. signal-cli on the
  same computer has to be registered or linked for it too.

### The accounts themselves

Run `test_signal_cli_echo.sh` first. It sends one message each way
between the two accounts, with signal-cli only.

| Exit code | Meaning |
|---|---|
| 0 | both arrived within 30 seconds |
| 1 | only the one from `TEST_SIGCHAT_NUMBER` arrived |
| 2 | only the one from `TEST_PEER_NUMBER` arrived |
| 3 | neither arrived |
| 64 | signal-cli, `test_env` or an account is missing |

### Linking and receiving

`test_send_receive.sh` starts hosted mode twice. The first time it only
checks that the PDDB shortens a record when a shorter one overwrites it.
The second time it links sigchat, receives five messages, waits seven
minutes, in which the server may close the connection and ask for a new
login, and receives one more. For each message it looks for a line in
sigchat's log; it does not compare the text.

A newly linked sigchat has accepted nobody, so these messages wait in a
message request. At the end the test deletes that request with the keys
and sends one more message, which has to make a new request. In between,
the log has to show that sigchat asked for the delete of the sender's
profile key and contact, and no line that says a delete failed. The test
does not look at what is left in the storage. It fails if the contact
list of `TEST_SIGCHAT_NUMBER` holds the peer by name, because sigchat
keeps such a contact on purpose.

| Exit code | Meaning |
|---|---|
| 0 | passed |
| 1 | something it needs is missing, the account has other linked devices, or the test could not remove the device it had linked |
| 2 | the PDDB check failed or gave no result |
| 3 | hosted mode did not start the second time, or linking failed |
| 4 | one of the five messages did not arrive |
| 5 | sigchat did not connect again after the server had closed the connection |
| 6 | the message after the wait did not arrive |
| 7 | the message request was not made, not deleted, or not made anew |

Each run takes one of the five places for linked devices of the account
in `TEST_SIGCHAT_NUMBER`, and the test frees it at the end. It removes a
device only if that is the only new one and has the app's default name,
`xous`. If it could not, it says so; remove the device yourself then.

The test refuses to run if that account has other linked devices, such as
a sigchat you linked by hand, and never removes those.
`ALLOW_OTHER_LINKED_DEVICES=1` runs it all the same and leaves those
devices linked, but `hosted.bin` is still replaced as described under
[Your hosted storage](#your-hosted-storage).

## Settings

| Variable | Default | Meaning |
|---|---|---|
| `XOUS_CORE_DIR` | `../xous-core` beside this repository | the xous-core checkout |
| `SIGCHAT_BIN_PATH` | `target/release/sigchat` | the binary to test |
| `DISPLAY` | `localhost:10.0` if it is not set | the X11 display |
| `XOUS_RUN` | `cargo xtask run` | the command that starts Xous, for example to put it in a sandbox. It gets `sigchat:<binary>` as its last argument and must pass on `DISPLAY`, `SIGCHAT_PDDB_TRUNCATE_TEST` and the app's output. |
| `BOOT_TIMEOUT`, `LINK_TIMEOUT` | 180, 90 | seconds to wait for the start, and for the link address and the end of linking |
| `PDDB_TRUNCATE_TIMEOUT` | 180 | seconds for the first start of `test_send_receive.sh`, which may have to compile Xous |
| `RECEIVE_COUNT`, `RECEIVE_TIMEOUT_PER_MSG` | 5, 30 | how many messages `test_send_receive.sh` receives, and the seconds it waits for each |
| `IDLE_DURATION` | 420 | seconds that it waits before the last message |
| `ECHO_TIMEOUT` | 30 | seconds `test_signal_cli_echo.sh` waits for each message |
| `WIPE_PDDB` | 1 | `0` leaves [`hosted.bin`](#your-hosted-storage) as it is |
| `KEEP_LOGS` | 0 | `1` keeps the directory with the logs |
| `INSPECT_HOLD` | off | seconds for which `test_link_qr.sh` keeps the window open after the result |
| `ALLOW_OTHER_LINKED_DEVICES` | 0 | `1` runs `test_send_receive.sh` although the account has [other linked devices](#linking-and-receiving) |

`test_send_receive.sh` sets `SIGCHAT_PDDB_TRUNCATE_TEST` for its first
start. sigchat then only runs the check of the PDDB, logs the result and
ends.

The tests stop only the processes they started. If one was killed hard,
stop the hosted Xous it left behind yourself.
