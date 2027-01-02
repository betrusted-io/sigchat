# Architecture

For someone who wants to read or change the code: the processes and
crates, how a message travels, what is stored, and what you trust when
you run sigchat.

## Processes

Xous is a microkernel: the network, the screen and the storage are
separate processes that answer messages. sigchat is one more process
beside them. Its crates, the Signal libraries and the TLS library are
all linked into it, so a fault in any of them is a fault in the process
that holds the account's keys.

The Signal libraries are three, one on top of the other. libsignal,
Signal's own, does the cryptography of the protocol.
libsignal-service-rs, whose crate is called libsignal-service, speaks to
Signal's servers. presage uses both to act as a client: it links,
receives and sends.

In the diagram, `gam` is the service through which apps draw on the
screen and get keys, `modals` shows dialogs, and `trng` hands out random
numbers from the hardware. A `Cmd` is an order from the main thread to
the worker, and an `Event` is what the worker reports back.

```
  sigchat process                             Xous services
  +--------------------------------------+
  | main thread: screens, keys           |--- gam, modals     screen, dialogs
  |     Cmd down, Event up               |
  | worker thread: presage, libsignal    |--- pddb            encrypted storage
  |     frames, HTTP requests            |--- trng            random numbers
  | network threads: WebSocket, TLS      |--- net, dns        TCP/IP, names, time
  +--------------------------------------+
         every thread                      --- log             serial log
```

