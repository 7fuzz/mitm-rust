//! Reads saved unit variants of enums that may since have lost some, so one removed name doesn't fail the whole value.
use std::fmt;
use serde::de::value::{Error, StrDeserializer};
use serde::de::{Deserialize, Deserializer, IntoDeserializer, Visitor};

pub fn or_none<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    let name = deserializer.deserialize_identifier(VariantName)?;
    let name: StrDeserializer<'_, Error> = name.as_str().into_deserializer();
    Ok(T::deserialize(name).ok())
}

pub fn or_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(deserializer: D) -> Result<T, D::Error> {
    or_none(deserializer).map(Option::unwrap_or_default)
}

struct VariantName;

impl Visitor<'_> for VariantName {
    type Value = String;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a variant name")
    }

    fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<String, E> {
        Ok(name.to_string())
    }
}
