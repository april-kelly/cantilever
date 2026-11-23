# cantilever

A terminal UI for reverse-engineering CAN traffic from `candump` logs: replay
captures, compare them, annotate what you learn, and export the result as a
DBC file that cantools, SavvyCAN, CANdb++ or python-can can load.

```
 cantilever  1 Playback   2 Compare                                                  project: untitled*
 Capture: ● brake ▾ Single   filter: (none)                sort: ID ┌ Inspector ───────────────────┐
┏ Messages (live state) · brake ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓│ 0x1A0 BrakeStatus            │
┃  ID       Name           Count     Hz DLC Data                   ┃│ tags: brake                  │
┃  0C9      ?                301    100   8 0E D8 00 00 00 00 00 0C┃│ confidence: Likely  tx: ABS  │
┃  1A0      BrakeStatus      150   49.9   8 01 B4 00 95 00 FF 00 4C┃│                              │
┃  2F0      ?                 60   20.0   2 80 03                  ┃│ Changes when the pedal is    │
┃  3E8      ?                 30   10.0   4 12 34 56 78            ┃│ pressed. Byte 3 unknown.     │
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛│ Signals (2)                  │
┌ Transport ───────────────────────────────────────────────────────┐│   PedalPos 8|8@1+            │
│ ⏸ PAUSED  x1    00:03.000 / 00:04.998  ━━━━━━━━━━━━━━●────────── ││     = 90 %                   │
└──────────────────────────────────────────────────────────────────┘└──────────────────────────────┘
```

The typical workflow: record a baseline log and a log of "the thing happening",
open both, look at the Compare view for what differs, then name, tag and
describe the interesting messages and bits. Annotations live in a small TOML
project file; the DBC is an export of it.

## Build and run

Requires Rust 1.88 or newer.

```sh
cargo build --release
./target/release/cantilever tests/data/idle.log tests/data/brake.log
```

```
cantilever [OPTIONS] [FILES]...            open logs (plain, .gz or .zst) in the TUI
cantilever idle.log brake.log vendor.dbc   .dbc files among them are imported
cantilever --project car.cantilever.toml       open a saved project
cantilever car.cantilever.toml [FILES]...      the same: a .toml among the files is the project
cantilever summary <FILES>...              per-ID statistics, no TUI
cantilever compare <A> <B>... [--by pgn] [--csv]
cantilever export --project p.cantilever.toml --out car.dbc [--include-guesses]
                                       [--include-stubs] [--cycle-times] [--tag T]
```

Useful options: `--split-iface` (one capture per interface of a multi-bus
log), `--iface can1`, `--bitrate 500k` or `--bitrate idle.log=250k` (for bus
load), `--dbc FILE` (import a DBC whatever its extension; repeatable),
`--j1939`, `--names pgns.csv`, `--filter EXPR`, `--cache`, `--theme
auto|truecolor|256|mono`, `--log-file FILE`.

### Input formats

| Format | Example |
| --- | --- |
| `candump -l` / `-L` log | `(1700000000.123456) can0 123#DEADBEEF` |
| extended ID | `(1700000000.123456) can0 18FEF100#0102030405060708` |
| CAN FD | `(1700000000.123456) can0 123##1AABBCCDD` |
| remote frame | `(1700000000.123456) can0 123#R` or `123#R4` |
| error frame | `(1700000000.123456) can0 20000080#0000000000000000` |
| human-readable with timestamps (`-ta`, `-td`, `-tz`, `-tA`) | `(1700000000.123456)  can0  123   [4]  DE AD BE EF` |

Malformed lines are counted and listed (`:errors`), never fatal. Delta
timestamps (`-td`) are detected and converted. Captures start at t = 0 by
default; `:align absolute` keeps real start times and `:offset <capture>
<time>` shifts one capture.

## The two views

**Playback** (`1`) replays the captures against one clock. The Monitor shows
one row per ID with the payload at the playhead, bytes that just changed
highlighted; `v` switches to the Trace, a chronological frame list. With
several captures open, `c` cycles Single / Stacked (one strip per capture) /
Merged (one stream ordered by time), and `C` chooses which captures take part.

