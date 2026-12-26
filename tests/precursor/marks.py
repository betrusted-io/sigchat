#!/usr/bin/env python3
"""usage: serial.sh since <line> 'perf/mark: ' | marks.py

Reads a masked serial log on standard input. Prints a table for the messages sent and one for those received, with
tabs between the columns: a row for each message, under each moment the milliseconds since the moment before it, or
"-" when the log lacks one of the two; then the median and the number of values.
A message without two moments in a row is left out: that is what the frame of a receipt or a typing notice looks like.
Exit: 0, or 1 when no message was found.
"""
import re
import statistics
import sys

MOMENTS = {
    "send": ["enter", "row", "handed", "taken", "returned", "saved", "shown", "receipt"],
    "recv": ["frame", "opened", "passed", "app", "row"],
}
MARK = re.compile(r"perf/mark: (send|recv)-([a-z]+) ts=(\d+) t=(\d+) \(\S+\.rs:\d+\)\s*$")
RESTART_MS = 60_000


def read(log):
    messages = {}
    run = latest = skipped = repeated = 0
    for line in log:
        if "perf/mark: " not in line:
            continue
        found = MARK.search(line)
        if not found or found.group(2) not in MOMENTS[found.group(1)]:
            skipped += 1
            continue
        side, moment, ts, t = found.group(1), found.group(2), found.group(3), int(found.group(4))
        if t < latest - RESTART_MS:
            run += 1
            latest = 0
        latest = max(latest, t)
        times = messages.setdefault((side, run, ts), {})
        repeated += moment in times
        times[moment] = min(t, times.get(moment, t))
    return messages, skipped, repeated, run


def steps(times, moments):
    pairs = zip(moments, moments[1:])
    return [times[b] - times[a] if a in times and b in times else None for a, b in pairs]


def main():
    sys.stdin.reconfigure(errors="replace")
    messages, skipped, repeated, restarts = read(sys.stdin)
    if skipped:
        print("marks: %d lines cut, masked or not understood" % skipped, file=sys.stderr)
    if repeated:
        print("marks: %d lines repeat a moment of a message, the earliest counts" % repeated, file=sys.stderr)
    if restarts:
        print("marks: the clock fell %d times by over a minute, taken as restarts" % restarts, file=sys.stderr)
    tables = []
    for side, moments in MOMENTS.items():
        rows = [(ts, steps(times, moments)) for (of, _, ts), times in messages.items() if of == side]
        rows = [(ts, values) for ts, values in rows if any(v is not None for v in values)]
        if not rows:
            continue
        columns = [[v for v in column if v is not None] for column in zip(*(values for _, values in rows))]
        rows.append(("median", [statistics.median_low(c) if c else None for c in columns]))
        rows.append(("count", [len(c) for c in columns]))
        table = ["\t".join([side] + moments[1:])]
        table += ["\t".join([name] + ["-" if v is None else str(v) for v in values]) for name, values in rows]
        tables.append("\n".join(table))
    if not tables:
        return 1
    print("\n\n".join(tables))
    return 0


if __name__ == "__main__":
    sys.exit(main())
