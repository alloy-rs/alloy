//! Ethereum types for pub-sub

use crate::{Filter, Header, Log, Transaction, TransactionReceipt};
use alloc::{boxed::Box, vec::Vec};
use alloy_primitives::B256;
use alloy_serde::WithOtherFields;

/// Subscription result.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(untagged))]
pub enum SubscriptionResult<T = Transaction, R = TransactionReceipt> {
    /// New block header.
    Header(Box<WithOtherFields<Header>>),
    /// Log
    Log(Box<Log>),
    /// Transaction hash
    TransactionHash(B256),
    /// Full Transaction
    FullTransaction(Box<T>),
    /// SyncStatus
    SyncState(PubSubSyncStatus),
    /// Transaction Receipts
    TransactionReceipts(Vec<R>),
}

/// Response type for a SyncStatus subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(untagged))]
pub enum PubSubSyncStatus {
    /// If not currently syncing, this should always be `false`.
    Simple(bool),
    /// Syncing metadata.
    Detailed(SyncStatusMetadata),
}

/// Sync status metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct SyncStatusMetadata {
    /// Whether the node is currently syncing.
    pub syncing: bool,
    /// The starting block.
    #[cfg_attr(feature = "serde", serde(with = "alloy_serde::quantity"))]
    pub starting_block: u64,
    /// The current block.
    #[cfg_attr(feature = "serde", serde(with = "alloy_serde::quantity"))]
    pub current_block: u64,
    /// The highest block.
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "alloy_serde::quantity::opt"
        )
    )]
    pub highest_block: Option<u64>,
}

#[cfg(feature = "serde")]
impl<T, R> serde::Serialize for SubscriptionResult<T, R>
where
    T: serde::Serialize,
    R: serde::Serialize,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match *self {
            Self::Header(ref header) => header.serialize(serializer),
            Self::Log(ref log) => log.serialize(serializer),
            Self::TransactionHash(ref hash) => hash.serialize(serializer),
            Self::FullTransaction(ref tx) => tx.serialize(serializer),
            Self::SyncState(ref sync) => sync.serialize(serializer),
            Self::TransactionReceipts(ref receipts) => receipts.serialize(serializer),
        }
    }
}

/// Subscription kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub enum SubscriptionKind {
    /// New block headers subscription.
    ///
    /// Fires a notification each time a new header is appended to the chain, including chain
    /// reorganizations. In case of a chain reorganization the subscription will emit all new
    /// headers for the new chain. Therefore the subscription can emit multiple headers on the same
    /// height.
    NewHeads,
    /// Logs subscription.
    ///
    /// Returns logs that are included in new imported blocks and match the given filter criteria.
    /// In case of a chain reorganization previous sent logs that are on the old chain will be
    /// resent with the removed property set to true. Logs from transactions that ended up in the
    /// new chain are emitted. Therefore, a subscription can emit logs for the same transaction
    /// multiple times.
    Logs,
    /// New Pending Transactions subscription.
    ///
    /// Returns the hash or full tx for all transactions that are added to the pending state and
    /// are signed with a key that is available in the node. When a transaction that was
    /// previously part of the canonical chain isn't part of the new canonical chain after a
    /// reorganization its again emitted.
    NewPendingTransactions,
    /// Node syncing status subscription.
    ///
    /// Indicates when the node starts or stops synchronizing. The result can either be a boolean
    /// indicating that the synchronization has started (true), finished (false) or an object with
    /// various progress indicators.
    Syncing,
    /// New transaction receipts subscription.
    ///
    /// Returns transaction receipts that are included in new imported blocks and match the given
    /// filter criteria. In case of a chain reorganization the subscription will emit transaction
    /// receipts for the new chain if they match the filter criteria. Therefore, the subscription
    /// can emit same transaction receipts multiple times.
    TransactionReceipts,
}

