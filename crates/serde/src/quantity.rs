//! Serde functions for encoding primitive numbers using the Ethereum JSON-RPC "quantity" format.
//!
//! Serializers emit a "hex encoded unsigned integer", with the special case of zero being `0x0`.
//! Deserializers also accept decimal strings for compatibility with existing RPC payloads.
//!
//! A regex for this format is: `^0x([1-9a-f]+[0-9a-f]*|0)$`.
//!
//! The helpers support [`bool`], `u8` through `u128`, and their [`core::num::NonZeroU8`] through
//! [`core::num::NonZeroU128`] counterparts. Booleans are encoded as the quantities `0x0` and
//! `0x1`.
//!
//! This is only valid for human-readable [`serde`] implementations.
//! For non-human-readable implementations, the format is unspecified.
//! Currently, it uses a fixed-width big-endian byte-array.

use private::ConvertRuint;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Serializes a primitive number as a "quantity" hex string.
pub fn serialize<T, S>(value: &T, serializer: S) -> Result<S::Ok, S::Error>
where
    T: ConvertRuint,
    S: Serializer,
{
    value.into_ruint().serialize(serializer)
}

/// Deserializes a primitive number from a "quantity" hex string.
pub fn deserialize<'de, T, D>(deserializer: D) -> Result<T, D::Error>
where
    T: ConvertRuint,
    D: Deserializer<'de>,
{
    T::Ruint::deserialize(deserializer)
        .and_then(|ruint| T::try_from_ruint(ruint).map_err(serde::de::Error::custom))
}

/// Serde functions for encoding optional primitive numbers using the Ethereum "quantity" format.
///
/// See [`quantity`](self) for more information.
pub mod opt {
    use super::private::ConvertRuint;
    use serde::{Deserialize, Deserializer, Serializer};

    /// Serializes an optional primitive number as a "quantity" hex string.
    pub fn serialize<T, S>(value: &Option<T>, serializer: S) -> Result<S::Ok, S::Error>
    where
        T: ConvertRuint,
        S: Serializer,
    {
        match value {
            Some(value) => serializer.serialize_some(&value.into_ruint()),
            None => serializer.serialize_none(),
        }
    }

    /// Deserializes an optional primitive number from a "quantity" hex string.
    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
    where
        T: ConvertRuint,
        D: Deserializer<'de>,
    {
        Option::<T::Ruint>::deserialize(deserializer)?
            .map(T::try_from_ruint)
            .transpose()
            .map_err(serde::de::Error::custom)
    }
}

/// Serde functions for encoding a list of primitive numbers using the Ethereum "quantity" format.
///
/// See [`quantity`](self) for more information.
pub mod vec {
    use super::private::ConvertRuint;
    use alloc::vec::Vec;
    use core::{fmt, marker::PhantomData};
    use serde::{
        de::{Error as _, SeqAccess, Visitor},
        ser::SerializeSeq,
        Deserializer, Serializer,
    };

    /// Serializes each primitive number in a vector as a "quantity" hex string.
    pub fn serialize<T, S>(value: &[T], serializer: S) -> Result<S::Ok, S::Error>
    where
        T: ConvertRuint,
        S: Serializer,
    {
        let mut seq = serializer.serialize_seq(Some(value.len()))?;
        for val in value {
            seq.serialize_element(&val.into_ruint())?;
        }
        seq.end()
    }

    /// Deserializes a vector of primitive numbers from "quantity" hex strings.
    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<Vec<T>, D::Error>
    where
        T: ConvertRuint,
        D: Deserializer<'de>,
    {
        struct VecVisitor<T> {
            marker: PhantomData<T>,
        }

        impl<'de, T> Visitor<'de> for VecVisitor<T>
        where
            T: ConvertRuint,
        {
            type Value = Vec<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a sequence")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                // Grow while reading instead of preallocating from `size_hint`, which may not
                // match the actual number of elements.
                let mut values = Vec::<T>::new();

                while let Some(value) = seq.next_element::<T::Ruint>()? {
                    values.push(T::try_from_ruint(value).map_err(A::Error::custom)?);
                }
                Ok(values)
            }
        }

