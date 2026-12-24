//! Deserialize the migrated PRS value tree without a second MessagePack parser.
//!
//! PRS staging already owns and validates this tree. Borrowing it keeps the
//! MessagePack parsing code independent of the number of session schema types.

use std::cell::Cell;

use rmp_serde::decode::Error;
use rmpv::Value;
use serde::de::Error as _;
use serde::de::{self, DeserializeSeed, IntoDeserializer, Visitor};
use serde::Deserializer as _;

#[derive(Clone, Copy)]
pub(super) struct Deserializer<'de>(&'de Value, Option<&'de ReadContext>);

#[derive(Default)]
pub(super) struct ReadContext {
    pub(super) document: bool,
    pub(super) named_only: bool,
    pub(super) epoch: Option<super::early::Epoch>,
    pub(super) skipped: Cell<bool>,
    pub(super) unknown_variant: Cell<bool>,
}

impl<'de> Deserializer<'de> {
    pub(super) fn prs(value: &'de Value, context: &'de ReadContext) -> Self {
        Self(value, Some(context))
    }

    #[cfg(test)]
    pub(super) fn plain(value: &'de Value) -> Self {
        Self(value, None)
    }

    fn record<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        historical: impl FnOnce(usize) -> Option<&'static [&'static str]>,
        visitor: V,
    ) -> Result<V::Value, Error> {
        let Some(context) = self.1 else {
            return self.deserialize_seq(visitor);
        };
        let entries = match self.0 {
            Value::Map(pairs) => {
                // In the usual writer order the keys are unique by construction.
                if !pairs
                    .iter()
                    .map(|(key, _)| key.as_str())
                    .eq(fields.iter().copied().map(Some))
                {
                    let mut seen = std::collections::HashSet::with_capacity(pairs.len());
                    for (key, _) in pairs {
                        let key = key.as_str().ok_or_else(|| {
                            Error::custom(format!("{name}: expected a string key"))
                        })?;
                        if !seen.insert(key) {
                            return Err(Error::custom(format!("{name}: duplicate field {key}")));
                        }
                    }
                }
                RecordEntries::Named(pairs.iter())
            }
            Value::Array(values) if !context.named_only => {
                let historical = historical(values.len()).ok_or_else(|| {
                    Error::custom(format!(
                        "unsupported {name} positional layout ({} fields)",
                        values.len()
                    ))
                })?;
                if values.len() > historical.len() {
                    return Err(Error::custom(format!(
                        "{name}: unsupported positional field count {}",
                        values.len()
                    )));
                }
                RecordEntries::Positional(historical.iter().zip(values))
            }
            _ => return Err(Error::custom(format!("{name}: expected a named record"))),
        };
        let mut access = RecordAccess {
            entries,
            fields,
            name,
            context,
            viewer_fields: if context.document {
                patinae_settings::Settings::viewer_fields(name)
            } else {
                &[]
            },
            pending: None,
            index: 0,
        };
        visitor.visit_map(&mut access)
    }

    fn child(self, value: &'de Value) -> Self {
        Self(value, self.1)
    }
}

impl<'de> IntoDeserializer<'de, Error> for Deserializer<'de> {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

