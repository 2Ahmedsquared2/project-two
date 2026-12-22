//! The node's periodic state file (`periodic_abci_states/{date}/{H}.rmp`,
//! `MessagePack`), read into flat tables.
//!
//! The layout is undocumented, so where each table sits is data, not code: a
//! [`Layout`] holds one path per table, and [`Layout::guess`] is a GUESS until
//! it has been run on a real file. [`paths`] lists what a file holds.
//!
//! The file is about 2 GB and untrusted. It is read once, front to back,
//! through a fixed buffer. No length in it is allocated before it is checked,
//! recursion is bounded by the layout or the listing depth and never by the
//! file, and an error names the byte offset and gives no partial table.
//!
//! See `docs/STATE_FILE.md` for the path syntax.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};

use rmp::Marker;

/// Longest string or byte string that is kept (a map key or a cell).
pub const MAX_TEXT: u64 = 4096;
/// Most cells one [`extract`] keeps, over all tables. Every row counts as one
/// more, and every 32 bytes of text too.
pub const MAX_CELLS: u64 = 100_000_000;
/// Deepest listing [`paths`] gives, and the longest path in a [`Layout`].
pub const MAX_DEPTH: usize = 64;
/// Most distinct paths [`paths`] lists.
pub const MAX_PATHS: usize = 100_000;
/// A map with more entries than this is a collection: its text keys are listed as `<str>`.
const MAX_FIELDS: u64 = 256;
/// A longer array is a list, whatever it starts with.
const MAX_TUPLE: u64 = 8;
const BUFFER: usize = 1 << 20;

/// Why a file gives no result. No variant carries text from the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The file ends inside the value.
    #[error("file ends inside a value at byte offset {offset}")]
    Truncated {
        /// Where the file ends.
        offset: u64,
    },
    /// The file goes on after its one value.
    #[error("bytes after the value at byte offset {offset}")]
    Trailing {
        /// The first extra byte.
        offset: u64,
    },
    /// The marker `MessagePack` never uses.
    #[error("reserved marker 0xc1 at byte offset {offset}")]
    Reserved {
        /// The marker.
        offset: u64,
    },
    /// Reading failed.
    #[error("read error ({kind}) at byte offset {offset}")]
    Io {
        /// Bytes read before it.
        offset: u64,
        /// What failed.
        kind: ErrorKind,
    },
    /// A map key or a wanted cell is longer than [`MAX_TEXT`].
    #[error("text of {len} bytes, more than {MAX_TEXT}, at byte offset {offset}")]
    TooLong {
        /// The value.
        offset: u64,
        /// Its claimed length.
        len: u64,
    },
    /// A key bound to `{user}` is no 20-byte address.
    #[error("a user key is not an address at byte offset {offset}")]
    NotAnAddress {
        /// The key.
        offset: u64,
    },
    /// An element of a list of pairs is no pair.
    #[error("a list element is not a key and value pair at byte offset {offset}")]
    NotAPair {
        /// The element.
        offset: u64,
    },
    /// A key on a table's path is twice in one map.
    #[error("a key on a table's path is twice in one map, at byte offset {offset}")]
    DuplicateKey {
        /// The second one.
        offset: u64,
    },
    /// One table names an element by `#n` where another binds the list's pairs.
    #[error(
        "the layout reads one list of pairs both by index and by key, at byte offset {offset}"
    )]
    MixedList {
        /// The list's first element.
        offset: u64,
    },
    /// More than [`MAX_CELLS`] cells.
    #[error("more than {MAX_CELLS} cells at byte offset {offset}")]
    TooManyCells {
        /// How far the file was read.
        offset: u64,
    },
    /// More than [`MAX_PATHS`] distinct paths.
    #[error("more than {MAX_PATHS} paths at byte offset {offset}: list a smaller depth")]
    TooManyPaths {
        /// How far the file was read.
        offset: u64,
    },
    /// A listing depth over [`MAX_DEPTH`].
    #[error("depth {depth} is over {MAX_DEPTH}")]
    Depth {
        /// The depth asked for.
        depth: usize,
    },
}

/// A table path that cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("bad layout: {0}")]
pub struct SpecError(String);

/// One value of a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cell {
    /// The row has no value at the column's path.
    Missing,
    /// Nil.
    Nil,
    /// A boolean.
    Bool(bool),
    /// An integer of zero or more, however it was written.
    Uint(u64),
    /// A negative integer.
    Int(i64),
    /// The bits of a 32-bit float; nothing here computes with floats.
    F32Bits(u32),
    /// The bits of a 64-bit float.
    F64Bits(u64),
    /// Text.
    Str(String),
    /// A 20-byte address.
    Addr([u8; 20]),
    /// Any other bytes, and text that is not UTF-8.
    Bin(Vec<u8>),
    /// A value that is no scalar (`array`, `map` or `ext`): its type, not its content.
    Unread(&'static str),
}