**Compare** (`2`) shows every ID seen in any capture with a column group per
capture: presence, count, rate (and its change against the reference capture),
lengths, distinct payloads, changing bits, and a 0–100 diff score that sorts
the most different IDs to the top. `Enter` opens the message diff: a per-bit
activity heatmap per capture, byte ranges, the most frequent payloads, a
period histogram and a sparkline of the byte or signal under the cursor.

The Inspector on the right (`i`) shows what is known about the selected
message in either view.

### Keys

`?` lists every binding for the current view. The most used ones:

| Key | Action |
| --- | --- |
| `Space` | play / pause |
| `[` `]` `=` | slower, faster, back to 1x (0.01x … 100x, max) |
| `←` `→`, `Shift-←` `Shift-→` | seek 1 s, 10 s |
| `Home` `End`, `g` | start, end, go to a time (`1:23.456`, `+5s`) |
| `,` `.` | step one frame back / forward |
| `<` `>` | previous / next frame of the selected ID |
| `0` | stop and rewind; `l` toggles looping |
| `v`, `f` | Monitor ↔ Trace; follow the playhead again |
| `s` `r` `x` `b` | sort column, reverse, hide static IDs, binary payloads |
| `c`, `C`, `{` `}` | display mode, capture selector, previous / next capture |
| `m`, `'` `"` | add a bookmark, next / previous bookmark |
| `A` | mark this moment in each capture, then align the captures on it |
| `t` `n` `d` `N` | tag, name, describe, set the transmitting node |
| `B`, `S` | bit inspector, signal editor |
| `V` | mark rows for bulk tagging |
| `/`, `:` | edit the filter, command line |
| `u`, `Ctrl-r` | undo, redo |
| `Ctrl-s`, `E`, `o` | save the project, export DBC, open files (logs, a project, DBC files to import) |
| `J` `G` `P` | J1939 columns, group by PGN, apply annotations to the whole PGN |
| `R` `F` `p` `y` (Compare) | set reference, cycle preset, jump to Playback, copy CSV |
| `q` | quit (asks when there are unsaved changes) |

The mouse works too: click to select, wheel to scroll, click or drag the
timeline.

### Commands (`:`)

`w [file]`, `q`, `q!`, `wq`, `open <file>...`, `project <file>`,
`close|reload|split-iface [capture]`, `offset <capture> <time>`,
`align first|absolute`, `bitrate <capture> <rate>`, `label <capture> <name>`,
`goto <time>`, `speed <factor|max>`, `stop`, `filter [expr]`,
`filter save|load|delete <name>`, `filters`, `tags`, `nodes`, `bookmarks`,
`name <name>`, `tag <tag>`, `export dbc [file]`, `export compare <file.csv>`,
`export log <file>`, `import dbc <file>`, `protocol raw|j1939`,
`compare-by id|pgn`, `names <file.csv>`, `apply-names [all]`, `j1939-nodes`,
`claims`, `tp on|off`, `errors`, `set <option> <value>`, `undo`, `redo`,
`help`. Captures are named by their number or label.

`:open` and the open dialog take several files separated by spaces. A file
ending in `.toml` is opened as the project, replacing the session (you are
asked first when there are unsaved changes); files ending in `.dbc` are
imported into the project; everything else is opened as a capture in it. If a
file is missing, or the project or a DBC does not parse, nothing is opened.
`:project <file>` opens a project whatever the file is called. Relative paths
start at the directory cantilever was started in and `~/` is your home
directory; the project stores them as clean paths relative to the project
file.

### Filters (`/`)

One expression language for Monitor, Trace and Compare:

```
id:0x100-0x1FF  id:18FEF100  ext  std  fd
tag:brake  -tag:ignore  named  unnamed  annotated  conf:guess
iface:can1  capture:idle  changing  static  rate>10  count<100  dlc:8
data[1]&0x80  data[0]=0x10  data[2]>5
pgn:0xFEF1  sa:0x00  da:0xFF  prio:<4
"free text"      matches names, descriptions, signal names and notes
```

Terms separated by spaces are ANDed, `|` ORs, `-` or `!` negates, parentheses
group. Numbers after `id:` are hexadecimal; elsewhere they are decimal unless
prefixed with `0x`. `:filter save <name>` keeps a filter in the project.

## Annotating

Everything is optional and can be partial: a tag alone is a valid annotation.

* **Tags** (`t`): fuzzy picker; `Space` toggles, typing a new name and `Enter`
  creates it. `:tags` renames, recolours, merges and deletes.
