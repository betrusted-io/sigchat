# Releasing sigchat

For whoever makes a release. Version 1.0.0 is the first in this
repository; the releases v0.1 to v0.4 are in the
[earlier repository](https://github.com/tunnell/xous-app-signal/releases).

A release is a commit of `main` together with a tag on the xous-core fork
that it is built against. The tag is needed because sigchat reaches
xous-core by path, so `Cargo.lock` cannot record which commit was used.
The other three forks are pinned by commit in `Cargo.toml`.

The tag on xous-core is named `sigchat-vX.Y`, after the first sigchat
release that uses it. A release that needs no change in xous-core keeps
the earlier tag and skips the steps about a new one: version 1.1.0 is
built against `sigchat-v1.0`. Once pushed, a tag is never moved or
deleted, because every later build of that sigchat version needs it.

The sections below are in the order in which the steps are done.

## Prepare the branch

On a branch from `main`:

1. Choose the xous-core commit that will get the new tag, and put the
   name of that tag wherever the old one is named. That is BUILDING.md,
   the workflows, `tests/precursor/build-and-bundle.sh` and any document
   that mentions it:

   ```sh
   git grep -n 'sigchat-v[0-9]'
   ```

2. Raise the version in two places: `[workspace.package]` in
   `Cargo.toml`, and `crates/sigchat/Cargo.toml`, which has a version of
   its own. The second is the one the app shows when it starts. A release
   with only fixes raises the last number, one with something new for the
   user the middle one.
3. Run `cargo metadata --format-version 1 >/dev/null`, which brings
   `Cargo.lock` up to date, and commit it with the rest.
4. Bring up to date what holds for one release only:
   - README.md: "What it does", "What was tested", and in "Security" the
     paragraph on earlier builds.
   - BUILDING.md: what was not tried, at the top; the versions under
     "Before you flash"; "Going back".
   - The times of a message, in README.md under "What was tested" and in
     FAQ.md under "What do the marks on my messages mean?". They need a
     measuring build, as [Test it](#test-it) says. Without a new one,
     leave them and make sure that the text names the build they are from.
   - docs/FORKS.md: the commits and what upstream has taken.

[docs/FORKS.md](docs/FORKS.md) describes the other forks, and how their
pins are moved.

## Test it

[tests/README.md](tests/README.md#what-a-release-has-to-pass) lists what a
release has to pass, a run on a device included. Test the commit you mean
to release, together with the xous-core commit that will get the tag. The
tag does not exist yet, so where BUILDING.md checks it out, check out that
commit instead. If something fails, fix it and start the list again.

Note how long a send takes on the device. If the notes of the last release
give times, compare with them, and if sending has become slower, find out
why before going on. Take the time from the device: in the serial log,
`handle_send_total_ms` in the lines `perf/cold-send: END` is the time the
worker took for one send, the save after it included. The seconds that
the device test notes for each message include the test's own waiting.

That total is all this line gives. How long after Enter a message leaves
or shows as sent, and how long a received one takes to the screen, need
an image built with the feature `timing-marks`;
[tests/precursor/README.md](tests/precursor/README.md) says how.

## Tag xous-core

Tag the commit that was tested:

```sh
cd path/to/xous-core
git tag -a sigchat-vX.Y <commit> -m "xous-core for sigchat X.Y"
git push origin sigchat-vX.Y
```

`origin` is [tunnell/xous-core](https://github.com/tunnell/xous-core).
Check with a fresh clone that the tag can be fetched.

If a fault is found after the tag was pushed and the fix is in xous-core,
the tag stays where it is and the fix gets a new tag name, so you start
again at [Prepare the branch](#prepare-the-branch).

## Open the pull request

Open it against `main`. The workflows clone the tag, so CI can pass only
now that the tag is pushed. Say what was run on the device, with the log
lines that show it, and which known problems ship anyway. Pass log lines
through `tests/precursor/mask.sh` and read the result before you post
them.

## Publish

1. Merge the pull request with a merge commit.
2. Tag the merged commit of `main` and push the tag. This needs write
   access to
   [betrusted-io/sigchat](https://github.com/betrusted-io/sigchat).
3. Create a GitHub release from that tag. A tag alone does not appear as
   the latest release.

The release notes must name the xous-core tag and link to BUILDING.md,
because sigchat is built by its users.
[CONTRIBUTING.md](CONTRIBUTING.md#release-notes) says how they should
read.

## Fixing a released version

Check out the release's tag and, beside it, the xous-core tag that its
BUILDING.md names. Reproduce the fault there, then fix it on `main`.

An image you build will not be identical to one built earlier from the
same sources: the bundle step writes the build time into the image and
signs it.
