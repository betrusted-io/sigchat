# sigchat

Unofficial Signal client for [Xous](https://github.com/betrusted-io/xous-core)
on [Precursor](https://www.crowdsupply.com/sutajio-kosagi/precursor).  The
previous sigchat branch used for collecting thoughts is available as the
branch called [legacy](https://github.com/betrusted-io/sigchat/tree/legacy).

**Prototype. Not for production use.**

Built on the Whisperfish Rust stack
([`presage`](https://github.com/whisperfish/presage),
[`libsignal-service-rs`](https://github.com/whisperfish/libsignal-service-rs),
and [`signalapp/libsignal`](https://github.com/signalapp/libsignal)) rather
than reimplementing the Signal protocol from primitives.

The driving project value is end-user verifiability: a user who buys a
Precursor should be able to read every line of Rust that ends up on their
device. The design therefore leans on upstream community-maintained code
(reused as-is or with small reviewable patches) and minimizes bespoke
Xous-specific glue.

---

## Feature support

Verified working on Precursor PVT2 hardware unless noted. Each
capability that maps to a Signal app feature is listed; the third
column says whether the gap is fundamental (hardware can't do it)
or a roadmap item (planned but not yet built).

### Messaging

| Feature | Status | Note |
|---|---|---|
| Link as a secondary device (QR scan) | ✅ | Boot, PDDB unlock, QR scan, decrypt ProvisionEnvelope, register, persist |
| Receive 1:1 text messages | ✅ | Near-instant once linked. Verified on hardware (2026-05-11) receiving DMs from multiple distinct senders. |
| Send 1:1 text messages | ✅ | Latency 1–4 min — Signal edge-server WS rotation race; transport refactor on roadmap |
| Conversation list (Home) | ✅ | Per-thread last-message + relative timestamp + unread indicator |
| Per-thread message view | ✅ | Optimistic-render compose; auto-mark-read on thread open |
| Group chats (read or write) | ❌ | Roadmap. Adds ~1 MiB of state per group + UI surface |
| Disappearing messages | ❌ | Body still displays but no timer indicator; sigchat doesn't honor the expire_timer (no auto-delete). Roadmap |
| Typing indicators | ❌ | Roadmap. Low priority |
| Read receipts (sending) | ❌ | Auto-mark-read on thread open updates UI state only; sigchat doesn't call any send-receipt API. Roadmap |
| Stories | ❌ | Out of scope. Built around media |

### Media + attachments

| Feature | Status | Note |
|---|---|---|
| Image / video / file attachments (send or receive) | ❌ | Out of scope. Display + storage budget too small for media-first UX |
| Voice notes | ❌ | Hardware: no microphone codec wired through Xous |
| Stickers | ❌ | Out of scope. Display is monochrome |
| Emoji reactions | ❌ | Inbound reactions arrive as DataMessages with empty body and are silently dropped at process_received. No outbound UI either. Roadmap |

### Calling

| Feature | Status | Note |
|---|---|---|
| Voice calls | ❌ | Hardware: no audio path on Precursor |
| Video calls | ❌ | Hardware: no camera, no codec |

### Account + profile

| Feature | Status | Note |
|---|---|---|
| Display name + phone number on Profile | ✅ | Read from registration data |
| Profile editing (name / picture / about) | ❌ | Roadmap. Read-only today |
| Username (`@alice.42`) on Profile | ❌ | No API to read one's own Signal username in our build (RegistrationData has no username field; Profile struct has no username field). The primary phone holds that state |
| Username lookup in "New chat" | ✅ | F1 → enter `name.42` → presage's `lookup_username` resolves to ACI; UI opens a Thread |
| Phone-number lookup in "New chat" | ❌ | Needs CDSI which requires boring-sys (BoringSSL) — disabled in this build because it can't target rv32-xous |
| Logout | ✅ | Settings → Logout: confirmation modal, then the worker wipes link state from the PDDB (`Cmd::Logout`) and the UI returns to the pre-link menu |
| Multiple linked accounts | ❌ | Single-account device by design |
| Primary registration (this device IS the primary) | ❌ | Out of scope. Secondary-device only — your phone stays primary |

### Hardware integration

| Feature | Status | Note |
|---|---|---|
| Wi-Fi (2.4 GHz only — Precursor is single-band) | ✅ | Configured via shellchat (`wlan off; wlan on; ssid scan; wlan status`); no in-app onboarding |
| Hardware-rooted key sealing (PDDB) | ✅ | Inherited from Xous; sigchat writes registration + sessions through `presage-store-pddb` |
| Sealed sender (Signal Protocol) | ✅ | Handled transparently by libsignal-service-rs |
| PQXDH (post-quantum key agreement) | ✅ | libsignal default; verified working on rv32 |

### Things handled by upstream code (not sigchat's own logic)

sigchat uses the Signal Protocol implementation in
[`signalapp/libsignal`](https://github.com/signalapp/libsignal)
(via [`libsignal-service-rs`](https://github.com/whisperfish/libsignal-service-rs)
and [`presage`](https://github.com/whisperfish/presage)). Cryptographic
primitives — Double Ratchet, X3DH/PQXDH, sealed sender, prekeys,
identity keys — are **not reimplemented** here. See
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for what sigchat adds
on top of those libraries (mostly: Xous IPC plumbing, a
sync-blocking-on-async transport bridge, and the GAM-rendered
UI).

---

## Where to learn more

- [`BUILDING.md`](BUILDING.md) — clone-to-running instructions
  for both hosted-mode emulator and Precursor hardware paths
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — how sigchat
  works, written for a Rust developer with passing crypto
  knowledge
- [`tests/README.md`](tests/README.md) — overview of the four
  testing approaches (unit / hosted / Renode / Precursor),
  pros and cons, and the checks a release has to pass
- [`tests/precursor/README.md`](tests/precursor/README.md) —
  hardware-test workflow: build, flash, watch UART (read this
  BEFORE running any flash command — its "Brick prevention"
  section is non-negotiable)

---

## Upstream patches

**This tree does not build against stock betrusted-io/xous-core.**
It needs the kernel fork below, checked out as a sibling directory
(see [BUILDING.md](BUILDING.md)). State as of 2026-12-18:

- **Kernel fork**: `tunnell/xous-core`, branch `sigchat-integration`
  = upstream `dev` as of 2026-07-25 plus 29 commits that are not
  upstream. The ones the build depends on: the `xas` entry in
  `apps/manifest.json` (upstream registers `sigchat` only), the
  `XOUS_EXTRA_LOCALES` hook in `locales/build.rs` that lets
  `crates/sigchat` use this repository's translations, and the
  `libs/chat` fixes the `sigchat` binary relies on. The ones the
  client needs at run time: the DNS CNAME-chain fix and the
  quiet-socket reaper fixes (filed once as
  [betrusted-io/xous-core#880](https://github.com/betrusted-io/xous-core/pull/880),
  closed unmerged). The rest are hosted-test conveniences. None has
  an open upstream pull request. Releases freeze the branch into
  `xas-vN` tags on the fork.
- **Crate forks**, pinned by rev in `Cargo.toml`, with compare URLs
  in [docs/FORKS.md](docs/FORKS.md): keepalive tolerance + a sync
  transport layer (`libsignal-service-rs`; the keepalive part was
  offered upstream as
  [whisperfish/libsignal-service-rs#431](https://github.com/whisperfish/libsignal-service-rs/pull/431)
  and closed unmerged by its author in 2026-07); tokio removal + a
  PNI-cipher fix (`presage`); the lizard module port from signalapp's
  tree (`curve25519-dalek`).

Already upstream: the net-service error-encoding fix
([betrusted-io/xous-core#877](https://github.com/betrusted-io/xous-core/pull/877),
merged 2026-06-02 as `2005a801c`) and its std-side twin
([rust-lang/rust#156414](https://github.com/rust-lang/rust/pull/156414),
merged; the kernel-side mirror covers the gap until it reaches a
stable toolchain). The keepalive-tolerance PR
([whisperfish/libsignal-service-rs#431](https://github.com/whisperfish/libsignal-service-rs/pull/431))
was closed unmerged by its author in 2026-07; its fix is a
deliberate fork delta now, not a pending patch.

What sigchat deliberately carries that upstream doesn't have — pins
and compare URLs in [docs/FORKS.md](docs/FORKS.md):

- **Kernel fork** (`tunnell/xous-core`, branch `sigchat-integration` =
  upstream `dev` + a small cherry-pick set): the `apps/manifest.json` sigchat registration, the DNS
  CNAME-chain fix, the quiet-socket reaper fixes (filed once as
  [#880](https://github.com/betrusted-io/xous-core/pull/880),
  closed pending the upstream Renode-CI net refactor), and a few
  hosted-test conveniences.
- **Crate forks**: keepalive tolerance + a sync transport layer
  (`libsignal-service-rs`); tokio removal + a PNI-cipher fix
  (`presage`); the lizard module port from signalapp's tree
  (`curve25519-dalek`).

---

## Layout

```
sigchat/
├── crates/
│   ├── presage-store-pddb/     storage trait impls over PDDB
│   ├── sigchat/                binary `sigchat`: the client on xous-core's libs/chat UI
│   ├── xous-net-bridge/        sync TLS + WS pump + channel bridge
│   ├── xous-pddb-ipc/          hand-rolled PDDB IPC client
│   ├── xous-signal-worker/     presage::Manager on worker thread + Cmd/Event channels

│   ├── sigchat/                binary entry point (binary name: `sigchat`)
├── docs/                       ARCHITECTURE.md (reader's-eye-view), FORKS.md (dependency fork pins)
└── tests/                      hosted-mode + Renode + precursor (hardware) test harnesses
```

The patched Signal-stack forks (presage, libsignal-service-rs,
curve25519-dalek) are consumed as rev-pinned git dependencies,
not in-tree copies — see [docs/FORKS.md](docs/FORKS.md).

---

## License

[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](https://www.gnu.org/licenses/agpl-3.0)
[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](https://opensource.org/licenses/Apache-2.0)

This project is dual-licensed under the terms of the AGPL 3.0 license, as
a derivative work; and under the terms of the Apache 2.0 license.
`SPDX-License-Identifier: AGPL-3.0 OR Apache-2.0`

You can choose between one of them if you use this work.
* [AGPLv3.0](https://www.gnu.org/licenses/license-list.html#AGPLv3.0)
* [Apachev2.0](https://www.apache.org/licenses/GPL-compatibility.html)

We have a **desire** to license sigchat under Apache-2.0 so that elements may
be readily incorporated into other future
[Xous](https://github.com/betrusted-io/xous-core) related projects.
We are **required** to license any derivative works of
[libsignal](https://github.com/signalapp/libsignal) under the AGPL-3.0 license.

---

## Contributing — including AI-assisted contributions

Contributions are welcome via pull request against `main`. See
[CONTRIBUTING.md](CONTRIBUTING.md) for how issues, PRs, and commit
messages should read, and [`tests/README.md`](tests/README.md) for
the checks a release has to pass.

Code written with an agent is welcome; generated text is not, except
in a collapsed block of the pull request description. See
[CONTRIBUTING.md](CONTRIBUTING.md). People need to be able to audit
this client.