TLS ends inside sigchat. The network services see two things in the
clear: the names of the servers, and the time request of the
[clock check](#the-clock) with its answer. Everything else that sigchat
sends and receives passes through them encrypted.

In hosted mode the same processes run as programs on Linux.

## Crates

The crates are `sigchat`, `xous-signal-worker`, `xous-net-bridge`,
`presage-store-pddb` and `xous-pddb-ipc`;
[crates/README.md](../crates/README.md) has a table of what each is for.
They all run in the sigchat process. The split is for reading and
testing, not for protection:

- The user interface is synchronous and must not wait for the network,
  while presage is async. So presage has a thread of its own, and the
  interface reaches it only through the types `Cmd` and `Event`
  (`xous-signal-worker/src/cmd.rs`).
- Storage and network are behind traits that presage and
  libsignal-service define, so each can be tested without a device. The
  worker's tests run the real presage against a made-up server inside
  the test (`xous-signal-worker/src/send_test.rs`).
- `xous-pddb-ipc` spares the store a dependency on xous-core's `pddb`
  crate and all that it pulls in. `sigchat` itself does use that crate.

[FORKS.md](FORKS.md) says what is changed in the Signal libraries and in
the kernel fork, xous-core.

## An incoming message

1. A reader thread (`xous-net-bridge/src/ws_pump.rs`) takes a frame from
   the TLS connection to `chat.signal.org` and puts it in a channel.
2. libsignal-service decodes the envelope. The server is not told yet
   that it has arrived.
3. presage has libsignal decrypt it and passes it on. It stores what it
   learns about the sender (contact, profile key, group), not the
   message.
4. The worker (`process_received` in `xous-signal-worker/src/lib.rs`)
   reduces it to sender, text and time and sends an `Event::Message`.
   For a picture, a file, a sticker, a poll or a contact, `describe.rs`
   puts a line in the text that names it, at most eight for a message
   and then one that says how many more there are. Content that leaves
   no text, such as a reaction, stops here.
5. A small thread in `sigchat` queues the event and wakes the main loop.
6. The main loop (`handle_worker_event`, `deliver_message`) shows it. If
   the sender's name is not known yet, the first message from that
   sender since the start is held for up to five seconds while the
   profile is fetched. A sender you have not accepted goes to the
   message requests, of which at most 20 are kept.
7. When nothing has arrived for a second, when the server says that its
   queue is empty, or when a message that can be read brings those that
   wait to 30 or more, the worker writes the changed sessions and group
   keys to the PDDB and then acknowledges the messages
   (`save_and_answer`). It does the same when the connection ends. It
   waits while a message is still in step 3, where a new group is
   fetched over the network. The server deletes a message only when it is
   acknowledged. If the save fails, or if the storage failed while a
   message was decrypted, the worker answers with an error and the server
   keeps the message. What the storage failed on is also taken back in
   memory, so that it can be read when it comes again with the next
   connection. A message that was read before is then refused by
   libsignal as a duplicate, as long as its session was saved or is still
   in memory. After a stop before the save it is shown again. Once the
   storage has failed on a message, a later one that cannot be decrypted
   stays on the server too until the next connection: it may need the
   group key that came with the first.

The main loop keeps up to five messages for each conversation in memory
and 50 in all, and up to five for each open message request. At a limit
the oldest read message goes first, then the oldest unread one, and one
that is still being sent only if there is no other.

## An outgoing message

1. Enter in a conversation reaches `handle_compose`. A line that was
   typed elsewhere, in whole or in part, is not sent: `sigchat/draft.rs`
   keeps each typed key with the conversation that was open. Otherwise
   the message is shown as "sending", and a `Cmd::SendMessage` goes to
   the worker.
2. The worker saves and acknowledges what arrived before, unless a
   message is still being handled. Then it calls presage, with its
   receive stream kept open and not read meanwhile; what arrives waits
   in a queue. For a first message to someone, libsignal-service fetches
   that person's prekeys, public keys left on the server so that others
   can write first, and starts a session. libsignal encrypts, which
   changes the session. The identity key of a new contact and the
   changed session are written to the PDDB before the message leaves.
   The session is written each time the message is encrypted: once for
   each device of that person, and again if the server wants it for
   other devices or without the seal that hides the sender. If a record
   cannot be written, nothing is sent.
3. One send is two requests: the message to the other person, then a
   copy for the account's own other devices. sigchat keeps two
   WebSockets to Signal, one signed in and one not. The copy goes over
   the first, and so does the message, unless the contact's profile key
   is known; then it goes over the second, which does not tell the
   server who sends. On each, a reader and a writer thread share the
   connection behind a lock. The reader waits for data without the lock
   and takes it only to read, for ten milliseconds at most when nothing
   is there, so a write leaves almost at once.
4. When the server has accepted the message, and the copy is made or has
   failed, the display changes to "sent". The session with the other
   devices is written before the copy leaves; if that fails, only the
   copy is missing. A delivery receipt from the person written to changes
   the display to "delivered".

If the connection closes during a send, the worker tries up to six
times, with growing pauses, and with the same time stamp. If the server
had taken the message before the connection closed, the other person
gets it twice. If the last attempt fails the same way and any of them
had got to the message, the worker waits 30 seconds for that person's
delivery receipt before it reports "NOT CONFIRMED". It reports only when
nothing has arrived for a second and no message is being handled, and
one of three things is true: the server has said on this connection that
its queue is empty, the connection is a minute old, or the 30 seconds
ended five minutes ago. So a receipt that the server still holds is
normally read first. Each new connection starts the first two anew, but
not the third. While no connection can be opened, the report comes after
20 failures in a row, or when the app is told that Signal refuses the
device. The worker waits in the same way after an attempt that gets no
answer within four minutes, and does not try again. The four minutes
cover the copy too: if only the copy gets no answer, the message ends as
"NOT CONFIRMED" although the server has it. Any other end is reported at
once: "NOT SENT" if the server refused the message, no attempt got to it
or a record could not be written first, and "NOT CONFIRMED" if it may
have arrived. The second also holds when the connection or the server
failed on the request for that person's keys, or when an attempt took
the four minutes before it came to the message: the library reports
these as it does for the message.

## When something fails

- No connection: the worker opens the receive stream again with growing
  pauses, after 20 failures every two minutes, and at once when the user
  sends. A connect that gets no answer is given up after two minutes for
  each address of the server.
  Until the network service has had its first address since the boot, a
  pause ends within a second of that address, and the app is told only
  after nine failures.
- Signal refuses the device (it was removed, or was offline too long):
  the worker tries every ten minutes and the app says so.
- The storage failed while a message was decrypted: the server keeps the
  message, but sends it again only on a new connection. So the worker
  opens one as soon as the old one is a minute old, no message is in
  hand and nothing has arrived for a second. Each time a message stays
  again, it waits twice as long, up to an hour. The pause is a minute
  again once the server says that its queue is empty, or the connection
  ends, and nothing has stayed on it. The app is not told. A message
  that was read and only could not be saved does not count as one that
  stayed: it waits for the next connection that comes anyway. If a
  record can never be read, such as a contact's key on a damaged page,
  this goes on once an hour for as long as the server keeps the message.
  libsignal keeps the keys of a contact's last five turns in a
  conversation. If more have passed meanwhile, the message cannot be
  read any more; it is acknowledged and lost.
- A panic in the Signal task: the worker logs the place, reports "Signal
  stopped", and starts the task again after a pause that grows from 2
  seconds to 5 minutes. The message in hand at that moment is
  acknowledged, even if the save just before failed, and is lost. A
  panic inside a send only ends that send, as "NOT CONFIRMED".

## What is stored

Everything sigchat keeps is in the PDDB, which encrypts it; sigchat adds
no encryption of its own. `<id>` is `aci` or `pni`, the two identities
of a Signal account: `aci` stands for the account itself, `pni` for its
phone number.

| Dictionary | Keys | Content |
|---|---|---|
| `signal.state` | `registration`, `aci_identity_key_pair`, `pni_identity_key_pair`, `sender_certificate`, `master_key` | The account: phone number, identifiers, server password, private identity keys |
| `signal.protocol.<id>.session` | the contact | Session state |
| `signal.protocol.<id>.identity` | contact and device number | Contacts' identity keys |
| `signal.protocol.<id>.prekey_bundle` | `all` | One-time prekeys |
| `signal.protocol.<id>.signed_prekey`, `.kyber_prekey`, `.kyber_meta` | numbers | The other prekeys and their use |
| `signal.protocol.<id>.sender_key` | sender, device and distribution | Group keys |
| `signal.contacts`, `signal.profile_keys` | account identifier | Names, numbers, profile keys |
| `signal.profiles`, `signal.profile_avatars` | a hash | Profiles and pictures |
| `signal.groups`, `signal.group_avatars` | the group's master key | Groups and pictures |
| `signal.request_state` | account identifier, or one derived from the group's master key | One letter: accepted; earlier builds also stored rejected |
| `sigchat.dialogue` | `boot`, `overview`, `lookup`, `thread` | An empty record for each kind of screen opened, made by the chat library; no messages |

Messages are not stored. Builds before version 1.0.0 wrote every
message to `signal.threads.<hash>` and sticker packs to
`signal.sticker_packs`; this version leaves such records alone and can
only delete them with a wipe.

A session, a prekey or a sender certificate that does not decode, as an
interrupted write can leave it, is logged and read as absent, so that a
new one can be made. Reading does not delete it. An error of the PDDB
stays an error, and so does a damaged registration or identity key. A
message from a contact whose stored key does not decode is acknowledged
and lost. If that key is on a page that cannot be read, or if the
registration does not decode, the message stays on the server. Nothing
can be sent to a contact whose key does not decode or cannot be read.

When you change this:

- A linked device holds data in these formats. A change to a dictionary
  name, a key or an encoding has to read what is already there, or users
  must link again.
- What a received message changes, session state, group keys and the use
  of a prekey, is kept in memory first. It is written before a send and
  after one that the server accepted, when it says that its queue is
  empty, when nothing has arrived for a second, when 30 messages wait to
  be acknowledged, and when the connection ends, but never while a
  message is being handled. After a power cut before that, the server
  sends the messages again. A write that fails is tried again at the
  next of these moments, but at most once a minute while the connection
  stands.
- The order is group keys, sessions, prekeys. A group key comes with a
  message that changes a session, and a used prekey is needed until its
  session is stored. So a group key that cannot be written holds back
  the sessions of its sender, and the prekeys wait too. After a stop in
  between, a message that is sent again finds what it needs or is a
  duplicate. A stop between the last two leaves a used one-time prekey
  in storage for good.
- A send does not wait for a message that is still being handled, such
  as the first one of a group that is being fetched. It writes only the
  records of the person written to, and for the copy those of our own
  account. So one case is left: if the message in hand comes from that
  person, or from our own phone, its session is written with the send,
  and a power cut before the message is shown loses it.
- A send writes each record before the message that needs it leaves. A
  message must not leave before its session is stored: after a power cut
  the next one would be encrypted from the old session, and the other
  side would refuse it as a duplicate. Only a sender certificate that
  cannot be written stops no message, because it can be fetched again.
- "Wipe and quit" first ends the worker, then deletes every dictionary
  whose name begins with `signal.` or `sigchat.` in every basis that is
  open, lists again, and says "wiped" only when none is left. While the
  system basis is locked it deletes nothing and says so.
- Every request of the store names the system basis, `.System`. Builds
  of `main` from before 27 December 2026 named none, and the PDDB then
  writes to the basis that was opened last. So the app looks into the other open bases when it comes to the
  front and before a link. If a `signal.` dictionary there holds a key, it
  says so. It refuses a link when the system basis has no account and
  such data is open, and when the system basis is locked.
- Deleting a message request deletes the group, and the contact, profile
  key and profile of its senders and the group's members, unless an
  accepted conversation or group or another open request needs them.
  Sessions, identity keys and sender keys stay.
- A contact from the phone's own list has no profile key. If it has a
  name, a contact made from a message does not replace it, and it stays
  when a request is deleted.
- `sigchat.dialogue` is written by xous-core's chat library, which names
  no basis, so it can still appear in a second one. Builds of `main` from
  before 27 December 2026 used the contact's identifier as its key;
  those records stay until a wipe.
- A record of at least one page of 4064 bytes is overwritten in place, a
  page at a time, if the new value is not shorter and fits the space the
  PDDB has reserved for the record. If that is interrupted, a record of
  several pages can be part new and part old. If it still decodes,
  nothing notices.
- Any other record is deleted and created again. A record shorter than a
  page shares its page with others, and if that page cannot be read, an
  overwrite in place stops the whole PDDB. A shorter value would
  keep the old end, because a write never truncates. A record that
  outgrows its space must not grow in place: after a restart the PDDB
  can place a new large record directly behind the last one, and the
  growing record would then overwrite it without an error.
- Without the feature `pddb-real` the store is in memory only and is
  gone when the app ends. With it, if the PDDB service cannot be reached
  at start, there is no store and sigchat refuses to link.

## Trust

### The connection

TLS is rustls 0.22.4, with version 0.17.7 of ring as ported by the Xous
project. TLS 1.2 and 1.3 are accepted. This version of rustls is old,
and there are published advisories against it and its certificate
library whose fixes it cannot take. `deny.toml` lists each one with the
reason why it is thought not to matter here.

For every Signal server sigchat accepts only the two root certificates
in `xous-net-bridge/certs/signal-production.pem`, not the public
certificate authorities:

- Signal's RSA root of 2022, valid to January 2032.
- Signal's Ed25519 root of June 2026, valid to June 2036.

In December 2026 Signal's own library began to trust a third root, with
a post-quantum key (ML-DSA-87; libsignal commit `86b765e06`). sigchat
leaves it out because rustls
0.22.4 with ring cannot verify such signatures. If Signal's servers move
to that root alone, sigchat stops connecting until its TLS library is
replaced. Which root the servers use today has not been checked.

### The account

sigchat is a linked device and leaves the account to the phone. It
sends no account settings to Signal's server and does not answer when
another device of the account asks for contacts, keys or the block
list.

### Contacts' identity keys

sigchat trusts the first identity key it sees for a contact, as Signal's
apps do. When that key changes, it accepts and stores the new one and
tells you nothing. The setting is `OnNewIdentity::Trust` in
`presage-store-pddb/src/lib.rs`. A changed key usually means a new phone,
but it is also what happens when someone, the server included, gets
between you and the contact. No screen shows or compares safety numbers.

### The clock

TLS needs the right time to judge certificates, and messages carry the
device's time, so at each start on the device `sigchat/clock.rs` checks
the system clock against a time server whose answer is not authenticated;
[FAQ.md](../FAQ.md#why-does-sigchat-ask-change-the-clock) says what it
changes and when it asks.

### The serial log

The device writes a log to its serial port, in clear text. By default
the sigchat process writes:

- when a message was sent or received, its direction and its length
- the last four characters of account identifiers, phone numbers and
  usernames
- names of PDDB dictionaries, sizes, times, durations and errors
- the servers contacted and the start of each request path

It does not write message text, contacts' names, the device name, typed
keys or the link address, the text inside the QR code. Where a text would
stand, the log has its length.

Someone who reads the log still learns when you write and how much.

- The cargo feature `verbose-pii` of the `sigchat` crate puts back the
  text, contacts' names, the device name, whole identifiers and typed
  keys. The feature `link-uri-uart`, made for automated tests, prints
  the link address; whoever reads it while you link can attach your
  sigchat to an account of theirs. Use neither in a build for yourself.
- The feature `timing-marks`, made for measuring, adds the time stamp of
  each message and of every other envelope that comes in, such as a
  receipt or a typing notice, with a clock in milliseconds at each step
  of its way (`perf/mark:`). No mark says that a message of yours
  leaves. If nothing came in during the two seconds before, and the
  contact has a session, look after `send-taken` for the first write of
  a session, `PddbBackend::put` with the dictionary
  `signal.protocol.aci.session`. The next line `dequeued frame` of kind
  Binary is the message. `send-returned` comes only when the server has
  answered the message and the copy, and `send-saved` after the save
  that follows. If something did come in, the save before the send
  writes sessions of its own after `send-taken`, and the answers to the
  server are Binary frames too and can come before the message.
- The filter for typed keys, for identifiers inside error texts and for
  the Signal libraries' own messages (`sigchat/log_filter.rs`) works only
  on the device. A hosted run prints typed keys in its terminal.
- One of the Signal libraries' own messages is the link address. On the
  device it is held back unless the feature `verbose-upstream-logs` is
  on; a hosted run prints it.
- It covers only the sigchat process. The keyboard service logs keys that
  are typed in over the serial port, the unlock PIN included, and, with
  the Braille layout, every key pressed.

### Everything else

- libsignal for the protocol, and the forks in [FORKS.md](FORKS.md).
- Xous and the hardware, which supply the random numbers (the `trng`
  service) and the PDDB's encryption.
- Signal's server, for delivery. It sees your account, your network
  address and when you connect, but not what you write.