impl Cell {
    fn is_key(&self, name: &str) -> bool {
        match self {
            Self::Str(text) => text == name,
            Self::Uint(n) => name.parse() == Ok(*n),
            _ => false,
        }
    }

    /// What the cell counts for in [`MAX_CELLS`]: long text counts as several.
    fn weight(&self) -> usize {
        1 + match self {
            Self::Str(text) => text.len() / 32,
            Self::Bin(bytes) => bytes.len() / 32,
            _ => 0,
        }
    }

    fn write_json(&self, out: &mut impl Write) -> std::io::Result<()> {
        match self {
            Self::Missing | Self::Nil => write!(out, "null"),
            Self::Bool(b) => write!(out, "{b}"),
            Self::Uint(n) => write!(out, "{n}"),
            Self::Int(n) => write!(out, "{n}"),
            Self::F32Bits(bits) => write!(out, "\"f32:{bits:#010x}\""),
            Self::F64Bits(bits) => write!(out, "\"f64:{bits:#018x}\""),
            Self::Str(text) => Ok(serde_json::to_writer(out, text)?),
            Self::Addr(bytes) => write_hex(out, bytes),
            Self::Bin(bytes) => write_hex(out, bytes),
            Self::Unread(kind) => write!(out, "\"<{kind}>\""),
        }
    }
}

fn write_hex(out: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    write!(out, "\"0x")?;
    for b in bytes {
        write!(out, "{b:02x}")?;
    }
    write!(out, "\"")
}

/// `0x` and 40 hex digits.
fn address(text: &str) -> Option<[u8; 20]> {
    let digits = text.strip_prefix("0x")?.as_bytes();
    let mut out = [0; 20];
    if digits.len() != 40 {
        return None;
    }
    for (byte, pair) in out.iter_mut().zip(digits.as_chunks::<2>().0) {
        for d in pair {
            let digit = char::from(*d).to_digit(16)?;
            *byte = *byte << 4 | u8::try_from(digit).ok()?;
        }
    }
    Some(out)
}

/// The start of one value. The bytes of text, byte strings and extensions, and
/// the elements of arrays and maps, are still unread.
#[derive(Clone, Copy)]
struct Head {
    offset: u64,
    kind: Kind,
}

#[derive(Clone, Copy)]
enum Kind {
    Nil,
    Bool(bool),
    Uint(u64),
    Int(i64),
    F32(u32),
    F64(u64),
    Str(u64),
    Bin(u64),
    Ext(u64),
    Array(u64),
    Map(u64),
}

impl Kind {
    fn signed(n: i64) -> Self {
        u64::try_from(n).map_or(Self::Int(n), Self::Uint)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Nil => "nil",
            Self::Bool(_) => "bool",
            Self::Uint(_) => "uint",
            Self::Int(_) => "int",
            Self::F32(_) => "f32",
            Self::F64(_) => "f64",
            Self::Str(_) => "str",
            Self::Bin(_) => "bin",
            Self::Ext(_) => "ext",
            Self::Array(_) => "array",
            Self::Map(_) => "map",
        }
    }
}

struct Reader<R> {
    inner: BufReader<R>,
    offset: u64,
}

