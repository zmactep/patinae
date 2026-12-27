//! PRS record semantics shared by streamed documents and migrated values.

use std::cell::Cell;
use std::fmt;

use serde::de::{self, DeserializeSeed, Error as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserializer;

#[derive(Default)]
pub(super) struct ReadContext {
    pub(super) document: bool,
    pub(super) named_only: bool,
    pub(super) epoch: Option<super::early::Epoch>,
    pub(super) skipped: Cell<bool>,
    pub(super) unknown_variant: Cell<bool>,
    pub(super) dynamic: Cell<Vec<(String, super::dynamic::Store)>>,
    pub(super) failed_scope: Cell<Option<&'static str>>,
    pub(super) invalid: Cell<Option<super::PrsError>>,
    pub(super) nested_io: Cell<bool>,
}

fn is_io_error(error: &impl de::Error) -> bool {
    error
        .source()
        .is_some_and(|cause| cause.is::<std::io::Error>())
}

impl ReadContext {
    #[cold]
    fn path_error<E: de::Error>(&self, path: impl fmt::Display, error: E) -> E {
        // Keep the typed read error until the document boundary. A dynamic
        // value's separate probe needs the full path for its own diagnostic.
        if self.document && is_io_error(&error) {
            self.nested_io.set(true);
            error
        } else {
            E::custom(format_args!("{path}: {error}"))
        }
    }
}

// Propagate the PRS policy through Serde's nested seeds. Scalars go straight
// to the underlying MessagePack decoder.
pub(super) struct Reader<'a, T>(pub(super) T, pub(super) &'a ReadContext);

impl<'de, T: DeserializeSeed<'de>> DeserializeSeed<'de> for Reader<'_, T> {
    type Value = T::Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        self.0.deserialize(Reader(d, self.1))
    }
}

macro_rules! scalar {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
            self.0.$method(visitor)
        }
    )*};
}

// Keep the established scalar diagnostic for a non-numeric MessagePack type.
struct Number<V>(V);

impl<'de, V: Visitor<'de>> Visitor<'de> for Number<V> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a MessagePack scalar")
    }

    fn visit_unit<E: de::Error>(self) -> Result<V::Value, E> {
        self.0.visit_unit()
    }
    fn visit_bool<E: de::Error>(self, value: bool) -> Result<V::Value, E> {
        self.0.visit_bool(value)
    }
    fn visit_i64<E: de::Error>(self, value: i64) -> Result<V::Value, E> {
        self.0.visit_i64(value)
    }
    fn visit_u64<E: de::Error>(self, value: u64) -> Result<V::Value, E> {
        self.0.visit_u64(value)
    }
    fn visit_f32<E: de::Error>(self, value: f32) -> Result<V::Value, E> {
        self.0.visit_f32(value)
    }
    fn visit_f64<E: de::Error>(self, value: f64) -> Result<V::Value, E> {
        self.0.visit_f64(value)
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<V::Value, E> {
        Err(E::custom("expected a MessagePack scalar"))
    }
    fn visit_bytes<E: de::Error>(self, _: &[u8]) -> Result<V::Value, E> {
        Err(E::custom("expected a MessagePack scalar"))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, _: A) -> Result<V::Value, A::Error> {
        Err(A::Error::custom("expected a MessagePack scalar"))
    }
    fn visit_map<A: MapAccess<'de>>(self, _: A) -> Result<V::Value, A::Error> {
        Err(A::Error::custom("expected a MessagePack scalar"))
    }
}

macro_rules! numbers {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
            self.0.deserialize_any(Number(visitor))
        }
    )*};
}

impl<'de, D: Deserializer<'de>> Deserializer<'de> for Reader<'_, D> {
    type Error = D::Error;

    fn is_human_readable(&self) -> bool {
        false
    }

    scalar! {
        deserialize_any deserialize_identifier deserialize_ignored_any
        deserialize_char deserialize_str deserialize_string deserialize_bytes
        deserialize_byte_buf deserialize_unit deserialize_i128 deserialize_u128
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0.deserialize_unit_struct(name, visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0
            .deserialize_newtype_struct(name, Reader(visitor, self.1))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
        self.0.deserialize_option(Reader(visitor, self.1))
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
        self.0.deserialize_seq(Reader(visitor, self.1))
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0.deserialize_tuple(len, Reader(visitor, self.1))
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0
            .deserialize_tuple_struct(name, len, Reader(visitor, self.1))
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
        self.0.deserialize_map(Reader(visitor, self.1))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: Fields,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0.deserialize_any(Record {
            name,
            fields,
            variant: None,
            visitor,
            context: self.1,
        })
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: Fields,
        visitor: V,
    ) -> Result<V::Value, D::Error> {
        self.0
            .deserialize_any(Tagged {
                name,
                variants,
                visitor,
                context: self.1,
            })?
            .ok_or_else(|| {
                self.1.unknown_variant.set(true);
                D::Error::custom("unknown variant")
            })
    }

    numbers! {
        deserialize_bool deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64
        deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64 deserialize_f32 deserialize_f64
    }
}

impl<'de, V: Visitor<'de>> Visitor<'de> for Reader<'_, V> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.expecting(f)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<V::Value, D::Error> {
        self.0.visit_some(Reader(d, self.1))
    }