        let visitor = VecVisitor { marker: PhantomData };
        deserializer.deserialize_seq(visitor)
    }
}

/// serde functions for handling `Vec<Vec<u128>>` via [U128](alloy_primitives::U128)
pub mod u128_vec_vec_opt {
    use alloy_primitives::U128;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[cfg(not(feature = "std"))]
    use alloc::vec::Vec;

    /// Deserializes an `u128` accepting a hex quantity string with optional 0x prefix or
    /// a number
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Vec<Vec<u128>>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Option::<Vec<Vec<U128>>>::deserialize(deserializer)?.map(|vec| {
            vec.into_iter().map(|v| v.into_iter().map(|val| val.to()).collect()).collect()
        }))
    }

    /// Serializes u128 as hex string
    pub fn serialize<S: Serializer>(
        value: &Option<Vec<Vec<u128>>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(rows) => s.serialize_some(&QuantityRows(rows)),
            None => s.serialize_none(),
        }
    }

    struct QuantityRows<'a>(&'a [Vec<u128>]);

    impl Serialize for QuantityRows<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.collect_seq(self.0.iter().map(|row| QuantityRow(row)))
        }
    }

    struct QuantityRow<'a>(&'a [u128]);

    impl Serialize for QuantityRow<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            super::vec::serialize(self.0, serializer)
        }
    }
}

/// Serde functions for encoding a `HashMap` of primitive numbers using the Ethereum "quantity"
/// format.
///
/// See [`quantity`](self) for more information.
pub mod hashmap {
    use super::private::ConvertRuint;
    use alloy_primitives::map::HashMap;
    use core::{fmt, hash::BuildHasher, marker::PhantomData};
    use serde::{
        de::{Error as _, MapAccess},
        ser::SerializeMap,
        Deserialize, Deserializer, Serialize, Serializer,
    };

    /// Serializes each primitive-number key in a `HashMap` as a "quantity" hex string.
    pub fn serialize<K, V, S, H>(map: &HashMap<K, V, H>, serializer: S) -> Result<S::Ok, S::Error>
    where
        K: ConvertRuint,
        V: Serialize,
        S: Serializer,
        H: BuildHasher,
    {
        let mut map_ser = serializer.serialize_map(Some(map.len()))?;
        for (key, value) in map {
            map_ser.serialize_entry(&key.into_ruint(), value)?;
        }
        map_ser.end()
    }

    /// Deserializes a `HashMap` whose primitive-number keys are "quantity" hex strings.
    pub fn deserialize<'de, K, V, D, H>(deserializer: D) -> Result<HashMap<K, V, H>, D::Error>
    where
        K: ConvertRuint + Eq + core::hash::Hash,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
        H: BuildHasher + Default,
    {
        struct HashMapVisitor<K, V, H> {
            marker: PhantomData<(K, V, H)>,
        }

        impl<'de, K, V, H> serde::de::Visitor<'de> for HashMapVisitor<K, V, H>
        where
            K: ConvertRuint + Eq + core::hash::Hash,
            V: Deserialize<'de>,
            H: BuildHasher + Default,
        {
            type Value = HashMap<K, V, H>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a map with quantity hex-encoded keys")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                // See `vec::deserialize`.
                let mut values = HashMap::with_hasher(H::default());

                while let Some((key, value)) = map.next_entry::<K::Ruint, V>()? {
                    values.insert(K::try_from_ruint(key).map_err(A::Error::custom)?, value);
                }
                Ok(values)
            }
        }

        let visitor = HashMapVisitor { marker: PhantomData };
        deserializer.deserialize_map(visitor)
    }
}