impl<R: Read> Reader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner: BufReader::with_capacity(BUFFER, inner),
            offset: 0,
        }
    }

    /// Hands the next `n` bytes to `each`, in pieces.
    fn consume(&mut self, mut n: u64, mut each: impl FnMut(&[u8])) -> Result<(), Error> {
        while n > 0 {
            let offset = self.offset;
            let buf = match self.inner.fill_buf() {
                Ok([]) => return Err(Error::Truncated { offset }),
                Ok(buf) => buf,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(Error::Io {
                        offset,
                        kind: e.kind(),
                    })
                }
            };
            let take = usize::try_from(n).map_or(buf.len(), |n| n.min(buf.len()));
            each(&buf[..take]);
            self.inner.consume(take);
            let taken = u64::try_from(take).unwrap_or(u64::MAX);
            self.offset = self.offset.saturating_add(taken);
            n = n.saturating_sub(taken);
        }
        Ok(())
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut out = [0; N];
        let mut at = 0;
        self.consume(u64::try_from(N).unwrap_or(u64::MAX), |piece| {
            out[at..at + piece.len()].copy_from_slice(piece);
            at += piece.len();
        })?;
        Ok(out)
    }

    fn len8(&mut self) -> Result<u64, Error> {
        Ok(u8::from_be_bytes(self.array()?).into())
    }
    fn len16(&mut self) -> Result<u64, Error> {
        Ok(u16::from_be_bytes(self.array()?).into())
    }
    fn len32(&mut self) -> Result<u64, Error> {
        Ok(u32::from_be_bytes(self.array()?).into())
    }

    fn head(&mut self) -> Result<Head, Error> {
        let offset = self.offset;
        let [byte] = self.array()?;
        let kind = match Marker::from_u8(byte) {
            Marker::Reserved => return Err(Error::Reserved { offset }),
            Marker::Null => Kind::Nil,
            Marker::False => Kind::Bool(false),
            Marker::True => Kind::Bool(true),
            Marker::FixPos(n) => Kind::Uint(n.into()),
            Marker::U8 => Kind::Uint(self.len8()?),
            Marker::U16 => Kind::Uint(self.len16()?),
            Marker::U32 => Kind::Uint(self.len32()?),
            Marker::U64 => Kind::Uint(u64::from_be_bytes(self.array()?)),
            Marker::FixNeg(n) => Kind::signed(n.into()),
            Marker::I8 => Kind::signed(i8::from_be_bytes(self.array()?).into()),
            Marker::I16 => Kind::signed(i16::from_be_bytes(self.array()?).into()),
            Marker::I32 => Kind::signed(i32::from_be_bytes(self.array()?).into()),
            Marker::I64 => Kind::signed(i64::from_be_bytes(self.array()?)),
            Marker::F32 => Kind::F32(u32::from_be_bytes(self.array()?)),
            Marker::F64 => Kind::F64(u64::from_be_bytes(self.array()?)),
            Marker::FixStr(n) => Kind::Str(n.into()),
            Marker::Str8 => Kind::Str(self.len8()?),
            Marker::Str16 => Kind::Str(self.len16()?),
            Marker::Str32 => Kind::Str(self.len32()?),
            Marker::Bin8 => Kind::Bin(self.len8()?),
            Marker::Bin16 => Kind::Bin(self.len16()?),
            Marker::Bin32 => Kind::Bin(self.len32()?),
            // An extension's length leaves out its type byte.
            Marker::FixExt1 => Kind::Ext(2),
            Marker::FixExt2 => Kind::Ext(3),
            Marker::FixExt4 => Kind::Ext(5),
            Marker::FixExt8 => Kind::Ext(9),
            Marker::FixExt16 => Kind::Ext(17),
            Marker::Ext8 => Kind::Ext(self.len8()? + 1),
            Marker::Ext16 => Kind::Ext(self.len16()? + 1),
            Marker::Ext32 => Kind::Ext(self.len32()? + 1),
            Marker::FixArray(n) => Kind::Array(n.into()),
            Marker::Array16 => Kind::Array(self.len16()?),
            Marker::Array32 => Kind::Array(self.len32()?),
            Marker::FixMap(n) => Kind::Map(n.into()),
            Marker::Map16 => Kind::Map(self.len16()?),
            Marker::Map32 => Kind::Map(self.len32()?),
        };
        Ok(Head { offset, kind })
    }

    /// Skips what is left of the value `head` starts. A counter, not a stack:
    /// nesting costs nothing.
    fn skip(&mut self, head: Head) -> Result<(), Error> {
        let mut left = self.skip_one(head)?;
        while left > 0 {
            let head = self.head()?;
            left = (left - 1).saturating_add(self.skip_one(head)?);
        }
        Ok(())
    }

    /// Skips the value's own bytes; returns how many values it holds.
    fn skip_one(&mut self, head: Head) -> Result<u64, Error> {
        match head.kind {
            Kind::Str(n) | Kind::Bin(n) | Kind::Ext(n) => self.consume(n, |_| ()).map(|()| 0),
            Kind::Array(n) => Ok(n),
            Kind::Map(n) => Ok(n.saturating_mul(2)),
            _ => Ok(0),
        }
    }

    fn text(&mut self, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
        if len > MAX_TEXT {
            return Err(Error::TooLong { offset, len });
        }
        let mut out = Vec::new();
        self.consume(len, |piece| out.extend_from_slice(piece))?;
        Ok(out)
    }

    /// Reads a value as a cell. The elements of an array or map stay unread.
    fn cell(&mut self, head: Head) -> Result<Cell, Error> {
        Ok(match head.kind {
            Kind::Nil => Cell::Nil,
            Kind::Bool(b) => Cell::Bool(b),
            Kind::Uint(n) => Cell::Uint(n),
            Kind::Int(n) => Cell::Int(n),
            Kind::F32(bits) => Cell::F32Bits(bits),
            Kind::F64(bits) => Cell::F64Bits(bits),
            Kind::Str(n) => match String::from_utf8(self.text(head.offset, n)?) {
                Ok(text) => Cell::Str(text),
                Err(e) => Cell::Bin(e.into_bytes()),
            },
            Kind::Bin(n) => {
                let bytes = self.text(head.offset, n)?;
                match <[u8; 20]>::try_from(bytes.as_slice()) {
                    Ok(address) => Cell::Addr(address),
                    Err(_) => Cell::Bin(bytes),
                }
            }
            Kind::Ext(_) => {
                self.skip(head)?;
                Cell::Unread(head.kind.name())
            }
            Kind::Array(_) | Kind::Map(_) => Cell::Unread(head.kind.name()),
        })
    }

    /// Reads a whole key. An array of 20 bytes is an address too: that is how
    /// serde writes a `[u8; 20]`.
    fn key(&mut self, head: Head) -> Result<Cell, Error> {
        match head.kind {
            Kind::Array(20) => {
                let mut bytes = Some([0_u8; 20]);
                for i in 0..20 {
                    let item = self.head()?;
                    let byte = match item.kind {
                        Kind::Uint(n) => u8::try_from(n).ok(),
                        _ => None,
                    };
                    self.skip(item)?;
                    if let (Some(out), Some(byte)) = (&mut bytes, byte) {
                        out[i] = byte;
                    } else {
                        bytes = None;
                    }
                }
                Ok(bytes.map_or(Cell::Unread("array"), Cell::Addr))
            }
            Kind::Array(_) | Kind::Map(_) => {
                self.skip(head)?;
                Ok(Cell::Unread(head.kind.name()))
            }
            _ => self.cell(head),
        }
    }

    fn end(&mut self) -> Result<(), Error> {
        let offset = self.offset;
        match self.consume(1, |_| ()) {
            Err(Error::Truncated { .. }) => Ok(()),
            Ok(()) => Err(Error::Trailing { offset }),
            Err(e) => Err(e),
        }
    }
}