    fn visit_none<E: de::Error>(self) -> Result<V::Value, E> {
        self.0.visit_none()
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, d: D) -> Result<V::Value, D::Error> {
        self.0.visit_newtype_struct(Reader(d, self.1))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<V::Value, A::Error> {
        let mut elements = Reader(seq, self.1);
        let len = elements.0.size_hint().unwrap_or_default();
        self.0.visit_seq(&mut elements).map_err(|error| {
            let remaining = elements.0.size_hint().unwrap_or_default();
            let index = len.saturating_sub(remaining + 1);
            self.1.path_error(format_args!("[{index}]"), error)
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<V::Value, A::Error> {
        self.0.visit_map(Reader(map, self.1))
    }
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for Reader<'_, A> {
    type Error = A::Error;

    fn size_hint(&self) -> Option<usize> {
        self.0.size_hint()
    }

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, A::Error> {
        self.0.next_element_seed(Reader(seed, self.1))
    }
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for Reader<'_, A> {
    type Error = A::Error;

    fn size_hint(&self) -> Option<usize> {
        self.0.size_hint()
    }

    fn next_key_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, A::Error> {
        self.0.next_key_seed(Reader(seed, self.1))
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, A::Error> {
        self.0.next_value_seed(Reader(seed, self.1))
    }
}

type Fields = &'static [&'static str];

struct Record<'a, V> {
    name: &'static str,
    fields: Fields,
    variant: Option<&'static str>,
    visitor: V,
    context: &'a ReadContext,
}

impl<'de, V: Visitor<'de>> Visitor<'de> for Record<'_, V> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: expected a named record", self.name)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Err(E::custom(format_args!(
            "{}: expected a named record",
            self.name
        )))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<V::Value, A::Error> {
        self.visit_fields(map, false)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<V::Value, A::Error> {
        let name = self.name;
        if self.context.named_only {
            return Err(A::Error::custom(format_args!(
                "{name}: expected a named record"
            )));
        }
        let len = seq.size_hint().unwrap_or_default();
        let historical = if self.variant.is_some() {
            super::positional::variant_fields(name, self.variant)
        } else {
            super::positional::fields(name, len, self.context.epoch)
        }
        .ok_or_else(|| {
            A::Error::custom(format_args!(
                "unsupported {name} positional layout ({len} fields)"
            ))
        })?;
        let keys = historical.get(..len).ok_or_else(|| {
            A::Error::custom(format_args!(
                "{name}: unsupported positional field count {len}"
            ))
        })?;
        self.visit_fields(
            Positional {
                keys: keys.iter(),
                seq,
            },
            true,
        )
    }
}

impl<'a, V> Record<'a, V> {
    fn visit_fields<'de, A: MapAccess<'de>>(
        self,
        map: A,
        positional: bool,
    ) -> Result<V::Value, A::Error>
    where
        V: Visitor<'de>,
    {
        let viewer = if self.context.document {
            patinae_settings::Settings::viewer_fields(self.name)
        } else {
            &[]
        };
        let result = self.visitor.visit_map(RecordAccess {
            map,
            positional,
            viewer,
            name: self.name,
            fields: self.fields,
            context: self.context,
            pending: None,
            seen: 0,
            other: None,
            index: 0,
        });
        if let Err(error) = &result {
            if self.context.named_only && self.context.document && !is_io_error(error) {
                self.context.record_error(self.name, &error.to_string());
            }
        }
        result
    }
}

struct Positional<A> {
    keys: std::slice::Iter<'static, &'static str>,
    seq: A,
}

impl<'de, A: SeqAccess<'de>> MapAccess<'de> for Positional<A> {
    type Error = A::Error;

    fn next_key_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, A::Error> {
        self.keys
            .next()
            .map(|key| seed.deserialize(de::value::BorrowedStrDeserializer::new(key)))
            .transpose()
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, A::Error> {
        self.seq
            .next_element_seed(seed)?
            .ok_or_else(|| A::Error::custom("expected record value"))
    }
}