/// Serde functions for encoding a `BTreeMap` of primitive numbers using the Ethereum "quantity"
/// format.
pub mod btreemap {
    use super::private::ConvertRuint;
    use alloc::collections::BTreeMap;
    use core::{fmt, marker::PhantomData};
    use serde::{
        de::{Error as _, MapAccess},
        ser::SerializeMap,
        Deserialize, Deserializer, Serialize, Serializer,
    };

    /// Serializes a `BTreeMap` of primitive numbers as a "quantity" hex string.
    pub fn serialize<K, V, S>(value: &BTreeMap<K, V>, serializer: S) -> Result<S::Ok, S::Error>
    where
        K: ConvertRuint + Ord,
        V: Serialize,
        S: Serializer,
    {
        let mut map = serializer.serialize_map(Some(value.len()))?;
        for (key, val) in value {
            map.serialize_entry(&key.into_ruint(), val)?;
        }
        map.end()
    }

    /// Deserializes a `BTreeMap` of primitive numbers from a "quantity" hex string.
    pub fn deserialize<'de, K, V, D>(deserializer: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: ConvertRuint + Ord,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        struct BTreeMapVisitor<K, V> {
            key_marker: PhantomData<K>,
            value_marker: PhantomData<V>,
        }

        impl<'de, K, V> serde::de::Visitor<'de> for BTreeMapVisitor<K, V>
        where
            K: ConvertRuint + Ord,
            V: Deserialize<'de>,
        {
            type Value = BTreeMap<K, V>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a map with quantity hex-encoded keys")
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut values = BTreeMap::new();

                while let Some((key, value)) = map.next_entry::<K::Ruint, V>()? {
                    values.insert(K::try_from_ruint(key).map_err(M::Error::custom)?, value);
                }
                Ok(values)
            }
        }

        let visitor = BTreeMapVisitor { key_marker: PhantomData, value_marker: PhantomData };
        deserializer.deserialize_map(visitor)
    }
}

/// Private implementation details of the [`quantity`](self) module.
#[expect(unnameable_types)]
mod private {
    use core::num::{NonZeroU128, NonZeroU16, NonZeroU32, NonZeroU64, NonZeroU8};

    #[doc(hidden)]
    pub trait ConvertRuint: Copy + Sized {
        type Ruint: Copy + serde::Serialize + serde::de::DeserializeOwned;

        fn into_ruint(self) -> Self::Ruint;

        fn try_from_ruint(ruint: Self::Ruint) -> Result<Self, &'static str>;
    }

    macro_rules! impl_from_ruint {
        ($($primitive:ty = $ruint:ty),* $(,)?) => {
            $(
                impl ConvertRuint for $primitive {
                    type Ruint = $ruint;

                    #[inline]
                    fn into_ruint(self) -> Self::Ruint {
                        self.try_into().ok().unwrap()
                    }

                    #[inline]
                    fn try_from_ruint(ruint: Self::Ruint) -> Result<Self, &'static str> {
                        ruint.try_into().map_err(|_| "value does not fit target type")
                    }
                }
            )*
        };
    }

    macro_rules! impl_nonzero_from_ruint {
        ($($primitive:ty = $ruint:ty => $inner:ty),* $(,)?) => {
            $(
                impl ConvertRuint for $primitive {
                    type Ruint = $ruint;

                    #[inline]
                    fn into_ruint(self) -> Self::Ruint {
                        self.get().try_into().ok().unwrap()
                    }

                    #[inline]
                    fn try_from_ruint(ruint: Self::Ruint) -> Result<Self, &'static str> {
                        Self::new(ruint.to::<$inner>()).ok_or("expected non-zero quantity")
                    }
                }
            )*
        };
    }

    impl_from_ruint! {
        bool = alloy_primitives::ruint::aliases::U1,
        u8   = alloy_primitives::U8,
        u16  = alloy_primitives::U16,
        u32  = alloy_primitives::U32,
        u64  = alloy_primitives::U64,
        u128 = alloy_primitives::U128,
    }

    impl_nonzero_from_ruint! {
        NonZeroU8 = alloy_primitives::U8 => u8,
        NonZeroU16 = alloy_primitives::U16 => u16,
        NonZeroU32 = alloy_primitives::U32 => u32,
        NonZeroU64 = alloy_primitives::U64 => u64,
        NonZeroU128 = alloy_primitives::U128 => u128,
    }
}