/// One step of a path.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seg {
    /// `name`: the entry of a map with this key.
    Key(String),
    /// `#n`: the element of an array at this index.
    Index(u64),
    /// `{name}`: every entry of a map, pair of a list of pairs, or element of
    /// any other array. The key, or the index, becomes a column.
    Bind(String),
}

#[derive(Clone, Debug)]
struct Spec {
    text: String,
    path: Vec<Seg>,
    binds: Vec<String>,
    cols: Vec<(String, Vec<Seg>)>,
}

fn name(text: &str) -> Result<String, SpecError> {
    let ok = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if text.is_empty() || !text.chars().all(ok) {
        return Err(SpecError(format!("{text:?} is not a name")));
    }
    Ok(text.to_owned())
}

fn parse_path(text: &str) -> Result<Vec<Seg>, SpecError> {
    if text == "." {
        return Ok(Vec::new());
    }
    let segs = text
        .split('/')
        .map(|seg| {
            if let Some(index) = seg.strip_prefix('#') {
                index
                    .parse()
                    .map(Seg::Index)
                    .map_err(|_| SpecError(format!("{seg:?} is not an index")))
            } else if let Some(bind) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                name(bind).map(Seg::Bind)
            } else if seg.is_empty() || seg.contains(['*', '{', '}', '<', '>', '#']) {
                Err(SpecError(format!("{seg:?} is not a key")))
            } else {
                Ok(Seg::Key(seg.to_owned()))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    if segs.len() > MAX_DEPTH {
        return Err(SpecError(format!("a path of over {MAX_DEPTH} steps")));
    }
    Ok(segs)
}

impl Spec {
    fn parse(text: &str) -> Result<Self, SpecError> {
        let mut parts = text.split(';').map(str::trim);
        let path = parse_path(parts.next().unwrap_or_default())?;
        let binds: Vec<String> = path
            .iter()
            .filter_map(|seg| match seg {
                Seg::Bind(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        let mut names = std::collections::BTreeSet::new();
        let mut cols = Vec::new();
        for part in parts {
            let (col, at) = part
                .split_once('=')
                .ok_or_else(|| SpecError(format!("{part:?} is not name=path")))?;
            let at = parse_path(at.trim())?;
            if at.iter().any(|seg| matches!(seg, Seg::Bind(_))) {
                return Err(SpecError(format!("{part:?} binds a key in a column")));
            }
            cols.push((name(col.trim())?, at));
        }
        for column in binds.iter().chain(cols.iter().map(|(name, _)| name)) {
            if !names.insert(column) {
                return Err(SpecError(format!("column {column} is there twice")));
            }
        }
        Ok(Self {
            text: text.trim().to_owned(),
            path,
            binds,
            cols,
        })
    }
}

/// Where each table is in the file.
#[derive(Clone, Debug)]
pub struct Layout {
    tables: Vec<(&'static str, Option<Spec>)>,
}

/// GUESS: none of these paths has been seen in a real file.
const GUESS: [(&str, Option<&str>); 7] = [
    ("context", Some("exchange/locus/ctx ; height=height ; time=time")),
    (
        "users",
        Some("exchange/locus/cls/{dex}/user_states/user_to_state/{user}"),
    ),
    (
        "positions",
        Some("exchange/locus/cls/{dex}/user_states/user_to_state/{user}/p/p/{asset} ; size=s ; entry_ntl=e"),
    ),
    (
        "leverage",
        Some("exchange/locus/cls/{dex}/user_states/user_to_state/{user}/p/p/{asset} ; cross=l/C ; isolated=l/I"),
    ),
    (
        "spot",
        Some("exchange/locus/scl/user_states/{user}/b/{token} ; total=t ; hold=e"),
    ),
    ("builders", None),
    (
        "open_interest",
        Some("exchange/locus/cls/{dex}/user_states/asset_to_oi_szi/{asset} ; size=."),
    ),
];

impl Layout {
    /// The layout to try first. Every path in it is a GUESS, and builder
    /// approvals have none.
    #[must_use]
    pub fn guess() -> Self {
        let tables = GUESS
            .iter()
            .map(|(table, spec)| (*table, spec.and_then(|s| Spec::parse(s).ok())))
            .collect();
        Self { tables }
    }

    /// Sets the path and columns of one table.
    pub fn set(&mut self, table: &str, spec: &str) -> Result<(), SpecError> {
        let slot = self
            .tables
            .iter_mut()
            .find(|(name, _)| *name == table)
            .ok_or_else(|| SpecError(format!("no table {table:?}")))?;
        slot.1 = Some(Spec::parse(spec)?);
        Ok(())
    }

    /// Sets tables from text: one `table: spec` a line; empty lines and lines
    /// that start with `#` are left out.
    pub fn set_all(&mut self, text: &str) -> Result<(), SpecError> {
        let mut seen = std::collections::BTreeSet::new();
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (table, spec) = line
                .split_once(':')
                .ok_or_else(|| SpecError(format!("{line:?} is not table: spec")))?;
            if !seen.insert(table.trim()) {
                return Err(SpecError(format!("table {table} is there twice")));
            }
            self.set(table.trim(), spec)?;
        }
        Ok(())
    }

    /// The path and columns of a table, as given.
    #[must_use]
    pub fn spec(&self, table: &str) -> Option<&str> {
        let (_, spec) = self.tables.iter().find(|(name, _)| *name == table)?;
        spec.as_ref().map(|s| s.text.as_str())
    }
}

/// One row: the keys on the way to it, then its columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// One per name in [`Table::binds`].
    pub binds: Vec<Cell>,
    /// One per name in [`Table::cols`].
    pub cells: Vec<Cell>,
}

/// One flat table, rows in file order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    /// Names of the bound keys.
    pub binds: Vec<String>,
    /// Names of the columns.
    pub cols: Vec<String>,
    /// The rows.
    pub rows: Vec<Row>,
}

impl Table {
    /// Writes one JSON object a line. **Addresses are written in full.**
    pub fn write_jsonl(&self, out: &mut impl Write) -> std::io::Result<()> {
        for row in &self.rows {
            let names = self.binds.iter().chain(&self.cols);
            for (i, (name, cell)) in names.zip(row.binds.iter().chain(&row.cells)).enumerate() {
                write!(out, "{}\"{name}\":", if i == 0 { '{' } else { ',' })?;
                cell.write_json(out)?;
            }
            writeln!(out, "}}")?;
        }
        Ok(())
    }
}

/// Counts only: no value from the file.
impl fmt::Display for Table {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let missing = |col: usize| {
            let gone = |row: &&Row| row.cells.get(col) == Some(&Cell::Missing);
            self.rows.iter().filter(gone).count()
        };
        let gaps: Vec<usize> = (0..self.cols.len()).map(missing).collect();
        let cells = self.rows.len() * self.cols.len() - gaps.iter().sum::<usize>();
        write!(f, "{} rows, {cells} cells", self.rows.len())?;
        for (col, gap) in self.cols.iter().zip(gaps).filter(|(_, gap)| *gap > 0) {
            write!(f, ", {col} missing in {gap}")?;
        }
        Ok(())
    }
}

/// What became of one table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// The layout has no path for it.
    NoPath,
    /// The path is nowhere in the file. Not the same as an empty table.
    NotFound,
    /// The path is there; no rows means the collection is there and empty.
    Rows(Table),
}

/// Something wanted below the value being read.
#[derive(Clone, Copy)]
struct Goal {
    table: usize,
    /// `None` on the way to a row, else the column.
    col: Option<usize>,
    /// Steps already taken.
    done: usize,
}

impl Goal {
    fn next(self) -> Self {
        Self {
            done: self.done + 1,
            ..self
        }
    }
}

struct Progress<'a> {
    spec: &'a Spec,
    binds: Vec<Cell>,
    cells: Vec<Cell>,
    rows: Vec<Row>,
    /// The deepest bound collection seen empty, and the deepest seen with an
    /// entry: 1 for the first `{name}` of the path, 0 for none.
    empty: usize,
    entered: usize,
}

