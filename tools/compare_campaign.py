"""Resume a strict consecutive comparison against an authorized loopback xrpld."""
import argparse
import fcntl
import io
import json
import os
from pathlib import Path
import re
import sqlite3
import stat
import time

from check_node import call, compare
from qualification_report import comparisons


def preflight(port, reference, low, high):
    if port == reference or not all(type(p) is int and 1 <= p <= 65535 for p in (port, reference)):
        raise ValueError("require distinct local ports")
    builds = []
    for p in (port, reference):
        info = call(p, "server_info", {})["info"]
        builds.append(info["build_version"])
        if (info["network_id"] != 0 or
                not (builds[-1] == "3.5.0" if p == reference else
                     re.fullmatch(r"XRPLite/[0-9A-Za-z.-]{1,40}", builds[-1]))):
            raise ValueError("unexpected network or version")
        spans = info["complete_ledgers"].split(",")
        if not any(int(a) <= low <= high <= int(b)
                   for a, b in (v.split("-") for v in spans)):
            raise ValueError("outside shared retained range")
    return builds


def pair(args, sequence, previous):
    lines = []
    compare(args.port, sequence, reference=args.reference, previous=previous,
            emit=lines.append, all_versions=True)
    text = "\n".join(lines)+"\n"
    if (len(lines) != 2 or len(text) > 512 or comparisons(io.StringIO(text), 1)["last"] != sequence
            or previous and lines[0].split()[-1] != previous.hex().upper()):
        raise ValueError("incomplete pair")
    return text


def history(db, first, emit=None):
    previous = last = None
    for n, data in db.execute("SELECT n,data FROM pairs ORDER BY n"):
        if data.count("\n") != 2 or len(data) > 512 or comparisons(io.StringIO(data), 1)["last"] != n:
            raise ValueError("bad checkpoint")
        _, _, _, _, identity, parent = data.splitlines()[0].split()
        if n != first or (previous and previous != parent):
            raise ValueError("nonconsecutive checkpoint")
        if emit:
            emit(data)
        previous, last = identity, (n, data, bytes.fromhex(parent))
        first += 1
    return last


def campaign(db, args):
    db.executescript("""
        CREATE TABLE IF NOT EXISTS metadata(value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS pairs(n INTEGER PRIMARY KEY, data TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS errors(n INTEGER, kind TEXT, attempts INTEGER,
                                         PRIMARY KEY(n,kind));
    """)
    prior = db.execute("SELECT value FROM metadata LIMIT 2").fetchall()
    if len(prior) > 1:
        raise ValueError("ambiguous campaign")
    last = history(db, args.first)
    low = last[0] if last else args.first
    if not low <= args.end <= min(args.first+999999, 0xffffffff):
        raise ValueError("invalid end")
    builds = preflight(args.port, args.reference, low, args.end)
    metadata = json.dumps([args.first, args.revision, builds, "mainnet-binary2-expanded1-plus-both-v1-v2"])
    if not prior:
        if last:
            raise ValueError("missing campaign metadata")
        with db:
            db.execute("INSERT INTO metadata VALUES(?)", (metadata,))
    elif prior != [(metadata,)]:
        raise ValueError("different campaign")
    previous = last[2] if last else None
    for n in range(low, args.end+1):
        try:
            data = pair(args, n, previous)
            if last and n == low:
                if data != last[1]:
                    raise ValueError("resume boundary changed")
            else:
                with db:
                    db.execute("INSERT INTO pairs VALUES(?,?)", (n, data))
            previous = bytes.fromhex(data.splitlines()[0].split()[4])
        except Exception as e:
            kind = type(e).__name__
            if isinstance(e, ValueError):
                kind = ("projection" if isinstance(e.args[0], tuple) or "projection" in str(e)
                        else "size_or_status" if "limit or status" in str(e) else "validation_or_rpc")
            with db:
                db.execute("""INSERT INTO errors VALUES(?,?,1)
                    ON CONFLICT(n,kind) DO UPDATE SET attempts=attempts+1""", (n, kind))
            raise
        if n < args.end:
            time.sleep(0.25)
    return dict(first=args.first, last=args.end, exact_pairs=args.end-args.first+1,
                failures=dict(db.execute("SELECT kind,SUM(attempts) FROM errors GROUP BY kind")),
                revision=args.revision, builds=builds)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("file", type=Path)
    p.add_argument("--first", type=int, required=True)
    p.add_argument("--end", type=int)
    p.add_argument("--port", type=int, default=5005)
    p.add_argument("--reference", type=int)
    p.add_argument("--revision")
    mode = p.add_mutually_exclusive_group(required=True)
    mode.add_argument("--online", action="store_true")
    mode.add_argument("--export", action="store_true")
    a = p.parse_args()
    if not 1 <= a.first <= 0xffffffff or (a.online and
            (not a.reference or not a.end or not re.fullmatch("[a-f0-9]{40}", a.revision or ""))):
        p.error("provide first sequence and, for online runs, reference, revision and end")
    os.umask(0o077)
    if a.file.parent.stat().st_mode & 0o077:
        p.error("use a private campaign directory")
    fd = os.open(a.file, os.O_NOFOLLOW | (os.O_RDONLY if a.export else os.O_RDWR | os.O_CREAT), 0o600)
    m = os.fstat(fd)
    if not stat.S_ISREG(m.st_mode) or m.st_nlink != 1 or m.st_mode & 0o077:
        p.error("unsafe campaign file")
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    db = sqlite3.connect(a.file.resolve().as_uri()+"?mode="+("ro" if a.export else "rw"), uri=True)
    db.setlimit(sqlite3.SQLITE_LIMIT_LENGTH, 1 << 16)
    if a.export:
        history(db, a.first, lambda x: print(x, end=""))
    else:
        print(json.dumps(campaign(db, a)))
    db.close()
    os.close(fd)


if __name__ == "__main__":
    main()