/// Parameters for transaction receipts subscription.
///
/// # Example
///
/// Subscribe to specific transaction receipts:
///
/// ```json
/// {
///   "transactionHashes": [
///     "0x5c504ed432cb51138bcf09aa5e8a410dd4a1e204ef84bfed1be16dfba1b22060"
///   ]
/// }
/// ```
///
/// Subscribe to all transaction receipts (no filter):
///
/// ```json
/// {
///   "transactionHashes": null
/// }
/// ```
///
/// ```json
/// {
///   "transactionHashes": []
/// }
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct TransactionReceiptsParams {
    /// Optional list of transaction hashes to filter by.
    ///
    /// If not provided or empty, all transaction receipts will be returned.
    #[cfg_attr(feature = "serde", serde(default))]
    pub transaction_hashes: Option<Vec<B256>>,
}

impl core::fmt::Display for SubscriptionKind {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NewHeads => write!(f, "newHeads"),
            Self::Logs => write!(f, "logs"),
            Self::NewPendingTransactions => write!(f, "newPendingTransactions"),
            Self::Syncing => write!(f, "syncing"),
            Self::TransactionReceipts => write!(f, "transactionReceipts"),
        }
    }
}

impl core::str::FromStr for SubscriptionKind {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "newHeads" => Ok(Self::NewHeads),
            "logs" => Ok(Self::Logs),
            "newPendingTransactions" => Ok(Self::NewPendingTransactions),
            "syncing" => Ok(Self::Syncing),
            "transactionReceipts" => Ok(Self::TransactionReceipts),
            _ => Err("invalid subscription kind"),
        }
    }
}

/// Any additional parameters for a subscription.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Params {
    /// No parameters passed.
    #[default]
    None,
    /// Log parameters.
    Logs(Box<Filter>),
    /// Boolean parameter for new pending transactions.
    Bool(bool),
    /// Transaction receipts parameters.
    TransactionReceipts(TransactionReceiptsParams),
}

impl Params {
    /// Returns true if it's a bool parameter.
    #[inline]
    pub const fn is_bool(&self) -> bool {
        matches!(self, Self::Bool(_))
    }

    /// Returns true if it's a log parameter.
    #[inline]
    pub const fn is_logs(&self) -> bool {
        matches!(self, Self::Logs(_))
    }

    /// Creates a new [`Params`] from a [`serde_json::Value`].
    #[cfg(feature = "serde")]
    pub fn from_json_value(v: serde_json::Value) -> Result<Self, serde_json::Error> {
        <Self as serde::Deserialize>::deserialize(v)
    }
}

impl From<Filter> for Params {
    fn from(filter: Filter) -> Self {
        Self::Logs(Box::new(filter))
    }
}

impl From<bool> for Params {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<TransactionReceiptsParams> for Params {
    fn from(params: TransactionReceiptsParams) -> Self {
        Self::TransactionReceipts(params)
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Params {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::None => (&[] as &[serde_json::Value]).serialize(serializer),
            Self::Logs(logs) => logs.serialize(serializer),
            Self::Bool(full) => full.serialize(serializer),
            Self::TransactionReceipts(params) => params.serialize(serializer),
        }
    }
}

/// Decoding of [`Params`].
#[cfg(feature = "serde")]
mod de {
    use super::*;
    use crate::filter::{read_field, FilterFields};
    use alloc::string::String;
    use serde::de::{DeserializeSeed, Error, MapAccess, SeqAccess, Unexpected, Visitor};

    /// Decodes [`Params`] in one pass over the input.
    pub(super) struct ParamsVisitor;

    impl<'de> Visitor<'de> for ParamsVisitor {
        type Value = Params;

        fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("a filter object, transaction receipts params, a bool or null")
        }

        fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
            Ok(Params::None)
        }

        fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
            Ok(Params::None)
        }

        fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_bool<E: Error>(self, value: bool) -> Result<Self::Value, E> {
            Ok(Params::Bool(value))
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            // `Params::None` serializes as `[]`. Reject an element where it starts, before any of
            // it is read.
            seq.next_element_seed(NoElement)?;
            Ok(Params::None)
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            // The object is transaction receipts params if it has `transactionHashes`, and a
            // filter otherwise. The fields of both are read in one pass, because the key that
            // decides it can come last.
            let mut filter = FilterFields::default();
            let mut transaction_hashes = None;
            let mut unknown = None;
            while let Some(key) = map.next_key::<String>()? {
                if key == "transactionHashes" {
                    read_field(&mut transaction_hashes, "transactionHashes", &mut map)?;
                } else if !filter.read_value(&key, &mut map)? {
                    map.next_value::<SkippedValue>()?;
                    unknown.get_or_insert(key);
                }
            }

            if let Some(transaction_hashes) = transaction_hashes {
                return Ok(TransactionReceiptsParams { transaction_hashes }.into());
            }
            if let Some(key) = unknown {
                return Err(FilterFields::unknown_field(&key));
            }
            filter.build().map(Into::into)
        }
    }

    /// Fails for any value without reading it.
    struct NoElement;

    impl<'de> DeserializeSeed<'de> for NoElement {
        type Value = ();

        fn deserialize<D>(self, _deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            Err(D::Error::invalid_type(Unexpected::Seq, &ParamsVisitor))
        }
    }

    /// Reads a value and drops it.
    ///
    /// Unlike `IgnoredAny`, it reads nested values through `deserialize_any`, so the
    /// deserializer's recursion limit still applies.
    struct SkippedValue;

    impl<'de> serde::Deserialize<'de> for SkippedValue {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(SkippedValueVisitor)
        }
    }

    struct SkippedValueVisitor;

    impl<'de> Visitor<'de> for SkippedValueVisitor {
        type Value = SkippedValue;

        fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("any value")
        }

        fn visit_bool<E: Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(SkippedValue)
        }

        fn visit_i64<E: Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok(SkippedValue)
        }

        fn visit_u64<E: Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok(SkippedValue)
        }

        fn visit_i128<E: Error>(self, _: i128) -> Result<Self::Value, E> {
            Ok(SkippedValue)
        }

        fn visit_u128<E: Error>(self, _: u128) -> Result<Self::Value, E> {
            Ok(SkippedValue)
        }

        fn visit_f64<E: Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(SkippedValue)
        }

        fn visit_str<E: Error>(self, _: &str) -> Result<Self::Value, E> {
            Ok(SkippedValue)
        }

        fn visit_bytes<E: Error>(self, _: &[u8]) -> Result<Self::Value, E> {
            Ok(SkippedValue)
        }

        fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
            Ok(SkippedValue)
        }

        fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
            Ok(SkippedValue)
        }

        fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            while seq.next_element::<SkippedValue>()?.is_some() {}
            Ok(SkippedValue)
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            while map.next_entry::<SkippedValue, SkippedValue>()?.is_some() {}
            Ok(SkippedValue)
        }
    }
}

#[cfg(feature = "serde")]
impl<'a> serde::Deserialize<'a> for Params {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'a>,
    {
        deserializer.deserialize_any(de::ParamsVisitor)
    }
}

#[cfg(all(test, feature = "serde"))]
mod tests {
    use super::*;
    use alloy_primitives::hex;
    use core::str::FromStr;
    use similar_asserts::assert_eq;

    const HASH: &str = "0x00000000000000000000000000000000000000000000000000000000000000aa";

    const fn receipts(transaction_hashes: Option<Vec<B256>>) -> Params {
        Params::TransactionReceipts(TransactionReceiptsParams { transaction_hashes })
    }

    /// A value as a JSON value under serde_json's `arbitrary_precision` feature gives it: an
    /// integer outside the 64-bit range goes to `visit_u128` or `visit_i128`.
    enum WideValue {
        U128(u128),
        I128(i128),
        EmptyArray,
    }

