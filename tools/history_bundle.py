"""Pack up to 32 local binary Mainnet ledger exports. No network or node access."""
import argparse
import hashlib
from pathlib import Path
import struct

from ledger_digest import blob, verify
from ledger_stream import decode, require

MAX_INPUT = 16 << 20
MAX_CHUNK = 8 << 20


def pack(paths):
    require(1 <= len(paths) <= 32)
    data = bytearray()
    child = None
    for path in paths:
        require(path.is_file())
        with path.open("rb") as source:
            raw = source.read(MAX_INPUT+1)
        require(len(raw) <= MAX_INPUT)
        result = decode(raw)["result"]
        n = result["ledger_index"]
        if isinstance(n, str):
            require(n.isascii() and n.isdecimal() and len(n) <= 10)
            n = int(n)
        require(type(n) is int and 0 < n < 2**32 and result["status"] == "success")
        rows = result["ledger"]["transactions"]
        require(type(rows) is list and len(rows) <= 65536)
        header = verify(result, n)
        if child is None:
            data.extend(struct.pack(">4sIIII", b"XLHB", 1, 0, n, len(paths)))
        else:
            require(n+1 == int.from_bytes(child[:4], "big")
                    and child[12:44] == blob(result["ledger_hash"])
                    and child[108:112] == header[112:116] < child[112:116])
        child = header
        frame = bytearray(header)
        frame.extend(struct.pack(">I", len(rows)))
        for row in rows:
            for field in ("tx_blob", "meta_blob"):
                value = blob(row[field])
                frame.extend(struct.pack(">I", len(value)))
                frame.extend(value)
        require(len(paths) == 1 or len(data)+36+len(frame) <= MAX_CHUNK)
        data.extend(struct.pack(">I", len(frame)))
        data.extend(hashlib.sha256(frame).digest())
        data.extend(frame)
    return data


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("exports", nargs="+", type=Path, help="newest first, one JSON reply per file")
    args = parser.parse_args()
    try:
        encoded = pack(args.exports)
        with args.output.open("xb") as dest:
            dest.write(encoded)
        print(len(args.exports), "unanchored bodies,", len(encoded), "bytes, sha256",
              hashlib.sha256(encoded).hexdigest())
    except (OSError, ValueError, KeyError, TypeError, AttributeError, OverflowError):
        parser.error("invalid, oversized or discontinuous input, or output unavailable")
