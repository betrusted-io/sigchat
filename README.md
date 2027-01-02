# sigchat

sigchat is an unofficial Signal client for the
[Precursor](https://www.crowdsupply.com/sutajio-kosagi/precursor), an
open-hardware handheld that runs the
[Xous](https://github.com/betrusted-io/xous-core) operating system. It
joins your Signal account as a linked device, as Signal Desktop does,
and sends and receives text messages. Your phone remains the primary
device though you can also link via signal-cli.

This is a prototype currently in alpha development. The Signal
Foundation neither makes nor supports the app.

![sigchat: a message request is accepted, a reply is sent and delivered, three messages arrive](docs/demo.gif)

The recording shows sigchat in hosted mode. Waiting times are cut.

## What it does today

| | |
|---|---|
| Account | linked from your phone, as a linked device; it cannot register one |
| Text with one person | read and write, with marks for sent and delivered |
| Groups | read only; marks appear only on what you wrote to the group on your phone |
| First message from someone new | arrives as a request that you accept or delete; sigchat cannot block anyone |
| Starting a conversation | by username (not tried on the device) or account identifier, not by phone number |
| Messages kept | up to five for each conversation and 50 in all, and none after a restart |
| Contacts | not asked for from your phone; names come from Signal profiles |
| Pictures, files, voice notes, stickers, polls, shared contacts | a line names what came, such as `[photo, 81 kB]`; the picture or file itself is not shown |
| Reactions, calls | not shown |
| Edited, deleted and disappearing messages | the text stays as it first came |
| Notice of a new message | the device vibrates, but not for a request |
| Safety numbers | cannot be shown or compared |
| Language | English |

The table is read from the source. [What works](#what-works) says what
was seen on a device, and [What does not work](#what-does-not-work) has
the details of the limits.

## Running it

There is no ready-made image. You build sigchat together with Xous, and
[BUILDING.md](BUILDING.md) has every command, in this order:

1. Set up a Linux computer: two repositories side by side, Rust 1.98.1
   and the Xous library for it.
2. Run it on that computer. In hosted mode Xous and sigchat are ordinary
   programs, with the Precursor's display in a window. No device is
   needed.
3. Build the image, flash it to a Precursor, and link sigchat from your
   phone.

[FAQ.md](FAQ.md) then says how to use it, from the first message on.

You need a Linux computer with about 30 GB of free disk. A phone with
Signal on it is needed for linking, not for looking at sigchat on the
computer. For the device you also need a Precursor, a 2.4 GHz Wi-Fi
network, and a Raspberry Pi with the Precursor debug board or only a USB
data cable. The way with only a USB cable has not been tried yet. All
device tests so far used one Precursor of the hardware revision PVT2.

Before you start:

- Linking uses your real Signal account and takes one of its five places
  for linked devices. In hosted mode the account's keys are then in a
  file on your computer, unprotected. Remove the linked device on your
  phone when you are done.
- Flashing replaces the Precursor's system software and every app, the
  password manager included. It does not write to your stored data, the
  loader, the gateware or the EC firmware. BUILDING.md says
  [what to do first](BUILDING.md#before-you-flash), a backup included,
  and [how to go back](BUILDING.md#going-back). The return to the stock
  system has not been tried from a sigchat build. The
  [list of words](BUILDING.md#words-on-this-page) explains loader,
  gateware and EC.

### Without a Precursor

A Precursor is not cheap, and you do not need one to try sigchat. Step 2
above is all it takes: in hosted mode Xous and sigchat run as ordinary
programs on a Linux computer, and the Precursor's screen is a window. It
is the same sigchat. You can look around without an account, or link it
from your phone and write messages from the window.

What is different from the device:

- There is no unlock PIN and no protected storage. After linking, the
  account's keys lie in a file on your computer, unprotected, so remove
  the linked device on your phone when you are done.
- Your keyboard stands for the Precursor's keys; BUILDING.md has the
  list.
- A computer is far faster than the Precursor's processor, so hosted
  mode tells you nothing about speed on the device.

The top of [BUILDING.md](BUILDING.md) lists the sections for this path;
the last of them is [Hosted mode](BUILDING.md#hosted-mode). It was
followed on Arch Linux only.

## What works

On a Precursor, in the tests of this version, read from the device's
serial log:

- Text messages to and from one person. In a conversation of twenty
  messages, ten each way, every one arrived once and in order.
- The link to the account survived every update of the image.
- At start sigchat compared the device's clock with a time server and
  found it right.
- The serial log held nothing of the messages' text, and no account
  identifier or phone number in full.

A typed message leaves about 2 seconds after Enter and shows as sent
once Signal's server has taken it. A message that comes in is on its way
to the screen within a second. These times were measured on one
Precursor, by its own clock, with a measuring build of December 2026 and
not with this version.

Seen on a Precursor with earlier builds, and not tried again with this
version: linking to an account, starting a conversation by account
identifier, and accepting a first message from someone new. Linking was
tried with this version in hosted mode.

Only unit tests stand behind what sigchat does when something goes
wrong: the notice that
[Signal refuses the device](FAQ.md#what-does-signal-refuses-this-device-mean),
the
[question before a wrong clock is changed](FAQ.md#why-does-sigchat-ask-change-the-clock),
trying again after a long time without network, and starting its Signal
task again after a fault.

## What does not work

The [table](#what-it-does-today) names more limits, such as groups.

- History. sigchat shows up to five messages for each conversation and
  50 in all, and keeps none of them: after a restart the list is empty.
  At a limit a new message pushes out the oldest read one, or the oldest
  unread one if none is read. Your own count as read, so one of them can
  go before its delivered mark has come.
- Every message through a fault or a power cut. One that arrives just
  before the power fails should be sent again by Signal's server after
  the restart; that was tried only on a computer, with a stand-in for
  the server. If you write to someone while sigchat still reads in a
  message of theirs, or one from your phone, and the power fails then,
  that message can be lost. If the power fails while a message of yours
  is being sent, nothing tells you after the restart whether it left.
  And when the Signal part of sigchat stops on a fault, the message that
  it was handling is lost.
- Long messages. By the source, the part of a message that does not fit
  on one screen is not drawn, and nothing marks the cut. That has not
  been tried.
- Your contacts. sigchat does not ask your phone for them. If the phone
  sends its list unasked, sigchat keeps it and shows its names; that has
  not been seen. A person appears when they write to you. A conversation that you begin on your
  phone should appear too; that has not been tried with this version.
  What you write on your phone to someone of whom it knows only the
  phone number does not appear in sigchat.
  A first message from someone who has only your phone number should
  arrive; only unit tests stand behind that.
- Anything but text. For a picture, a file, a voice note, a sticker, a
  poll or a contact there is only a line that names it. For reactions,
  stories and calls there is nothing.
- Edits, deletions and disappearing messages. A message that the sender
  edits or deletes stays as it was, and one that should disappear stays
  until newer ones push it out or sigchat is restarted.
- Typing indicators and read receipts, shown or sent.
- Finding someone by phone number, because the Signal service for that
  needs a library that does not build for the Precursor's processor.
- Registering a new account. sigchat can only be linked to an account
  that a phone already has, and it holds one account.

## Security

What sigchat relies on:

- The Signal protocol code is libsignal v0.91.0, unchanged. Signal says
  of that library: "Use outside of Signal is unsupported." The
  curve25519-dalek crate beneath it is a fork; see
  [How it is built](#how-it-is-built).
- Keys and session state are kept in the PDDB, the Precursor's encrypted
  storage, which your unlock PIN opens when the device starts.
- Connections to Signal's servers accept only two root certificates,
  both Signal's own, and not the public certificate authorities.

Known weaknesses:

- sigchat accepts a contact's new identity key and tells you nothing.
  Signal's apps show that the safety number has changed. sigchat cannot
  show or compare safety numbers at all.
- Whoever has the unlocked device, or the device and its unlock PIN, has
  the account's keys and can read and send as you. The remedy is to
  remove the device under Linked devices in Signal on your phone. That
  stops the device from connecting. It does not change the account's
  identity key, which the device held as well.
- sigchat keeps the account in the storage's system basis only. Builds
  of `main` from before 27 December 2026 wrote it into whichever PDDB
  basis was unlocked last, so a device that used one with a second basis
  open may hold Signal data there. This version says so and does not use
  that data; see
  [FAQ.md](FAQ.md#what-does-signal-data-lies-in-the-pddb-basis-mean).
- The time server's answer in the clock check is not authenticated, so
  whoever controls the network can choose the time it offers;
  [FAQ.md](FAQ.md#why-does-sigchat-ask-change-the-clock) says within
  which limits, and when sigchat asks you first.
- sigchat writes a log to the serial port, and whoever reads it learns
  when you write and how much; [The serial
  log](docs/ARCHITECTURE.md#the-serial-log) says what else it holds.
- The changes sigchat makes to other projects, listed in
  [docs/FORKS.md](docs/FORKS.md), have had no independent review either.
- Signal does not support unofficial clients, and a change to its
  servers can break sigchat without notice. The Signal libraries it
  uses date from April 2026.

If you linked a build from before this version: such a build stored
every message on the device, and by the source it removed your
account's registration lock and made your number findable each time it
connected. Wipe it, and look at "Registration Lock" and "Who can find
me by number" in Signal on your phone.

Use sigchat to experiment, not for conversations that matter.

To report a vulnerability, use "Report a vulnerability" on the Security
tab of this repository. If that is not available, open an issue that
says only "security contact requested". Do not put details in a public
issue.

## How it is built

A Precursor is built so that its owner can inspect what it runs.
sigchat tries to extend that to a messenger: a Signal client in which
the part that is new is small enough for one person to read. It does
not implement the Signal protocol. The protocol and its cryptography
come from Signal's own
[libsignal](https://github.com/signalapp/libsignal), reached through
the Whisperfish project's
[presage](https://github.com/whisperfish/presage) and
[libsignal-service-rs](https://github.com/whisperfish/libsignal-service-rs).
What sigchat adds is in a few crates of its own: storage in the PDDB, a
network layer that works without tokio, the usual Rust async runtime,
and the user interface. With everything it depends on, the program is
built from a few hundred crates.

sigchat needs changed versions of four projects: xous-core, presage,
libsignal-service-rs and curve25519-dalek. For each it uses a fork,
kept under [github.com/tunnell](https://github.com/tunnell): the
original at a fixed commit plus a few commits, more for xous-core than
for the others. libsignal itself is not changed.
[docs/FORKS.md](docs/FORKS.md) says what each fork changes and why, and
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) how the parts work
together, what is stored and what is trusted.

## Documentation

- [BUILDING.md](BUILDING.md): building, hosted mode, flashing, linking.
- [FAQ.md](FAQ.md): using sigchat, and what its messages mean.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
  [docs/FORKS.md](docs/FORKS.md): how sigchat is built up, what it
  stores, what it trusts, and what it changes in other projects.
- [tests/README.md](tests/README.md): how sigchat is tested and what a
  release has to pass.
- [CONTRIBUTING.md](CONTRIBUTING.md): how issues, pull requests and
  commit messages should read. Code written with an agent is welcome if
  you say so and can explain it; text written by one is not, except in
  a collapsed block of a pull request or an issue.

Bugs and ideas go to the
[issue tracker](https://github.com/betrusted-io/sigchat/issues).

## Licence

sigchat's own source is offered under AGPL-3.0-only or Apache-2.0, at
your choice (`SPDX-License-Identifier: AGPL-3.0-only OR Apache-2.0`).
The texts are in [LICENSE-AGPL](LICENSE-AGPL) and
[LICENSE-APACHE](LICENSE-APACHE).

A built sigchat contains libsignal, which Signal licenses under
AGPL-3.0, so the AGPL applies to the program as a whole. The Apache-2.0
option is there so that parts of sigchat that do not depend on
libsignal can be reused in other Xous projects.

## Earlier work

The sigchat code of 2023 and 2024 is kept on the branch
[legacy](https://github.com/betrusted-io/sigchat/tree/legacy) of this
repository, as is the [first prototype](https://github.com/tunnell/xous-signal-client)
based on this branch that resulted in linking being successful.
The releases v0.1 to v0.4 are in the [earlier repository](https://github.com/tunnell/xous-app-signal/releases).