impl<'a> Progress<'a> {
    fn new(spec: &'a Spec) -> Self {
        Self {
            spec,
            binds: Vec::new(),
            cells: Vec::new(),
            rows: Vec::new(),
            empty: 0,
            entered: 0,
        }
    }

    fn enter(&mut self, key: Cell) {
        self.binds.push(key);
        self.entered = self.entered.max(self.binds.len());
    }

    fn finish(self) -> Found {
        // An empty collection explains having no rows only if nothing went past
        // it: one empty dex must not hide a wrong path below the others.
        if self.rows.is_empty() && self.empty <= self.entered {
            return Found::NotFound;
        }
        Found::Rows(Table {
            binds: self.spec.binds.clone(),
            cols: self
                .spec
                .cols
                .iter()
                .map(|(name, _)| name.clone())
                .collect(),
            rows: self.rows,
        })
    }
}

struct Extractor<'a, R> {
    rd: Reader<R>,
    tables: Vec<Progress<'a>>,
    cells: u64,
}

impl<'a, R: Read> Extractor<'a, R> {
    /// The steps `goal` still has to take.
    fn ahead(&self, goal: Goal) -> &'a [Seg] {
        let spec = self.tables[goal.table].spec;
        let path = goal.col.map_or(&spec.path, |col| &spec.cols[col].1);
        &path[goal.done..]
    }

    /// Reads one value for `goals`. Recurses one level per path step, so never
    /// deeper than two paths of [`MAX_DEPTH`].
    fn value(&mut self, head: Head, goals: &[Goal]) -> Result<(), Error> {
        let (mut deeper, mut here, mut rows) = (Vec::new(), Vec::new(), Vec::new());
        for &goal in goals {
            if !self.ahead(goal).is_empty() {
                deeper.push(goal);
            } else if goal.col.is_some() {
                here.push(goal);
            } else {
                rows.push(goal.table);
                let table = &mut self.tables[goal.table];
                table.cells = vec![Cell::Missing; table.spec.cols.len()];
                for (col, (_, path)) in table.spec.cols.iter().enumerate() {
                    let goal = Goal {
                        table: goal.table,
                        col: Some(col),
                        done: 0,
                    };
                    if path.is_empty() {
                        here.push(goal);
                    } else {
                        deeper.push(goal);
                    }
                }
            }
        }
        if here.is_empty() && deeper.is_empty() {
            self.rd.skip(head)?;
        } else {
            let read = if here.is_empty() {
                false
            } else {
                let cell = self.rd.cell(head)?;
                for goal in here {
                    if let Some(col) = goal.col {
                        self.tables[goal.table].cells[col] = cell.clone();
                    }
                }
                true
            };
            match head.kind {
                Kind::Array(n) => self.list(n, &deeper)?,
                Kind::Map(n) => self.map(n, &deeper)?,
                _ if read => (),
                _ => self.rd.skip(head)?,
            }
        }
        for table in rows {
            let table = &mut self.tables[table];
            let row = Row {
                binds: table.binds.clone(),
                cells: std::mem::take(&mut table.cells),
            };
            // A row with no cell still takes memory, so a row counts as one more.
            let size: usize = row.binds.iter().chain(&row.cells).map(Cell::weight).sum();
            table.rows.push(row);
            let size = u64::try_from(size).unwrap_or(u64::MAX);
            self.cells = self.cells.saturating_add(size).saturating_add(1);
        }
        if self.cells > MAX_CELLS {
            return Err(Error::TooManyCells {
                offset: self.rd.offset,
            });
        }
        Ok(())
    }

    /// Notes that the collection `goals` bind next is empty.
    fn empty(&mut self, goals: &[Goal]) {
        for &goal in goals {
            if let Some(Seg::Bind(_)) = self.ahead(goal).first() {
                let table = &mut self.tables[goal.table];
                table.empty = table.empty.max(table.binds.len() + 1);
            }
        }
    }

    /// Reads the next value for `goals`, the bound ones under `key`.
    fn entry(&mut self, key: &Cell, offset: u64, goals: &[Goal]) -> Result<(), Error> {
        if goals.is_empty() {
            let head = self.rd.head()?;
            return self.rd.skip(head);
        }
        let mut bound = Vec::new();
        for &goal in goals {
            // `goals` have taken this step, so it is the one before.
            let spec = self.tables[goal.table].spec;
            if let (None, Some(Seg::Bind(name))) = (goal.col, spec.path.get(goal.done - 1)) {
                let cell = match key {
                    Cell::Addr(_) => key.clone(),
                    Cell::Str(text) if name == "user" => {
                        Cell::Addr(address(text).ok_or(Error::NotAnAddress { offset })?)
                    }
                    _ if name == "user" => return Err(Error::NotAnAddress { offset }),
                    _ => key.clone(),
                };
                self.tables[goal.table].enter(cell);
                bound.push(goal.table);
            }
        }
        let head = self.rd.head()?;
        self.value(head, goals)?;
        for table in bound {
            self.tables[table].binds.pop();
        }
        Ok(())
    }

    fn map(&mut self, n: u64, goals: &[Goal]) -> Result<(), Error> {
        if n == 0 {
            self.empty(goals);
        }
        let mut seen = vec![false; goals.len()];
        for _ in 0..n {
            let head = self.rd.head()?;
            let key = self.rd.key(head)?;
            let mut inside = Vec::new();
            for (goal, seen) in goals.iter().zip(&mut seen) {
                match self.ahead(*goal).first() {
                    Some(Seg::Bind(_)) => inside.push(goal.next()),
                    Some(Seg::Key(name)) if key.is_key(name) => {
                        if std::mem::replace(seen, true) {
                            return Err(Error::DuplicateKey {
                                offset: head.offset,
                            });
                        }
                        inside.push(goal.next());
                    }
                    _ => (),
                }
            }
            self.entry(&key, head.offset, &inside)?;
        }
        Ok(())
    }

    fn list(&mut self, n: u64, goals: &[Goal]) -> Result<(), Error> {
        if n == 0 {
            self.empty(goals);
        }
        let (mut binds, mut picks, mut users) = (Vec::new(), Vec::new(), false);
        for &goal in goals {
            match self.ahead(goal).first() {
                Some(Seg::Bind(name)) => {
                    users |= name == "user";
                    binds.push(goal.next());
                }
                Some(Seg::Index(at)) => picks.push((*at, goal.next())),
                _ => (),
            }
        }
        // The first element says what the list is; the rest must agree.
        let mut pairs = users;
        for i in 0..n {
            let head = self.rd.head()?;
            let offset = head.offset;
            let is_pair = matches!(head.kind, Kind::Array(2));
            pairs |= i == 0 && is_pair && !binds.is_empty();
            if pairs {
                if !picks.is_empty() {
                    return Err(Error::MixedList { offset });
                }
                if !is_pair {
                    return Err(Error::NotAPair { offset });
                }
                let head = self.rd.head()?;
                let key = self.rd.key(head)?;
                self.entry(&key, head.offset, &binds)?;
                continue;
            }
            let mut inside = binds.clone();
            inside.extend(picks.iter().filter(|(at, _)| *at == i).map(|(_, g)| *g));
            for goal in &binds {
                self.tables[goal.table].enter(Cell::Uint(i));
            }
            self.value(head, &inside)?;
            for goal in &binds {
                self.tables[goal.table].binds.pop();
            }
        }
        Ok(())
    }
}

