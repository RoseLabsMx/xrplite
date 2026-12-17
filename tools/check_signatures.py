"""Independently check signature equations on the frozen protocol fixtures with OpenSSL.

This is a fixture reader, not a general XRPL parser or an authority decision.
Even deliberately invalid schemas have real signatures in these controls.
"""
import base64
import hashlib
import json
import subprocess
import tempfile
from pathlib import Path

FIXTURES = Path(__file__).resolve().parents[1] / "tests" / "fixtures"


def frozen(name, expected):
    with (FIXTURES / name).open("rb") as src:
        data = src.read(65536)
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError("unexpected fixture")
    return data


def check(key, signature, preimage):
    ed = key[0] == 0xED
    if ed:
        spki = bytes.fromhex("302a300506032b6570032100") + key[1:]
        message = preimage
    else:
        spki = bytes.fromhex("3036301006072a8648ce3d020106052b8104000a032200") + key
        message = hashlib.sha512(preimage).digest()[:32]
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory)
        (path / "key").write_bytes(spki)
        (path / "sig").write_bytes(signature)
        (path / "message").write_bytes(message)
        subprocess.run(
            ["openssl", "pkeyutl", "-verify", "-pubin", "-keyform", "DER",
             "-inkey", "key", "-sigfile", "sig", "-in", "message"] + (["-rawin"] if ed else []),
            cwd=path, check=True, stdout=subprocess.DEVNULL,
        )


def manifest(raw):
    # All frozen manifests start with Sequence and use single-byte VL lengths.
    offset = 5
    signed = b"MAN\0" + raw[:offset]
    fields = {}
    while offset < len(raw):
        tag = raw[offset]
        length_at = offset + (2 if tag == 0x70 else 1)
        end = length_at + 1 + raw[length_at]
        fields[tag] = raw[length_at + 1:end]
        if tag not in (0x76, 0x70):
            signed += raw[offset:end]
        offset = end
    check(fields[0x71], fields[0x70], signed)
    if 0x73 in fields:
        check(fields[0x73], fields[0x76], signed)
        return fields[0x73]
    return None


def envelope(data):
    key = manifest(base64.b64decode(data["manifest"]))
    for item in data.get("blobs_v2", [data]):
        signer = manifest(base64.b64decode(item["manifest"])) if item is not data and "manifest" in item else key
        blob = base64.b64decode(item["blob"])
        check(signer, bytes.fromhex(item["signature"]), blob)
        for member in json.loads(blob)["validators"]:
            manifest(base64.b64decode(member["manifest"]))


def validation(raw):
    # The fixture signing key is followed immediately by Signature.
    start = raw.index(b"\x73\x21")
    sig = start + 35
    end = sig + 2 + raw[sig + 1]
    check(raw[start + 2:sig], raw[sig + 2:end], b"VAL\0" + raw[:sig] + raw[end:])


if __name__ == "__main__":
    validation(frozen("109037289.val", "0875a5e67d3314e62289f581b887d75d638dd57ac8d43cd32372b99a7a9c3caf"))
    alternate = frozen("live-alternates.hex", "5023a6cc517ef3069172a544ad2d3231cac4ca1718bee3079e2b2ae57fdf9edc")
    for row in alternate.splitlines():
        validation(bytes.fromhex(row.decode().split()[2]))
    examples = json.loads(frozen("signatures.json", "3cef9eeb669eea19282608d4b0ea91023539684880f56c21fc6d81fa9a39b604"))
    for name, value in examples.items():
        if name == "votes":
            for vote in value.values():
                validation(bytes.fromhex(vote))
        elif isinstance(value, dict):
            envelope(value)
        elif len(value) > 66:
            manifest(bytes.fromhex(value))
    policy = json.loads(frozen("policy.json", "31c1bb3ec3ddba79c45247b4b49e5a932af0830ef1d4aff2d88f47227bd5b9b3"))
    for entry in policy["lists"] + [policy["removed"], policy["expired"]]:
        envelope(entry)
    for name in ("rotate", "revoked", "publisher_revoke"):
        manifest(bytes.fromhex(policy[name]))
    for name in ("child", "fork", "grand"):
        for vote in policy[name]["votes"]:
            validation(bytes.fromhex(vote))
    for name in ("partial", "rotated", "equivocation"):
        validation(bytes.fromhex(policy[name]))
    print("All frozen public and synthetic signature equations matched.")