impl<'de> de::Deserializer<'de> for Deserializer<'de> {
    type Error = Error;

    fn is_human_readable(&self) -> bool {
        false
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0 {
            Value::Nil => visitor.visit_unit(),
            Value::Boolean(value) => visitor.visit_bool(*value),
            Value::Integer(value) => {
                if let Some(value) = value.as_u64() {
                    visitor.visit_u64(value)
                } else {
                    visitor.visit_i64(value.as_i64().expect("negative MessagePack integer"))
                }
            }
            Value::F32(value) => visitor.visit_f32(*value),
            Value::F64(value) => visitor.visit_f64(*value),
            Value::String(value) => match std::str::from_utf8(value.as_bytes()) {
                Ok(value) => visitor.visit_borrowed_str(value),
                Err(error) => visitor
                    .visit_borrowed_bytes(value.as_bytes())
                    .map_err(|_: Error| Error::Utf8Error(error)),
            },
            Value::Binary(value) => visitor.visit_borrowed_bytes(value),
            Value::Array(values) => {
                let mut elements = values.iter();
                let mut seq = de::value::SeqDeserializer::new(
                    elements.by_ref().map(|value| self.child(value)),
                );
                let result = visitor.visit_seq(&mut seq);
                let value = match result {
                    Ok(value) => {
                        seq.end()?;
                        value
                    }
                    Err(error) => {
                        return Err(Error::custom(format!(
                            "[{}]: {error}",
                            values.len().saturating_sub(elements.len() + 1)
                        )))
                    }
                };
                Ok(value)
            }
            Value::Map(values) => {
                let mut map = de::value::MapDeserializer::new(
                    values
                        .iter()
                        .map(|(key, value)| (self.child(key), self.child(value))),
                );
                let value = visitor.visit_map(&mut map)?;
                map.end()?;
                Ok(value)
            }
            Value::Ext(tag, bytes) => visitor.visit_newtype_struct(extension(*tag, bytes)),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if self.0.is_nil() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        if name == rmp_serde::MSGPACK_EXT_STRUCT_NAME {
            return match self.0 {
                Value::Ext(tag, bytes) => visitor.visit_newtype_struct(extension(*tag, bytes)),
                _ => Err(Error::custom("expected MessagePack extension")),
            };
        }
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        if matches!(self.0, Value::Array(values) if values.is_empty()) {
            visitor.visit_unit()
        } else {
            self.deserialize_any(visitor)
        }
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let result = match self.0 {
            Value::Map(values) => match values.as_slice() {
                [(key, value)] => visitor.visit_enum(EnumAccess {
                    name,
                    key: self.child(key),
                    value: Some(self.child(value)),
                }),
                _ => Err(Error::custom("expected a single-entry enum map")),
            },
            _ => visitor.visit_enum(EnumAccess {
                name,
                key: self,
                value: None,
            }),
        };
        if result.is_err() {
            let tag = match self.0 {
                Value::Map(fields) if fields.len() == 1 => &fields[0].0,
                value => value,
            };
            let unknown = tag.as_str().is_some_and(|name| !variants.contains(&name))
                || tag
                    .as_u64()
                    .is_some_and(|index| index >= variants.len() as u64);
            if let Some(context) = self.1.filter(|_| unknown) {
                context.unknown_variant.set(true);
            }
        }
        result
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        // rmp-serde also accepts MessagePack binary values for Vec<u8> and tuples.
        if let Value::Binary(bytes) = self.0 {
            visitor.visit_seq(de::value::SeqDeserializer::new(bytes.iter().copied()))
        } else {
            self.deserialize_any(visitor)
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.record(
            name,
            fields,
            |len| super::positional::fields(name, len, self.1.and_then(|c| c.epoch)),
            visitor,
        )
    }

    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i128(self.integer128()?)
    }

    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u128(self.integer128()? as u128)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        // The binary parser has already validated and consumed the entire value.
        visitor.visit_unit()
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.number(visitor)
    }

    serde::forward_to_deserialize_any! {
        char str string bytes byte_buf unit map identifier
    }
}

impl<'de> Deserializer<'de> {
    fn number<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0 {
            Value::Nil => visitor.visit_unit(),
            Value::Boolean(value) => visitor.visit_bool(*value),
            Value::Integer(value) => {
                if let Some(value) = value.as_u64() {
                    visitor.visit_u64(value)
                } else {
                    visitor.visit_i64(value.as_i64().expect("negative MessagePack integer"))
                }
            }
            Value::F32(value) => visitor.visit_f32(*value),
            Value::F64(value) => visitor.visit_f64(*value),
            _ => Err(Error::custom("expected a MessagePack scalar")),
        }
    }

    fn integer128(self) -> Result<i128, Error> {
        match self.0 {
            Value::Integer(value) => value
                .as_u64()
                .map(i128::from)
                .or_else(|| value.as_i64().map(i128::from))
                .ok_or_else(|| Error::custom("invalid MessagePack integer")),
            Value::Binary(bytes) => {
                let bytes: [u8; 16] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| Error::LengthMismatch(16))?;
                Ok(i128::from_be_bytes(bytes))
            }
            _ => Err(Error::custom("expected integer or 16-byte binary value")),
        }
    }
}

// A positional record presents frozen names to the same Serde visitor as a
// named record. Values (including coordinates) remain borrowed from staging.
enum RecordEntries<'a> {
    Named(std::slice::Iter<'a, (Value, Value)>),
    Positional(
        std::iter::Zip<std::slice::Iter<'static, &'static str>, std::slice::Iter<'a, Value>>,
    ),
}