/// Reads every table of `layout` in one pass, in the layout's order. An error
/// gives no table at all.
///
/// A table's rows are kept in memory (at most [`MAX_CELLS`] cells), the file is not.
pub fn extract<R: Read>(file: R, layout: &Layout) -> Result<Vec<(String, Found)>, Error> {
    let specs = layout.tables.iter().filter_map(|(_, spec)| spec.as_ref());
    let mut ex = Extractor {
        rd: Reader::new(file),
        tables: specs.map(Progress::new).collect(),
        cells: 0,
    };
    let goals: Vec<Goal> = (0..ex.tables.len())
        .map(|table| Goal {
            table,
            col: None,
            done: 0,
        })
        .collect();
    let head = ex.rd.head()?;
    ex.value(head, &goals)?;
    ex.rd.end()?;
    let mut done = ex.tables.into_iter();
    Ok(layout
        .tables
        .iter()
        .map(|(name, spec)| {
            let found = spec.as_ref().and_then(|_| done.next());
            let found = found.map_or(Found::NoPath, Progress::finish);
            ((*name).to_owned(), found)
        })
        .collect())
}

/// One path of a file and one type seen there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRow {
    /// Keys from the top, joined by `/`; `.` is the top itself. `*` is every
    /// element of a list, `#n` one of a tuple, `<..>` every key of that type.
    pub path: String,
    /// `MessagePack` type.
    pub kind: &'static str,
    /// How many values of this type are at this path.
    pub seen: u64,
    /// Smallest and largest element count, for arrays and maps.
    pub len: Option<(u64, u64)>,
}

