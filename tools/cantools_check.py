#!/usr/bin/env python3
"""Cross-validate cantilever's DBC export with Python cantools.

    cargo run -p cantilever-dbc --example crosscheck -- out/ [seed]
    python tools/cantools_check.py out/                 # decode cross-check
    python tools/cantools_check.py --load some.dbc ...  # strict load only

The cross-check loads `out/crosscheck.dbc` in cantools' strict mode (which
rejects overlapping signals and signals that do not fit their message), then
compares every message definition and every decoded value recorded in
`out/crosscheck.jsonl` with what cantools makes of the same file and payloads.
Raw integers must match exactly; scaled values within floating-point noise.
Float signals are compared through their bit pattern, so that NaN and the
infinities count as equal to themselves.
"""

import json
import math
import struct
import sys
from pathlib import Path

import cantools

EXTENDED = 0x80000000


def close(a, b):
    if math.isnan(a) or math.isnan(b):
        return math.isnan(a) and math.isnan(b)
    if math.isinf(a) or math.isinf(b):
        return a == b
    return math.isclose(a, b, rel_tol=1e-9, abs_tol=1e-9)


def float_from_bits(bits, length):
    """The IEEE 754 number with this bit pattern (32 or 64 bits)."""
    return struct.unpack("<f" if length == 32 else "<d", bits.to_bytes(length // 8, "little"))[0]


def check_definition(spec, msg, problems):
    where = f"{spec['name']} (0x{spec['id'] & 0x1FFFFFFF:X})"

    def expect(what, got, want):
        if got != want:
            problems.append(f"{where}: {what}: cantools has {got!r}, cantilever wrote {want!r}")

    expect("name", msg.name, spec["name"])
    expect("length", msg.length, spec["length"])
    expect("extended", msg.is_extended_frame, spec["extended"])
    expect("fd", bool(msg.is_fd), spec["fd"])
    expect("senders", list(msg.senders), [spec["sender"]] if spec["sender"] else [])
    expect("signal names", sorted(s.name for s in msg.signals), sorted(s["name"] for s in spec["signals"]))
    by_name = {s.name: s for s in msg.signals}
    for want in spec["signals"]:
        sig = by_name.get(want["name"])
        if sig is None:
            continue
        w = f"signal {want['name']}"
        expect(f"{w} start bit", sig.start, want["start"])
        expect(f"{w} length", sig.length, want["length"])
        expect(f"{w} byte order", sig.byte_order, want["byte_order"])
        expect(f"{w} float", bool(sig.is_float), want["float"])
        if not want["float"]:
            # A float is written with `-`, which says nothing about it.
            expect(f"{w} signed", sig.is_signed, want["signed"])
        if not close(float(sig.scale), want["scale"]) or not close(float(sig.offset), want["offset"]):
            problems.append(f"{where}: {w} scaling: cantools has ({sig.scale}, {sig.offset}), cantilever wrote ({want['scale']}, {want['offset']})")
        for bound in ("min", "max"):
            got = getattr(sig, bound + "imum")
            if (got is None) != (want[bound] is None) or (got is not None and not close(float(got), want[bound])):
                problems.append(f"{where}: {w} {bound}: cantools has {got!r}, cantilever wrote {want[bound]!r}")
        expect(f"{w} unit", sig.unit or None, want["unit"])
        expect(f"{w} receivers", list(sig.receivers), want["receivers"])
        choices = {str(k): str(v) for k, v in (sig.choices or {}).items()}
        expect(f"{w} value table", choices, want["choices"])
        if want["mux"] == "M":
            expect(f"{w} is multiplexer", sig.is_multiplexer, True)
        elif want["mux"] is None:
            expect(f"{w} multiplexer ids", sig.multiplexer_ids, None)
        else:
            expect(f"{w} multiplexer ids", sig.multiplexer_ids, [want["mux"]])


def cross_check(directory):
    directory = Path(directory)
    db = cantools.database.load_file(directory / "crosscheck.dbc", strict=True)
    problems = []
    messages = values = cases = unselected = 0
    multiplexed = {}
    floats = {}
    for line in (directory / "crosscheck.jsonl").read_text(encoding="utf-8").splitlines():
        record = json.loads(line)
        msg = db.get_message_by_frame_id(record["id"] & ~EXTENDED)
        if record["kind"] == "message":
            messages += 1
            check_definition(record, msg, problems)
            multiplexed[record["id"]] = {s["name"] for s in record["signals"] if isinstance(s["mux"], int)}
            floats[record["id"]] = {s["name"]: s["length"] for s in record["signals"] if s["float"]}
            continue
        cases += 1
        data = bytes.fromhex(record["data"])
        try:
            raw = msg.decode(data, decode_choices=False, scaling=False)
            scaled = msg.decode(data, decode_choices=False, scaling=True)
        except cantools.database.errors.DecodeError as e:
            # cantools refuses a multiplexer value that selects no signals. cantilever
            # shows the remaining signals; it must not show any multiplexed one.
            shown = multiplexed[record["id"]] & set(record["signals"])
            if not multiplexed[record["id"]] or shown:
                problems.append(f"{msg.name} {record['data']}: cantools: {e}; cantilever decoded {sorted(record['signals'])}")
            unselected += 1
            continue
        if set(raw) != set(record["signals"]):
            problems.append(f"{msg.name} {record['data']}: cantools decodes {sorted(raw)}, cantilever {sorted(record['signals'])}")
            continue
        for name, want in record["signals"].items():
            values += 1
            length = floats[record["id"]].get(name)
            if length is not None:
                number = float_from_bits(int(want["raw"]), length)
                if not close(float(raw[name]), number):
                    problems.append(f"{msg.name}.{name} {record['data']}: float {raw[name]} (cantools) != {number} (bits {want['raw']}, cantilever)")
                elif not close(float(scaled[name]), want["value"]):
                    problems.append(f"{msg.name}.{name} {record['data']}: value {scaled[name]} (cantools) != {want['value']} (cantilever)")
            elif int(want["raw"]) != raw[name]:
                problems.append(f"{msg.name}.{name} {record['data']}: raw {raw[name]} (cantools) != {want['raw']} (cantilever)")
            elif not close(float(scaled[name]), want["value"]):
                problems.append(f"{msg.name}.{name} {record['data']}: value {scaled[name]} (cantools) != {want['value']} (cantilever)")
    if messages != len(db.messages):
        problems.append(f"cantools sees {len(db.messages)} messages, cantilever wrote {messages}")
    for p in problems[:40]:
        print("MISMATCH", p)
    print(
        f"cantools {cantools.__version__}: {messages} messages, {cases} payloads "
        f"({unselected} with a multiplexer value that selects nothing), "
        f"{values} signal values compared, {len(problems)} mismatches"
    )
    return not problems


def load_only(paths):
    ok = True
    for path in paths:
        try:
            db = cantools.database.load_file(path, strict=True)
        except Exception as e:  # noqa: BLE001 - any failure to load is the finding
            print(f"FAILED {path}: {e}")
            ok = False
            continue
        signals = sum(len(m.signals) for m in db.messages)
        print(f"loaded {path}: {len(db.messages)} messages, {signals} signals, {len(db.nodes)} nodes")
    return ok


def main(argv):
    if len(argv) >= 2 and argv[0] == "--load":
        return 0 if load_only(argv[1:]) else 1
    if len(argv) != 1:
        print(__doc__)
        return 2
    return 0 if cross_check(argv[0]) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
