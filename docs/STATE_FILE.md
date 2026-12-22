# The node's periodic state file

`p2-node state-file FILE --paths DEPTH` lists what is in `periodic_abci_states/{date}/{H}.rmp`
(MessagePack, about 2 GB): every key path with its types, how often it was seen and its smallest and
largest element count. Code: `crates/p2-node/src/state_file.rs`.

**No real file has been read yet.** Every test uses made-up files, and the layout is undocumented.
Reading accounts into tables comes after a real listing shows where they are.

## The three first reads

From `ACCOUNT_STATE_DESIGN.md` section 7.

| Read | Answer |
|---|---|
| 1. Does the file hold accounts (top-level keys, open interest, balances, positions, spot) | not run on a real file |
| 2. Leverage, mode and the counters | not run on a real file |
| 3. Does it agree with the L4 snapshot and the first fills | not run on a real file |

## Reading a listing

`exchange/locus/ctx/height uint seen 1` is one path and one type. `.` is the top. `*` is every element
of a list, `#n` one element of an array of at most 8 that starts with a scalar, and `<addr>`, `<int>`,
`<str>` every key of that type.

## Which keys are shown

A value is never shown, and neither is an address (20 bytes, 20 small numbers, or 40 hex digits with
or without `0x`). A text key could be an account name or a referral code, so it is shown only when all
of these hold; otherwise it is `<str>`, and all hidden keys of a map are listed as one:

1. It is a plain field name: a lowercase letter, then letters, digits or `_`, under 40 characters.
2. At least 16 maps at the same path have it, and at least half of the maps there do. A field is in
   nearly every record; a popular referral code is not.
3. Those maps have at most 256 entries, and it is one of the first 256 keys seen at that path.

This hides real fields too: a key of a map that is in the file once, such as the top level, is always
`<str>`. `--show-names` drops rules 1 and 2 and shows every key of letters, digits, `_`, `-` and `.`.
**Its output may hold account names and referral codes: read it on the machine, keep it out of the
repo, chats and PRs, and copy out only the field names.** Addresses stay hidden with it.

The rule lowers the risk, it is no proof: a name that half the records share would be shown.

## What it refuses

The file is untrusted input, read once through a 1 MiB buffer. A file that is cut, or has bytes after
its value, is an error with the byte offset and gives no listing.

| Limit | Value |
|---|---|
| Listing depth | 64 |
| Distinct paths kept | 100,000 |
| Text key that is read (a longer one is skipped and is `<str>`) | 64 bytes |

Memory goes with the distinct paths, not with the file.

## The MessagePack crate

`rmp` 0.8.15, pinned: only its marker table is used, the lengths and limits are ours. It is MIT, was
already in the lockfile through `hl-order` and `rmp-serde`, and its one `unsafe` block is in the
encoder (`src/encode/buffer.rs`), which this reader does not call. Its manifest says
`looking-for-maintainer`; the part used here is one `match` on a byte. RustSec and OSV listed no
advisory for it on 2026-12-22.