impl fmt::Display for PathRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} seen {}", self.path, self.kind, self.seen)?;
        match self.len {
            Some((min, max)) => write!(f, " len {min}..{max}"),
            None => Ok(()),
        }
    }
}

/// How many values, and the smallest and largest element count.
type Stat = (u64, Option<(u64, u64)>);

#[derive(Default)]
struct Node {
    path: String,
    types: BTreeMap<&'static str, Stat>,
    /// In the order first seen.
    children: Vec<usize>,
    by_label: BTreeMap<String, usize>,
}

struct Lister<R> {
    rd: Reader<R>,
    nodes: Vec<Node>,
}

/// How a map key is listed. Only a key that looks like a field name is shown:
/// anything else could be an address or some other user data.
fn label(key: &Cell, entries: u64) -> String {
    match key {
        Cell::Addr(_) => "<addr>".to_owned(),
        Cell::Str(text) => {
            let hex = text.strip_prefix("0x").unwrap_or(text);
            let field = |c: char| c.is_ascii_alphanumeric() || "_-.".contains(c);
            if hex.len() == 40 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                "<addr>".to_owned()
            } else if entries > MAX_FIELDS
                || text.is_empty()
                || text.len() > 39
                || text.starts_with("0x")
                || !text.chars().all(field)
            {
                "<str>".to_owned()
            } else {
                text.clone()
            }
        }
        Cell::Uint(_) | Cell::Int(_) => "<int>".to_owned(),
        Cell::Unread(kind) => format!("<{kind}>"),
        _ => "<other>".to_owned(),
    }
}

