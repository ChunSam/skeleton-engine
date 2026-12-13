//! Carries enum variants through the [`ron::Value`] that migration steps operate on.
//!
//! `ron::Value` has no enum concept: parsing `Closed(reopen_day:3)` drops the variant name. So
//! before the payload text is parsed, every variant is rewritten into a one-entry map,
//! `{"$variant:Closed":(reopen_day:3)}`, and [`EnumValue`] turns that map back into a variant
//! when the migrated tree is deserialized.
//!
//! `ron::Number` also stops at `i64::MAX` (a larger integer parses as a lossy float), so such an
//! integer travels the same way, as `{"$u64:18446744073709551615":()}`.

use ron::Value;
use serde::de::{
    value::StringDeserializer, DeserializeOwned, DeserializeSeed, Deserializer, EnumAccess, Error,
    IntoDeserializer, MapAccess, SeqAccess, VariantAccess, Visitor,
};

/// Key prefix of the one-entry map that stands for an enum variant.
const VARIANT_PREFIX: &str = "$variant:";

/// Key prefix of the one-entry map that stands for an integer above `i64::MAX`.
const BIG_UINT_PREFIX: &str = "$u64:";

/// Recursion limit for parsing marked text: each enum adds a marker map around its body, so the
/// default of 128 would refuse a save that loads directly. Still bounded, to protect the stack
/// from a damaged save.
const MARKED_RECURSION_LIMIT: usize = 256;

/// Parses payload text into the tree the migration steps operate on, marking enum variants.
pub(super) fn parse(text: &str) -> Result<Value, ron::error::SpannedError> {
    ron::Options::default()
        .with_recursion_limit(MARKED_RECURSION_LIMIT)
        .from_str(&mark_variants(text))
}

/// Deserializes `T` from a migrated tree, reading marker maps back as enum variants.
pub(super) fn from_value<T: DeserializeOwned>(value: Value) -> Result<T, ron::Error> {
    T::deserialize(EnumValue(value))
}

/// Rewrites every enum variant in `text` into its marker map.
///
/// `text` must be the compact output of [`ron::ser::to_string`], where the only bare identifiers
/// are struct field names, keywords and enum variants.
fn mark_variants(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut open: Vec<Bracket> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let b = bytes[i];
        i += 1;
        match b {
            b'"' | b'\'' => {
                while i < bytes.len() && bytes[i] != b {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(bytes.len());
                out.push_str(&text[start..i]);
            }
            b'(' | b'[' | b'{' => {
                open.push(Bracket::new(b));
                out.push(b as char);
            }
            b',' => {
                if let Some(bracket) = open.last_mut() {
                    bracket.several = true;
                }
                out.push(',');
            }
            b')' | b']' | b'}' => {
                out.push(b as char);
                let Some(bracket) = open.pop() else {
                    continue;
                };
                if bracket.marker {
                    out.push('}');
                } else if let Some(at) = bracket.some_at {
                    // `Option`'s `Some` holds exactly one unnamed value; anything else is a game
                    // enum's own `Some` variant, which `Value` could not even parse.
                    if bracket.several || bytes[i - 2] == b'(' {
                        out.replace_range(at..at + "Some".len(), &marker_head("Some"));
                        out.push('}');
                    }
                }
            }
            // Numbers, including `-inf` and exponents.
            b'0'..=b'9' | b'-' | b'+' | b'.' => {
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || b"_.+-".contains(&bytes[i]))
                {
                    i += 1;
                }
                let number = &text[start..i];
                if number.parse::<i64>().is_err() && number.parse::<u64>().is_ok() {
                    out.push_str(&format!("{{\"{BIG_UINT_PREFIX}{number}\":()}}"));
                } else {
                    out.push_str(number);
                }
            }
            _ if b.is_ascii_alphabetic() || b == b'_' || !b.is_ascii() => {
                // `r#name` is how ron writes a name that is not a plain identifier.
                let raw = text[start..].starts_with("r#");
                if raw {
                    i += 1;
                }
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric()
                        || bytes[i] == b'_'
                        || !bytes[i].is_ascii()
                        || (raw && b".+-".contains(&bytes[i])))
                {
                    i += 1;
                }
                let ident = &text[start..i];
                let has_body = bytes.get(i) == Some(&b'(');
                if bytes.get(i) == Some(&b':') {
                    if let Some(bracket) = open.last_mut().filter(|b| b.open == b'(') {
                        // A field name, so this group is a struct.
                        bracket.several = true;
                        out.push_str(ident);
                        continue;
                    }
                }
                // Keywords that read the same as a variant are left alone here; `deserialize_enum`
                // sorts them out once it knows the target is an enum.
                let keyword = match ident {
                    "Some" if has_body => {
                        let mut bracket = Bracket::new(b'(');
                        bracket.some_at = Some(out.len());
                        open.push(bracket);
                        out.push_str("Some(");
                        i += 1;
                        continue;
                    }
                    "Some" => false,
                    "None" | "true" | "false" | "inf" | "NaN" => !has_body,
                    _ => false,
                };
                if keyword {
                    out.push_str(ident);
                    continue;
                }
                out.push_str(&marker_head(ident.strip_prefix("r#").unwrap_or(ident)));
                if has_body {
                    let mut bracket = Bracket::new(b'(');
                    bracket.marker = true;
                    open.push(bracket);
                    out.push('(');
                    i += 1;
                } else {
                    out.push_str("()}");
                }
            }
            _ => out.push(b as char),
        }
    }
    out
}

