"""Build temporary v2 differential samples with the pinned XRPLA source checkout."""
import hashlib
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

PIN = {"history_codec": "cd82a9665dd45ea9642b8f161f0a79bad279170cf04c51248ef0f5203eb55791",
       "field_codec": "a344f658367b7119f9b15d7665a394b63e3b8d14b041c41e098e6eadd7e51bfb",
       "delta_codec": "d1aba2240316619008ea6fbf0129b08016ac35ffd1a6a935ca96518cac158960"}


class Frames:
    @staticmethod
    def compress(data, level):
        return subprocess.check_output(["zstd", "-q", "-c", f"-{level}"], input=data)

    @staticmethod
    def decompress(data):
        return subprocess.check_output(["zstd", "-qdc"], input=data)


def main(root):
    with tempfile.TemporaryDirectory() as folder:
        work = Path(folder)
        for name, expected in PIN.items():
            file = name + ".py"
            source = (root / "tools" / file).read_bytes()
            if hashlib.sha256(source).hexdigest() != expected:
                raise ValueError(f"unexpected {file}")
            (work / file).write_bytes(source)
        sys.path.insert(0, folder)
        import history_codec
        records = []
        for seq in (109037289, 109053423):
            lines = Path(f"tests/fixtures/{seq}.txt").read_text().splitlines()
            header = bytes.fromhex(lines[0].split()[0])
            record = bytearray(struct.pack("<II", seq, 118) + header + struct.pack("<I", len(lines)-1))
            for row in lines[1:]:
                for field in row.split()[:2]:
                    raw = bytes.fromhex(field)
                    record.extend(struct.pack("<I", len(raw)) + raw)
            records.append(record)
            rows = [(seq, bytes(record), [(bytes(32), b"")])]
            segment, _ = history_codec.encode(rows, Frames())
            restored = history_codec.Archive(segment, Frames()).restore()
            if history_codec.body_from_records(restored) != history_codec.original_body(rows):
                raise ValueError("reference mismatch")
            (work / str(seq)).write_bytes(segment)
        parent = bytes(32)
        chain = []
        for seq in range(256, 357):
            row = bytearray(records[seq % 2])
            struct.pack_into("<I", row, 0, seq)
            row[20:52] = parent
            struct.pack_into(">I", row, 8, seq)
            struct.pack_into(">II", row, 116, seq * 4 - 4, seq * 4)
            parent = hashlib.sha512(b"LWR\0" + row[8:126]).digest()[:32]
            chain.append((seq, bytes(row), []))
        segment, _ = history_codec.encode(chain, Frames(), page_ledgers=16, level=3)
        (work / "window").write_bytes(segment)
        for name, group in (("older", chain[:30]), ("newer", chain[30:100])):
            segment, _ = history_codec.encode(group, Frames(), page_ledgers=16, level=3)
            (work / name).write_bytes(segment)
        subprocess.run(["cargo", "test", "--release", "--offline", "--locked", "--bin", "xrplite",
                        "xrph_", "--", "--ignored", "--nocapture", "--test-threads=1"], check=True,
                       env=dict(os.environ, XRPH_FIXTURES=folder))


if __name__ == "__main__":
    main(Path(sys.argv[1]))
