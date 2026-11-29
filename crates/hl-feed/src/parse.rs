//! Parsing of hl-node block-info lines, borrowed from the line's bytes.
//!
//! A line is `{"local_time":..,"block_time":..,"block_number":N,"events":[..]}`.
//! [`parse_line`] hands each event to a callback as it is decoded, so no
//! `Vec` of events is built: the only allocation is for a string that
//! contains an escape (none seen in node output).

use std::borrow::Cow;
use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;

/// A book side. The node writes `"B"`/`"A"`; the docs' raw book diff example
/// shows `"Bid"`/`"Ask"`. All four are accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
pub enum Side {
    /// Buy side.
    #[serde(rename = "B", alias = "Bid")]
    Bid,
    /// Sell side.
    #[serde(rename = "A", alias = "Ask")]
    Ask,
}

impl Side {
    /// `"B"` or `"A"`, as the public API writes it.
    #[must_use]
    pub fn letter(self) -> &'static str {
        match self {
            Self::Bid => "B",
            Self::Ask => "A",
        }
    }
}

/// The three header fields of a block-info line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header<'a> {
    /// The writing node's clock when it wrote the line.
    pub local_time: &'a str,
    /// The block's consensus time.
    pub block_time: &'a str,
    /// The block height.
    pub block_number: u64,
}

/// What a raw book diff did to one resting order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RawDiff<'a> {
    /// The order left the book.
    Remove,
    /// The order was placed on the book.
    New {
        /// Resting size.
        sz: &'a str,
    },
    /// The resting size changed (a partial fill or a modify).
    Update {
        /// Size before.
        #[serde(rename = "origSz")]
        orig_sz: &'a str,
        /// Size after.
        #[serde(rename = "newSz")]
        new_sz: &'a str,
    },
}

/// One event of a `node_raw_book_diffs` line.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DiffEvent<'a> {
    /// Order id.
    pub oid: u64,
    /// Coin name.
    #[serde(borrow)]
    pub coin: Cow<'a, str>,
    /// Book side; an event without one cannot be placed and is counted bad.
    #[serde(default)]
    pub side: Option<Side>,
    /// Limit price, a decimal string.
    pub px: &'a str,
    /// What happened to the order.
    #[serde(borrow)]
    pub raw_book_diff: RawDiff<'a>,
}

/// One fill as `node_fills` writes it (API fill format).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Fill<'a> {
    /// Coin name.
    #[serde(borrow)]
    pub coin: Cow<'a, str>,
    /// Fill price, a decimal string.
    pub px: &'a str,
    /// Fill size, a decimal string.
    pub sz: &'a str,
    /// This user's side of the fill.
    pub side: Side,
    /// Block time in Unix milliseconds.
    pub time: u64,
    /// True for the side that crossed the spread (the taker).
    pub crossed: bool,
    /// Trade id, shared by the two fills of one trade.
    pub tid: u64,
    /// This user's order id.
    pub oid: u64,
}

/// One event of a `node_fills` line: `[user, fill]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FillEvent<'a>(pub &'a str, #[serde(borrow)] pub Fill<'a>);

/// Why a line was refused.
#[derive(Debug)]
pub struct ParseError(serde_json::Error);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a node line: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum Field {
    LocalTime,
    BlockTime,
    BlockNumber,
    Events,
    #[serde(other)]
    Other,
}

struct EventsSeed<'f, E, F> {
    on_event: &'f mut F,
    event: PhantomData<E>,
}

impl<'de, E: Deserialize<'de>, F: FnMut(E)> DeserializeSeed<'de> for EventsSeed<'_, E, F> {
    type Value = ();
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, E: Deserialize<'de>, F: FnMut(E)> Visitor<'de> for EventsSeed<'_, E, F> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of events")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(event) = seq.next_element::<E>()? {
            (self.on_event)(event);
        }
        Ok(())
    }
}

struct LineVisitor<E, F> {
    on_event: F,
    event: PhantomData<E>,
}

