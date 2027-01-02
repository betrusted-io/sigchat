# Contributing

The merged pull requests are this project's history. The code says what
it does now; the pull requests say why it got that way, what was tried
and dropped, and what was measured on real hardware. Someone reading
them in a year should be able to follow the reasoning without asking
anyone.

[BUILDING.md](BUILDING.md) gets you to a working build, and
[tests/README.md](tests/README.md) says which tests a change needs.

## What a pull request says

Write it for a person: yourself in a year, or someone who just unboxed a
Precursor and wants to know why sending was slow. They have not followed
your last three weeks, and they do not know what a `BufferingBackend`
is. Say enough that they need not open the diff to follow you.

Four things, in prose, usually in one to three paragraphs:

1. What someone would notice: the symptom, in plain words.
2. Why it happened: the mechanism, and the number that proves it.
3. What you changed.
4. What is still broken, what you did not test, and `Closes #N`.

Start where the reader is. "Wiping settings looks like the device has
crashed" comes before any sentence about flash sectors. Dense material
belongs in the commit messages, and there you can go as deep as you
like.

An example, adapted from a fix to the build instructions:

> Follow our USB setup instructions on Arch and the flashing tool still
> can't open the device. The rule file was named `99-precursor.rules`,
> and systemd hands out the permission from `73-seat-late.rules`, so by
> the time our rule ran, the thing that reads it had already finished.
> Renamed to `70-precursor.rules`, with a line saying why the number
> matters.
>
> The troubleshooting table had the same problem, and an older recipe
> that fails on Arch and Fedora for a different reason. It now points
> back at the setup section instead of repeating a second recipe.
>
> Not tested on Fedora or Debian, only on Arch, where it was reported.
>
> Closes #N, reported by @name, who found the systemd issue that
> explains the ordering.

Symptom, cause, fix, what was not checked, credit.

**Write titles as xous-core does.** That means a lowercase plain-English
subject, with an optional component in front (`pddb: ...`, `docs: ...`)
and no `fix(scope):` or `feat:` prefix. No trailing period, under about
72 characters. Name the effect, not the file touched: "a wipe takes
minutes, not a minute" beats "update modal string".

**One concern per pull request.** Bug fixes, refactors and documentation
go in separate ones, even when they touch the same file. If a change
needs headings to stay navigable, split it.

**Claims need their evidence inline.** Don't write "much faster"; write
the number and where it came from. "About 25 flash sector operations per
17 KiB record, at about 100 ms each on a PVT2" can be checked.
"Significantly improves wipe performance" cannot. If a claim rests on
something you did not run, say so. The honest form is "hardware-verified
2026-07-31, send round-trip 10.7 s"; the dishonest form is a ticked
checkbox next to a test nobody ran.

**Say what you don't know.** Name the remaining risk, the hang you
couldn't reproduce, the part you didn't test. Unqualified confidence in a
security-relevant change is a defect.

