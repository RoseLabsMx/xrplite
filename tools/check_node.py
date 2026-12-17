"""Compare Mainnet ledger commitments and rows against local xrpld or public s1."""
import argparse
import hashlib
import http.client
import json
import time

from ledger_digest import verify


def unique(items):
    result = dict(items)
    if len(result) != len(items):
        raise ValueError("duplicate RPC field")
    return result


def call(port, method, params):
    conn = (http.client.HTTPConnection("127.0.0.1", port, timeout=5) if port
            else http.client.HTTPSConnection("s1.ripple.com", 51234, timeout=12))
    try:
        conn.request("POST", "/", json.dumps(dict(method=method, params=[params])),
                     {"Content-Type": "application/json"})
        resp = conn.getresponse()
        raw = resp.read((16 << 20) + 1)
        if resp.status != 200 or len(raw) > 16 << 20:
            raise ValueError("RPC response limit or status")
        reply = json.loads(raw, object_pairs_hook=unique)["result"]
        if reply.get("status") != "success":
            raise ValueError(f"RPC error for {method} on {'local' if port else 'reference'}")
        return reply
    finally:
        conn.close()


def digest(value):
    data = json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(data).hexdigest()


def difference(a, b):
    if type(a) is type(b):
        if isinstance(a, dict):
            for key in sorted(a.keys() | b.keys()):
                if key not in b or key not in a:
                    return key
                if a[key] != b[key]:
                    return key + "." + difference(a[key], b[key])
        if isinstance(a, list):
            for i, (x, y) in enumerate(zip(a, b)):
                if x != y:
                    return str(i) + "." + difference(x, y)
    return "value"


def compare(port, n, expanded=True, reference=None, previous=None):
    for binary in ([True, False] if expanded else [True]):
        params = dict(ledger_index=n, transactions=True, expand=True, binary=binary)
        if binary:
            params["api_version"] = 2
        local = call(port, "ledger", params)
        ref = call(reference, "ledger", params)
        for obj in (local, ref):
            if obj["validated"] is not True or int(obj["ledger_index"]) != n:
                raise ValueError("validation or sequence mismatch")
        def rows(r):
            ledger = r["ledger"]
            return [r["ledger_hash"], ledger["ledger_data"] if binary else [ledger[k] for k in ("account_hash","transaction_hash","parent_hash")], ledger["transactions"]]
        x, y = rows(local), rows(ref)
        if digest(x) != digest(y):
            raise ValueError((n, binary, difference(x, y), digest(x), digest(y)))
        if binary:
            header = verify(local, n, previous)
            identity = x[0]
            count = len(x[2])
        elif (x[0] != identity or len(x[2]) != count or
              x[1] != [header[i:i+32].hex().upper() for i in (76, 44, 12)]):
            raise ValueError("binary and expanded ledgers disagree")
        print(n, "binary" if binary else "expanded", len(x[2]), digest(x),
              identity, header[12:44].hex().upper(), flush=True)
        if reference is None:
            time.sleep(1)
    return bytes.fromhex(identity)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--online", action="store_true", required=True)
    parser.add_argument("--port", type=int, default=5005)
    parser.add_argument("--samples", type=int, default=1)
    parser.add_argument("--sequence", type=int)
    parser.add_argument("--reference-port", type=int, help="isolated local xrpld 3.5.0 instead of public s1")
    args = parser.parse_args()
    if args.reference_port is not None:
        if args.reference_port == args.port or not 1 <= args.reference_port <= 65535:
            parser.error("require a distinct reference port")
        if call(args.reference_port, "server_info", {})["info"]["build_version"] != "3.5.0":
            parser.error("reference build mismatch")
    limit = 1_000_000 if args.reference_port and args.sequence else 60
    if args.sequence is not None and not 0 < args.sequence <= (1 << 32) - args.samples:
        parser.error("invalid sequence range")
    if not (1 <= args.samples <= limit and 1 <= args.port <= 65535):
        parser.error("invalid port or sample count")
    previous = None
    for i in range(args.samples):
        if i:
            time.sleep(0.2 if args.reference_port and args.sequence else 30)
        seq = (args.sequence + i if args.sequence is not None else
               call(args.port, "server_info", {})["info"]["validated_ledger"]["seq"])
        previous = compare(args.port, seq, reference=args.reference_port,
                           previous=previous if args.sequence else None)
