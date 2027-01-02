# Changed dependencies

sigchat needs changed versions of four projects: xous-core, presage,
libsignal-service-rs and curve25519-dalek. For each it uses a fork that
is the original at a fixed commit plus a few commits. This file names
the base and the commit of each fork, says what the commits change and
why, and records what has been offered upstream.

The forks are kept under the maintainer's account,
[github.com/tunnell](https://github.com/tunnell).

## The operating system: xous-core

An app for Xous links crates from the xous-core repository, and app and
system are built into one image. So this fork is both the source that
sigchat compiles against and the system that ends up on the device.

| | |
|---|---|
| Original | [betrusted-io/xous-core](https://github.com/betrusted-io/xous-core), branch `dev`, at `9d0e8614c` (2026-12-23) |
| Fork | [tunnell/xous-core](https://github.com/tunnell/xous-core), branch `sigchat-v1`, tag `sigchat-v1.0`, at `5d281c0db` |
| Difference | [compare](https://github.com/betrusted-io/xous-core/compare/dev...tunnell:xous-core:sigchat-v1) |

You clone the fork beside sigchat; [BUILDING.md](../BUILDING.md) has
the commands. `Cargo.lock` cannot record its commit, because sigchat
reaches these crates by path. BUILDING.md and the CI workflows that
build sigchat name the tag instead, and a published tag is never moved.

What the commits do:

| Change | Does sigchat need it? |
|---|---|
| Network. First, the name service accepts answers that contain an alias (CNAME), which Signal's servers send. Second, read and write timeouts fire when they should. Third, the network service ignores a report without an address, which arrives when Wi-Fi drops. | Yes, to run. Without the first, linking fails with "DNS failure". Without the second, a read with a timeout of a few seconds could block for more than a minute and hold up sends. Without the third, the network service crashed on a Precursor and took the storage service with it; the kernel with the fix has run on a device, but not through a Wi-Fi drop. |
| The chat screen library, `libs/chat`: fixes, and new calls for alignment, headers and labels. | Yes: the new calls to compile, the fixes to draw correctly. |
| Build. A newer curve25519-dalek is accepted. | Yes, to compile. |
| Build. An app can take its translations from outside the xous-core tree. | No longer. sigchat builds its own texts since version 1.1.0. |
| Keyboard input is meant to keep working after an app quits. It has run on the device, but this case was not tested. | Useful. |
| Conveniences for running on a desktop. One also acts on the device: Enter selects in menus. | For tests. |
| An old menu entry, a fix to the password manager and its tests, and changes for swap, which moves what does not fit in the RAM to other memory. | No. |

Offered upstream, to betrusted-io/xous-core: the timeout fixes, as
pull request [880](https://github.com/betrusted-io/xous-core/pull/880),
and the password manager fix, as
[883](https://github.com/betrusted-io/xous-core/pull/883). Both were
closed without being merged. Two more were withdrawn: the author flags
of the chat library (856), with which sigchat puts your own messages on
the right, and the menu entry (908).

The network changes were then offered as three pull requests, and
upstream merged all three: the alias in a name answer
([1044](https://github.com/betrusted-io/xous-core/pull/1044)),
the timeouts ([1045](https://github.com/betrusted-io/xous-core/pull/1045))
and the report without an address
([1046](https://github.com/betrusted-io/xous-core/pull/1046)). The tag
`sigchat-v1.0` is older than that and still carries its own copies; they
go at the next move to a newer upstream. The rest has not been offered.

Two earlier changes that began in this work are upstream and no longer in
the fork: the network error codes, pull request
[877](https://github.com/betrusted-io/xous-core/pull/877), and test
plumbing for the Renode emulator, pull request
[918](https://github.com/betrusted-io/xous-core/pull/918).

## The three Signal libraries

`Cargo.toml` pins each fork by commit and redirects the original
address to it with `[patch]`. You clone nothing; cargo fetches them,
and `Cargo.lock` records the same commits.

| Crate | Original and base | Fork and branch | Pinned commit |
|---|---|---|---|
| presage | [whisperfish/presage](https://github.com/whisperfish/presage) at `600c4ed` (2026-04-19) | [tunnell/presage](https://github.com/tunnell/presage), `sigchat-v1.1` | `c3a81b2d2450c7c32a6b6801bf19efb0bef6a610` |
| libsignal-service (repository libsignal-service-rs) | [whisperfish/libsignal-service-rs](https://github.com/whisperfish/libsignal-service-rs) at `782c0d6` (2026-04-04) | [tunnell/libsignal-service-rs](https://github.com/tunnell/libsignal-service-rs), `sigchat-v1.1` | `b8341bc9bdaf045db02cd6a39e1e17bd845eb0bf` |
| curve25519-dalek and its derive crate | [betrusted-io/curve25519-dalek](https://github.com/betrusted-io/curve25519-dalek) at `16e087ab9` (4.1.2) | [tunnell/curve25519-dalek](https://github.com/tunnell/curve25519-dalek), `xous-signal-4.1.3` | `1d8cf48a484db9628cf56eff0a6cd0f8d48f3b79` |

To read a difference, open the comparison below or run
`git log <base>..<pinned commit>` in a clone of the fork.

### presage

What the commits change
([compare](https://github.com/whisperfish/presage/compare/600c4ed...tunnell:presage:sigchat-v1.1)):

- It runs on a small single-threaded executor. The original needs
  tokio, which has no port to Xous.
- The caller runs the websocket task, to match the fork of
  libsignal-service, and can read the server's close code.
- Messages addressed to the account's phone-number identity were
  always refused. They are now opened with the keys of that identity.
  A first message sent to the phone number arrives in the unit tests;
  it has not been tried on a device.
- A linked device leaves the account to the phone. It sends no account
  attributes and does not answer the sync requests of the account's
  other devices. The original did both, although only the phone has
  the right values.
- A group message whose key has the wrong length is refused as an error.
  It used to stop the receiving task with a panic.
- A linked device does not download the sticker packs that are installed
  on the account's other devices. sigchat shows no stickers, and a pack
  can be megabytes.
- An app can choose when the server is told that a message has arrived,
  and so save the message first. The original answers at once, and the
  server does not send an answered message again. The app also learns
  why a message could not be opened.
- A message that was sent is not reported as failed when saving it fails
  afterwards. The copy of it for the account's other devices is sent
  once more if the connection closed on it.
- A delivery receipt that comes from the server itself is handed to the
  app. It used to end in the log.
- The timer for disappearing messages is kept also when the sender has
  no contact record yet and the profile cannot be fetched, if the
  message carries the sender's profile key.
- A contact list from the phone no longer deletes the contacts that it
  does not name.

Nothing was offered upstream. Upstream has since made some of these
fixes itself: for the phone-number identity (2026-10-13, and for the
choice of the keys `399ffbb51` and `24ce1c84e`), for the group key
(`96f5e925c`, 2026-10-11) and for the contact list (`e8e2082cd`,
2026-06-29). For the last two the fork uses upstream's code. The commits
remain here because the base is older. For the answer to the server,
upstream has a form of its own (`81815abf1`, 2026-12-11), in which the
library answers after its own save and the app has no say.

### libsignal-service-rs

This is the largest of the three
([compare](https://github.com/whisperfish/libsignal-service-rs/compare/782c0d6...tunnell:libsignal-service-rs:sigchat-v1.1)).
What the commits change:

- Network access goes through an interface that sigchat implements.
  The original uses reqwest and tokio, which do not compile for Xous.
- A slow connection is not dropped at the first unanswered keepalive.
  Up to three may be outstanding. On the device, sends used to lose the
  connection while one was outstanding.
- The link address, the text inside the QR code, advertises the
  `backup5` capability. By a comment in the fork, Signal's phone apps
  drop the link without it.
- Linking tells the server the capabilities it now asks for. Without
  this the server answered 409 for accounts whose phone already had
  them.
- One-time prekeys are made 25 at a time, not 100. The device's flash
  memory is slow, and the larger batch outlasted the connection and
  started again without end.
- The login writes the account's phone number from its fields. The
  original goes through the phonenumber crate's formatter, which first
  builds a table of all countries. On a Precursor that took 39 seconds
  of every start.
- Each message from the server comes with a handle, and the server is
  told that it has arrived only when the handle is used. A request that
  nobody takes any more no longer ends the connection, so answers
  already given still go out.
- The copy of a message for the account's other devices no longer
  changes the result of the message. No copy goes out when the server
  has refused the message. A copy that fails does not make the message a
  failed one, and a copy that a closed connection cut off is handed back
  to be sent again.
- The sender of a message and the people in a contact list are read from
  the binary address fields too. The text fields are no longer filled.
- Every message keeps its sender's time. Some had the server's, and the
  receipts for them, which name the sender's, did not find them.
- A sync message, such as the phone's copy of a message you sent, is
  taken only at the account address.

Offered upstream: the keepalive change only, as pull request
[431](https://github.com/whisperfish/libsignal-service-rs/pull/431),
closed unmerged by its author. The capabilities change is a port of two
commits that upstream already has. Upstream has since rewritten the
prekey upload (pull request
[462](https://github.com/whisperfish/libsignal-service-rs/pull/462),
merged), which should make that commit unnecessary at the
next base. The same holds for the handle, which is upstream's own code
(pull request
[442](https://github.com/whisperfish/libsignal-service-rs/pull/442),
merged), and for the changes to the binary fields, the sender's time and
the sync messages, which upstream has made too. The `backup5` marker,
the network interface, the changes to the copies and the one for a
request that nobody takes are not upstream and have not been offered.

### curve25519-dalek

The commits are on top of the Xous project's own fork, not on the
original crate
([compare](https://github.com/betrusted-io/curve25519-dalek/compare/16e087ab9...tunnell:curve25519-dalek:xous-signal-4.1.3)).

- The version number goes from 4.1.2 to 4.1.3.
- Signal's `lizard` module is added, copied byte for byte from
  signalapp/curve25519-dalek at the tag `signal-curve25519-4.1.3`.
- The correction that made the original crate's 4.1.3 a security
  release: scalar subtraction no longer lets the compiler make a branch
  that depends on a secret. It touches the 32 and 64 bit code, which
  now equals the original 4.1.3, and the Xous project's copy of the 32
  bit code for its hardware engine.

Apart from that correction no existing arithmetic is changed. Xous and
Signal each keep a fork of this crate, and libsignal needs the module
from Signal's. A build with both would hold two copies of the crate and
fail on duplicate point types, so one fork carries both sets of
changes. The Precursor has a hardware engine for this curve; sigchat
does not switch it on.

Not offered upstream.

## What is not sigchat's fork

libsignal is used unchanged, at Signal's tag v0.91.0.

sha2, ring and getrandom are the Xous project's modified
copies of those crates, which stock xous-core uses too. sigchat changes
nothing in them. A `[patch]` entry applies only in the workspace that
declares it, so sigchat repeats them. getrandom is taken from the
xous-core repository itself, folder `imports/getrandom`, at
`2005a801c917753175d3826446ce1352c119e020`.

xous-core also replaces the aes crate with its own, `services/aes`,
which uses the AES instructions of the Precursor's processor. sigchat
does not repeat that entry, so the Signal libraries run the stock aes
crate in software.

The async crates (async-task, async-executor, async-channel,
async-lock, event-listener, futures-lite and futures-timer) are pinned
to exact commits of their original repositories and are not modified.
They replace tokio, and pinning them gives the whole build one copy of
each. tokio, mio and reqwest do not appear in `Cargo.lock`.

## Rules for changing a pin

- presage and libsignal-service move together. In the fork, `ws()`
  returns the connection and its task, and the presage fork is written
  against exactly that.
- Every crate that depends on libsignal-service sets
  `default-features = false`. The default feature turns on contact
  discovery, which pulls in BoringSSL, and that has no build for the
  Precursor's processor. Today the crates concerned are
  `xous-net-bridge` and the presage fork.
- The four `[patch]` entries for curve25519-dalek and its derive crate,
  two for crates.io and two for Signal's address, name the same commit. If they differ, two
  copies of the crate return.
- The `lizard` module needs the crate's `digest` feature. libsignal
  turns it on.

## Moving to a newer upstream

For the three Signal libraries:

1. Fetch upstream in the fork and read what has changed since the
   base.
2. Rebase the fork's commits onto the new base and push them as a new
   branch, named `sigchat-v` and the sigchat version, such as
   `sigchat-v1.1` (the curve25519-dalek fork is named for its version). Never force-push an
   existing branch: a released `Cargo.lock` must stay fetchable.
3. Update the pins in `Cargo.toml`, presage and libsignal-service
   together, regenerate `Cargo.lock`, and update this file.
4. Run the tests that [tests/README.md](../tests/README.md) asks of a
   change to the network layer.

For xous-core, rebase onto a new branch in the same way and update this
file. At a release only xous-core gets a tag, and
[RELEASING.md](../RELEASING.md) says how to make it and where to change
its name.

When upstream takes one of these changes, it is dropped at the next
rebase.
