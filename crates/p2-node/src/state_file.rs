//! Lists what is in the node's periodic state file
//! (`periodic_abci_states/{date}/{H}.rmp`, `MessagePack`).
//!
//! The layout is undocumented and no real file has been read yet. [`paths`]
//! gives every key path with its types and element counts, and no value.
//!
//! The file is about 2 GB and untrusted. It is read once, front to back,
//! through a fixed buffer. No length in it is allocated before it is checked,
//! recursion is bounded by the listing depth and never by the file, and an
//! error names the byte offset and gives no partial listing.
//!
//! See `docs/STATE_FILE.md` for which keys are shown.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, BufReader, ErrorKind, Read};

use rmp::Marker;

/// Deepest listing [`paths`] gives.
pub const MAX_DEPTH: usize = 64;
/// Most distinct paths [`paths`] keeps.
pub const MAX_PATHS: usize = 100_000;
/// A map with more entries than this is a collection: its text keys are listed
/// as `<str>`. Also the most text keys kept apart at one path.
const MAX_FIELDS: usize = 256;
/// Longest text key that is read; a longer one is skipped and listed as `<str>`.
const MAX_KEY: u64 = 64;
/// A text key is shown only if at least this many maps at its path have it.
const MIN_MAPS: u64 = 16;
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

/// The start of one value. The bytes of text, byte strings and extensions, and
/// the elements of arrays and maps, are still unread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Nil,
    Bool,
    Uint(u64),
    Int(i64),
    F32,
    F64,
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
            Self::Bool => "bool",
            Self::Uint(_) => "uint",
            Self::Int(_) => "int",
            Self::F32 => "f32",
            Self::F64 => "f64",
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

    fn head(&mut self) -> Result<Kind, Error> {
        let offset = self.offset;
        let [byte] = self.array()?;
        let kind = match Marker::from_u8(byte) {
            Marker::Reserved => return Err(Error::Reserved { offset }),
            Marker::Null => Kind::Nil,
            Marker::False | Marker::True => Kind::Bool,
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
            Marker::F32 => self.consume(4, |_| ()).map(|()| Kind::F32)?,
            Marker::F64 => self.consume(8, |_| ()).map(|()| Kind::F64)?,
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
        Ok(kind)
    }

    /// Skips what is left of the value `head` starts. A counter, not a stack:
    /// nesting costs nothing.
    fn skip(&mut self, head: Kind) -> Result<(), Error> {
        let mut left = self.skip_one(head)?;
        while left > 0 {
            let head = self.head()?;
            left = (left - 1).saturating_add(self.skip_one(head)?);
        }
        Ok(())
    }

    /// Skips the value's own bytes; returns how many values it holds.
    fn skip_one(&mut self, head: Kind) -> Result<u64, Error> {
        match head {
            Kind::Str(n) | Kind::Bin(n) | Kind::Ext(n) => self.consume(n, |_| ()).map(|()| 0),
            Kind::Array(n) => Ok(n),
            Kind::Map(n) => Ok(n.saturating_mul(2)),
            _ => Ok(0),
        }
    }

    /// Reads a whole map key and gives its label: the text of one that looks
    /// like a field name, else only its type.
    fn key(&mut self, entries: u64) -> Result<String, Error> {
        let head = self.head()?;
        match head {
            Kind::Str(n) if n <= MAX_KEY => {
                let mut text = Vec::new();
                self.consume(n, |piece| text.extend_from_slice(piece))?;
                return Ok(text_label(&text, entries));
            }
            // An array of 20 bytes is an address too: that is how serde writes a `[u8; 20]`.
            Kind::Array(20) => {
                let mut address = true;
                for _ in 0..20 {
                    let item = self.head()?;
                    address &= matches!(item, Kind::Uint(0..=255));
                    self.skip(item)?;
                }
                return Ok(if address { "<addr>" } else { "<array>" }.to_owned());
            }
            _ => self.skip(head)?,
        }
        Ok(match head {
            Kind::Bin(20) => "<addr>".to_owned(),
            Kind::Uint(_) | Kind::Int(_) => "<int>".to_owned(),
            _ => format!("<{}>", head.name()),
        })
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

fn text_label(text: &[u8], entries: u64) -> String {
    let hex = text.strip_prefix(b"0x").unwrap_or(text);
    let field = |c: &u8| c.is_ascii_alphanumeric() || b"_-.".contains(c);
    if hex.len() == 40 && hex.iter().all(u8::is_ascii_hexdigit) {
        return "<addr>".to_owned();
    }
    let small = usize::try_from(entries).is_ok_and(|n| n <= MAX_FIELDS);
    match std::str::from_utf8(text) {
        Ok(name)
            if small
                && (1..40).contains(&name.len())
                && !name.starts_with("0x")
                && text.iter().all(field) =>
        {
            name.to_owned()
        }
        _ => "<str>".to_owned(),
    }
}

/// `field`, `someField`, `some_field`: how a program names a field.
fn is_plain(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Which text keys a listing shows. Neither shows an address, a value, or a
/// text key of a map with more than 256 entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Names {
    /// Only a plain field name that at least 16 maps at its path have, and at
    /// least half of them. Any other text key could be an account name or a
    /// referral code, so it is `<str>`.
    Common,
    /// Every key that could be a field name. **May show account names and
    /// referral codes.**
    All,
}

/// One path of a file and one type seen there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRow {
    /// Keys from the top, joined by `/`; `.` is the top itself. `*` is every
    /// element of a list, `#n` one of a tuple, `<..>` every key of that type
    /// that is not shown.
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

fn widen(a: Option<(u64, u64)>, b: Option<(u64, u64)>) -> Option<(u64, u64)> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (a, b) => a.or(b),
    }
}

