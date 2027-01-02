# Using sigchat

For someone who has sigchat running, on a Precursor or in hosted mode.
The [README](README.md) says what it can and cannot do, and
[BUILDING.md](BUILDING.md) how to install it.

Most of the dialogs described here have been seen in hosted mode and
read in the source, not on a Precursor's screen, so what you see may
differ in detail.

## First use

1. Open sigchat: the centre key, "Switch to App...", "sigchat". The
   first screen shows "(not linked)".
2. If the question "sigchat: Change the clock?" comes up on a Precursor,
   see [below](#why-does-sigchat-ask-change-the-clock). If you are not
   sure, choose No.
3. [Link sigchat to your account](#how-do-i-link-sigchat-to-my-account).
   This uses your real Signal account; the [README](README.md#security)
   says what that means.
4. The conversation list is empty at first: sigchat gets neither your
   contacts nor your earlier messages.

For the first message, take the way that was seen on a Precursor, with
earlier builds:

1. Ask someone you have already written to in Signal to write to you.
   The message appears in the list as a
   [message request](#what-is-a-message-request), marked with `?`.
2. Up and down choose it, and right or Enter opens it.
3. Press right to accept.
4. Type your answer, and Enter sends it. F2 goes back to the list.

[How do I write to someone new?](#how-do-i-write-to-someone-new) has the
other ways.

After each start sigchat shows its first screen, with your own phone
number in full once it is linked. Enter or F2 leads to the list, and no
key leads back. From then on, trouble with the connection is shown in the
line at the top.

## Linking

### How do I link sigchat to my account?

You need a phone with Signal on it, and the Precursor must be on Wi-Fi
(in hosted mode: the computer on the network).

1. Press F1. In the list, move to "Link new account" and press Enter to
   mark it, then move down to "Okay" and press Enter.
2. Give the device a name. Your phone will list it under that name. The
   suggestion is "xous".
3. Wait for the QR code. On the phone, open Signal's settings, then
   Linked devices, then link a new device, and scan the code.
4. Press a key on the Precursor to close the code, and wait. Linking can
   take a few minutes after the scan, so leave the device switched on.
   When it is done, sigchat shows the conversation list and, briefly,
   "Linked to Signal account" at the top.

### Linking failed. What now?

sigchat says "Failed to link this device". Try again; a failed attempt
cleans up after itself. Common causes:

- The code expired. Scan it soon after it appears.
- The account already has five linked devices, which is Signal's limit.
  Remove one on your phone.
- There is no [connection](#sigchat-does-not-connect-what-can-i-check).

If sigchat says that settings from a previous link are still stored, use
["Wipe and quit"](#how-do-i-remove-my-account-from-the-precursor) in the
F1 menu, as it tells you, and link again.

### What does "Signal refuses this device" mean?

Usually that the device is no longer linked to your account. Either
somebody removed it on your phone, or Signal removed it because it was
offline too long. By the source of Signal's server, read in December
2026, a linked device may be offline for 45 days. The message appears once the server has refused the device several
times over at least three minutes. Nothing is deleted.

Look under Linked devices in Signal on your phone:

- If the device is still listed, wait. sigchat tries again every ten
  minutes and says so when Signal accepts it.
- If it is not listed, press F1 and choose "Link new account". sigchat
  asks "Link again?". Yes does the same as
  ["Wipe and quit"](#how-do-i-remove-my-account-from-the-precursor): it
  deletes everything sigchat has stored and closes it. Restart the
  Precursor and link as above. If sigchat says "Already linked." instead, it has been
  restarted in the meantime: wait until the message about the refusal
  comes back.

### What does "Signal data lies in the PDDB basis" mean?

The Precursor's storage, the PDDB, can hold several separately locked
parts, called bases. sigchat keeps your account in the system basis, the
one your PIN opens. Builds of `main` from before 27 December 2026 wrote
into the basis that was unlocked last. If you used one with a second
basis open, part of the account or all of it may lie there. sigchat
looks when it comes to the front and when you link, tells you once, and
neither uses, moves nor deletes that data.

- If the message says that the system basis has no account, the account
  is only in the other basis, and sigchat does not link while that basis
  is open. Lock it and link again, or delete the data with "Wipe and
  quit" and then link.
- If it says that the data "also" lies there, your account in the system
  basis is in use. Do not choose "Wipe and quit" to clean up: it deletes
  that account too.
- If messages fail after that second notice, the newer part of the
  account lies in the other basis, and there is no safe way to join the
  two. Remove the device under Linked devices in Signal on your phone,
  unlock the other basis, choose "Wipe and quit", restart the Precursor
  and link again.

sigchat does not report the empty records that such a build left for
each conversation opened with a second basis open. Their names are the
contacts' identifiers. A wipe with that basis open deletes them.

### What does "The system basis is locked" mean?

Your account is in the system basis, so sigchat can neither read nor save
anything, and it does not link. Restart the Precursor and enter your PIN.

## Keys and menus

### What do the keys do?

| Key | What it does |
|---|---|
| F1 | Account and settings |
| F2 | Conversation list |
| F3 | New message, by username |
| F4 | Help |
| Up, down | Move through the list, or through the messages of a conversation |
| Right | Open the selected conversation |
| Enter | Open the selected conversation, or send what you typed |
| Left | sigchat's own menu, but not after you typed something or pressed Enter; see below |
| Centre key | The system's main menu |

The newest conversation is at the bottom of the list, and Enter opens it
unless you have selected another. In a
[message request](#what-is-a-message-request) the arrow keys answer it.

### What is in the menus?

F1 opens "Account and settings": "Profile info" shows your phone number,
the device name and your account identifier; "Link new account" and
"Wipe and quit" are described on this page. Each is marked with Enter
and started from the "Okay" row below.

A question with Yes and No works like that list: move to the answer,
press Enter to mark it, then move down to "Okay" and press Enter. No is
marked at first, so Enter on "Okay" alone answers No.

The left arrow opens a menu with "Conversations...", "Link device" and
"Close menu". "Link device" does the same as "Link new account" under
F1. After you type something or press Enter, the left arrow does nothing;
press up, and it opens the menu again. By the source, no key moves the
cursor in the line you type: to correct a word, delete back to it.

## Messages

### How do I write to someone new?

Ask the person to write to you, or write to them from your phone once;
the conversation should then appear in sigchat (the second way has not
been tried with this version). If your phone knows only the person's
phone number, the conversation does not appear yet. It appears when
they answer, as a [message request](#what-is-a-message-request).

Or press F3 and enter a Signal username, such as `name.1234`, or an
account identifier, a code of 36 characters such as
`01234567-89ab-cdef-0123-456789abcdef` that sigchat shows under "Profile
info" and Signal's own apps do not show. A phone number does not work.
While sigchat looks a username up it shows "Looking up" and takes no
message; the conversation opens when the name is found. If you press F2
meanwhile, it does not open; press F3 and enter the name again.
Usernames have not been tried on the device.

### What is a message request?

A first message from a person or group arrives as a request, marked with
`?` in the list. This includes people you already know, until you write
to them from sigchat or, once it is linked, from your phone. Writing
from your phone does not count if the phone knows only their phone
number.

Open the request, then press right to accept it, down to delete it, or
up to see who is asking. Replying to a person also accepts. The screen
says that accepting shares your name and photo; in this version that
happens when you first write to the person, not when you accept. Before a
request is deleted sigchat asks, with No selected first. The name and
profile that came with it are then deleted too, unless another open
request, or a conversation or group you accepted, needs them. The keys of
the encryption stay, and they are stored under the sender's identifier.
The sender is not told and can write again: sigchat cannot block anyone.
It keeps at most 20 open requests and drops the oldest for a new one.

### Why do I see `uuid:` and some letters instead of a name?

sigchat does not know the name yet. It takes the name from the sender's
Signal profile, which it fetches when a message from them arrives. If
that fails, you see the phone number if sigchat has it, or `uuid:` and
the first eight characters of the account identifier, and sigchat does
not ask again for that person until it is restarted. If the profile
came back without a name, sigchat asks again when that person next
writes, and the name can appear one message later.

sigchat does not ask your phone for your contacts, so do not expect the
names you gave people there.

### Where are my older messages?

sigchat shows up to five messages for each conversation and 50 in all,
and keeps no message on the device. A sixth message in a conversation
pushes out the oldest one there that you have read, or the oldest unread
one if you have read none. A busy conversation can take a message from
another one only when there are 50 in all, and then too the read ones go
first. After a restart the list is empty until something new arrives, and
requests you had not answered are gone from it too.

A conversation leaves the list with its last message, and comes back with
the next one. While a conversation is open, more than five messages can
stand on the screen; when you open it again, only those that sigchat
still holds are there.

### Why did a message not arrive?

- It was a reaction, a story or a call. sigchat shows nothing for those.
  For a picture, a file, a voice note, a sticker, a poll or a contact it
  shows a line, such as `[photo, 81 kB]`. Look at the rest on your phone.
- It is waiting as a message request.
- sigchat is not [connected](#sigchat-does-not-connect-what-can-i-check).

Messages to a group are shown, but you cannot reply to them.

### Why is a long message cut?

By the source, there are two limits. What does not fit on one screen is
not drawn, and nothing marks that. Apart from that, sigchat keeps about
2900 characters of a message from someone else or from your phone, fewer
in scripts other than Latin, and then ends it in "…". The first limit has
not been tried; a unit test covers the second.

### How do I notice a new message?

By the source:

- The device vibrates twice, whichever app is open. It does not vibrate
  for a [message request](#what-is-a-message-request), so look at the
  list for those.
- In the list, a conversation with unread messages has a `*` before its
  name and their number in brackets, such as `(2)`.
- The line at the top of sigchat ends in the number for all
  conversations, such as `(2 unread)`. Requests are not counted there.

### What do the marks on my messages mean?

| In a conversation | In the list | Meaning |
|---|---|---|
| "sending" | sending | On its way, no answer yet |
| one check mark | sent | Signal's server has it |
| two check marks | delivered | The other person's device has it |
| cross, "not sent" | NOT SENT | Refused, or it never left |
| "? not confirmed" | NOT CONFIRMED | No answer came or the server had a fault, it may have arrived |

sigchat never shows whether a message was read. A message has left about
2 seconds after Enter (measured on one Precursor with a measuring build
of December 2026), and the mark for sent comes once Signal's server has
taken it. sigchat saves the state of the encryption before the message
leaves; the measured build saved it afterwards, so it can take longer
now. A message marked "not confirmed" may have arrived: the connection
broke at the wrong moment, or Signal's server had a fault or gave no
answer for four minutes. Ask before you send it again. If it did arrive,
the mark can still turn into "delivered".

### What does "Not sent, may not be for this chat" mean?

Xous has one input line for all apps, and what you typed stays in it when
you open another conversation. sigchat sends a line only if you typed all
of it in the conversation in which you press Enter. Otherwise it sends
nothing and shows the text under this notice; type it again if you want
to send it. The notice is still there when you open the conversation
again, until you send a message in any conversation, another line is
refused or sigchat restarts.

On the list, Enter opens the selected conversation, and a line that was
already typed appears there under the same notice. On the first screen
and during a username lookup, Enter drops the line without a notice.

sigchat can also refuse a line that was right, for example once after you
began it in sigchat and erased it in another app.

## Connection and clock

### sigchat does not connect. What can I check?

The first screen shows "signal status", which should go from "connecting"
to "connected". Before sigchat is linked it shows "off".

- Wi-Fi is set up in the system, not in sigchat: in Shellchat, the
  system's command line, with the commands in
  [BUILDING.md](BUILDING.md#wi-fi), or in the main menu under
  Preferences, "WiFi settings", which has not been tried here.
  `wlan status` shows whether you are connected. The Precursor sees only
  2.4 GHz networks.
- If the [clock](#why-does-sigchat-ask-change-the-clock) is far off, every
  connection fails, because Signal's certificate looks invalid. With a
  clock that is behind, the serial log says
  `invalid peer certificate: NotValidYet`.
- "Receive: no connection to Signal, still trying" means that sigchat
  has been offline for some minutes. It tries again every two minutes,
  and at once when you send something. You need not restart it. An
  attempt to connect that gets no answer is given up after two minutes
  for each address.
- "Receive: Signal stopped, starting it again in ... s" means that the
  part of sigchat that talks to Signal ran into a fault and is started
  again by itself. A message that arrived at that moment can be lost.
  If the line keeps coming back, restart sigchat and
  [report it](#reporting-a-bug).
- Any other line that begins with "Receive:" means that the connection
  has just failed or closed. sigchat tries again by itself within half a
  minute, and the line goes away when it succeeds. A line that begins
  with "Send:" says why a message is marked "not sent" or
  "not confirmed".

### Why does sigchat ask "Change the clock?"

At each start of a Precursor, sigchat compares the clock with time
servers of the public pool `pool.ntp.org`, whether or not you have
opened or linked it. If they differ by more than five minutes, it shows
both times and asks.

- Yes sets the clock to the network's time.
- No, which is selected at first, leaves the clock alone. sigchat does
  not ask again until its next start.

If sigchat [does not connect](#sigchat-does-not-connect-what-can-i-check)
after you answered No, the clock may really be wrong. Compare it with a
watch. If it is, set it by hand as described below, or restart the
Precursor and answer Yes.

The servers' answers are not authenticated. Whoever controls the network
can choose the time they offer, within limits: not before sigchat was
built, and not more than five years after that. So compare it with a
watch. The times are in UTC; allow for your time zone. If you are not
sure, choose No.

A clock that was never set is set without a question, and sigchat tells
you the new time. To set it by hand, open the main menu, then
Preferences, then "Set time".

While the servers give no usable answer, sigchat tries again, at least
every ten minutes.

### Why do the times end in Z?

They are in UTC, because the device has no time zone set or its zone is
UTC. Choose "Set timezone" in Preferences.

## Wiping

### How do I remove my account from the Precursor?

Press F1, choose "Wipe and quit" and answer Yes. No is selected at
first. This deletes the account, its keys, contacts, profiles and your
answers to message requests, and whatever messages an earlier build
stored, and it cannot be undone. sigchat then looks at what is left in
the storage that is unlocked. It says "Signal data wiped" only if nothing
is, and closes; restart the Precursor before you use it again. If it says
that the wipe is not complete, repeat it. If it says that nothing was
wiped because the system basis is locked, restart the Precursor, enter
your PIN when asked, and repeat it.

The wipe covers the storage that is unlocked at that moment. If you
ever used a build from before 27 December 2026 while another PDDB basis
was open, unlock that basis first, so that one wipe covers both.

The wipe does not tell Signal. Remove the device under Linked devices on
your phone as well.

A backup of the device that was made while it was linked still holds
the account: delete it, or make a new one after the wipe.

### What if I lose the Precursor?

Remove it under Linked devices on your phone. It can then no longer send
or receive as you. What is stored on it stays there, protected by the
unlock PIN that you enter when the Precursor starts. That includes the
account's identity key, which removing the device does not change.

## Reporting a bug

Open an issue at
[betrusted-io/sigchat](https://github.com/betrusted-io/sigchat/issues)
and say:

- which version you run. The first screen shows it after "sigchat v".
  The number does not change with every build, so add the commit you
  built;
- whether you use a Precursor or hosted mode;
- what you did, what you expected and what happened, with the exact text
  of any error.

Leave out phone numbers, account identifiers, your unlock PIN, passwords
and pictures of the QR code. Read the serial log before you attach it,
because it can hold private data; [The serial
log](docs/ARCHITECTURE.md#the-serial-log) says which.

Do not report a security problem in a public issue. The
[README](README.md#security) says how to report one.
