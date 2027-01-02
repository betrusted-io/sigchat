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

## What it does

| | |
|---|---|
| Account | linked from your phone; it cannot register one |
| Text with one person | read and write, with marks for sent and delivered |
| Groups | read only |
| First message from a person or group | arrives as a request that you accept or delete, even from people you know; no blocking |
| Starting a conversation | by username or account identifier, not by phone number |
| Messages kept | five for each conversation, 50 in all, none after a restart |
| Names | from Signal profiles; your phone's contacts are not fetched |
| Pictures, files, voice notes, stickers, polls, contacts | a line such as `[photo, 81 kB]`; look at the rest on your phone |
| Reactions, stories, calls, typing, read receipts | not shown |
| Edited, deleted and disappearing messages | stay as they first came |
| New message | the device vibrates, but not for a request |
| Language | English |

Other limits:

- A message longer than one screen is cut, and nothing marks the cut.
- What you write on your phone to someone whose phone number is all
  your phone knows does not appear in sigchat.
- A power cut can still lose a message: one of yours that is being sent,
  or one from the same person or your phone that is being read in while
  you write. So can a fault in sigchat's Signal part.

## What was tested

On one Precursor, a conversation of twenty messages, ten each way: each
arrived once and in order, and the device stayed linked through the
update. In a build of December 2026 a message left about 2 seconds after
Enter; now it can take longer.

Not tried on a device with this version: linking, starting a
conversation, accepting a message request, a first message from someone
who has only your phone number, and a power cut in the middle of a
message. The [issue
tracker](https://github.com/betrusted-io/sigchat/issues) has the open
faults.

## Running it

There is no ready-made image. [BUILDING.md](BUILDING.md) has every
command, and [FAQ.md](FAQ.md) says how to use sigchat. Linking uses your
real Signal account and takes one of its five places for linked devices.

### Without a Precursor

In hosted mode Xous and sigchat run as ordinary programs on a Linux
computer, with the Precursor's screen in a window. You can look around
without an account, or link it and write messages. The account's keys
then lie unprotected in a file on your computer, so remove the linked
device on your phone when you are done.

### On a Precursor

You need a Precursor, a phone with Signal, 2.4 GHz Wi-Fi, a Linux
computer with about 30 GB of free disk, and a Raspberry Pi with the
Precursor debug board. That is the only way tried so far; there is also
one with only a USB data cable.

Flashing replaces the Precursor's system software and every app, the
password manager included. It does not write to your stored data, or to
the [loader, the gateware and the EC](BUILDING.md#words-on-this-page).
Make a backup and read [what to do first](BUILDING.md#before-you-flash)
and [how to go back](BUILDING.md#going-back). The return to the stock
system has not been tried.

## Security

Use sigchat to experiment, not for conversations that matter. Nobody
independent has reviewed it.

- sigchat accepts a contact's new identity key and tells you nothing,
  and it cannot show safety numbers.
- Whoever has the unlocked device, or the device and its PIN, can read
  and send as you. Removing the linked device on your phone stops it from
  connecting, but does not change the account's identity key, which the
  device also holds.
- The network's time is not authenticated;
  [FAQ.md](FAQ.md#why-does-sigchat-ask-change-the-clock) says what
  follows from that.
- The serial port gives out a log. It shows when you write and how much,
  [and some more](docs/ARCHITECTURE.md#the-serial-log).
- Signal does not support unofficial clients. A change to its servers can
  break sigchat without notice.

The protocol and its cryptography are Signal's own
[libsignal](https://github.com/signalapp/libsignal), unchanged but for a
fork of the curve25519-dalek crate beneath it. Keys are kept in the
PDDB, the Precursor's encrypted storage. Connections accept only
Signal's own root certificates.

Builds from before v1.0.0 stored every message. Reading their code showed
that they also removed your account's registration lock and made your
number findable. If you linked one,
[wipe it](FAQ.md#how-do-i-remove-my-account-from-the-precursor), and check
"Registration Lock" and "Who can find me by number" in Signal on your
phone. If you used it with a second PDDB basis open, a part of the storage
with its own password, read the
[FAQ](FAQ.md#what-does-signal-data-lies-in-the-pddb-basis-mean) before you
wipe.

To report a vulnerability, use "Report a vulnerability" on the Security
tab. If that is not available, open an issue that says only "security
contact requested".

## How it is built

sigchat is a few crates: storage in the PDDB, a network layer without
tokio, and the user interface. It reaches libsignal through the
Whisperfish project's
[presage](https://github.com/whisperfish/presage) and
[libsignal-service-rs](https://github.com/whisperfish/libsignal-service-rs).
These two, curve25519-dalek and xous-core are forks, each the original
at a fixed commit plus some commits.

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how the parts work
  together, what is stored and what is trusted
- [docs/FORKS.md](docs/FORKS.md): what each fork changes and why
- [tests/README.md](tests/README.md): how sigchat is tested
- [CONTRIBUTING.md](CONTRIBUTING.md): how to send a change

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