**Every link must resolve for a stranger.** A path in your private notes
is a dead end that looks like evidence. Quote the three relevant lines of
the log instead, or leave it out. A serial log holds identifiers and
typed keys: pass the lines through `tests/precursor/mask.sh` and read
the result first ([The serial log](docs/ARCHITECTURE.md#the-serial-log)).

**Name sections, don't number them.** Write "the clone section of
BUILDING.md", not "BUILDING.md section 1". Numbers go wrong as soon as
someone inserts a heading. Link to the heading where you can.

## What an issue says

Give it a plain title that names the symptom. Lead with where the problem
came from and what is broken, with file and line. Then the shape of a fix
as a short list, then what has to happen before or after it, and the
effort if you know it. Don't design the fix in the issue; that is what
the pull request is for.

**No offers of paid work.** sigchat is a volunteer project: nobody is
paid for work on it, and nobody pays for it. Do not use the tracker to
offer a service for a fee. If you want to help, contribute.

## Code style

[STYLE.md](STYLE.md) has short rules for Rust, which hold for the
lines you add or touch (please do not restyle code around your change),
and a few for documents.

## Commit messages

Same style as titles: lowercase, plain English, no trailing period. Add a
body only when the subject can't carry it, and then explain why, not
what; the diff already shows what. Wrap bodies at 72 columns.

`Closes #N` goes in the pull request description, not in the commit
message: every time a commit that names an issue is rebased, the issue is
notified again.

One logical change per commit. A pull request whose commits each need a
paragraph of explanation is usually several pull requests.

## Release notes

Written for someone deciding whether to flash the thing. Lead with what
now works and what it was verified against, then fixes as cause and
consequence, then the limits. The
[v0.3 notes](https://github.com/tunnell/xous-app-signal/releases/tag/v0.3)
in the earlier repository are the template, including the line that says
"1:1 text only", which is the most useful sentence in them.
[RELEASING.md](RELEASING.md#publish) says what the notes must name.

## Security-relevant changes

**Say what an attacker gained before and does not gain now.** If you
can't write that sentence, you have a bug fix, so call it one. "Fixed a
security issue" tells a reader nothing they can act on.

**Name who is not affected.** Here that usually means which dependency
pins, which firmware revision, or whether the device has to be unlocked
already.

**Bound the compromise in the same sentence that admits it.** Next to
what an attacker learns, say what stays out of reach.

**Show severity with specifics, not adjectives.** Say what an attack
needs, not "hard to exploit", and what it leads to, not "minor".

When a change looks like a security fix but closes nothing exploitable,
say so.

Vulnerabilities do not go in a pull request. Use "Report a vulnerability"
on the Security tab of this repository; if that is not available, open an
issue saying only "security contact requested" and nothing else. Never
put reproduction details, captured traffic or account identifiers in a
public issue. A capture of real Signal traffic can identify the people in
it.

## AI-assisted work

Code written with an agent is welcome. Text written by one is not,
with the two exceptions below.

**Say that you used one.** One sentence in the pull request is enough:
that an agent wrote the code or helped with it and, if you know it,
whether it was one of the current frontier models or a smaller one. A
reviewer reads a diff differently for knowing it.

**Name no company, tool or model.** Not in the pull request, not in a
commit message and not in the code, and never as a trailer or a
co-author line. This project does not advertise for anyone. If the name
matters for the change itself, say so in the pull request text. It
still stays out of the commit history and out of the code.

**One collapsed block may hold what an agent wrote.** That is the first
exception. A pull request description, an issue or a comment may carry
one such block: what the agent ran, what it did not, where a reviewer
should look harder.

```
<details><summary>Agent info</summary>
...
</details>
```

Everything outside that block is yours, in your own words: the rest of
the pull request text, commit messages, issues, comments and replies to
review. Nothing generated goes there.

**The issue tracker is no exception.** A post that an agent drafted, in
whole or in part, goes inside the block, whether it opens an issue or
answers one. The maintainers may hide a post that does not.

**An agent writes no comments.** A comment in the code comes from a
person, without exception, and it is held to the bar xous-core sets:
write one only where a careful reader would otherwise be misled. What
the code does and how it came to be belong in the commit message.
Notes meant for agents go in an `AGENTS.md` beside the code they
describe.

**The maintainers may use agents for text on the issue tracker.** That
is the second exception, and it is theirs alone. The tracker is where
the open work is kept in order and where submissions written with
agents are reviewed, and the maintainers use agents for both. An issue
from anyone else is in that person's own words, with the collapsed
block if an agent has something to add.

**We may review with an agent's help.** If we believe that a pull
request or an issue was made with AI tools, we may use an agent to help
us review it. If you tell us that you used none and that you do not want
such a review, we respect that and review by hand when we can. There are
good reasons to want no AI near one's work, and you need not give yours.

Review by hand takes longer. An issue or pull request that has waited 90
days for an answer from us, with nothing else happening in it, may be
closed. That is housekeeping, not a verdict: you can always reopen it.

You vouch for every line you submit. "The agent wrote it" is not a
defence of a diff you did not read.

## What we don't do

This is a guide for writing, not a detector for rejecting people. Surface
style says little about effort, and penalising it hits non-native English
speakers and users of translation tools hardest. Judge whether a
contributor can explain the change.

- Section scaffolding: `## Summary`, `## Changes`, `## Test plan` on a
  change that fits in a paragraph.
- Checkbox test plans. They get merged with boxes unticked. Say what you
  ran, in the past tense, in a sentence.
- Emoji as status markers.
- Restating the diff in prose. GitHub shows the diff already.
- Tables summarising other pull requests. Link them.
- Copying BUILDING.md into a description. Link the section.
- Inflated words such as "dramatically" standing in for a fact. If the
  number is good, give the number. Comparisons are fine if they say
  something.
- Length as evidence of effort. The short descriptions are the better
  ones.

## Review and branches

Pull requests go to `main`, the only branch that development uses. They
are merged with a merge commit, not squashed, so each of your commits
stays in the history.

CI must be green before merge. It runs `tests/ci/run.sh`, which you can
run yourself first; [tests/README.md](tests/README.md) lists what it
checks and which toolchains it needs. A warning from the compiler or from
clippy, on the PC or for the device, fails it.