struct RecordAccess<'a, A> {
    map: A,
    positional: bool,
    name: &'static str,
    fields: Fields,
    viewer: Fields,
    context: &'a ReadContext,
    pending: Option<&'static str>,
    index: usize,
    seen: u64,
    other: Option<ahash::AHashSet<String>>,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for RecordAccess<'_, A> {
    type Error = A::Error;

    fn next_key_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, A::Error> {
        loop {
            let Some(key) = self.map.next_key_seed(Key {
                name: self.name,
                fields: self.fields,
                index: self.index,
                seen: &mut self.seen,
                other: &mut self.other,
                context: self.context,
                positional: self.positional,
            })?
            else {
                return Ok(None);
            };
            self.index += 1;
            if let Some(key) = key {
                if self.name == "SessionProxy" && key == "dynamic_settings" {
                    let settings = self
                        .map
                        .next_value_seed(super::dynamic::Owners(self.context))
                        .map_err(|error| self.context.path_error(key, error))?;
                    self.context.dynamic.set(settings);
                    continue;
                }
                if !self.viewer.contains(&key) {
                    self.pending = Some(key);
                    return seed
                        .deserialize(de::value::BorrowedStrDeserializer::new(key))
                        .map(Some);
                }
            }
            self.map.next_value::<IgnoredAny>()?;
        }
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, A::Error> {
        let key = self
            .pending
            .take()
            .ok_or_else(|| A::Error::custom("expected record key"))?;
        self.map
            .next_value_seed(Reader(seed, self.context))
            .map_err(|error| {
                if self.name == "DynamicSettingStore" {
                    self.context.failed_scope.set(Some(key));
                    error
                } else {
                    self.context.path_error(key, error)
                }
            })
    }
}

struct Key<'a> {
    context: &'a ReadContext,
    positional: bool,
    name: &'static str,
    fields: Fields,
    index: usize,
    seen: &'a mut u64,
    other: &'a mut Option<ahash::AHashSet<String>>,
}

impl<'de> DeserializeSeed<'de> for Key<'_> {
    type Value = Option<&'static str>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        let name = self.name;
        d.deserialize_identifier(self).map_err(|error| {
            if !is_io_error(&error) && error.to_string().starts_with("invalid type:") {
                D::Error::custom(format_args!("{name}: expected a string key"))
            } else {
                error
            }
        })
    }
}

impl<'de> Visitor<'de> for Key<'_> {
    type Value = Option<&'static str>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: expected a string key", self.name)
    }

    fn visit_str<E: de::Error>(self, key: &str) -> Result<Self::Value, E> {
        let index = if self.fields.get(self.index) == Some(&key) {
            Some(self.index)
        } else {
            self.fields.iter().position(|&field| field == key)
        };
        // Most records (including every atom and bond) need no allocation.
        let duplicate = if let Some(i) = index.filter(|&i| i < u64::BITS as usize) {
            let bit = 1 << i;
            let duplicate = *self.seen & bit != 0;
            *self.seen |= bit;
            duplicate
        } else {
            !self.other.get_or_insert_default().insert(key.to_owned())
        };
        if duplicate {
            return Err(E::custom(format_args!(
                "{}: duplicate field {key}",
                self.name
            )));
        }
        if index.is_none()
            && !self.positional
            && (self.context.named_only || !super::early::known_setting(self.name, key))
        {
            self.context.skipped.set(true);
        }
        Ok(index.map(|i| self.fields[i]))
    }
}

// The enum's own variant list decides compatibility, including numeric tags.
// A payload is consumed even for an unknown dynamic setting so that the next
// entry can still be decoded from a non-seekable reader.
struct Tagged<'a, V> {
    name: &'static str,
    variants: Fields,
    visitor: V,
    context: &'a ReadContext,
}

impl<'de, V: Visitor<'de>> Visitor<'de> for Tagged<'_, V> {
    type Value = Option<V::Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a variant tag or a single-entry enum map")
    }

    fn visit_str<E: de::Error>(self, tag: &str) -> Result<Self::Value, E> {
        let result = self
            .visitor
            .visit_enum(de::value::StrDeserializer::new(tag));
        if result.is_err() && !self.variants.contains(&tag) {
            self.context.unknown_variant.set(true);
        }
        result.map(Some)
    }

    fn visit_u64<E: de::Error>(self, tag: u64) -> Result<Self::Value, E> {
        if tag >= self.variants.len() as u64 {
            self.context.unknown_variant.set(true);
            return Err(E::invalid_value(de::Unexpected::Unsigned(tag), &self));
        }
        self.visitor
            .visit_enum(de::value::U32Deserializer::new(tag as u32))
            .map(Some)
    }

    fn visit_i64<E: de::Error>(self, tag: i64) -> Result<Self::Value, E> {
        let index = tag
            .try_into()
            .map_err(|_| E::invalid_value(de::Unexpected::Signed(tag), &self))?;
        self.visit_u64(index)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        if map.size_hint() != Some(1) {
            return Err(A::Error::custom("expected a single-entry enum map"));
        }
        let tag = map.next_key_seed(Variant(self.variants))?.flatten();
        let Some(tag) = tag else {
            map.next_value::<IgnoredAny>()?;
            // Restore the decoder's nesting depth before reporting the skip.
            return Ok(None);
        };
        self.visitor
            .visit_enum(Payload {
                map,
                name: self.name,
                tag,
                context: self.context,
            })
            .map(Some)
    }
}

