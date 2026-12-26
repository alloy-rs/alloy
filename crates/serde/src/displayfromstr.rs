//! Serde functions for (de)serializing using FromStr and Display
//!
//! Useful for example in encoding SSZ `uintN` primitives using the "canonical JSON mapping"
//! described in the consensus-specs here: <https://github.com/ethereum/consensus-specs/blob/dev/ssz/simple-serialize.md#json-mapping>
//!
//! # Example
//! ```
//! use alloy_serde;
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
//! pub struct Container {
//!     #[serde(with = "alloy_serde::displayfromstr")]
//!     value: u64,
//! }
//!
//! let val = Container { value: 18112749083033600 };
//! let s = serde_json::to_string(&val).unwrap();
//! assert_eq!(s, "{\"value\":\"18112749083033600\"}");
//!
//! let deserialized: Container = serde_json::from_str(&s).unwrap();
//! assert_eq!(val, deserialized);
//! ```

use core::{fmt, marker::PhantomData, str::FromStr};
use serde::{de, Deserializer, Serializer};

/// Serialize a type `T` that implements [fmt::Display] as a quoted string.
pub fn serialize<T, S>(value: &T, serializer: S) -> Result<S::Ok, S::Error>
where
    T: fmt::Display,
    S: Serializer,
{
    serializer.collect_str(value)
}

/// Deserialize a quoted string to a type `T` using [FromStr].
pub fn deserialize<'de, T, D>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr,
    T::Err: fmt::Display,
{
    struct FromStrVisitor<T>(PhantomData<T>);

    impl<T: FromStr<Err: fmt::Display>> de::Visitor<'_> for FromStrVisitor<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a string")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<T, E> {
            value.parse().map_err(E::custom)
        }

        fn visit_bytes<E: de::Error>(self, value: &[u8]) -> Result<T, E> {
            let s = core::str::from_utf8(value)
                .map_err(|_| E::invalid_value(de::Unexpected::Bytes(value), &self))?;
            self.visit_str(s)
        }
    }

    deserializer.deserialize_str(FromStrVisitor(PhantomData))
}

#[cfg(test)]
mod tests {
    use super::deserialize;
    use serde::de::value::{BytesDeserializer, Error};

    #[test]
    fn quoted_numbers() {
        let parse =
            |json: &str| deserialize::<u64, _>(&mut serde_json::Deserializer::from_str(json));
        assert_eq!(parse(r#""18446744073709551615""#).unwrap(), u64::MAX);
        assert_eq!(parse(r#""4\u0032""#).unwrap(), 42);
        assert!(parse("42").is_err());
        assert!(parse(r#""-1""#).is_err());
    }

    #[test]
    fn utf8_bytes() {
        let parse = |bytes: &[u8]| deserialize::<u64, _>(BytesDeserializer::<Error>::new(bytes));
        assert_eq!(parse(b"42").unwrap(), 42);
        assert!(parse(b"\xff").is_err());
    }
}