impl<R: Read> Lister<R> {
    fn child(&mut self, node: usize, label: &str) -> Result<usize, Error> {
        if let Some(&child) = self.nodes[node].by_label.get(label) {
            return Ok(child);
        }
        let child = self.nodes.len();
        if child >= MAX_PATHS {
            return Err(Error::TooManyPaths {
                offset: self.rd.offset,
            });
        }
        let path = match self.nodes[node].path.as_str() {
            "." => label.to_owned(),
            parent => format!("{parent}/{label}"),
        };
        self.nodes.push(Node {
            path,
            ..Node::default()
        });
        self.nodes[node].children.push(child);
        self.nodes[node].by_label.insert(label.to_owned(), child);
        Ok(child)
    }

    /// Recurses once per level of `depth`.
    fn value(&mut self, head: Head, node: usize, depth: usize) -> Result<(), Error> {
        let kind = head.kind;
        let stat = self.nodes[node].types.entry(kind.name()).or_default();
        stat.0 += 1;
        if let Kind::Array(n) | Kind::Map(n) = kind {
            let (min, max) = stat.1.unwrap_or((n, n));
            stat.1 = Some((min.min(n), max.max(n)));
        }
        match kind {
            Kind::Array(n) if depth > 0 => {
                let mut tuple = false;
                for i in 0..n {
                    let item = self.rd.head()?;
                    if i == 0 {
                        // A list of records starts with a record, a tuple with its key.
                        let record = matches!(item.kind, Kind::Array(_) | Kind::Map(_));
                        tuple = n <= MAX_TUPLE && !record;
                    }
                    let child = if tuple {
                        self.child(node, &format!("#{i}"))?
                    } else {
                        self.child(node, "*")?
                    };
                    self.value(item, child, depth - 1)?;
                }
                Ok(())
            }
            Kind::Map(n) if depth > 0 => {
                for _ in 0..n {
                    let head = self.rd.head()?;
                    let key = self.rd.key(head)?;
                    let child = self.child(node, &label(&key, n))?;
                    let item = self.rd.head()?;
                    self.value(item, child, depth - 1)?;
                }
                Ok(())
            }
            _ => self.rd.skip(head),
        }
    }
}

/// Lists every path of the file down to `depth` keys, parents first, with the
/// types and element counts seen there. No value is listed, and no key that
/// could be an address.
pub fn paths<R: Read>(file: R, depth: usize) -> Result<Vec<PathRow>, Error> {
    if depth > MAX_DEPTH {
        return Err(Error::Depth { depth });
    }
    let mut lister = Lister {
        rd: Reader::new(file),
        nodes: vec![Node {
            path: ".".to_owned(),
            ..Node::default()
        }],
    };
    let head = lister.rd.head()?;
    lister.value(head, 0, depth)?;
    lister.rd.end()?;
    let mut out = Vec::new();
    let mut todo = vec![0];
    while let Some(at) = todo.pop() {
        let node = &lister.nodes[at];
        todo.extend(node.children.iter().rev());
        out.extend(node.types.iter().map(|(kind, (seen, len))| PathRow {
            path: node.path.clone(),
            kind,
            seen: *seen,
            len: *len,
        }));
    }
    Ok(out)
}
