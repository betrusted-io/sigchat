#!/usr/bin/env python3
"""Fail when a log call at info level or above prints an account id,
a phone number, a username or a URL without log_id or log_text.

It goes by the names of the arguments, so a value under another name,
or inside a struct printed with {:?}, is not seen.
"""
import re
import subprocess
import sys

NAMES = r"\b(?:\w+_)?(?:aci|pni|uuid|phone|e164|recipient|sender|username|author_label)\b|\b(?:\w*url|input)\b"
CALL = re.compile(r"\b(?:(?:log|tracing)::)?(?:info|warn|error)!\s*\(")
STRING = re.compile(r'"(?:\\.|[^"\\])*"', re.S)
EXEMPT = re.compile(r'#\[cfg\(feature = "link-uri-uart"\)\]\s*$')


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
    rest = drop_calls(args, "log_id|log_text|pending")
    rest = re.sub(r"[\w.&]+(?:\(\))?\.(?:len|is_some|is_none)\(\)", "", STRING.sub("", rest))
    return re.findall(NAMES, rest + " " + captured)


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
    print(f"{calls} log calls checked, {bad} with an identifier in full")
    return 1 if bad else 0


sys.exit(main())