struct RecordAccess<'de> {
    name: &'static str,
    entries: RecordEntries<'de>,
    index: usize,
    fields: &'static [&'static str],
    context: &'de ReadContext,
    viewer_fields: &'static [&'static str],
    pending: Option<(&'de str, &'de Value)>,
}

impl<'de> de::MapAccess<'de> for RecordAccess<'de> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        loop {
            let pair = match &mut self.entries {
                RecordEntries::Named(iter) => iter
                    .next()
                    .map(|(k, v)| (k.as_str().expect("validated record key"), v)),
                RecordEntries::Positional(iter) => iter.next().map(|(k, v)| (*k, v)),
            };
            let Some((key, value)) = pair else {
                return Ok(None);
            };
            let index = self.index;
            self.index += 1;
            if self.viewer_fields.contains(&key) {
                continue;
            }
            if self.fields.get(index) == Some(&key) || self.fields.contains(&key) {
                self.pending = Some((key, value));
                return seed
                    .deserialize(de::value::BorrowedStrDeserializer::new(key))
                    .map(Some);
            }
            if matches!(self.entries, RecordEntries::Named(_))
                && (self.context.named_only || !super::early::known_setting(self.name, key))
            {
                self.context.skipped.set(true);
            }
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let (key, value) = self
            .pending
            .take()
            .ok_or_else(|| Error::custom("expected record key"))?;
        seed.deserialize(Deserializer::prs(value, self.context))
            .map_err(|error| Error::custom(format!("{key}: {error}")))
    }
}

struct EnumAccess<'de> {
    name: &'static str,
    key: Deserializer<'de>,
    value: Option<Deserializer<'de>>,
}

impl<'de> de::EnumAccess<'de> for EnumAccess<'de> {
    type Error = Error;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self), Error> {
        Ok((seed.deserialize(self.key)?, self))
    }
}

impl<'de> de::VariantAccess<'de> for EnumAccess<'de> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        match self.value {
            None | Some(Deserializer(Value::Nil, _)) => Ok(()),
            Some(_) => Err(Error::custom("expected nil for unit variant")),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        seed.deserialize(
            self.value
                .ok_or_else(|| Error::custom("expected variant payload"))?,
        )
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Error> {
        self.value
            .ok_or_else(|| Error::custom("expected tuple variant payload"))?
            .deserialize_tuple(len, visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let payload = self
            .value
            .ok_or_else(|| Error::custom("expected variant payload"))?;
        payload.record(
            self.name,
            fields,
            |_| super::positional::variant_fields(self.name, self.key.0.as_str()),
            visitor,
        )
    }
}

// MessagePack extensions are represented to Serde as a newtype containing
// a two-element sequence (signed tag, borrowed byte payload).
fn extension(tag: i8, bytes: &[u8]) -> impl de::Deserializer<'_, Error = Error> {
    de::value::SeqDeserializer::new(
        [ExtensionPart::Tag(tag), ExtensionPart::Bytes(bytes)].into_iter(),
    )
}

enum ExtensionPart<'de> {
    Tag(i8),
    Bytes(&'de [u8]),
}

impl<'de> IntoDeserializer<'de, Error> for ExtensionPart<'de> {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

