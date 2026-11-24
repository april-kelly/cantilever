#!/usr/bin/env python3
"""Regenerate the sample candump logs in this directory.

The logs are synthetic but follow the exact output format of can-utils
`candump -L` (and of plain `candump -ta` / `-td` for the human-readable ones).
They tell a small story used by the tests and the README: `idle.log` is a
vehicle standing still, `brake.log` the same vehicle with the brake pedal
being pressed.  Run `python3 generate.py` to rewrite them; output is
deterministic.
"""
import gzip
import random
import struct
import subprocess

def crc8(data):
    crc = 0xFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = ((crc << 1) ^ 0x1D) & 0xFF if crc & 0x80 else (crc << 1) & 0xFF
    return crc ^ 0xFF

def fmt(ts_us, iface, ident, data, extended=False):
    idtxt = f"{ident:08X}" if extended else f"{ident:03X}"
    return f"({ts_us // 1_000_000}.{ts_us % 1_000_000:06d}) {iface} {idtxt}#{data.hex().upper()}"

def scenario(name, start_s, braking, seed):
    rng = random.Random(seed)
    events = []
    dur = 5_000_000
    def periodic(period_us, jitter_us, make):
        t = rng.randrange(0, period_us)
        n = 0
        while t < dur:
            events.append((t, make(t, n)))
            t += period_us + rng.randrange(-jitter_us, jitter_us + 1)
            n += 1
    # Pedal position: 0 until 1.5 s, ramps to 180 by 2.5 s, released at 4 s.
    def pedal(t):
        if not braking or t < 1_500_000 or t > 4_000_000:
            return 0
        return min(180, (t - 1_500_000) * 180 // 1_000_000)
    def speed(t):  # 1/256 km/h
        if not braking:
            return 0
        v = 60 * 256
        if t > 1_500_000:
            v = max(0, v - (t - 1_500_000) * 20 * 256 // 1_000_000)
        return v
    def engine(t, n):
        rpm = 800 + rng.randrange(-12, 13) + (0 if not braking else max(0, 900 - t // 4000))
        return (0x0C9, False, struct.pack(">HBxxxxB", rpm * 4, 0x12 if not braking else 0x00, n & 0x0F))
    def brake(t, n):
        p = pedal(t)
        body = bytes([0x01 if p > 0 else 0x00, p, 0x00, n & 0xFF, 0x00, 0xFF, 0x00])
        return (0x1A0, False, body + bytes([crc8(body)]))
    def static(t, n):
        return (0x3E8, False, bytes.fromhex("12345678"))
    def ccvs(t, n):
        return (0x18FEF100, True, struct.pack("<BHBBBBB", 0xF3, speed(t), 0x00, 0xC0 if pedal(t) else 0x00, 0xFF, 0xFF, 0xFF))
    def eec1(t, n):
        rpm = 800 + rng.randrange(-8, 9)
        return (0x0CF00400, True, struct.pack("<BBBHBBB", 0xF0, 0x7D, 0x7D + (n % 3), rpm * 8, 0x00, 0x0F, 0xFF))
    def lamp(t, n):
        return (0x2F0, False, bytes([0x80 if pedal(t) else 0x00, n & 0x03]))
    def idle_only(t, n):
        return (0x4B0, False, bytes([n & 0xFF, 0xAA, 0x55]))
    periodic(10_000, 150, engine)
    periodic(20_000, 200, brake)
    periodic(100_000, 500, static)
    periodic(100_000, 800, ccvs)
    periodic(20_000, 300, eec1)
    if braking:
        periodic(50_000, 400, lamp)
    else:
        periodic(200_000, 900, idle_only)
    events.sort(key=lambda e: e[0])
    base = start_s * 1_000_000
    lines = [fmt(base + t, "can0", ident, data, ext) for t, (ident, ext, data) in events]
    with open(f"{name}.log", "w") as f:
        f.write("\n".join(lines) + "\n")
    return lines

idle = scenario("idle", 1_700_000_000, False, 1)
brake = scenario("brake", 1_700_000_600, True, 2)

# The same capture compressed, for the transparent-decompression tests.
with open("idle.log", "rb") as src, gzip.GzipFile("idle.log.gz", "wb", mtime=0) as dst:
    dst.write(src.read())
try:
    subprocess.run(["zstd", "-q", "-f", "-o", "brake.log.zst", "brake.log"], check=True)
except (FileNotFoundError, subprocess.CalledProcessError):
    print("zstd not available: brake.log.zst not regenerated")

# Every frame type the parser knows, two interfaces, and lines that must be skipped.
mixed = """\
(1700001000.000000) can0 123#DEADBEEF
(1700001000.010000) can1 18FEF100#0102030405060708
(1700001000.020000) can0 123##1AABBCCDD
(1700001000.030000) can0 1ABCDEF0##3000102030405060708090A0B
(1700001000.040000) can0 123#R
(1700001000.050000) can0 124#R4
(1700001000.060000) can0 20000080#0000000000000000
this line is not a frame
(1700001000.070000) can1 7FF#
(1700001000.080000) can0 123#DEADBEEG
(1700001000.090000) can0 800#00
(1700001000.100000) can0 123#DEADBEFF T
(1700001000.110000) can1 18FEF100#0102030405060709

(1700001000.120000) can0 123#DEADBEEF
"""
open("mixed.log", "w").write(mixed)

# `candump -ta can0` (absolute) and `candump -td can0` (delta) console output.
human_ta = [f" ({1_700_002_000 + i // 100}.{(i % 100) * 10_000:06d})  can0  {0x100 + (i % 3) * 0x10:03X}   [{2}]  {i % 256:02X} {0xA0 + i % 3:02X}" for i in range(30)]
human_ta.insert(5, " (1700002000.045000)  can0  18FEF100   [8]  01 02 03 04 05 06 07 08")
human_ta.insert(9, " (1700002000.075000)  can0  321  [12]  00 11 22 33 44 55 66 77 88 99 AA BB")
human_ta.insert(12, " (1700002000.095000)  can0  100   [0]  remote request")
open("human_ta.log", "w").write("\n".join(human_ta) + "\n")
human_td = [" (000.000000)  can0  100   [2]  00 A0"]
for i in range(1, 30):
    gap = [10_000, 2_500, 7_500][i % 3]
    human_td.append(f" (000.{gap:06d})  can0  {0x100 + (i % 3) * 0x10:03X}   [2]  {i % 256:02X} A{i % 3}")
open("human_td.log", "w").write("\n".join(human_td) + "\n")

# J1939: address claims, a BAM and an RTS/CTS transport session, PDU1 and PDU2 traffic.
def j(prio, pgn, da, sa):
    pf = (pgn >> 8) & 0xFF
    ident = (prio << 26) | ((pgn & 0x3FF00) << 8) | sa
    ident |= (da << 8) if pf < 240 else ((pgn & 0xFF) << 8)
    return ident
t0 = 1_700_003_000_000_000
ev = []
ev.append((0, j(6, 0xEE00, 0xFF, 0x00), struct.pack("<Q", 0x8000_2100_0420_0001)))
ev.append((5_000, j(6, 0xEE00, 0xFF, 0x21), struct.pack("<Q", 0x0001_3300_0860_0002)))
for i in range(40):
    ev.append((20_000 + i * 50_000, j(3, 0xF004, 0, 0x00), struct.pack("<BBBHBBB", 0xF0, 0x7D, 0x80 + i % 4, (800 + i) * 8, 0, 0x0F, 0xFF)))
    ev.append((30_000 + i * 50_000, j(6, 0xFEF1, 0, 0x00), struct.pack("<BHBBBBB", 0xF3, i * 64, 0, 0, 0xFF, 0xFF, 0xFF)))
    if i % 2 == 0:
        ev.append((35_000 + i * 50_000, j(6, 0xFEF1, 0, 0x21), struct.pack("<BHBBBBB", 0xF3, i * 64 + 3, 0, 0, 0xFF, 0xFF, 0xFF)))
# BAM: DM1 (PGN 0xFECA), 17 bytes in 3 packets from SA 0x00.
dm1 = bytes(range(1, 18))
ev.append((500_000, j(7, 0xEC00, 0xFF, 0x00), bytes([32, 17, 0, 3, 0xFF, 0xCA, 0xFE, 0x00])))
for seq in range(3):
    chunk = dm1[seq * 7:seq * 7 + 7].ljust(7, b"\xff")
    ev.append((560_000 + seq * 60_000, j(7, 0xEB00, 0xFF, 0x00), bytes([seq + 1]) + chunk))
# RTS/CTS: PGN 0xD300, 9 bytes in 2 packets from 0x21 to 0x00.
ev.append((1_000_000, j(7, 0xEC00, 0x00, 0x21), bytes([16, 9, 0, 2, 2, 0x00, 0xD3, 0x00])))
ev.append((1_010_000, j(7, 0xEC00, 0x21, 0x00), bytes([17, 2, 1, 0xFF, 0xFF, 0x00, 0xD3, 0x00])))
ev.append((1_020_000, j(7, 0xEB00, 0x00, 0x21), bytes([1, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7])))
ev.append((1_030_000, j(7, 0xEB00, 0x00, 0x21), bytes([2, 0xA8, 0xA9, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF])))
ev.append((1_040_000, j(7, 0xEC00, 0x21, 0x00), bytes([19, 9, 0, 2, 0xFF, 0x00, 0xD3, 0x00])))
# A request (PDU1) for the address claim PGN.
ev.append((1_500_000, j(6, 0xEA00, 0xFF, 0x21), bytes([0x00, 0xEE, 0x00])))
ev.sort(key=lambda e: e[0])
open("j1939.log", "w").write("\n".join(fmt(t0 + t, "can0", ident, data, True) for t, ident, data in ev) + "\n")

# PGN / SPN names for the J1939 sample (made-up wording, not SAE text).
open("j1939_names.csv", "w").write("""\
pgn,name
0xF004,Engine Controller 1
0xFEF1,Cruise And Vehicle Speed
0xFECA,Active Trouble Codes
pgn,spn,name,start_bit,length,factor,offset,unit
0xF004,190,Engine Speed,4.1,16,0.125,0,rpm
0xF004,513,Actual Torque,3.1,8,1,-125,%
0xFEF1,84,Vehicle Speed,2.1,16,0.00390625,0,km/h
""")
# J1939 diagnostics: three ECUs sending DM1 once a second, and a DM2 on request.
# The engine has no fault at first, one from 2 s (amber lamp), a second one
# from 4 s (the list then takes a transport session, and the red lamp is on),
# and the first is gone from 7 s. The brakes report a proprietary code
# throughout; the transmission reports that it has none.
def dtc(spn, fmi, count):
    return bytes([spn & 0xFF, (spn >> 8) & 0xFF, ((spn >> 16) << 5) | fmi, count])
def report(t, pgn, sa, lamps, flash, codes):
    """A list of trouble codes: one frame, or announced to all and sent in packets."""
    body = bytes([lamps, flash]) + (b"".join(codes) if codes else bytes(4))
    if len(body) <= 8:
        return [(t, j(6, pgn, 0xFF, sa), body.ljust(8, b"\xff"))]
    packets = -(-len(body) // 7)
    out = [(t, j(7, 0xEC00, 0xFF, sa), bytes([32, len(body), 0, packets, 0xFF]) + pgn.to_bytes(3, "little"))]
    for seq in range(packets):
        chunk = body[seq * 7:seq * 7 + 7].ljust(7, b"\xff")
        out.append((t + 50_000 * (seq + 1), j(7, 0xEB00, 0xFF, sa), bytes([seq + 1]) + chunk))
    return out
t0 = 1_700_004_000_000_000
ev = []
ev.append((0, j(6, 0xEE00, 0xFF, 0x00), struct.pack("<Q", 0x8000_2100_0420_0001)))
ev.append((4_000, j(6, 0xEE00, 0xFF, 0x03), struct.pack("<Q", 0x8000_2300_0420_0002)))
ev.append((8_000, j(6, 0xEE00, 0xFF, 0x0B), struct.pack("<Q", 0x8000_2900_0420_0003)))
for i in range(100):
    ev.append((20_000 + i * 100_000, j(3, 0xF004, 0, 0x00), struct.pack("<BBBHBBB", 0xF0, 0x7D, 0x80 + i % 4, (800 + i) * 8, 0, 0x0F, 0xFF)))
oil_low, coolant_high = dtc(100, 1, 3), dtc(110, 0, 1)
for s in range(10):
    t = s * 1_000_000
    if s < 2:
        engine = (0x00, 0xFF, [])
    elif s < 4:
        engine = (0x04, 0xFF, [oil_low])
    elif s < 7:
        engine = (0x14, 0xFF, [oil_low, coolant_high])
    else:
        # The amber lamp flashes fast once the engine is only hot.
        engine = (0x04, 0xF7, [coolant_high])
    ev += report(t + 200_000, 0xFECA, 0x00, *engine)
    ev += report(t + 400_000, 0xFECA, 0x0B, 0x01, 0xFF, [dtc(520_200, 31, 12)])
    ev += report(t + 600_000, 0xFECA, 0x03, 0x00, 0xFF, [])
# A service tool asks everyone for DM2; the engine answers with what was active before.
ev.append((8_450_000, j(6, 0xEA00, 0xFF, 0xF9), bytes([0xCB, 0xFE, 0x00])))
ev += report(8_500_000, 0xFECB, 0x00, 0x04, 0xF7, [oil_low, dtc(190, 2, 1)])
ev.sort(key=lambda e: e[0])
open("dtc.log", "w").write("\n".join(fmt(t0 + t, "can0", ident, data, True) for t, ident, data in ev) + "\n")

# What some of those codes mean, as a table to import (made-up wording, not SAE text).
open("dtc_codes.csv", "w").write("""\
spn,fmi,spn_name,name,description
100,,Engine oil pressure,,
100,1,,Oil pressure critically low,"Seen with the sender unplugged.
The red lamp follows a few seconds later."
110,,Engine coolant temperature,,
520200,31,,Trailer brake warning,
""")
print(f"idle.log: {len(idle)} frames, brake.log: {len(brake)} frames")
