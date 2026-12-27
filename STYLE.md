# Style

## Rust

rustfmt decides the layout, with the settings of xous-core. These rules
cover what it cannot decide. They hold for new and touched lines. Nobody
restyles the rest: a restyle hides the changes that matter and collides
with other people's branches.

Where a rule comes from is named with it. "Ours" marks a rule that is
our own judgement.

1. **A statement fits on one line, or its value opens there.** If
   rustfmt leaves a line ending in `=`, first try a name for the
   intermediate value, a helper for a repeated closure, or one level
   less nesting. If none of them reads better, keep the break. (Ours.
   xous-core has the break as often as we do, from rustfmt.)

       let old_end = kcache.start + kcache.reserved;
       let new_vpages = (old_end..new_end).step_by(VPAGE_SIZE);

2. **No type annotation that the right side already states**, and no
   closure written out more than twice. (Ours)

3. **Data from outside never panics.** What comes from the network,
   from storage or from another process returns an error. `expect` with
   a reason is for start-up and for what cannot happen. (Rust for Linux)

4. **An error keeps its cause or says why not.** `map_err(|_| ...)`
   only where the cause holds nothing, or something that must not be
   logged. `let _ =` only where failure does not matter. (Rust API
   Guidelines, on meaningful errors; the rest is ours.)

5. **Every `unsafe` block has a `SAFETY:` comment, written by a
   person,** and holds one operation where it can. (Rust for Linux,
   Tock)

6. **Whatever grows from outside input has a limit,** checked before
   the allocation. No clone where a borrow will do. (The Embedded Rust
   Book, on running out of memory)

7. **The thread that draws never waits** on the network or a slow
   write, and no lock is held across a blocking message or an `.await`.
   (The Xous Book, on blocking messages)

8. **No `as` that can lose bits or a sign on a value from outside:**
   use `try_from`. Other casts are fine. (Ours)

9. **`info!` is for what someone reading a serial log needs,** once per
   event. Detail goes to `debug!`. No account identifiers and no message
   text; `tests/ci/run.sh t0` checks that.

10. **Names say what the thing is, not its type,** and do not repeat
    the module's name. A short name is fine in a short scope. (Rust API
    Guidelines)

11. **Comments as in [CONTRIBUTING.md](CONTRIBUTING.md):** only where a
    careful reader would otherwise be misled. Rule 5 is such a case.

12. **A new crate needs a reason in the pull request:** what it saves
    and what it brings along. Default features off.

## Documents

The `.md` files say what holds from one release to the next. They are
brought up to date once per release, not with every change, so the code
can grow without making them wrong.

- No counts that the next commit changes: lines of code, files,
  commits, tests. "Eight commits, 25 files" belongs in a pull request,
  not in a document.
- No line numbers. Name the file and the function.
- A measured number only where the reader needs it to decide something,
  such as a limit or a time to expect, with what it was measured on.
- The state of work in progress goes into the pull request or the
  issue.

## What a machine checks

rustfmt today. Clippy's default lints, as errors, once the change that
clears the existing findings is merged. Possible later, one at a time:
`undocumented_unsafe_blocks`, `cast_possible_truncation`, `unwrap_used`.

## Not adopted

A limit on the length of a function or a file, doc comments on every
item, a ban on `as` or on plain arithmetic, rustfmt settings of our own.
