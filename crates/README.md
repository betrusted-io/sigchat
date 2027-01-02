# Crates

sigchat is one program, built from five crates. Four of them are
libraries that only `sigchat` uses.

| Crate | What it is for |
|---|---|
| [sigchat](sigchat/) | The program: screens, keys, message requests, the clock check, the log filter. Draws with the chat library of xous-core. |
| [xous-signal-worker](xous-signal-worker/) | The thread that runs presage: linking, receiving, sending, retries. |
| [xous-net-bridge](xous-net-bridge/) | TLS, HTTP and WebSocket over blocking sockets, in the form libsignal-service asks for. Holds Signal's root certificates. |
| [presage-store-pddb](presage-store-pddb/) | Storage: presage's storage traits, written against the PDDB, the Precursor's encrypted storage. |
| [xous-pddb-ipc](xous-pddb-ipc/) | A small client for the PDDB service. |

[docs/ARCHITECTURE.md](../docs/ARCHITECTURE.md) explains how they work
together, why they are separate, what is stored and what is trusted.
The changed versions of presage and the other libraries are not in this
repository; see [docs/FORKS.md](../docs/FORKS.md). What follows is what
you would not guess from the code of each crate.

## sigchat

| File | What it holds |
|---|---|
| `main.rs` | The main loop, the screens, sending and receiving as the user sees them, the wipe |
| `lib.rs`, `api.rs` | Wrappers around the chat library and the dialogs; message numbers |
| `store.rs`, `dialogue.rs` | The messages in memory and the conversation list made from them |
| `draft.rs` | The typed keys, and whether a line belongs to the open conversation |
| `msgreq.rs` | Message requests: which senders are accepted |
| `clock.rs` | The check of the clock at start |
| `log_filter.rs` | What reaches the serial log |

Cargo features:

| Feature | Effect |
|---|---|
| `hosted` or `precursor` | The target. One of the two is needed. |
| `pddb-real` | Stores in the PDDB. Without it, everything is in memory only. |
| `link-uri-uart` | Prints the link address, the text inside the QR code, to the log, for automated linking. |
| `verbose-pii` | Prints message text, names, whole identifiers and typed keys to the log; see [The serial log](../docs/ARCHITECTURE.md#the-serial-log). |
| `timing-marks` | Writes a line with a clock to the log at each step of a message, for measuring; see [The serial log](../docs/ARCHITECTURE.md#the-serial-log). |
| `verbose-upstream-logs` | Also prints the info lines of the Signal libraries, the link address among them. Has no effect in hosted mode, where they are not filtered. |

CI does not run clippy with `verbose-pii`. With that feature and `hosted`,
the clippy command of `t0` fails on two unused items in `log_filter.rs`,
because the unit tests that use them are left out.

The screen texts are in `locales/i18n.json` at the top of the repository
and, for many dialogs, in `main.rs`. `auto_i18n.py` puts the English text,
marked `*EN*`, where a translation is missing. Run it inside `locales/`, because it
rewrites every JSON file below the folder it is started in.

## xous-signal-worker

- `src/cmd.rs` defines the `Cmd` values that the thread accepts and the
  `Event` values it sends back.
- presage's `Manager` belongs to one task, `manager_task`, which either
  receives or carries out one operation, a send or a lookup.
- `src/refusal.rs` decides when refusals by the server mean that the
  device has been removed: five in a row, over at least three minutes.

## xous-net-bridge

- `src/http.rs` starts a thread and opens a connection for each request.
- `src/ws_pump.rs` gives each WebSocket a reader and a writer thread and
  connects them to async code by channels. tungstenite cannot read and
  write at once, so the two threads share it behind a lock. The reader
  waits for data without the lock and takes it only to read, so the
  writer need not wait for a frame to arrive.

## presage-store-pddb

The store writes through the trait `KvBackend`, which has these
implementations:

- `PddbBackend`, the real one. It needs the feature `pddb-backend`, which
  sigchat's `pddb-real` turns on.
- `NoBackend`, which answers every call with an error. sigchat uses it
  when the PDDB cannot be reached at start.
- `MockBackend`, in memory, for tests and for builds of sigchat without
  `pddb-real`.
- `BufferingBackend`, which wraps another one and collects the writes of
  one send.
- `SkipUnchanged`, which wraps `PddbBackend` and does not write a record
  whose stored bytes are already the new ones.

`src/redact.rs` has the functions that shorten identifiers and texts for
the log. The other crates use them too.

A linked device holds data in these formats. A change to a dictionary
name, a key or an encoding has to read what is already there, or users
must link again. The dictionaries are listed under
[What is stored](../docs/ARCHITECTURE.md#what-is-stored).

## xous-pddb-ipc

It has only the calls that `presage-store-pddb` needs, and spares the
store xous-core's own `pddb` crate, which brings many other services with
it.

The numbers and structures in `src/api.rs` are copies of those in
xous-core's `services/pddb/src/api.rs` and must stay equal to them.
Nothing checks this, neither the build nor the crate's tests. Compare
the two files whenever the xous-core fork moves.