/// An open bracket in [`mark_variants`].
struct Bracket {
    open: u8,
    /// Closing it also closes a marker map.
    marker: bool,
    /// Where the `Some` in front of it starts in the output, in case it turns out to be a variant.
    some_at: Option<usize>,
    /// It holds named fields or more than one value.
    several: bool,
}

impl Bracket {
    fn new(open: u8) -> Self {
        Self {
            open,
            marker: false,
            some_at: None,
            several: false,
        }
    }
}

/// The text in front of a marker map's body.
fn marker_head(name: &str) -> String {
    format!("{{\"{VARIANT_PREFIX}{name}\":")
}

/// [`Value`]'s own deserializer, plus `deserialize_enum` for marker maps. Everything else is
/// delegated or mirrored, so a payload without enums deserializes as before.
struct EnumValue(Value);

macro_rules! delegate_integers {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ron::Error> {
            match big_uint(&self.0) {
                Some(n) => visitor.visit_u64(n),
                None => self.0.$method(visitor),
            }
        }
    )*};
}

impl<'de> Deserializer<'de> for EnumValue {
    type Error = ron::Error;

    serde::forward_to_deserialize_any! {
        bool f32 f64 char str string bytes byte_buf option unit unit_struct newtype_struct seq
        tuple tuple_struct map struct identifier ignored_any
    }

