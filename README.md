# cantilever

A terminal UI for reverse-engineering CAN traffic, from `candump` logs or live
from a SocketCAN interface: replay captures, compare them, annotate what you
learn, and export the result as a DBC file that cantools, SavvyCAN, CANdb++ or
python-can can load.

```
 cantilever  0 Capture   1 Playback   2 Compare   3 Signals   4 DTC              project: untitled*
 Capture: ● brake ▾ Single   filter: (none)                sort: ID ┌ Inspector ───────────────────┐
┏ Messages (live state) · brake ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓│   0x1A0 BrakeStatus          │
┃  ID       Name           Count     Hz DLC Data                   ┃│   tags: brake                │
┃  0C9      ?                301    100   8 0E D8 00 00 00 00 00 0C┃│   description: Changes when  │
┃  1A0      BrakeStatus      150   49.9   8 01 B4 00 95 00 FF 00 4C┃│     the pedal is pressed.    │
┃  2F0      ?                 60   20.0   2 80 03                  ┃│     Byte 3 unknown.          │
┃  3E8      ?                 30   10.0   4 12 34 56 78            ┃│   confidence: Likely         │
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛│ Signals (2)                  │
┌ Transport ───────────────────────────────────────────────────────┐│   PedalPos 8|8@1+            │
│ ⏸ PAUSED  x1    00:03.000 / 00:04.998  ━━━━━━━━━━━━━━●────────── ││     = 90 %                   │
└──────────────────────────────────────────────────────────────────┘└──────────────────────────────┘
```

(The Playback view, with the Inspector that `i` opens beside it.)