    impl<'de> serde::Deserializer<'de> for WideValue {
        type Error = serde::de::value::Error;

        fn deserialize_any<V: serde::de::Visitor<'de>>(
            self,
            visitor: V,
        ) -> Result<V::Value, Self::Error> {
            match self {
                Self::U128(value) => visitor.visit_u128(value),
                Self::I128(value) => visitor.visit_i128(value),
                Self::EmptyArray => visitor
                    .visit_seq(serde::de::value::SeqDeserializer::new(core::iter::empty::<u8>())),
            }
        }

        fn deserialize_option<V: serde::de::Visitor<'de>>(
            self,
            visitor: V,
        ) -> Result<V::Value, Self::Error> {
            visitor.visit_some(self)
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
            unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier
            ignored_any
        }
    }

    impl<'de> serde::de::IntoDeserializer<'de, serde::de::value::Error> for WideValue {
        type Deserializer = Self;

        fn into_deserializer(self) -> Self {
            self
        }
    }

    #[test]
    fn params_decode() {
        let hash = B256::from_str(HASH).unwrap();

        // The key that selects transaction receipts params can come first or last, and the other
        // fields of such an object are ignored.
        for (json, expected) in [
            ("[]".to_string(), Params::None),
            ("null".to_string(), Params::None),
            ("false".to_string(), Params::Bool(false)),
            (r#"{"transactionHashes":null}"#.to_string(), receipts(None)),
            (format!(r#"{{"transactionHashes":["{HASH}"]}}"#), receipts(Some(vec![hash]))),
            (
                format!(r#"{{"fromBlock":"0x1","other":[1],"transactionHashes":["{HASH}"]}}"#),
                receipts(Some(vec![hash])),
            ),
            (
                format!(r#"{{"transactionHashes":[],"topics":["{HASH}"],"other":{{}}}}"#),
                receipts(Some(vec![])),
            ),
            (
                format!(r#"{{"topics":[null,"{HASH}"]}}"#),
                Params::Logs(Box::new(Filter::new().topic1(hash))),
            ),
            ("{}".to_string(), Params::Logs(Box::default())),
        ] {
            assert_eq!(serde_json::from_str::<Params>(&json).unwrap(), expected, "{json}");
            let value = serde_json::from_str(&json).unwrap();
            assert_eq!(Params::from_json_value(value).unwrap(), expected, "{json}");
        }
    }

    #[test]
    fn params_decode_rejects() {
        const EXPECTED: &str =
            "expected a filter object, transaction receipts params, a bool or null";
        const FIELDS: &str =
            "expected one of `fromBlock`, `toBlock`, `address`, `topics`, `blockHash`";

        for (json, message) in [
            ("[1]".to_string(), format!("invalid type: sequence, {EXPECTED} at line 1 column 1")),
            // The input ends in the first element. Only a decoder that rejects the element before
            // it reads it reports the type.
            ("[[".to_string(), format!("invalid type: sequence, {EXPECTED} at line 1 column 1")),
            ("1".to_string(), format!("invalid type: integer `1`, {EXPECTED} at line 1 column 1")),
            (r#"{"other":1}"#.to_string(), format!("unknown field `other`, {FIELDS} at line 1 column 11")),
            (
                r#"{"other":1,"toBlock":"0x1"}"#.to_string(),
                format!("unknown field `other`, {FIELDS} at line 1 column 27"),
            ),
            (
                r#"{"toBlock":"0x1","toBlock":"0x1"}"#.to_string(),
                "duplicate field `toBlock` at line 1 column 26".to_string(),
            ),
            (
                r#"{"transactionHashes":[],"transactionHashes":[]}"#.to_string(),
                "duplicate field `transactionHashes` at line 1 column 43".to_string(),
            ),
            (
                r#"{"transactionHashes":[],"topics":1}"#.to_string(),
                "invalid type: integer `1`, expected an array of at most four topic criteria at line 1 column 34".to_string(),
            ),
            (
                r#"{"blockHash":null,"transactionHashes":["0x12"]}"#.to_string(),
                "invalid string length at line 1 column 45".to_string(),
            ),
            (
                format!(r#"{{"blockHash":"{HASH}","fromBlock":"0x1"}}"#),
                "cannot specify both blockHash and fromBlock/toBlock, choose one or the other at line 1 column 100".to_string(),
            ),
            // The input ends in the sixth topic criterion. Only a decoder that does not read the
            // whole object first reports the number of topics.
            (
                r#"{"topics":[[],[],[],[],[],["#.to_string(),
                "exceeded maximum topics len at line 1 column 23".to_string(),
            ),
        ] {
            let err = serde_json::from_str::<Params>(&json).unwrap_err();
            assert_eq!(err.to_string(), message, "{json}");
        }
    }

    #[test]
    fn params_decode_skips_unknown_field_under_recursion_limit() {
        let nested = |depth| {
            format!(
                r#"{{"extra":{}null{},"transactionHashes":[]}}"#,
                "[".repeat(depth),
                "]".repeat(depth)
            )
        };
        assert_eq!(serde_json::from_str::<Params>(&nested(8)).unwrap(), receipts(Some(vec![])));

        let err = serde_json::from_str::<Params>(&nested(200)).unwrap_err();
        assert_eq!(err.to_string(), "recursion limit exceeded at line 1 column 136");
    }

    #[test]
    fn params_decode_skips_unknown_wide_integer() {
        for extra in
            [WideValue::U128(u128::from(u64::MAX) + 1), WideValue::I128(i128::from(i64::MIN) - 1)]
        {
            let map = serde::de::value::MapDeserializer::<_, serde::de::value::Error>::new(
                [("extra", extra), ("transactionHashes", WideValue::EmptyArray)].into_iter(),
            );
            assert_eq!(
                <Params as serde::Deserialize>::deserialize(map).unwrap(),
                receipts(Some(vec![]))
            );
        }
    }

    #[test]
    fn params_serde() {
        // Test deserialization of boolean parameter
        let s: Params = serde_json::from_str("true").unwrap();
        assert_eq!(s, Params::Bool(true));

        // Test deserialization of null (None) parameter
        let s: Params = serde_json::from_str("null").unwrap();
        assert_eq!(s, Params::None);

        // Test deserialization of log parameters
        let filter = Filter::default();
        let s: Params = serde_json::from_str(&serde_json::to_string(&filter).unwrap()).unwrap();
        assert_eq!(s, Params::Logs(Box::new(filter)));

        // Test deserialization of transaction receipts parameters
        let json = r#"{"transactionHashes":["0x5c504ed432cb51138bcf09aa5e8a410dd4a1e204ef84bfed1be16dfba1b22060"]}"#;
        let param: Params = serde_json::from_str(json).unwrap();
        match param {
            Params::TransactionReceipts(params) => {
                assert_eq!(
                    params.transaction_hashes,
                    Some(vec![B256::from(hex!(
                        "0x5c504ed432cb51138bcf09aa5e8a410dd4a1e204ef84bfed1be16dfba1b22060"
                    ))])
                );
            }
            _ => panic!("Expected TransactionReceipts variant"),
        }

        // Test deserialization of transaction receipts parameters, with null transactionHashes
        let json = r#"{"transactionHashes":null}"#;
        let param: Params = serde_json::from_str(json).unwrap();
        match param {
            Params::TransactionReceipts(params) => {
                assert_eq!(params.transaction_hashes, None);
            }
            _ => panic!("Expected TransactionReceipts variant"),
        }

        // Test deserialization of transaction receipts parameters, with empty transactionHashes
        let json = r#"{"transactionHashes":[]}"#;
        let param: Params = serde_json::from_str(json).unwrap();
        match param {
            Params::TransactionReceipts(params) => {
                assert_eq!(params.transaction_hashes, Some(vec![]));
            }
            _ => panic!("Expected TransactionReceipts variant"),
        }
    }

    #[test]
    fn subscription_kind_str_roundtrip() {
        for kind in [
            SubscriptionKind::NewHeads,
            SubscriptionKind::Logs,
            SubscriptionKind::NewPendingTransactions,
            SubscriptionKind::Syncing,
            SubscriptionKind::TransactionReceipts,
        ] {
            let s = kind.to_string();
            let parsed: SubscriptionKind = s.parse().unwrap();
            assert_eq!(kind, parsed);

            // Verify FromStr matches serde
            let serde_str = serde_json::to_string(&kind).unwrap();
            let serde_str = serde_str.trim_matches('"');
            assert_eq!(s, serde_str);
            assert_eq!(SubscriptionKind::from_str(serde_str).unwrap(), kind);
        }
    }

    #[test]
    fn params_serialize() {
        let filter = serde_json::to_string(&Filter::default()).unwrap();
        for (param, expected) in [
            (Params::None, "[]"),
            (Params::Bool(true), "true"),
            (Params::Bool(false), "false"),
            (Params::Logs(Box::default()), filter.as_str()),
            (
                Params::TransactionReceipts(TransactionReceiptsParams {
                    transaction_hashes: Some(vec![B256::from(hex!(
                        "0x5c504ed432cb51138bcf09aa5e8a410dd4a1e204ef84bfed1be16dfba1b22060"
                    ))]),
                }),
                r#"{"transactionHashes":["0x5c504ed432cb51138bcf09aa5e8a410dd4a1e204ef84bfed1be16dfba1b22060"]}"#,
            ),
            (
                Params::TransactionReceipts(TransactionReceiptsParams::default()),
                r#"{"transactionHashes":null}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&param).unwrap(), expected);
        }

        // None must be serialized as `null` (not omitted) so that round-tripping
        // through `Params::from_json_value` keeps the `TransactionReceipts` variant.
        let param = Params::TransactionReceipts(TransactionReceiptsParams::default());
        let roundtrip: Params =
            serde_json::from_str(&serde_json::to_string(&param).unwrap()).unwrap();
        assert_eq!(roundtrip, param);
    }

    #[test]
    fn sync_status_metadata_serde() {
        let metadata = SyncStatusMetadata {
            syncing: true,
            starting_block: 900,
            current_block: 902,
            highest_block: Some(1108),
        };

        let serialized = serde_json::to_string(&metadata).unwrap();
        // Block numbers should be hex-encoded per EIP-1474
        assert_eq!(
            serialized,
            r#"{"syncing":true,"startingBlock":"0x384","currentBlock":"0x386","highestBlock":"0x454"}"#
        );

        // Roundtrip
        let deserialized: SyncStatusMetadata = serde_json::from_str(&serialized).unwrap();
        assert_eq!(metadata, deserialized);

        // Test without highest_block
        let metadata_no_highest = SyncStatusMetadata {
            syncing: false,
            starting_block: 0,
            current_block: 100,
            highest_block: None,
        };
        let serialized = serde_json::to_string(&metadata_no_highest).unwrap();
        assert_eq!(serialized, r#"{"syncing":false,"startingBlock":"0x0","currentBlock":"0x64"}"#);

        let deserialized: SyncStatusMetadata = serde_json::from_str(&serialized).unwrap();
        assert_eq!(metadata_no_highest, deserialized);
    }
}

#[cfg(all(test, feature = "serde"))]
mod params_none_tests {
    use super::*;

    #[test]
    fn params_none_roundtrip() {
        let serialized = serde_json::to_string(&Params::None).unwrap();
        assert_eq!(serde_json::from_str::<Params>(&serialized).unwrap(), Params::None);
    }

    #[test]
    fn params_non_empty_array_is_rejected() {
        assert!(serde_json::from_str::<Params>("[true]").is_err());
    }
}