* **Name** (`n`) and **description** (`d`, multi-line; `Ctrl-s` saves). Each
  message and signal has a confidence: Unknown, Guess, Likely or Confirmed
  (`Alt-1`…`Alt-4` in the description editor).
* **Bit inspector** (`B`): the payload as a byte × bit grid with the live
  value, how often each bit flips, and defined signals overlaid. Select bits
  (`v`) or bytes (`V`), then `d` attaches a free-text note or `S` opens the
  signal editor with start, length and byte order filled in. `o` flips the
  byte order and shows both interpretations of the current payload.
* **Suggestions** in the bit inspector: counters, checksum candidates, constant
  bytes and bits that differ from the reference capture, each accepted with one
  key.
* **Signals** carry name, layout, sign, factor, offset, min/max, unit,
  receivers, a value table, optional multiplexing and an SPN. Overlapping
  signals are allowed as alternative hypotheses; only one of them is exported.
* All edits are undoable (`u`, 1000 levels).

### J1939

`:protocol j1939` (or `--j1939`) shows priority, PGN, source and destination
address for 29-bit IDs, adds `pgn:` / `sa:` / `da:` / `prio:` filters, groups
rows by PGN (`G`), can match Compare rows by PGN (`:compare-by pgn`), decodes
address claims (`:claims`, `:j1939-nodes`) and shows reassembled transport
protocol messages (BAM and RTS/CTS) as single Trace entries. No SAE data is
bundled; load your own names with `:names file.csv`:

```
pgn,name
0xFEF1,Cruise And Vehicle Speed
pgn,spn,name,start_bit,length,factor,offset,unit
0xFEF1,84,Vehicle Speed,2.1,16,0.00390625,0,km/h
```

## Project file

`Ctrl-s` writes `<name>.cantilever.toml`: capture references (relative path, label,
colour, offset, interface, bitrate, SHA-256), tags, nodes, bookmarks, saved
filters, export settings and the annotations. Frames are never stored;
captures are parsed again on open (`--cache` keeps a binary cache next to the
project). Saves are atomic, and a modified project is autosaved every 60 s to
`<project>.autosave`, which is offered for recovery after a crash.

```toml
version = 1

[[capture]]
path = "logs/idle.log"
label = "idle"
bitrate = 500000

[message.0x1A0]
name = "BrakeStatus"
description = "Changes when the pedal is pressed. Byte 3 unknown."
tags = ["brake"]
confidence = "likely"
byte_notes = { 3 = "looks like a rolling counter" }

[[message.0x1A0.signal]]
name = "PedalPos"
start_bit = 8
length = 8
factor = 0.4
unit = "%"
confidence = "guess"
```

Message keys are the hex ID, with an `x` suffix for 29-bit IDs
(`0x18FEF100x`) and `+fd` for CAN FD. `start_bit` is the position of the
signal's **least significant bit**, counted as `byte * 8 + bit` with bit 0 the
LSB of each byte, for both byte orders. That differs from DBC, which numbers
Motorola signals from their most significant bit; the conversion happens on
export and import, and the UI shows the DBC notation (`7|16@0+`).

## DBC export and import

`E` (or `:export dbc file.dbc`, or `cantilever export`) writes a Vector-format DBC.

| In the project | In the DBC |
| --- | --- |
| nodes | `BU_`, transmitter on `BO_`, receivers on `SG_` |
| message | `BO_`; 29-bit IDs carry bit 31; unnamed ones become `MSG_<id>` |
| description, byte and bit notes | `CM_ BO_`, notes appended as `[byte 3] …` lines |
| signal, its description, value table | `SG_`, `CM_ SG_`, `VAL_` |
| multiplexing | `M` / `m<n>` |
| tags, confidence | attributes `CantileverTags`, `CantileverConfidence` (`CantileverSigTags`, `CantileverSigConfidence` on signals) |
| CAN FD, J1939 | `VFrameFormat` (`StandardCAN_FD`, `ExtendedCAN_FD`, `J1939PG`), `BusType`, `ProtocolType`, `SPN`, `NmStationAddress`, `NmJ1939*` |
| observed period (optional) | `GenMsgCycleTime` |

