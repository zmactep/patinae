//! Decode extension values independently, retaining the type's own enum tags.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use patinae_settings::{DynamicSettingStore, DynamicSettingValues, SettingValue};
use serde::de::{DeserializeSeed, Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use super::de::{ReadContext, Reader};

type Entries = Fields<Entry, true>;

pub(super) struct Owners<'a>(pub(super) &'a ReadContext);

impl<'de> DeserializeSeed<'de> for Owners<'_> {
    type Value = Vec<(String, Store)>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Owners<'_> {
    type Value = Vec<(String, Store)>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map of dynamic setting owners")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut owners = Vec::new();
        while let Some(owner) = map.next_key::<String>()? {
            let store = map
                .next_value_seed(Reader(PhantomData::<Store>, self.0))
                .map_err(|error| {
                    // Only errors inside a scope are setting diagnostics. Record
                    // errors (e.g. repeated global) keep their normal Serde path.
                    if let Some(scope) = self.0.failed_scope.take() {
                        self.0.invalid.set(Some(super::invalid(format!(
                            "dynamic_settings.{owner}.{scope}.{error}"
                        ))));
                    }
                    error
                })?;
            owners.push((owner, store));
        }
        Ok(owners)
    }
}

#[derive(Default, Deserialize)]
#[serde(rename = "DynamicSettingStore")]
pub(super) struct Store {
    #[serde(default)]
    global: Entries,
    #[serde(default)]
    per_object: Fields<Entries>,
}

// Preserve paths on errors and filter unknown variants before a duplicate
// key can overwrite a known value. A malformed known value must abort the
// stream immediately: its payload may be only partially consumed.
#[derive(Default)]
struct Fields<T, const LEAF: bool = false>(Vec<(String, T)>);

impl<'de, T: Deserialize<'de>, const LEAF: bool> Deserialize<'de> for Fields<T, LEAF> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Names<T, const LEAF: bool>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>, const LEAF: bool> Visitor<'de> for Names<T, LEAF> {
            type Value = Fields<T, LEAF>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of dynamic settings")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(name) = map.next_key::<String>()? {
                    let value = map.next_value().map_err(|error| {
                        if LEAF {
                            A::Error::custom(format_args!("{name:?}: {error}"))
                        } else {
                            A::Error::custom(format_args!("{name}.{error}"))
                        }
                    })?;
                    entries.push((name, value));
                }
                Ok(Fields(entries))
            }
        }

        d.deserialize_map(Names::<T, LEAF>(PhantomData))
    }
}

#[derive(Default)]
struct Entry(Option<SettingValue>);

impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let probe = ReadContext::default();
        match SettingValue::deserialize(Reader(d, &probe)) {
            Ok(value) => Ok(Self(Some(value))),
            Err(_) if probe.unknown_variant.get() => Ok(Self(None)),
            Err(error) => Err(error),
        }
    }
}

impl Entries {
    fn known(self, context: &ReadContext) -> impl Iterator<Item = (String, SettingValue)> + '_ {
        self.0.into_iter().filter_map(|(name, Entry(value))| {
            if value.is_none() {
                context.skipped.set(true);
            }
            value.map(|value| (name, value))
        })
    }
}

/// Moves the values gathered while reading out of `context`, dropping unknown variants.
pub(super) fn take_dynamic_settings(context: &ReadContext) -> DynamicSettingValues {
    let mut owners = BTreeMap::new();
    for (owner, store) in context.dynamic.take() {
        let mut values = DynamicSettingStore::default();
        for (name, value) in store.global.known(context) {
            values.set(&name, value);
        }
        // A repeated object replaces its entire map, even if it is empty.
        let mut objects = BTreeMap::new();
        for (object, entries) in store.per_object.0 {
            objects.insert(object, entries.known(context).collect::<Vec<_>>());
        }
        for (object, entries) in objects {
            for (name, value) in entries {
                values.set_object(&object, &name, value);
            }
        }
        owners.insert(owner, values);
    }
    owners.into()
}