#[cfg(test)]
mod tests {
    use alloc::{collections::BTreeMap, string::ToString, vec, vec::Vec};
    use alloy_primitives::map::HashMap;
    use core::num::{NonZeroU128, NonZeroU16, NonZeroU32, NonZeroU64, NonZeroU8};
    use serde::{Deserialize, Serialize};

    macro_rules! nonzero_quantity_roundtrip_test {
        ($name:ident, $ty:ty, $value:expr, $json:literal) => {
            #[test]
            fn $name() {
                #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
                struct Value {
                    #[serde(with = "super")]
                    inner: $ty,
                }

                let val = Value { inner: <$ty>::new($value).unwrap() };
                let s = serde_json::to_string(&val).unwrap();
                assert_eq!(s, $json);

                let deserialized: Value = serde_json::from_str(&s).unwrap();
                assert_eq!(val, deserialized);
            }
        };
    }

    nonzero_quantity_roundtrip_test!(
        test_nonzero_u8_via_ruint,
        NonZeroU8,
        7u8,
        "{\"inner\":\"0x7\"}"
    );
    nonzero_quantity_roundtrip_test!(
        test_nonzero_u16_via_ruint,
        NonZeroU16,
        1000u16,
        "{\"inner\":\"0x3e8\"}"
    );
    nonzero_quantity_roundtrip_test!(
        test_nonzero_u32_via_ruint,
        NonZeroU32,
        1000u32,
        "{\"inner\":\"0x3e8\"}"
    );
    nonzero_quantity_roundtrip_test!(
        test_nonzero_u64_via_ruint,
        NonZeroU64,
        1000u64,
        "{\"inner\":\"0x3e8\"}"
    );
    nonzero_quantity_roundtrip_test!(
        test_nonzero_u128_via_ruint,
        NonZeroU128,
        1000u128,
        "{\"inner\":\"0x3e8\"}"
    );

    #[test]
    fn test_hex_u64() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Value {
            #[serde(with = "super")]
            inner: u64,
        }