Export validates first: overlapping exported signals, signals beyond the
message length and duplicate names block the export; identifiers that had to
be sanitised are listed. Guess-confidence items are left out unless enabled.
Output is deterministic. The file is written as Windows-1252 when every
character allows it (what most DBC tools assume) and as UTF-8 otherwise.

An existing database is merged into the project by any of these:

* `o` (the open dialog) or `:open vendor.dbc`, alone or together with logs;
* `cantilever idle.log vendor.dbc` on the command line, or `--dbc FILE` for a
  database whose name does not end in `.dbc`;
* `:import dbc <file>`, which also takes any file name.

Where the database disagrees with the project, a merge view offers keep mine /
take theirs / keep both signals. Several files are merged one after the other,
each as its own undo step, so a later file is compared with what the earlier
ones brought in. Export followed by import reproduces the annotations.

## Configuration

`~/.config/cantilever/config.toml` (all keys optional):

```toml
fps = 30
theme = "auto"               # auto | truecolor | 256 | mono
default_byte_order = "intel"
cache = false
rate_change_percent = 10.0   # threshold of the "Rate changed" preset
autosave_secs = 60
undo_levels = 1000
mouse = true

[diff_weights]
presence = 0.5
rate = 0.15
dlc = 0.10
bits = 0.25

[keys.playback]              # contexts: global, playback, compare
p = "play-pause"
[keys.global]
q = "none"                   # unbind
ctrl-q = "quit"
```

## Performance

Measured with `examples/bench_load` and `examples/bench_ui` on a 20-core Linux
desktop, files in the page cache, release build:

| | Target | Measured |
| --- | --- | --- |
| parse throughput | ≥ 100 MB/s per file per core | 210–370 MB/s |
| 1 GB log (21.7 M frames) usable | < 10 s | 6.3 s |
| memory | 15 M frames in < 1 GB | 39.5 bytes per frame including payload (0.82 GB for 21.7 M frames) |
| seek | < 100 ms | 0.2 ms mean, 0.7 ms worst |
| comparison of 5 captures × 2000 IDs | < 1 s | 3 ms |
| key press to redraw on the 1 GB capture | < 50 ms | 14 ms worst (playback at max speed), otherwise below 3 ms |

Work that grows with the size of a capture (parsing, filtering the Trace by
payload, J1939 analysis, splitting by interface, exporting a log) runs on
worker threads once a capture exceeds 100 000 frames, so the UI stays live.

## Development

```sh
cargo test --workspace                         # unit, property, scenario and snapshot tests
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
INSTA_UPDATE=always cargo test -p cantilever --test snapshots   # re-record screen snapshots
```

* `crates/cantilever-core` — frame and capture model, parser, statistics,
  comparison, playback engine, filter language, J1939, project model. No UI
  dependencies.
* `crates/cantilever-dbc` — DBC export, import (via `can-dbc`) and merge.
* `crates/cantilever` — the ratatui application and the CLI. The TUI is driven
  headlessly in `crates/cantilever/tests` through ratatui's `TestBackend`.
* `tests/data` — sample logs and `generate.py`, which regenerates them.

Cross-validation against Python cantools:

```sh
cargo run -p cantilever-dbc --example crosscheck -- out/ 1     # seed 1
pip install cantools && python tools/cantools_check.py out/
```

The generator exports a randomised database and records how cantilever decodes
random payloads with it; the script makes cantools load the same file in
strict mode and decode the same payloads, and reports any difference.

Fuzzing (`fuzz/`, needs `cargo-fuzz` and a nightly toolchain):

```sh
cargo +nightly fuzz run parse_log fuzz/corpus/parse_log tests/data
cargo +nightly fuzz run import_dbc fuzz/corpus/import_dbc crates/cantilever-dbc/tests/data
```

The first directory receives the inputs the fuzzer finds; the sample files
only seed the run.

Benchmarks:

```sh
cargo run --release -p cantilever-core --example gen_log -- big.log 1000   # 1 GB synthetic log
cargo run --release -p cantilever-core --example bench_load -- big.log
cargo run --release -p cantilever --example bench_ui -- big.log
```

## Not in this version

* Live capture from SocketCAN. The playback engine only talks to a
  `FrameSource` trait, so a live source can be added without touching the
  views; transmitting frames is out of scope.
* ISO-TP, UDS, CANopen; log formats other than candump (ASC, BLF, TRC, PCAP).
* Annotating reassembled J1939 transport payloads (they are display-only).
