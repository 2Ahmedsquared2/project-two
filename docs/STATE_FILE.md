# The node's periodic state file

`p2-node state-file` reads `periodic_abci_states/{date}/{H}.rmp` (MessagePack, about 2 GB) into flat
tables: `crates/p2-node/src/state_file.rs`.

**Not run on a real file.** Every test uses made-up files. The layout is undocumented and the
built-in paths are a GUESS. No count or path on this page is a finding.

## The three first reads

From `ACCOUNT_STATE_DESIGN.md` section 7.

| Read | Answer |
|---|---|
| 1. Does the file hold accounts (top-level keys, open interest, balances, positions, spot) | not run on a real file |
| 2. Leverage, mode and the counters | not run on a real file |
| 3. Does it agree with the L4 snapshot and the first fills | not run on a real file |

| Table | Path tried first (GUESS) | Found at | Cells |
|---|---|---|---|
| `context` | `exchange/locus/ctx ; height=height ; time=time` | not run on a real file | not run |
| `users` | `exchange/locus/cls/{dex}/user_states/user_to_state/{user}` | not run on a real file | not run |
| `positions` | `users` path, then `/p/p/{asset} ; size=s ; entry_ntl=e` | not run on a real file | not run |
| `leverage` | `positions` path, then `; cross=l/C ; isolated=l/I` | not run on a real file | not run |
| `spot` | `exchange/locus/scl/user_states/{user}/b/{token} ; total=t ; hold=e` | not run on a real file | not run |
| `builders` (approvals) | none | not run on a real file | not run |
| `open_interest` | `exchange/locus/cls/{dex}/user_states/asset_to_oi_szi/{asset} ; size=.` | not run on a real file | not run |

The guess has no path for the abstraction mode, the abstraction counter, the cumulative volume, the
mark and oracle prices or the open-interest cap. They need the path listing first.

## The day a file is there

1. `p2-node state-file FILE --paths 4`, then deeper. It lists each path with its types, how often it
   was seen and the smallest and largest element count.
2. Write the real paths in a layout file and run `p2-node state-file FILE --layout LAYOUT`. It prints
   per table `found` with rows and cells, `not found`, or `no path given`.
3. Check one known public figure (the biggest perp's open interest) before trusting a column's
   meaning. A path that is found says nothing about its unit.
4. Fill in the tables above and correct `GUESS` in the code.

`--out NEW_DIR` writes one JSON-lines file per table. **Those files, and the output of
`--show-addresses`, hold user addresses: keep them out of the repo.** All other output has none.

## Layout file

One `table: path ; column=path ; ...` a line, `#` for a comment line. The table names are the seven above.

| Step | Meaning |
|---|---|
| `name` | the map entry with this key (text, or a whole number) |
| `#n` | the array element at index n |
| `{name}` | every map entry; the key becomes a column |
| `{name}` on an array | if its first element has two elements, every element is a key and value pair; otherwise the index is the key |
| `{user}` | as above, but an array must be pairs and every key must be an address: `0x` text, 20 bytes, or 20 numbers |
| `.` | the value itself |

A list of two-element records that are not pairs is therefore misread as pairs. The path listing
shows such a list as `*/#0` and `*/#1`; look at it before binding one.

In a listing `*` is every element of a list, `#n` one element of an array of at most 8 that starts
with a scalar, and `<addr>`, `<str>`, `<int>` every key of that kind. Text keys are shown only when
they look like field names and their map has at most 256 entries.

## What it refuses

The file is untrusted input. It is read once through a 1 MiB buffer. A file that is cut, has bytes
after its value or holds a bad user key is an error with the byte offset, and gives no table.

| Limit | Value |
|---|---|
| Text of a map key that is read, or of a cell | 4,096 bytes |
| Cells kept in memory, all tables (a row counts one more, 32 bytes of text one more) | 100,000,000 |
| Listing depth, steps in a layout path | 64 |
| Distinct paths listed | 100,000 |

Memory goes with the rows kept, not with the file: a made-up 1.1 GB file with 2.8 million rows (13.2
million by the count above) peaked at 556 MB on a Mac, so the limit is about 4 GB. Listing the same
file's paths peaked at 3.6 MB. The limit is a prior; whether a real file fits is not known. Floats are kept as their bits.
A `null` in the output is a missing value or a nil.

## The MessagePack crate

`rmp` 0.8.15, pinned: only its marker table is used, the lengths and limits are ours. It is MIT, was
already in the lockfile through `hl-order` and `rmp-serde`, and its one `unsafe` block is in the
encoder (`src/encode/buffer.rs`), which this reader does not call. Its manifest says
`looking-for-maintainer`; the part used here is one `match` on a byte.