impl<'de, E: Deserialize<'de>, F: FnMut(E)> Visitor<'de> for LineVisitor<E, F> {
    type Value = Header<'de>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a node block-info line")
    }
    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<Header<'de>, A::Error> {
        let (mut local_time, mut block_time, mut block_number) = (None, None, None);
        let mut events = false;
        while let Some(key) = map.next_key::<Field>()? {
            match key {
                Field::LocalTime => local_time = Some(map.next_value::<&'de str>()?),
                Field::BlockTime => block_time = Some(map.next_value::<&'de str>()?),
                Field::BlockNumber => block_number = Some(map.next_value::<u64>()?),
                Field::Events => {
                    map.next_value_seed(EventsSeed {
                        on_event: &mut self.on_event,
                        event: PhantomData,
                    })?;
                    events = true;
                }
                Field::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        if !events {
            return Err(de::Error::missing_field("events"));
        }
        Ok(Header {
            local_time: local_time.ok_or_else(|| de::Error::missing_field("local_time"))?,
            block_time: block_time.ok_or_else(|| de::Error::missing_field("block_time"))?,
            block_number: block_number.ok_or_else(|| de::Error::missing_field("block_number"))?,
        })
    }
}

/// Parses one complete line, calling `on_event` for each event in order,
/// and returns the header.
///
/// Events are handed over as they are decoded, so when the line turns out
/// to be bad further on (a line the writer tore), the events before the
/// fault have already been delivered. The caller counts the error and
/// treats what it built from that line as suspect.
pub fn parse_line<'a, E, F>(line: &'a [u8], on_event: F) -> Result<Header<'a>, ParseError>
where
    E: Deserialize<'a>,
    F: FnMut(E),
{
    let mut de = serde_json::Deserializer::from_slice(line);
    let header = de::Deserializer::deserialize_map(
        &mut de,
        LineVisitor {
            on_event,
            event: PhantomData,
        },
    )
    .map_err(ParseError)?;
    de.end().map_err(ParseError)?;
    Ok(header)
}

/// A naive UTC timestamp `YYYY-MM-DDTHH:MM:SS[.f{1,9}]` as Unix nanoseconds.
/// `None` for anything [`hl_latency::parse_naive_utc_ms`] rejects.
#[must_use]
pub fn naive_utc_ns(s: &str) -> Option<u64> {
    let ms = hl_latency::parse_naive_utc_ms(s).ok()?;
    // Digits four to nine of the fraction: what the millisecond value cut off.
    let frac = s.as_bytes().get(20..).unwrap_or_default();
    let sub_ms = frac
        .iter()
        .chain(std::iter::repeat(&b'0'))
        .take(9)
        .skip(3)
        .fold(0u64, |acc, &c| acc * 10 + u64::from(c.wrapping_sub(b'0')));
    ms.checked_mul(1_000_000)?.checked_add(sub_ms)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_diff_line_gives_its_header_and_events_in_order() {
        let line = br#"{"local_time":"2026-11-19T12:00:00.130","block_time":"2026-11-19T12:00:00.100","block_number":1001,"events":[{"user":"0xaa","oid":11,"coin":"BTC","side":"Bid","px":"100000.0","raw_book_diff":{"update":{"origSz":"0.5","newSz":"0.4"}}},{"user":"0xcc","oid":14,"coin":"BTC","side":"A","px":"100010.0","raw_book_diff":"remove"},{"user":"0xcc","oid":31,"coin":"xyz:FOO","px":"1.5","raw_book_diff":{"new":{"sz":"0.1","insertBefore":12}}}]}"#;
        let mut events: Vec<DiffEvent<'_>> = Vec::new();
        let header = parse_line(line, |e| events.push(e)).unwrap();
        assert_eq!(header.block_number, 1001);
        assert_eq!(header.local_time, "2026-11-19T12:00:00.130");
        assert_eq!(header.block_time, "2026-11-19T12:00:00.100");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].side, Some(Side::Bid));
        assert_eq!(
            events[0].raw_book_diff,
            RawDiff::Update {
                orig_sz: "0.5",
                new_sz: "0.4"
            }
        );
        assert_eq!(events[1].side, Some(Side::Ask));
        assert_eq!(events[1].raw_book_diff, RawDiff::Remove);
        assert_eq!(events[2].side, None);
        assert_eq!(events[2].coin, "xyz:FOO");
        assert_eq!(events[2].raw_book_diff, RawDiff::New { sz: "0.1" });
    }

    #[test]
    fn a_line_without_events_or_with_a_torn_tail_is_refused() {
        let ok = br#"{"local_time":"a","block_time":"b","block_number":1,"events":[]}"#;
        assert!(parse_line::<DiffEvent<'_>, _>(ok, |_| {}).is_ok());
        for bad in [
            &br#"{"local_time":"a","block_time":"b","block_number":1}"#[..],
            br#"{"local_time":"a","block_time":"b","events":[]}"#,
            br#"{"local_time":"a","block_time":"b","block_number":1,"events":[{"oid":1"#,
            br#"{"local_time":"a","block_time":"b","block_number":1,"events":[]} x"#,
            br"[]",
            b"",
        ] {
            assert!(parse_line::<DiffEvent<'_>, _>(bad, |_| {}).is_err());
        }
    }

    #[test]
    fn nanosecond_timestamps_keep_every_digit() {
        assert_eq!(
            naive_utc_ns("2026-11-23T23:00:00.051529628"),
            hl_latency::parse_naive_utc_ms("2026-11-23T23:00:00.051")
                .ok()
                .map(|ms| ms * 1_000_000 + 529_628)
        );
        assert_eq!(naive_utc_ns("1970-01-01T00:00:01.5"), Some(1_500_000_000));
        assert_eq!(naive_utc_ns("1970-01-01T00:00:01"), Some(1_000_000_000));
        assert_eq!(naive_utc_ns("not a time"), None);
    }
}