The typical workflow: record a baseline log and a log of "the thing happening"
(with `candump`, or here: see [Live capture](#live-capture)), look at the
Compare view for what differs, then name, tag and describe the interesting
messages and bits, and try out in the Signals view what the bytes of a message
might mean. On a J1939 bus the DTC view lists the trouble codes the ECUs
report, to be named and described as well. Annotations live in a small TOML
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
cantilever --live [INTERFACE] [FILES]...   start with the live capture dialog (Linux)
cantilever summary <FILES>...              per-ID statistics, no TUI
cantilever compare <A> <B>... [--by pgn] [--csv]
cantilever export --project p.cantilever.toml --out car.dbc [--include-guesses]
                                       [--include-stubs] [--cycle-times] [--tag T]
```

Useful options: `--split-iface` (one capture per interface of a multi-bus
log), `--iface can1`, `--bitrate 500k` or `--bitrate idle.log=250k` (for bus
load), `--dbc FILE` (import a DBC whatever its extension; repeatable),
`--j1939`, `--names pgns.csv`, `--dtc codes.csv` (import a table of J1939
trouble codes; repeatable), `--filter EXPR`, `--cache`, `--theme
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

## Live capture

`L` (or `:live`, or starting with `--live`) records from a SocketCAN interface
while you look at what arrives. It opens a dialog with the CAN interfaces that
`ip link` lists, each shown as it is set at this moment:

```
┏ Live capture ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓
┃ Interface          can0  can1  vcan0                                             ┃
┃ Bitrate           500k                                                           ┃
┃ Sample point      0.875                                                          ┃
┃ Listen only       [ ] no                                                         ┃
┃ Record to         can0.log                                                       ┃
┃ now: gs_usb · down · 250 kbit/s · sample point 0.875 · listen-only               ┃
┃ Enter first runs these as root, through sudo where it takes that:                ┃
┃ ip link set can0 type can bitrate 500000 sample-point 0.875 listen-only off      ┃
┃ ip link set can0 up                                                              ┃
┃                                                                                  ┃
┃ never transmit, not even the acknowledgement of a frame                          ┃
┃ ↑↓ fields · Enter start capturing · Ctrl-r look again · Esc cancel               ┃
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛
```

The fields start out with the adapter's current settings: bitrate, sample
point (`0.875` or `87.5%`; empty leaves it to the driver), listen-only, and
CAN FD with its data bitrate where the controller may be able to do it. `←`
`→` on the first field choose another interface, whose settings then replace
them. A virtual interface (`vcan`, `vxcan`) has nothing to set. The `now:`
line says how the interface is, and the lines after it what `Enter` will do
about the difference, as the `ip` commands it will run: none when the
interface is up and already set as the fields say, only `ip link set … up`
when it is merely down, and never more than what differs (changing a setting
means taking the interface down first, which interrupts whoever else uses
it). A controller that went bus-off is restarted. With no CAN interface
present the dialog says so and keeps looking, so an adapter plugged in now
appears by itself; `Ctrl-r` looks again at once.

The Capture view (`0`) lists the same interfaces, as they are set, under the
captures of the project, and keeps the list up to date. `Tab` goes to it, and
`Enter` on an interface opens this dialog for that interface.

**Root.** Reading an interface takes no privileges; setting one up does. The
commands are first tried as you, which is enough for root and for a user who
may administer the network. Where that is refused they are run through
`sudo`, the way they would be in a terminal, except that `sudo` talks to a
dialog: what it says is shown, and what it asks can be answered there. That
is a password in most places, and may be something else first:

```
┏ sudo ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓
┃ Setting up can0 takes root. Once sudo knows it is you, it runs:                  ┃
┃   ip link set can0 type can bitrate 500000 sample-point 0.875 listen-only off    ┃
┃   ip link set can0 up                                                            ┃
┃                                                                                  ┃
┃ [sudo] Place your finger on the fingerprint reader                               ┃
┃ [sudo] Verification timed out                                                    ┃
┃                                                                                  ┃
┃ [sudo: authenticate] Password: ••••••                                            ┃
┃ It goes to sudo and nowhere else: it is not kept, shown or written down.         ┃
┃ Enter give it to sudo · Esc give up                                              ┃
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛
```

* The words in the dialog are `sudo`'s own, and so is the decision: a finger
  on the reader, a password, a code, or nothing at all when `sudo` still
  remembers you from this terminal or is set up not to ask. In the last case
  no dialog appears.
* What you type shows as dots. It is written to `sudo`'s standard input and
  to nothing else, and wiped from memory afterwards. It can be typed before
  `sudo` asks (while it still waits for a finger, say) and is handed over
  when it does.
* If `sudo` does not take an answer it asks again, as often as it sees fit;
  its last word is shown when it gives up. `Esc` gives up on your side.
* `sudo` is only ever run to run one of the commands shown, never to find
  out whether it would ask: where failed attempts are counted, an attempt
  nobody can answer counts as one.
* Without `sudo`, or if you would rather not: run the commands shown in
  another terminal, press `Ctrl-r`, and `Enter` then has nothing left to set
  up.

**The capture.** What is heard is written to a candump log as it arrives:
`can0.log` (or `can0-2.log`, …) next to the project, or in the directory
cantilever was started in while the project has no file yet, or wherever
*Record to* says. A recording never replaces a file that exists. So a live
capture is a capture like any other, labelled by its file, that happens to be
growing: it is in the project, and the log is complete on disk when it is
stopped, or when something stops cantilever.

While it runs, `● LIVE can0` is in the top bar of every view and the capture
is marked `LIVE` wherever it is named. Playback follows the newest frames
(the transport says `● LIVE`): `Space` holds the picture still while the
recording goes on, `←` and `,` look back, and `End` returns to the live
edge. The Monitor, the Trace, filters, Compare (brought up to date twice a
second), the Signals view, J1939 and annotating all work on what has arrived
so far, also next to captures opened from files.

`L` again asks whether to stop, and `:live stop` stops without asking (that
is the way in the Signals view, where `L` moves a signal). `:live can1` opens
the dialog for a second capture, from another interface; in the Capture view,
`Enter` on an interface that is being recorded asks whether to stop that
capture, and no other. Quitting and opening another project stop what is
running first.

When things go wrong: an interface that goes down is waited for, one that is
unplugged ends the capture and keeps what was heard. Frames that arrived
faster than they could be read are counted and reported. If the log can no
longer be written, that is said, and `:export log <file>` saves what is in
memory. A capture that heard nothing leaves neither a capture nor a file
behind, and says so, which usually means the wrong bitrate.

To try it without hardware:

```sh
sudo modprobe vcan && sudo ip link add dev vcan0 type vcan && sudo ip link set vcan0 up
cantilever --live vcan0        # and in another terminal: cangen vcan0
```

Limits: SocketCAN is Linux; elsewhere the dialog says there is nothing to
capture from. cantilever only listens: it never sends a frame (whether the
controller acknowledges frames is the *Listen only* setting). Error frames
are recorded. A capture is held in memory while it is open, about 40 bytes
per frame, which is some 290 MB for an hour at 2000 frames a second.

## The views

**Capture** (`0`) is where captures come from and are looked after:

```
 cantilever  0 Capture   1 Playback   2 Compare   3 Signals   4 DTC              project: untitled*
 Capture: ● brake ▾ Single   timeline: every capture starts at 0                         3 captures
┏ Captures · 3 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓
┃  #     Capture     State        Frames  IDs Length      Bitrate       Offset     File            ┃
┃  1 [x] ● brake *   on display     1202    6 00:04.998   —                        brake.log       ┃
┃  2 [x] ● idle      ready          1125    6 00:04.997   —                        idle.log        ┃
┃  3 [x] ● mixed     ready            11    6 00:00.120   500 kbit/s    -1.250 s   mixed.log       ┃
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛
┌ mixed ───────────────────────────────────────────────────────────────────────────────────────────┐
│ File      logs/mixed.log · 559 B                                                                 │
│ Recorded  2023-11-14 22:30:00 UTC                                                                │
│ Frames    11 in 00:00.120 · 8 data, 2 remote, 1 error · 6 IDs · 91.7 frames/s                    │
│ Bus       can0, can1 · 500 kbit/s · load 1.7 %                                                   │
│ Timeline  starts at 00:00.000 (offset -1.250 s) · takes part in Stacked and Merged               │
│ Notes     3 malformed lines (i lists them) · s splits it by interface                            │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
┌ CAN interfaces ──────────────────────────────────────────────────────────────────────────────────┐
│  can0   gs_usb · down · 250 kbit/s · sample point 0.875 · listen-only                            │
│  vcan0  vcan · up · nothing to set                                                               │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

The table has the captures of the project by the numbers `:` commands take:
which one the other views show, which take part in Stacked and Merged
(`[x]`), which is the reference of Compare (`*`), and which are being
recorded or failed to load. Under it is all there is to say about the capture
under the cursor, and under that the CAN interfaces of the machine as they
are set at this moment. `Tab` moves between the captures and the interfaces.

| Key | Action |
| --- | --- |
| `o`, `L` | open files; capture live, or stop capturing |
| `Enter` | show the capture in Playback; on an interface, capture from it (or stop the capture that is recorded from it) |
| `Space` | take the capture in or out of Stacked and Merged |
| `c`, `t` | display mode: Single, Stacked, Merged; timeline: every capture starts at 0, or real start times |
| `e` | label, colour, time offset and bitrate |
| `*` | make it the reference of Compare |
| `r` `R` | read it from its file again; point it at a file that has moved |
| `s` | split it into one capture per interface |
| `i` | its malformed lines, or why it did not load |
| `w` | write it to a candump log |
| `d` | remove it from the project (a capture that is being recorded is stopped first) |

These are the keys of the capture list (`C`), which does the same from any
view in a dialog. Keys that work on a message (`n`, `S`, `B`, `/`…) have
nothing to work on here and say so.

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

**Signals** (`3`) plots the message selected in either of the other views,
one lane per signal, and reshapes signals with single keys; see
[Trying out signals](#trying-out-signals).

**DTC** (`4`) lists the J1939 trouble codes the ECUs report in their
diagnostic messages, with what each is doing at the playhead, and keeps what
you know about them; see [Trouble codes](#trouble-codes-dtc).

**The selected message** is the same in every view. The message under the
cursor in Playback is the one under the cursor in Compare, the one Signals
plots and the one the Inspector shows, and it stays that until you move a
cursor to another one: the views can be changed as often as it takes to look
at one message from all sides. Coming from Compare with a message the capture
on display does not have, Playback shows a capture that has it. In the Trace,
where the cursor is on a frame, the frames of the selected message are marked
`▸`. (Before you have chosen a message each table has its cursor on its first
row: the Monitor on the first ID, Compare on what differs most. Doing
something to the message under the cursor, such as opening or naming it, is
choosing it.)

The Inspector shows what is known about the selected message in Playback and
Compare: its name, its tags and its description (all three are there, saying
`(unnamed)` or `(none)`, before anything is known), figures per capture, its
signals and its notes. It is hidden until asked for. `i` opens it to the
right of the view with the cursor in it, since it is opened to be used, and
`i` again closes it; `Enter` on a message in Playback goes to it too. `Esc`
or `Tab` give the keys back to the table: on a screen of 100 columns or more
the Inspector then stays open beside it, and on a narrower one it is there
for as long as it has the keys. In the Inspector `↑` `↓` move over the name,
the tags, the description, the signals and the notes, and what the cursor is
on is edited with `Enter` (the message is named, tags are chosen, the
description is written, a signal or a note is edited) and removed with `x`: a
signal or a note is deleted, the name or the description cleared, the tags
taken off the message. The cursor starts on the first signal when the message
has signals, with the name, the tags and the description above it, and on
the name otherwise. The bottom line says what the keys do where the cursor
is.

The capture on display is named in every view: in the line under the tabs in
Capture, Playback, Signals and DTC (`Capture: ● brake`), per column group in
Compare, and with `LIVE` beside it while it is being recorded.

### Keys

`?` opens the help: every key and every command, in tabs by subject (General,
Capture, Playback, Annotate, Compare, Signals, DTC, Filter, Commands), each with
what belongs together under a heading. It opens on the tab of the view it is
asked for in, and shows the keys as they are bound, also where the config file
changed them. `←` `→` turn the tabs. `/` searches all of them at once: for
words (`bookmark`, `byte order`), or for a key by its name (`G`, `ctrl-s`,
`space`) to see what that key does in each view; `Enter` keeps what was found
to scroll through, `Esc` goes back to the tabs. `:help <words>` opens the help
on a search.

The most used keys:

| Key | Action |
| --- | --- |
| `0` `1` `2` `3` `4` | the Capture, Playback, Compare, Signals and DTC views |
| `Space` | play / pause |
| `[` `]` `=` | slower, faster, back to 1x (0.01x … 100x, max) |
| `←` `→`, `Shift-←` `Shift-→` | seek 1 s, 10 s |
| `Home` `End`, `g` | start, end, go to a time (`1:23.456`, `+5s`) |
| `,` `.` | step one frame back / forward |
| `<` `>` | previous / next frame of the selected ID |
| `Backspace` | stop and rewind; `l` toggles looping |
| `v`, `f` | Monitor ↔ Trace; follow the playhead again |
| `s` `r` `x` `b` | sort column, reverse, hide static IDs, binary payloads |
| `c`, `C`, `{` `}` | display mode, capture selector, previous / next capture |
| `L` | capture live from a CAN interface, or stop capturing |
| `i`, `Enter`, `Tab` | open the Inspector and go to it (or close it), go to it from a message, move the focus |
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
`live [interface|stop]`, `close|reload|split-iface [capture]`, `offset <capture> <time>`,
`align first|absolute`, `bitrate <capture> <rate>`, `label <capture> <name>`,
`goto <time>`, `speed <factor|max>`, `stop`, `filter [expr]`,
`filter save|load|delete <name>`, `filters`, `tags`, `nodes`, `bookmarks`,
`name <name>`, `tag <tag>`, `export dbc [file]`, `export compare <file.csv>`,
`export log <file>`, `import dbc <file>`, `export dtc <file.csv>`,
`import dtc <file.csv>`, `graph line|histogram|waterfall|auto`, `protocol raw|j1939`,
`compare-by id|pgn`, `names <file.csv>`, `apply-names [all]`, `j1939-nodes`,
`claims`, `tp on|off`, `errors`, `set <option> <value>`, `undo`, `redo`,
`help [words]`. Captures are named by their number (the Capture view shows
it) or label.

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
  creates it. `Del` deletes the tag under the cursor from the project, with
  every use of it (it says how many and asks first; `u` brings it back). To
  take tags off one message only, untick them, or press `x` on the tags in
  the Inspector. `:tags` renames, recolours, merges and deletes. The Monitor
  shows the tags of each message in a column as wide as they need, where the
  screen has the room.
* **Name** (`n`) and **description** (`d`, multi-line; `Ctrl-s` saves). Each
  message and signal has a confidence: Unknown, Guess, Likely or Confirmed
  (`Alt-1`…`Alt-4` in the description editor). The Inspector shows the name
  first and the description in full, and `Enter` on either there edits it.
* **Bit inspector** (`B`): the payload as a byte × bit grid with the live
  value, how often each bit flips, and defined signals overlaid. Select bits
  (`v`) or bytes (`V`), then `d` attaches a free-text note or `S` opens the
  signal editor with start, length and byte order filled in. `o` flips the
  byte order and shows both interpretations of the current payload.
* **Suggestions** in the bit inspector: counters, checksum candidates, constant
  bytes and bits that differ from the reference capture, each accepted with one
  key.
* **Signals** carry name, layout, type (unsigned, signed, or a float of 8, 10,
  12, 14, 16, 32 or 64 bits), factor, offset, min/max, unit, receivers, a value
  table, optional multiplexing and an SPN. Overlapping signals are allowed as
  alternative hypotheses; only one of them is exported. `S` opens the editor
  with every property; the Signals view (`3`) changes one at a time and
  shows at once what the values turn into.
* All edits are undoable (`u`, 1000 levels).

## Trying out signals

The Signals view (`3`) is for finding out what the bytes of a message mean by
trying: every change is one key, redraws the graph at once and is one undo
step.

```
 cantilever  0 Capture   1 Playback   2 Compare   3 Signals   4 DTC              project: untitled*
 Capture: ● brake ▾ 1 of 2 with this message ({ } switch)
┌ 0x1A0 BrakeStatus · 8 bytes · payload at 00:03.000 · 250 frames · 50.0 Hz ───────────────────────┐
│ byte  0  01    1  B4    2  00    3  95    4  00    5  FF    6  00    7  4C                       │
│ bits  00000001 10110100 00000000 10010101 00000000 11111111 00000000 01001100                    │
│ B3_7 · start 31 · 1 bit · Intel · bit · scale 1 · offset 0 · unit — · = 1                        │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
┏ Waterfall (auto) · 10 signals + 1 byte without one ━━━━━━━━━━━━━━━━━━━━━━━ 00:00.000 – 00:04.998 ┓
┃  Pressed      0|1@1+    bit     Pressed ▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▒███████████████████████████▒▁▁▁▁▁▁▁▁▁▁▁┃
┃  PedalPos     8|8@1+    uint       90 % ▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▂▂▃▃▄▅▅▆▆▇██████████████████▁▁▁▁▁▁▁▁▁▁▁▁┃
┃▸ B3_7         31|1@1+   bit           1 ▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▒███████████████████████████┃
┃  B3_6         30|1@1+   bit           0 ▁▁▁▁▁▁▁▁▁▁▁▁▁▁▒██████████████▒▁▁▁▁▁▁▁▁▁▁▁▁▁▒█████████████┃
┃  B3_5         29|1@1+   bit           0 ▁▁▁▁▁▁▁▒██████▒▁▁▁▁▁▁▁███████▒▁▁▁▁▁▁▒██████▒▁▁▁▁▁▁▁▒█████┃
┃  B3_4         28|1@1+   bit           1 ▁▁▁▒███▒▁▁▁███▒▁▁▁▒███▁▁▁▒███▒▁▁▁███▒▁▁▁▒██▒▁▁▁▒███▒▁▁▒██┃
┃  B3_3         27|1@1+   bit           0 ▁▁█▒▁▒█▒▁▒█▁▒█▒▁▒█▒▁▒█▁▒█▒▁▒█▒▁██▁▒█▒▁▒█▒▁█▒▁▒█▒▁▒█▒▁█▒▁▒┃
┃  B3_2         26|1@1+   bit           1 ▁█▒▒▒▒▒▒▒▒█▁▒▒▒▒▒▒▒▒▒█▒▒▒▒▒▒▒▒▒▁█▒▒▒▒▒▒▒▒▒▁▒▒▒▒▒▒▒▒▒█▁▒▒▒┃
┃  B3_1         25|1@1+   bit           0 ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒┃
┃  B3_0         24|1@1+   bit           1 ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒┃
┃  byte 7                 raw        0x4C █▆▅▄▆▄▂▂▄▂▄▅▆█▇▁▇▃▅▄▆▄▅█▃▁▁▄▅▅▃▅▇▇▁▃▄▂▃▁█▂█▂▄▄▆▃▂▄▃▂▃▅▅▇▅┃
┃  250 frames                             ──────────────────────────────────▲──────────────────────┃
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛
```

The first line names the capture that is plotted, and how many of the open
captures have the message. Under it is the payload at the playhead with every
signal's bits in its colour and the row under the cursor highlighted, and
that row's properties spelled out. Below, each row has a lane; here byte 3, a counter, has been split into
its bits with `b`. The rows are the signals of the message and,
as candidates, every byte that changes and has no signal yet: the first
change made to such a byte turns it into a signal, so there is nothing to
create before you start. Rows are in the order of the payload.

| Key | Action |
| --- | --- |
| `↑` `↓` | select a signal, or a byte without one |
| `-` `+`, `[` `]` | one bit narrower / wider; narrower / wider to the next whole byte |
| `H` `L`, `K` `J` (or Shift-arrows) | move one bit left / right; one byte earlier / later |
| `o` | byte order: Intel ↔ Motorola |
| `t` `T` | next / previous type: uint, int, float, bit |
| `f` `F` | a float shorter than 32 bits: one bit more / fewer for the exponent |
| `s` `O` `U`, `n` | scale (`0.25` or `1/256`), offset, unit (empty clears each); name |
| `a` | add the next signal shaped like this one in the free bits after it |
| `c` | copy the signal in place, to try another reading of the same bits |
| `b` | split into one-bit flags |
| `x`, `e` | delete; exported or not |
| `g` | next graph: line, histogram, waterfall (`:graph auto` goes back to automatic) |
| `z` `Z`, `Esc` | zoom the time axis in / out around the playhead; show everything |
| `r` | hide or show the bytes without a signal |
| `{` `}` | plot another capture that has the message |
| `Space` `←` `→` `,` `.` `<` `>` | play, seek and step as in Playback |
| `Enter`, `d`, `B` | the signal editor, its description, the bit inspector |

**Graphs.** *Line* draws each value over time a few rows high, with its range
beside it. *Histogram* counts how often each value occurs and marks where the
current one falls. *Waterfall* gives every row a single line: a flag is a
block while it is set, anything else a bar as high as the value is in its
range. Many flags then fit on one screen and line up in time, which is why a
message whose signals are mostly one-bit flags gets the waterfall without
being asked; other messages start with lines. A graph chosen with `g` stays
with its message for the session. Graphs over time show the playhead as a
column, follow it when zoomed, and take a mouse click as a seek.

**Width, position and type.** Changing the width keeps the DBC start bit
(the least significant bit of an Intel signal, the most significant of a
Motorola one), so both grow into the following bytes. Moves follow the
payload as drawn, bit 7 on the left. The types are what the bits are read as:
an unsigned or signed integer, a float or a single bit. A float is 8, 10, 12,
14, 16, 32 or 64 bits wide: as a float a signal keeps its bits when it has one
of those widths and otherwise takes the next one up, `-` `+` step through
them, and `[` `]` through the ones that are whole bytes. Going through float
or bit and back restores the width the signal had. A type that would not fit
where the signal lies is skipped.

**Floats.** At 32 and 64 bits a float is IEEE 754 single or double precision,
at 16 bits half precision. No standard covers anything shorter, so such a
float is read as a half-precision one that stops early: a sign bit, 5 bits of
exponent, and the rest as the fraction (2 bits of it in a byte, 8 in 14 bits),
with subnormal numbers, infinities and NaN meaning what they mean in IEEE 754.
Not every device splits a short float like that, so `f` and `F` move a bit
from the fraction to the exponent and back, between 2 bits and 11 as far as
the width leaves room; the line under the payload names the split in force.
With an 8-bit exponent the float is the leading bits of a single, with 11
those of a double. The graph redraws with each press: for a quantity that
changes gradually, the right split is the one that draws a smooth line.

**Alternatives.** `c` makes a copy that is not exported, so two readings of
the same bytes can be compared lane by lane without breaking the export;
exported signals that overlap are marked with `!`.

On a very long capture the graph reads a sample of the frames (it says so
under the lanes); zooming in brings every frame back.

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

### Trouble codes (DTC)

The DTC view (`4`) reads the J1939 diagnostic messages of the captures: DM1
(active trouble codes) and its relatives DM2, DM6, DM12, DM23, DM27 and DM28,
in single frames and, when an ECU lists more than one code, reassembled from
the transport protocol. A row is a trouble code as one ECU reports it: its
SPN, which says what is in trouble, and its FMI, which says in what way.

```
 cantilever  0 Capture   1 Playback   2 Compare   3 Signals   4 DTC       project: untitled*  J1939
 Capture: ● dtc   3 ECUs report · 4 codes · 3 active at 00:05.500                         sort: ECU
┏ Trouble codes · 4 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓
┃  State       ECU          SPN FMI Name                            Count Lamps     First      Last┃
┃  ● active    00 ECU_00    100   1 Oil pressure critically low         3 ·RA·  00:02.200 00:08.600┃
┃  ● active    00 ECU_00    110   0 Engine coolant temperature: abo     1 ·RA·  00:04.300 00:09.200┃
┃  · not yet   00 ECU_00    190   2 erratic, intermittent or incorr     1       00:08.600 00:08.600┃
┃  ● active    0B ECU_0B 520200  31 Trailer brake warning              12 ···P  00:00.400 00:09.400┃
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛
┌ SPN 100 FMI 1 · ECU 00 ──────────────────────────────────────────────────────────────────────────┐
│ Failure  FMI 1: below normal range (most severe)                                                 │
│ SPN      Engine oil pressure                                                                     │
│ Name     Oil pressure critically low                                                             │
│ About    Seen with the sender unplugged.                                                         │
│          The red lamp follows a few seconds later.                                               │
│ ECU      00 ECU_00 · its lamps now: red stop on, amber warning on                                │
│ Reports  DM1 active · 00:02.200 – 00:06.300 · 5 messages · count 3 · red stop on, … · and 1 more │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
┌ Transport ───────────────────────────────────────────────────────────────────────────────────────┐
│ ⏸ PAUSED  x1    00:05.500 / 00:09.920  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━●───────────────────────── │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

Like the Monitor, the table says how things are at the playhead. A code is
*active* while the last DM1 (or DM12) of its ECU lists it, *pending* or
*permanent* while DM6, DM27 or DM28 do, *inactive* once it is gone from those
lists or when DM2 or DM23 list it as previously active, and *not yet* where
the capture only has it later. Beside that are the occurrence count the ECU
sends, the lamps it lights while it lists the code (`M` malfunction
indicator, `R` red stop, `A` amber warning, `P` protect; in lower case while
they flash), and when the code was first and last listed. Under the table is
everything about the code under the cursor, with every list it was in. `<`
and `>` move the playhead to where that code next appears in a list or is
gone from one, and `p` shows the diagnostic message itself in Playback.

What a code means is yours to say, on two levels. `n` names the **SPN**
(`Engine oil pressure`): every code of that SPN goes by the name, with its
failure mode, which cantilever spells out for the 32 FMIs in words of its
own. `Enter` edits the **code**: a name of its own (`Oil pressure critically
low`) and a description, which `d` writes in as many lines as it takes. An
SPN that a signal of the project carries, or that the name table (`:names`)
knows, goes by that name until it is given one here. `a` adds a code no
capture reports; such codes are in the list as *defined* (`v` hides them).
`x` deletes what is defined for a code, and `u` undoes any of this.

| Key | Action |
| --- | --- |
| `↑` `↓`, `s` `r`, `/`, `v` | select; sort (by ECU, SPN, state, first report) and reverse; find by words and numbers; hide what is only defined |
| `n`, `Enter`, `d` | name the SPN; edit the code's own name and description; write the description |
| `a`, `x` | add a code or the name of an SPN by hand; delete what is defined for the code |
| `I`, `w`, `y` | import a table of codes; write one; copy it as CSV |
| `<` `>`, `p` | to the previous / next change of the code; show its diagnostic message in Playback |
| `Space` `←` `→` `Backspace` | play, seek and stop as in Playback |
| `{` `}`, `c` | another capture; Single, Stacked or Merged (the rows then say which capture they are from) |

**Tables of codes.** `I` (or `:import dtc file.csv`, or `--dtc file.csv` at
the start) merges a table into the project, and `w` (or `:export dtc
file.csv`) writes one. A table is CSV, with
commas, semicolons or tabs, whose first row names its columns:

```
spn,fmi,spn_name,name,description
100,,Engine oil pressure,,
100,1,,Oil pressure critically low,"Seen with the sender unplugged."
520200,31,,Trailer brake warning,
```

Only `spn` is needed. A row without an FMI names its SPN, from `spn_name` or
else `name`; a table with a single column of text, such as a vendor's
`SPN;FMI;Description`, has the names of its codes there. Columns with other
headings are passed over, and rows that cannot be used are listed after the
import. What the project lacks is added. Where a table says something else
than the project you are asked whose word to take, and an import is one undo
step. A table that is written has what is defined and, per capture and ECU,
what was reported (`listed_as`, `occurrence_count`, `first_seen_s`,
`last_seen_s`, `reports`, `lamps`): it serves as a report, and reads back as
the definitions.

No SAE data is bundled here either: the names of SPNs are yours, or your
tables'. The view reads lists of codes and nothing else, so freeze frames
(DM4, DM25), readiness (DM5) and the lamps of single codes (DM31) are not
decoded, and since cantilever never sends a frame, codes are neither
requested nor cleared. An ECU that sets the conversion method bit lays its
SPNs out in one of three older ways and does not say which: such a code is
shown read the current way, with the two other readings in its details.

## Project file

`Ctrl-s` writes `<name>.cantilever.toml`: capture references (relative path, label,
colour, offset, interface, bitrate, SHA-256), tags, nodes, bookmarks, saved
filters, export settings, the annotations, and what is known of J1939 trouble
codes. Frames are never stored;
captures are parsed again on open (`--cache` keeps a binary cache next to the
project). A live capture is in the project as the log it was recorded to. Saves are atomic, and a modified project is autosaved every 60 s to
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

[spn]
100 = "Engine oil pressure"

[dtc.100.1]
name = "Oil pressure critically low"
description = "Seen with the sender unplugged."
```

A signal is an unsigned integer unless it says `signed = true` or
`float = true`; a float shorter than 32 bits whose exponent is not 5 bits wide
adds `exponent_bits = 4`. Message keys are the hex ID, with an `x` suffix for 29-bit IDs
(`0x18FEF100x`) and `+fd` for CAN FD. `start_bit` is the position of the
signal's **least significant bit**, counted as `byte * 8 + bit` with bit 0 the
LSB of each byte, for both byte orders. That differs from DBC, which numbers
Motorola signals from their most significant bit; the conversion happens on
export and import, and the UI shows the DBC notation (`7|16@0+`). `[spn]` has
the names of J1939 SPNs as trouble codes go by them, and `[dtc.<spn>.<fmi>]`
what is known of one trouble code.

## DBC export and import

`E` (or `:export dbc file.dbc`, or `cantilever export`) writes a Vector-format DBC.

| In the project | In the DBC |
| --- | --- |
| nodes | `BU_`, transmitter on `BO_`, receivers on `SG_` |
| message | `BO_`; 29-bit IDs carry bit 31; unnamed ones become `MSG_<id>` |
| description, byte and bit notes | `CM_ BO_`, notes appended as `[byte 3] …` lines |
| signal, its description, value table | `SG_`, `CM_ SG_`, `VAL_` |
| float signals of 32 and 64 bits | `SIG_VALTYPE_` (1 = single, 2 = double); written with `-` |
| shorter float signals | nothing: DBC has no such type, so they are left out with a warning |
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

[keys.playback]              # contexts: global, capture, playback, compare, signals, dtc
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
| a signal edit replotted in the Signals view, 1 GB capture, message with 503 000 frames | < 50 ms | 26–32 ms, 38 ms worst (histogram of 15 signals) |
| frames a live capture can take in | more than a bus delivers (classic CAN at 1 Mbit/s: at most about 21 000 a second) | 2.8 million a second, 41 bytes per frame |

Work that grows with the size of a capture (parsing, filtering the Trace by
payload, J1939 analysis, splitting by interface, exporting a log) runs on
worker threads once a capture exceeds 100 000 frames, so the UI stays live.
A capture that is being recorded is not gone over again as it grows: its
index, its statistics, the J1939 analysis and the list the Trace shows are
each continued with the frames that arrived, a few milliseconds at a time
between redraws.
The graphs of the Signals view instead read a bounded number of frames per
redraw (all of them for anything but very busy messages in very long
captures), each once for all the signals on screen.

## Development

```sh
cargo test --workspace                         # unit, property, scenario and snapshot tests
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
INSTA_UPDATE=always cargo test -p cantilever --test snapshots   # re-record screen snapshots
```

* `crates/cantilever-core` — frame and capture model, parser, statistics,
  comparison, playback engine, filter language, J1939 and its diagnostics
  (trouble codes), project model. No UI dependencies.
* `crates/cantilever-dbc` — DBC export, import (via `can-dbc`) and merge.
* `crates/cantilever-socketcan` — live capture: the CAN interfaces of the
  machine and their settings (read from `ip -details -json link show`), the
  `ip` commands that set one up, running them through `sudo` when that takes
  root, and the thread that reads a raw CAN socket and records what it hears.
  The project's only `unsafe` code is in its `socket.rs`. It builds
  everywhere and captures on Linux.
* `crates/cantilever` — the ratatui application and the CLI. The TUI is driven
  headlessly in `crates/cantilever/tests` through ratatui's `TestBackend`.
  Live capture is tested there on a made-up machine (`tests/common/bench.rs`:
  interfaces, a `sudo` that asks what real ones ask, and frames that arrive
  when a test says so), so the tests need no adapter and no root. The
  conversation with `sudo` is tested on its own against stand-in `ip` and
  `sudo` scripts, and the socket code against frames sent over a socket pair.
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

* Transmitting frames, and live capture from anything but SocketCAN: there
  is none on Windows or macOS (record with the adapter's own tool and open
  the log).
* A live capture that outgrows memory: it is all kept, so a very long one is
  better recorded with `candump -L` and opened afterwards.
* ISO-TP, UDS, CANopen; log formats other than candump (ASC, BLF, TRC, PCAP).
* Annotating reassembled J1939 transport payloads (they are display-only).
* In the Signals view: several captures in one graph (one at a time, `{` `}`
  switch), and types other than integers, flags and floats (no BCD or text).
  A float always has a sign bit, a binary exponent and the IEEE 754 bias;
  floats built another way are not read.
