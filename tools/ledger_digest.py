"""Independent, offline XRPL binary ledger commitment check. No trust decision."""
import hashlib
import json
import sys


def half(data):
    return hashlib.sha512(data).digest()[:32]


def frame(value):
    n = len(value)
    if not 1 <= n <= 918744:
        raise ValueError("invalid variable length")
    if n < 193:
        return bytes([n]) + value
    if n <= 12480:
        return ((193 << 8) + n - 193).to_bytes(2, "big") + value
    return ((241 << 16) + n - 12481).to_bytes(3, "big") + value


def tree(items, depth=0):
    if not items:
        return bytes(32)
    if depth and len(items) == 1:
        return items[0][1]
    if depth == 64:
        raise ValueError("duplicate transaction id")
    groups = [[] for _ in range(16)]
    for key, leaf in items:
        groups[int(key[depth], 16)].append((key, leaf))
    return half(b"MIN\0" + b"".join(tree(group, depth + 1) for group in groups))


def blob(text):
    value = bytes.fromhex(text)
    if value.hex().upper() != text:
        raise ValueError("noncanonical hex")
    return value


def verify(result, sequence, previous=None):
    ledger = result["ledger"]
    header = blob(ledger["ledger_data"])
    if (len(header) != 118 or int.from_bytes(header[:4], "big") != sequence
            or ledger["closed"] is not True
            or half(b"LWR\0" + header) != blob(result["ledger_hash"])):
        raise ValueError("header mismatch")
    if previous and header[12:44] != previous:
        raise ValueError("parent mismatch")
    items = []
    for row in ledger["transactions"]:
        tx, meta = blob(row["tx_blob"]), blob(row["meta_blob"])
        key = half(b"TXN\0" + tx)
        if key != blob(row["hash"]):
            raise ValueError("transaction id mismatch")
        items.append((key.hex(), half(b"SND\0" + frame(tx) + frame(meta) + key)))
    if tree(items) != header[44:76]:
        raise ValueError("transaction root mismatch")
    return header


if __name__ == "__main__":
    from check_node import unique
    previous = last = None
    for path in sys.argv[1:]:
        with open(path, "rb") as source:
            data = source.read((16 << 20) + 1)
        if len(data) > 16 << 20:
            raise ValueError("oversize input")
        r = json.loads(data, object_pairs_hook=unique)["result"]
        n = int(r["ledger_index"])
        verify(r, n, previous if last == n - 1 else None)
        previous, last = blob(r["ledger_hash"]), n
        print(n, len(r["ledger"]["transactions"]), r["ledger_hash"])