struct Variant(Fields);

impl<'de> DeserializeSeed<'de> for Variant {
    type Value = Option<&'static str>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_identifier(self)
    }
}

impl<'de> Visitor<'de> for Variant {
    type Value = Option<&'static str>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a variant name or index")
    }

    fn visit_str<E: de::Error>(self, tag: &str) -> Result<Self::Value, E> {
        Ok(self.0.iter().copied().find(|&variant| variant == tag))
    }

    fn visit_u64<E: de::Error>(self, tag: u64) -> Result<Self::Value, E> {
        Ok(usize::try_from(tag)
            .ok()
            .and_then(|i| self.0.get(i))
            .copied())
    }

    fn visit_i64<E: de::Error>(self, tag: i64) -> Result<Self::Value, E> {
        let index = tag
            .try_into()
            .map_err(|_| E::invalid_value(de::Unexpected::Signed(tag), &self))?;
        self.visit_u64(index)
    }
}

struct Payload<'a, A> {
    map: A,
    name: &'static str,
    tag: &'static str,
    context: &'a ReadContext,
}

impl<'de, A: MapAccess<'de>> de::EnumAccess<'de> for Payload<'_, A> {
    type Error = A::Error;
    type Variant = Self;

    fn variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<(T::Value, Self), A::Error> {
        Ok((
            seed.deserialize(de::value::BorrowedStrDeserializer::new(self.tag))?,
            self,
        ))
    }
}

impl<'de, A: MapAccess<'de>> de::VariantAccess<'de> for Payload<'_, A> {
    type Error = A::Error;

    fn unit_variant(mut self) -> Result<(), A::Error> {
        self.map.next_value()
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        mut self,
        seed: T,
    ) -> Result<T::Value, A::Error> {
        self.map.next_value_seed(Reader(seed, self.context))
    }

    fn tuple_variant<V: Visitor<'de>>(
        mut self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, A::Error> {
        self.map.next_value_seed(Any(Reader(visitor, self.context)))
    }

    fn struct_variant<V: Visitor<'de>>(
        mut self,
        fields: Fields,
        visitor: V,
    ) -> Result<V::Value, A::Error> {
        self.map.next_value_seed(Any(Record {
            name: self.name,
            fields,
            variant: Some(self.tag),
            visitor,
            context: self.context,
        }))
    }
}

struct Any<V>(V);

impl<'de, V: Visitor<'de>> DeserializeSeed<'de> for Any<V> {
    type Value = V::Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self.0)
    }
}

// Look only as far as the version, without assuming any particular key order.
// A positional root may be a legacy raw Session or an old envelope.
pub(super) fn version(input: impl std::io::Read) -> Result<Option<u64>, super::PrsError> {
    use rmp_serde::decode::Error;
    struct Probe<'a>(&'a mut Option<u64>);

    impl<'de> Visitor<'de> for Probe<'_> {
        type Value = ();

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a PRS document or a raw session")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if key == "prs_format_version" {
                    *self.0 = Some(map.next_value()?);
                    break;
                }
                map.next_value::<IgnoredAny>()?;
            }
            Ok(())
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            if seq.size_hint() == Some(4) {
                *self.0 = seq.next_element()?;
            }
            Ok(())
        }
    }

    let mut version = None;
    match rmp_serde::Deserializer::new(input).deserialize_any(Probe(&mut version)) {
        // rmp-serde reports the deliberately unread tail of the container.
        Ok(()) | Err(Error::LengthMismatch(_)) => Ok(version),
        Err(Error::TypeMismatch(_)) => {
            Err(super::invalid("PRS document has no integer format version"))
        }
        Err(Error::Syntax(_)) => Err(super::invalid(
            "MessagePack root is neither a document nor a Session",
        )),
        Err(error) => Err(super::invalid_decode(error)),
    }
}
