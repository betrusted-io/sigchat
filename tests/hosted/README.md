# tests/hosted — running hosted-mode tests

Hosted mode runs the full Xous kernel + services + apps as a
single Linux process, with the GAM rendered to a minifb window
labelled "Precursor". It boots in seconds, uses your real Wi-Fi
via the host kernel, and talks to the real Signal server. It's
the workhorse for UI iteration and most logic-bug fixes — see
[`../README.md`](../README.md) for how it compares to the other
testing approaches.

## Prerequisites

- [`../../BUILDING.md`](../../BUILDING.md) through "Pin the Rust
  toolchain" done (toolchain, `xous-core` cloned next to this repo)
- `xset q` returns without error (X11 display reachable; over
  SSH use `ssh -X`)
- `WAYLAND_DISPLAY` empty in the shell that launches hosted Xous, so
  minifb opens an X11 window. The drivers here search for that window
  and inject keys through X11; under a native Wayland window they find
  nothing and fail silently.
- A real Signal account with `signal-cli` 0.14.7 or newer as the test
  peer. Older releases do not work against the current server: on
  0.14.3 every `receive` returned rc=2 with a NullPointerException out
  of `getSender()`, and sending to a phone number failed with a 404
  from the directory lookup.

## Scripts in this folder

| File | Purpose |
|---|---|
| `test_link_qr.sh` | Headless smoke test: boots hosted, drives sigchat to its link screen, gates on the provisioning URL appearing in the kernel log. The cheapest end-to-end check. |
| `test_send_receive.sh` | Full send/receive integration test against `signal-cli`. Six phases: PDDB-truncate guard (refs #14), boot + automated link via `signal-cli addDevice`, receive 5 messages, idle for one server-side reauth cycle, post-idle receive proof. Per-phase exit codes (0 PASS, 2 #14 regression, 3 link, 4 recv, 5 idle, 6 post-idle). Needs `signal-cli` registered on **both** `TEST_PEER_NUMBER` and `TEST_SIGCHAT_NUMBER` so it can play sender AND primary-that-approves-the-link. Phase 4 (send-from-sigchat) deferred — needs a compose keystroke driver. |
| `test_signal_cli_echo.sh` | Phase 0: signal-cli bidirectional echo. Catches bad account state BEFORE sigchat testing. NL→US + US→NL, each timed; PASS if <10 s per direction. Exit codes 0 (both), 1 (only NL→US), 2 (only US→NL), 3 (neither). Halt the rest of the pipeline if this fails. |
| `test_sigchat_round_trip.py` | sigchat-side round-trip after Phase 0 PASS. Phase 1 auto-link via `signal-cli addDevice`, auto-dismisses the QR modal via `XSendEvent` so `gam_app` drains `Event::LinkComplete`. Round 1: peer→sigchat + sigchat reply ×2. Round 2: sigchat→peer + peer reply ×2. Each step timed; summary at exit. sigchat-side sends prompt the maintainer to type into the thread; timing anchors on `worker/send: handle_send entered`. |
| `test_sigchat_round_trip_pcap.py` | Wraps `test_sigchat_round_trip.py` + concurrent `tcpdump` capture filtered to `.signal.org` IPs on :443. Pcap archived alongside the inner test's logs. Reports TCP-level census (SYN/FIN/RST count) at exit. Needs `PCAP=1`. |
| `drive_link.py` | Helper used by `test_link_qr.sh` to script keystrokes into the minifb window. |
| `scan_receive.sh` | Boots hosted with a longer hold so you can scan the QR from your phone and verify a receive end-to-end. |
| `test_helpers.sh` | Shared bash helpers (sourced by the other scripts). |
| `test_env.example` | Template for `tests/hosted/test_env` (gitignored) — copy and fill in before running scripts that need a peer phone number. |

`test_send_receive.sh` and `test_sigchat_round_trip.py` link a device to
`TEST_SIGCHAT_NUMBER` and remove that one device when they end, if it is
the only new one and has the app's default name, `xous`. They
refuse to start when the account already lists other linked devices;
`ALLOW_OTHER_LINKED_DEVICES=1` runs them anyway and leaves those devices
linked. If a run could not remove its device it says so, and the next
run refuses until you have looked.

The tests stop only the processes they started. They refuse to start
while a window named Precursor is open, because their keys could land in
it. If a test was killed hard, stop the hosted Xous it left behind
yourself.

The tests start the app with `cargo xtask run` in the xous-core checkout.
`XOUS_RUN` replaces that command, for example to put it in a sandbox. It
gets `sigchat:<binary>` as its last argument and must pass on `DISPLAY`,
`SIGCHAT_PDDB_TRUNCATE_TEST` and the app's output.

No packets are captured unless `PCAP=1` is set, because the capture runs
`sudo tcpdump`.

## Running the headless link smoke test

```sh
cd /path/to/sigchat
INSPECT_HOLD=900 bash tests/hosted/test_link_qr.sh
```

`INSPECT_HOLD` keeps the kernel alive for that many seconds
after the QR code appears, so you can scan it from your phone
and observe the rest of the link flow interactively. Skip it
(or set to a small value) if you only want to validate that sigchat
reaches the QR-display stage.

The script writes its kernel log to a temp directory whose path
it prints on startup. Save that path if you need to diff
against a known-good run.

## Running ad-hoc hosted with signal-cli as peer

For send/receive testing you'll want a non-headless session.
Build sigchat first:

```sh
cd /path/to/sigchat
cargo build --release -p sigchat --features pddb-real,hosted
```

Then from the **xous-core** directory, which is a sibling of this repo:

```sh
cd /path/to/xous-core
cargo xtask run sigchat:../sigchat/target/release/sigchat
```

Once the minifb window appears: main menu → Switch to App →
sigchat, then F1 → Link new account. Scan the QR from your phone.
Then send a message from your other Signal account to your linked
phone; it should appear in sigchat's chat list within seconds.
Send a reply to verify the outbound path.

`signal-cli` makes a useful test peer because you can script
sends/receives from a separate terminal:

```sh
# In a side terminal — assumes signal-cli is registered to a
# different Signal account than the one sigchat links to
signal-cli -u +SECONDARY_NUMBER send -m "hello from side terminal" +PRIMARY_NUMBER
signal-cli -u +SECONDARY_NUMBER receive
```
