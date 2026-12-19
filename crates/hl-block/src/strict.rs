//! A raw JSON value that rejects repeated object keys and reads every key as
//! plain text.

use std::fmt;

use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

/// Decodes to the same [`Value`] `serde_json` would give, except that a key
/// repeated in an object, at any depth, is an error. `serde_json` keeps the
/// last one and says nothing.
///
/// Used for every free-form value on the line, the actions and the native
/// responses. It is not `Value`'s own `Deserialize`: with `serde_json`'s
/// `raw_value` feature on (Cargo unifies it in from `p2-node` and
/// `hl-dataset`), that one reads an object whose first key is
/// `$serde_json::private::RawValue` as JSON text and parses the text again with
/// a fresh depth count. Here every key is a `String`, so the marker is only a
/// key and the depth limit of the outer parse holds.
pub(crate) struct StrictValue(pub(crate) Value);

impl<'de> Deserialize<'de> for StrictValue {
    #[inline]
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(StrictVisitor).map(Self)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    #[inline]
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    #[inline]
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    #[inline]
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }

    // How serde hands over a number with a fraction, an exponent or more digits
    // than a `u64` holds. Stored unread, as `serde_json` does for a `Value`.
    #[expect(
        clippy::disallowed_types,
        reason = "serde's Visitor::visit_f64 signature; the value is passed through"
    )]
    #[inline]
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(Number::from_f64(v).map_or(Value::Null, Value::Number))
    }

    #[inline]
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    #[inline]
    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    #[inline]
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    #[inline]
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(StrictValue(v)) = seq.next_element()? {
            out.push(v);
        }
        Ok(Value::Array(out))
    }

    // The seen-keys set is the map being built: `insert` already searches for
    // the key, so a repeat costs one `is_some` and no second structure. Same
    // loop as `serde_json`'s own `Value` visitor, which drops the old value
    // silently; keys are open-ended here, so a fixed key list or bitset would
    // miss repeats in payloads.
    // The loop change and `#[inline]` were measured together on Linux.
    // Instructions were about 1.4% below base at the expected, peak and burst
    // loads, and 0.39% below at idle. At idle, cycles were 1.73% above base.
    #[inline]
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(name) = map.next_key::<String>()? {
            let StrictValue(v) = map.next_value()?;
            if out.insert(name, v).is_some() {
                return Err(A::Error::custom("duplicate key"));
            }
        }
        Ok(Value::Object(out))
    }
}