impl<'de> de::Deserializer<'de> for ExtensionPart<'de> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self {
            Self::Tag(tag) => visitor.visit_i8(tag),
            Self::Bytes(bytes) => visitor.visit_borrowed_bytes(bytes),
        }
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};
    use std::collections::BTreeMap;
    use std::fmt::Debug;

    fn compare<T>(value: &Value)
    where
        T: de::DeserializeOwned + PartialEq + Debug,
    {
        let mut bytes = Vec::new();
        rmpv::encode::write_value(&mut bytes, value).unwrap();
        let expected = rmp_serde::from_slice::<T>(&bytes);
        let actual = T::deserialize(Deserializer::plain(value));
        match (expected, actual) {
            (Ok(expected), Ok(actual)) => assert_eq!(actual, expected, "input: {value:?}"),
            (Err(_), Err(_)) => {}
            (expected, actual) => {
                panic!("input: {value:?}; binary: {expected:?}; tree: {actual:?}")
            }
        }
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    enum Choice {
        Unit,
        Newtype(String),
        Tuple(i32, bool),
        Struct { values: Vec<Option<u64>> },
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Record {
        name: String,
        choice: Choice,
        values: Vec<Option<i64>>,
    }

    #[test]
    fn named_and_positional_structs_and_all_enum_shapes_match_binary_decoder() {
        for choice in [
            Choice::Unit,
            Choice::Newtype("text".into()),
            Choice::Tuple(-7, true),
            Choice::Struct {
                values: vec![None, Some(u64::MAX)],
            },
        ] {
            let record = Record {
                name: "molecule".into(),
                choice,
                values: vec![None, Some(-1), Some(i64::MAX)],
            };
            for bytes in [
                rmp_serde::to_vec(&record).unwrap(),
                rmp_serde::to_vec_named(&record).unwrap(),
            ] {
                let value = rmpv::decode::read_value(&mut bytes.as_slice()).unwrap();
                compare::<Record>(&value);
            }
        }
    }

    #[test]
    fn scalar_ranges_containers_and_rejected_types_match_binary_decoder() {
        let mut values = vec![
            Value::Nil,
            Value::Boolean(true),
            Value::from("Unit"),
            Value::from("text"),
            Value::F32(1.5),
            Value::F64(-2.5),
            Value::Binary(vec![0, 255]),
            Value::Array(vec![]),
            Value::Array(vec![Value::from(1), Value::from(2)]),
            Value::Map(vec![]),
            Value::Map(vec![(Value::from("k"), Value::from(1))]),
            Value::Map(vec![(Value::from("Unit"), Value::Nil)]),
            Value::Map(vec![(Value::from("Unit"), Value::from(1))]),
            Value::Map(vec![
                (Value::from("Unit"), Value::Nil),
                (Value::from("k"), Value::Nil),
            ]),
            Value::Ext(7, vec![1, 2]),
        ];
        for value in [i64::MIN, -129, -128, -1, 0, 127, 128, 255, 256, i64::MAX] {
            values.push(Value::from(value));
        }
        values.push(Value::from(u64::MAX));
        for value in values {
            compare::<bool>(&value);
            compare::<i8>(&value);
            compare::<i64>(&value);
            compare::<u8>(&value);
            compare::<u64>(&value);
            compare::<i128>(&value);
            compare::<u128>(&value);
            compare::<String>(&value);
            compare::<Option<u64>>(&value);
            compare::<Vec<u8>>(&value);
            compare::<[u8; 2]>(&value);
            compare::<BTreeMap<String, u64>>(&value);
            compare::<Choice>(&value);
        }
    }

    #[test]
    fn wide_integers_and_borrowed_bytes_match_binary_decoder() {
        for value in [i128::MIN, -1, 0, i128::MAX] {
            let bytes = rmp_serde::to_vec(&value).unwrap();
            let tree = rmpv::decode::read_value(&mut bytes.as_slice()).unwrap();
            compare::<i128>(&tree);
            compare::<u128>(&tree);
        }
        let value = Value::Binary(vec![0, 128, 255]);
        let decoded = <&[u8]>::deserialize(Deserializer::plain(&value)).unwrap();
        assert_eq!(decoded, &[0, 128, 255]);
        let invalid_utf8 = rmpv::decode::read_value(&mut [0xa1, 0xff].as_slice()).unwrap();
        compare::<String>(&invalid_utf8);
        assert_eq!(
            <&[u8]>::deserialize(Deserializer::plain(&invalid_utf8)).unwrap(),
            &[255]
        );
    }

    #[test]
    fn extensions_unit_structs_and_unknown_fields_remain_supported() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        struct Unit;
        compare::<Unit>(&Value::Nil);
        compare::<Unit>(&Value::Array(vec![]));
        compare::<Unit>(&Value::Array(vec![Value::Nil]));

        #[derive(Debug, PartialEq, Deserialize)]
        #[serde(rename = "_ExtStruct")]
        struct Ext<'a>(#[serde(borrow)] (i8, &'a [u8]));
        let value = Value::Ext(-7, vec![1, 2, 3]);
        let mut bytes = Vec::new();
        rmpv::encode::write_value(&mut bytes, &value).unwrap();
        assert_eq!(
            Ext::deserialize(Deserializer::plain(&value)).unwrap(),
            rmp_serde::from_slice::<Ext>(&bytes).unwrap()
        );

        #[derive(Debug, PartialEq, Deserialize)]
        struct Known {
            number: u64,
        }
        compare::<Known>(&Value::Map(vec![
            (Value::from("number"), Value::from(42)),
            (Value::from("unknown"), Value::Array(vec![value])),
        ]));
    }
}