        let val = Value { inner: 1000 };
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"inner\":\"0x3e8\"}");

        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);
    }

    #[test]
    fn test_u128_via_ruint() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Value {
            #[serde(with = "super")]
            inner: u128,
        }

        let val = Value { inner: 1000 };
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"inner\":\"0x3e8\"}");

        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);

        let s = "{\"inner\":\"1000\"}".to_string();
        let deserialized: Value = serde_json::from_str(&s).unwrap();

        assert_eq!(val, deserialized);
    }

    #[test]
    fn test_u128_opt_via_ruint() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Value {
            #[serde(with = "super::opt")]
            inner: Option<u128>,
        }

        let val = Value { inner: Some(1000) };
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"inner\":\"0x3e8\"}");

        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);

        let s = "{\"inner\":\"1000\"}".to_string();
        let deserialized: Value = serde_json::from_str(&s).unwrap();

        assert_eq!(val, deserialized);

        let val = Value { inner: None };
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"inner\":null}");

        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);
    }

    #[test]
    fn test_nonzero_u64_opt_via_ruint() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Value {
            #[serde(with = "super::opt")]
            inner: Option<NonZeroU64>,
        }

        let val = Value { inner: Some(NonZeroU64::new(1000).unwrap()) };
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"inner\":\"0x3e8\"}");

        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);

        let s = "{\"inner\":\"1000\"}".to_string();
        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);

        let val = Value { inner: None };
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"inner\":null}");

        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);
    }

    #[test]
    fn test_nonzero_u64_zero_is_rejected() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Value {
            #[serde(with = "super")]
            inner: NonZeroU64,
        }

        let err = serde_json::from_str::<Value>("{\"inner\":\"0x0\"}").unwrap_err();
        assert_eq!(err.to_string(), "expected non-zero quantity at line 1 column 15");
    }

    #[test]
    fn test_nonzero_u64_opt_zero_is_rejected() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Value {
            #[serde(with = "super::opt")]
            inner: Option<NonZeroU64>,
        }

        let err = serde_json::from_str::<Value>("{\"inner\":\"0x0\"}").unwrap_err();
        assert_eq!(err.to_string(), "expected non-zero quantity at line 1 column 15");
    }

    #[test]
    fn test_u128_vec_via_ruint() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Value {
            #[serde(with = "super::vec")]
            inner: Vec<u128>,
        }

        let val = Value { inner: vec![1000, 2000] };
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"inner\":[\"0x3e8\",\"0x7d0\"]}");

        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);
    }

    #[test]
    fn test_u128_vec_vec_opt_via_ruint() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Value {
            #[serde(with = "super::u128_vec_vec_opt")]
            inner: Option<Vec<Vec<u128>>>,
        }

        let val = Value { inner: Some(vec![vec![1000, 2000], vec![3000, 4000]]) };
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"inner\":[[\"0x3e8\",\"0x7d0\"],[\"0xbb8\",\"0xfa0\"]]}");

        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);

        for (inner, expected) in [
            (vec![], r#"{"inner":[]}"#),
            (
                vec![vec![], vec![0, u128::MAX]],
                r#"{"inner":[[],["0x0","0xffffffffffffffffffffffffffffffff"]]}"#,
            ),
        ] {
            let val = Value { inner: Some(inner) };
            let serialized = serde_json::to_string(&val).unwrap();
            assert_eq!(serialized, expected);
            assert_eq!(serde_json::from_str::<Value>(&serialized).unwrap(), val);
        }

        let val = Value { inner: None };
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"inner\":null}");

        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);
    }

    #[test]
    fn test_u128_hashmap_via_ruint() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Value {
            #[serde(with = "super::hashmap")]
            inner: HashMap<u128, u128>,
        }

        let mut inner_map = HashMap::default();
        inner_map.insert(1000, 2000);
        inner_map.insert(3000, 4000);

        let val = Value { inner: inner_map.clone() };
        let s = serde_json::to_string(&val).unwrap();

        // Deserialize and verify that the original `val` and deserialized version match
        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val.inner, deserialized.inner);
    }

    #[test]
    fn test_size_hint_is_not_preallocated() {
        use serde::de::value::{Error, MapDeserializer, SeqDeserializer};

        // Reports a `usize::MAX` size hint but yields no items.
        struct Lying<T>(core::marker::PhantomData<T>);
        impl<T> Iterator for Lying<T> {
            type Item = T;
            fn next(&mut self) -> Option<T> {
                None
            }
            fn size_hint(&self) -> (usize, Option<usize>) {
                (usize::MAX, Some(usize::MAX))
            }
        }

        let seq = SeqDeserializer::<_, Error>::new(Lying::<u64>(Default::default()));
        let values: Vec<u64> = super::vec::deserialize(seq).unwrap();
        assert!(values.is_empty());

        let map = MapDeserializer::<_, Error>::new(Lying::<(u64, u64)>(Default::default()));
        let values: HashMap<u64, u64> = super::hashmap::deserialize(map).unwrap();
        assert!(values.is_empty());
    }

    #[test]
    fn test_u128_btreemap_via_ruint() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Value {
            #[serde(with = "super::btreemap")]
            inner: BTreeMap<u128, u128>,
        }

        let mut inner_map = BTreeMap::new();
        inner_map.insert(1000, 2000);
        inner_map.insert(3000, 4000);

        let val = Value { inner: inner_map };
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"inner\":{\"0x3e8\":2000,\"0xbb8\":4000}}");

        let deserialized: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(val, deserialized);
    }
}