    delegate_integers!(
        deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64
        deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64
    );

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ron::Error> {
        match self.0 {
            Value::Map(map) => visit_map(map, visitor),
            Value::Seq(seq) => visit_seq(seq, visitor),
            Value::Option(Some(inner)) => visitor.visit_some(EnumValue(*inner)),
            leaf => leaf.deserialize_any(visitor),
        }
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, ron::Error> {
        let marked = match self.0 {
            Value::Map(map) if map.len() == 1 => map.iter().next().and_then(|(k, v)| match k {
                Value::String(k) => k
                    .strip_prefix(VARIANT_PREFIX)
                    .map(|name| (name.to_string(), v.clone())),
                _ => None,
            }),
            // A game enum may name its variants like RON keywords. These forms were left
            // unmarked, and only here is it known that an enum is wanted.
            Value::Bool(b) => Some((b.to_string(), Value::Unit)),
            Value::Number(ron::Number::Float(f)) if f.get().is_nan() => {
                Some(("NaN".to_string(), Value::Unit))
            }
            Value::Number(ron::Number::Float(f)) if f.get() == f64::INFINITY => {
                Some(("inf".to_string(), Value::Unit))
            }
            Value::Option(None) => Some(("None".to_string(), Value::Unit)),
            Value::Option(Some(inner)) => Some(("Some".to_string(), Value::Seq(vec![*inner]))),
            _ => None,
        };
        match marked {
            Some((name, body)) => visitor.visit_enum(Variant { name, body }),
            None => Err(ron::Error::custom("expected an enum variant")),
        }
    }
}

/// The integer a [`BIG_UINT_PREFIX`] marker map stands for: one entry, a `()` value and a number
/// above `i64::MAX`. Only an integer target asks, so a map read as a map stays one.
fn big_uint(value: &Value) -> Option<u64> {
    match value {
        Value::Map(map) if map.len() == 1 => match map.iter().next()? {
            (Value::String(k), Value::Unit) => k
                .strip_prefix(BIG_UINT_PREFIX)?
                .parse()
                .ok()
                .filter(|&n| n > i64::MAX as u64),
            _ => None,
        },
        _ => None,
    }
}

fn visit_map<'de, V: Visitor<'de>>(map: ron::Map, visitor: V) -> Result<V::Value, ron::Error> {
    let len = map.len();
    let mut entries = Entries {
        entries: map.into_iter().collect::<Vec<_>>().into_iter(),
        value: None,
    };
    let out = visitor.visit_map(&mut entries)?;
    if entries.entries.len() == 0 {
        Ok(out)
    } else {
        Err(ron::Error::invalid_length(len, &"fewer entries"))
    }
}

fn visit_seq<'de, V: Visitor<'de>>(seq: Vec<Value>, visitor: V) -> Result<V::Value, ron::Error> {
    let len = seq.len();
    let mut items = Items(seq.into_iter());
    let out = visitor.visit_seq(&mut items)?;
    if items.0.len() == 0 {
        Ok(out)
    } else {
        Err(ron::Error::invalid_length(len, &"fewer elements"))
    }
}

struct Entries {
    entries: std::vec::IntoIter<(Value, Value)>,
    value: Option<Value>,
}

impl<'de> MapAccess<'de> for Entries {
    type Error = ron::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, ron::Error> {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        self.value = Some(value);
        seed.deserialize(EnumValue(key)).map(Some)
    }

    fn next_value_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<S::Value, ron::Error> {
        let value = self
            .value
            .take()
            .ok_or_else(|| ron::Error::custom("map value requested before its key"))?;
        seed.deserialize(EnumValue(value))
    }
}

struct Items(std::vec::IntoIter<Value>);

impl<'de> SeqAccess<'de> for Items {
    type Error = ron::Error;

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, ron::Error> {
        self.0
            .next()
            .map(|v| seed.deserialize(EnumValue(v)))
            .transpose()
    }
}

struct Variant {
    name: String,
    body: Value,
}

impl<'de> EnumAccess<'de> for Variant {
    type Error = ron::Error;
    type Variant = EnumValue;

    fn variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<(S::Value, EnumValue), ron::Error> {
        let name: StringDeserializer<ron::Error> = self.name.into_deserializer();
        Ok((seed.deserialize(name)?, EnumValue(self.body)))
    }
}

impl<'de> VariantAccess<'de> for EnumValue {
    type Error = ron::Error;

    fn unit_variant(self) -> Result<(), ron::Error> {
        match self.0 {
            Value::Unit => Ok(()),
            other => Err(ron::Error::custom(format!(
                "expected a unit variant, got {other:?}"
            ))),
        }
    }

    fn newtype_variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<S::Value, ron::Error> {
        match self.0 {
            Value::Seq(mut seq) if seq.len() == 1 => seed.deserialize(EnumValue(seq.remove(0))),
            other => Err(ron::Error::custom(format!(
                "expected a newtype variant, got {other:?}"
            ))),
        }
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, ron::Error> {
        match self.0 {
            Value::Seq(seq) => visit_seq(seq, visitor),
            // `V()` parses as a unit.
            Value::Unit => visit_seq(Vec::new(), visitor),
            other => Err(ron::Error::custom(format!(
                "expected a tuple variant, got {other:?}"
            ))),
        }
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, ron::Error> {
        match self.0 {
            Value::Map(map) => visit_map(map, visitor),
            Value::Unit => visit_map(ron::Map::new(), visitor),
            other => Err(ron::Error::custom(format!(
                "expected a struct variant, got {other:?}"
            ))),
        }
    }
}
