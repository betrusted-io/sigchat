#!/usr/bin/env python3
"""Fail when a log call at info level or above prints an account id,
a phone number, a username or a URL without log_id or log_text, or
message text, a display name or a device name without log_private.

It goes by the names of the arguments, so a value under another name,
or inside a struct printed with {:?}, is not seen.
"""
import re
import subprocess
import sys
from pathlib import Path

NAMES = r"\b(?:\w+_)?(?:aci|pni|uuid|phone|e164|recipient|sender|username|author_label)\b|\b(?:\w*url|input)\b"
PRIVATE = r"\b(?:(?:\w+_)?(?:body|snippet|line2|label|title|header|name)|text|name_str)\b"
LABELS = "status_label|release_cause_label"
CALL = re.compile(r"\b(?:(?:log|tracing)::)?(?:info|warn|error)!\s*\(")
STRING = re.compile(r'"(?:\\.|[^"\\])*"', re.S)
EXEMPT = re.compile(r'#\[cfg\(feature = "link-uri-uart"\)\]\s*$')

LIBRARY = "../xous-core/libs/chat/src"
FILTER = "crates/sigchat/log_filter.rs"
HARMLESS = re.compile(
    r"(?:self\.)?(?:n|e|len|index|post_index|dict|pddb_dict|pddb_key|dialogue_id|event|layout_range)"
    r"|expected_h|header_height|footer_height|dialogue\.title|xous::process::id\(\)"
    r"|[\w.()]+\.(?:len|height)\(\)")
NOT_A_KEY = [
    '"Unexpected message: {:?}", msg',
    '"failed to read {}: {e}", key',
    '"failed to get {}: {e}", key',
]


def close(text, start):
    """Index just past the parenthesis that matches the one before start."""
    depth = 1
    i = start
    while depth:
        if text[i] == '"':
            i = STRING.match(text, i).end()
            continue
        depth += {"(": 1, ")": -1}.get(text[i], 0)
        i += 1
    return i


def drop_calls(args, names):
    while m := re.search(r"(?:\w+::)*(?:%s)\(" % names, args):
        args = args[: m.start()] + args[close(args, m.end()):]
    return args


def exposed(args):
    captured = " ".join(re.findall(r"\{(\w+)[:}]", " ".join(STRING.findall(args))))
    args = re.sub(r"\bmatch &?[\w.]+ \{", "{", STRING.sub("", args))
    args = re.sub(r"[\w.&]+(?:\(\))?\.(?:len|is_some|is_none|chars\(\)\.count)\(\)", "", args)
    args = re.sub(r"\baddress\.name\(\)", "address_uuid", args)
    ids = drop_calls(args, "log_id|log_text|log_private|pending")
    private = drop_calls(args, "log_private|" + LABELS)
    return re.findall(NAMES, ids + " " + captured) + re.findall(PRIVATE, private + " " + captured)


def unlisted(args):
    captured = re.findall(r"\{(\w+)[:}]", " ".join(STRING.findall(args)))
    args = re.sub(r"dict, key\b", "dict", STRING.sub("", args))
    values = [a.strip() for a in args.split(",") if a.strip()]
    return [v for v in values + captured if not HARMLESS.fullmatch(v)]


def check_library():
    with open(FILTER, encoding="utf-8") as f:
        withheld = tuple(w[:-1] for w in STRING.findall(re.search(r"CHAT_TEXT.*?\];", f.read(), re.S)[0]))
    known = list(NOT_A_KEY)
    calls = 0
    bad = 0
    for path in sorted(Path(LIBRARY).rglob("*.rs")):
        text = path.read_text(encoding="utf-8")
        for m in CALL.finditer(text):
            calls += 1
            args = " ".join(text[m.end(): close(text, m.end()) - 1].split())
            if args.startswith(withheld):
                continue
            if args in known:
                known.remove(args)
                continue
            values = unlisted(args)
            if values:
                bad += 1
                line = text.count("\n", 0, m.start()) + 1
                print(f"{path}:{line}: logs {', '.join(values)}, neither known as harmless nor withheld")
    print(f"{calls} log calls of the chat library checked, {bad} with an unknown value")
    return calls > 0 and bad == 0


def main():
    files = subprocess.check_output(["git", "ls-files", "crates/*.rs"], text=True).split()
    calls = 0
    bad = 0
    for path in files:
        with open(path, encoding="utf-8") as f:
            text = f.read()
        for m in CALL.finditer(text):
            calls += 1
            if EXEMPT.search(text[: m.start()]):
                continue
            names = exposed(text[m.end(): close(text, m.end()) - 1])
            if names:
                bad += 1
                line = text.count("\n", 0, m.start()) + 1
                print(f"{path}:{line}: logs {', '.join(sorted(set(names)))} in full")
    if calls == 0:
        print("no log calls found; the check itself is broken")
        return 2
    print(f"{calls} log calls checked, {bad} with something private in full")
    return 0 if check_library() and not bad else 1


sys.exit(main())