#[derive(Default)]
struct Node {
    label: String,
    types: BTreeMap<&'static str, Stat>,
    /// In the order first seen.
    children: Vec<usize>,
    by_label: BTreeMap<String, usize>,
}

struct Lister<R> {
    rd: Reader<R>,
    nodes: Vec<Node>,
}

impl<R: Read> Lister<R> {
    fn child(&mut self, node: usize, label: &str) -> Result<usize, Error> {
        let known = &self.nodes[node].by_label;
        // Names that never stop coming are data, not fields.
        let label = if known.len() >= MAX_FIELDS && !known.contains_key(label) && !is_mark(label) {
            "<str>"
        } else {
            label
        };
        if let Some(&child) = known.get(label) {
            return Ok(child);
        }
        let child = self.nodes.len();
        if child >= MAX_PATHS {
            return Err(Error::TooManyPaths {
                offset: self.rd.offset,
            });
        }
        self.nodes.push(Node {
            label: label.to_owned(),
            ..Node::default()
        });
        self.nodes[node].children.push(child);
        self.nodes[node].by_label.insert(label.to_owned(), child);
        Ok(child)
    }

    /// Recurses once per level of `depth`.
    fn value(&mut self, head: Kind, node: usize, depth: usize) -> Result<(), Error> {
        let stat = self.nodes[node].types.entry(head.name()).or_default();
        stat.0 += 1;
        if let Kind::Array(n) | Kind::Map(n) = head {
            stat.1 = widen(stat.1, Some((n, n)));
        }
        match head {
            Kind::Array(n) if depth > 0 => {
                let mut tuple = false;
                for i in 0..n {
                    let item = self.rd.head()?;
                    if i == 0 {
                        // A list of records starts with a record, a tuple with its key.
                        let record = matches!(item, Kind::Array(_) | Kind::Map(_));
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
                    let label = self.rd.key(n)?;
                    let child = self.child(node, &label)?;
                    let item = self.rd.head()?;
                    self.value(item, child, depth - 1)?;
                }
                Ok(())
            }
            _ => self.rd.skip(head),
        }
    }
}

/// Whether a label is one of ours (`*`, `#n`, `<..>`) and no text from the file.
fn is_mark(label: &str) -> bool {
    label.starts_with(['*', '#', '<'])
}

/// Adds the rows of `group`, nodes listed as one path, and of all below it.
/// Hidden keys of one map become one `<str>`, so their number does not show
/// either. Recurses once per level of the listing.
fn rows(nodes: &[Node], group: &[usize], path: &str, names: Names, out: &mut Vec<PathRow>) {
    let mut types: BTreeMap<&'static str, Stat> = BTreeMap::new();
    let mut children: Vec<(&str, Vec<usize>)> = Vec::new();
    let mut at: BTreeMap<&str, usize> = BTreeMap::new();
    for node in group.iter().map(|&i| &nodes[i]) {
        for (kind, (seen, len)) in &node.types {
            let stat = types.entry(kind).or_default();
            *stat = (stat.0 + seen, widen(stat.1, *len));
        }
        for &child in &node.children {
            let label = nodes[child].label.as_str();
            let slot = *at.entry(label).or_insert(children.len());
            if slot == children.len() {
                children.push((label, Vec::new()));
            }
            children[slot].1.push(child);
        }
    }
    let maps = types.get("map").map_or(0, |stat| stat.0);
    out.extend(types.into_iter().map(|(kind, (seen, len))| PathRow {
        path: path.to_owned(),
        kind,
        seen,
        len,
    }));

    let mut shown: Vec<(&str, Vec<usize>)> = Vec::new();
    for (label, group) in children {
        let of = |i: &usize| nodes[*i].types.values().map(|stat| stat.0).sum::<u64>();
        let seen: u64 = group.iter().map(of).sum();
        let common = is_plain(label) && seen >= MIN_MAPS && seen >= maps.div_ceil(2);
        let label = if is_mark(label) || names == Names::All || common {
            label
        } else {
            "<str>"
        };
        match shown.iter_mut().find(|(other, _)| *other == label) {
            Some((_, all)) => all.extend(group),
            None => shown.push((label, group)),
        }
    }
    for (label, group) in shown {
        let below = if path == "." {
            label.to_owned()
        } else {
            format!("{path}/{label}")
        };
        rows(nodes, &group, &below, names, out);
    }
}

/// Lists every path of the file down to `depth` keys, parents first, with the
/// types and element counts seen there. No value is listed and no address;
/// `names` says which text keys are.
pub fn paths<R: Read>(file: R, depth: usize, names: Names) -> Result<Vec<PathRow>, Error> {
    if depth > MAX_DEPTH {
        return Err(Error::Depth { depth });
    }
    let mut lister = Lister {
        rd: Reader::new(file),
        nodes: vec![Node::default()],
    };
    let head = lister.rd.head()?;
    lister.value(head, 0, depth)?;
    lister.rd.end()?;
    let mut out = Vec::new();
    rows(&lister.nodes, &[0], ".", names, &mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{Kind, Reader};

    /// What `rmp` writes comes back as the same integer, at both ends of the range.
    #[test]
    fn integers_round_trip_at_the_limits() {
        for n in [0, 127, 128, u64::from(u32::MAX) + 1, u64::MAX - 1, u64::MAX] {
            let mut file = Vec::new();
            rmp::encode::write_uint(&mut file, n).unwrap();
            assert_eq!(Reader::new(file.as_slice()).head(), Ok(Kind::Uint(n)));
        }
        for n in [
            -1,
            -32,
            -33,
            i64::from(i32::MIN) - 1,
            i64::MIN + 1,
            i64::MIN,
        ] {
            let mut file = Vec::new();
            rmp::encode::write_sint(&mut file, n).unwrap();
            assert_eq!(Reader::new(file.as_slice()).head(), Ok(Kind::Int(n)));
        }
        // A signed marker with a positive value is the same number.
        let file = [&[0xd3][..], &i64::MAX.to_be_bytes()].concat();
        let max = u64::try_from(i64::MAX).unwrap();
        assert_eq!(Reader::new(file.as_slice()).head(), Ok(Kind::Uint(max)));
    }
}
