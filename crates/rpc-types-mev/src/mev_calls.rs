use crate::common::{Privacy, ProtocolVersion, Validity};

use alloy_eips::BlockId;
use alloy_primitives::{Bytes, TxHash, U256};
use alloy_rpc_types_eth::{BlockOverrides, Log};
use serde::{
    de::{value::MapAccessDeserializer, Error as _, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize, Serializer,
};

/// A bundle of transactions to send to the matchmaker.
///
/// Note: this is for `mev_sendBundle` and not `eth_sendBundle`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MevSendBundle {
    /// The version of the MEV-share API to use.
    #[serde(rename = "version")]
    pub protocol_version: ProtocolVersion,
    /// Data used by block builders to check if the bundle should be considered for inclusion.
    pub inclusion: Inclusion,
    /// The transactions to include in the bundle.
    #[serde(rename = "body")]
    pub bundle_body: Vec<BundleItem>,
    /// Requirements for the bundle to be included in the block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validity: Option<Validity>,
    /// Preferences on what data should be shared about the bundle and its transactions
    #[serde(skip_serializing_if = "Option::is_none")]
    pub privacy: Option<Privacy>,
}

impl MevSendBundle {
    /// Create a new bundle request.
    pub const fn new(
        block_num: u64,
        max_block: Option<u64>,
        protocol_version: ProtocolVersion,
        bundle_body: Vec<BundleItem>,
    ) -> Self {
        Self {
            protocol_version,
            inclusion: Inclusion { block: block_num, max_block },
            bundle_body,
            validity: None,
            privacy: None,
        }
    }
}

/// Bincode-compatible [MevSendBundle] serde implementation.
#[cfg(feature = "serde-bincode-compat")]
pub(super) mod serde_bincode_compat {
    use std::borrow::Cow;

    use crate::{BundleItem, Inclusion, Privacy, ProtocolVersion, Validity};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use serde_with::{DeserializeAs, SerializeAs};

    /// Bincode-compatible [super::MevSendBundle] serde implementation.
    ///
    /// Intended to use with the [serde_with::serde_as] macro in the following way:
    /// ```rust
    /// use alloy_rpc_types_mev::{serde_bincode_compat, MevSendBundle};
    /// use serde::{Deserialize, Serialize};
    /// use serde_with::serde_as;
    ///
    /// #[serde_as]
    /// #[derive(Serialize, Deserialize)]
    /// struct Data {
    ///     #[serde_as(as = "serde_bincode_compat::MevSendBundle")]
    ///     request: MevSendBundle,
    /// }
    /// ```
    #[derive(Debug, Serialize, Eq, PartialEq, Deserialize)]
    pub struct MevSendBundle<'a> {
        /// The version of the MEV-share API to use.
        pub protocol_version: Cow<'a, ProtocolVersion>,
        /// Data used by block builders to check if the bundle should be considered for inclusion.
        pub inclusion_block: u64,
        /// The maximum block number for inclusion, if any.
        pub inclusion_max_block: Option<u64>,
        /// The transactions to include in the bundle.
        pub bundle_body: Vec<Cow<'a, BundleItem>>,
        /// Requirements for the bundle to be included in the block.
        pub validity: Option<Cow<'a, Validity>>,
        /// Preferences on what data should be shared about the bundle and its transactions
        pub privacy: Option<Cow<'a, Privacy>>,
    }

    impl<'a> From<&'a super::MevSendBundle> for MevSendBundle<'a> {
        fn from(value: &'a super::MevSendBundle) -> Self {
            Self {
                protocol_version: Cow::Borrowed(&value.protocol_version),
                inclusion_block: value.inclusion.block,
                inclusion_max_block: value.inclusion.max_block,
                bundle_body: value.bundle_body.iter().map(Cow::Borrowed).collect(),
                validity: value.validity.as_ref().map(Cow::Borrowed),
                privacy: value.privacy.as_ref().map(Cow::Borrowed),
            }
        }
    }

    impl<'a> From<MevSendBundle<'a>> for super::MevSendBundle {
        fn from(value: MevSendBundle<'a>) -> Self {
            Self {
                protocol_version: value.protocol_version.into_owned(),
                inclusion: Inclusion {
                    block: value.inclusion_block,
                    max_block: value.inclusion_max_block,
                },
                bundle_body: value.bundle_body.into_iter().map(|item| item.into_owned()).collect(),
                validity: value.validity.map(Cow::into_owned),
                privacy: value.privacy.map(Cow::into_owned),
            }
        }
    }

    impl SerializeAs<super::MevSendBundle> for MevSendBundle<'_> {
        fn serialize_as<S>(source: &super::MevSendBundle, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: Serializer,
        {
            MevSendBundle::from(source).serialize(serializer)
        }
    }

    impl<'de> DeserializeAs<'de, super::MevSendBundle> for MevSendBundle<'de> {
        fn deserialize_as<D>(deserializer: D) -> Result<super::MevSendBundle, D::Error>
        where
            D: Deserializer<'de>,
        {
            MevSendBundle::deserialize(deserializer).map(Into::into)
        }
    }
    #[cfg(test)]
    mod tests {
        use crate::{MevSendBundle, Refund, RefundConfig, Validity};
        use bincode::config;
        use serde::{Deserialize, Serialize};
        use serde_with::serde_as;

        use super::super::serde_bincode_compat;
        #[test]
        fn test_send_bundle_request_bincode_roundtrip() {
            #[serde_as]
            #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
            struct Data {
                #[serde_as(as = "serde_bincode_compat::MevSendBundle")]
                request: MevSendBundle,
            }

            let with_refunds = MevSendBundle {
                validity: Some(Validity {
                    refund: Some(vec![Refund { body_idx: 0, percent: 90 }]),
                    refund_config: Some(vec![RefundConfig { percent: 100, ..Default::default() }]),
                }),
                ..Default::default()
            };
            for request in [MevSendBundle::default(), with_refunds] {
                let data = Data { request };
                let encoded = bincode::serde::encode_to_vec(&data, config::legacy()).unwrap();
                let (decoded, _) =
                    bincode::serde::decode_from_slice::<Data, _>(&encoded, config::legacy())
                        .unwrap();
                assert_eq!(decoded, data);
            }
        }
    }
}

/// Data used by block builders to check if the bundle should be considered for inclusion.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Inclusion {
    /// The first block the bundle is valid for.
    #[serde(with = "alloy_serde::quantity")]
    pub block: u64,
    /// The last block the bundle is valid for.
    #[serde(default, with = "alloy_serde::quantity::opt", skip_serializing_if = "Option::is_none")]
    pub max_block: Option<u64>,
}

impl Inclusion {
    /// Creates a new inclusion with the given min block..
    pub const fn at_block(block: u64) -> Self {
        Self { block, max_block: None }
    }

    /// Returns the block number of the first block the bundle is valid for.
    #[inline]
    pub const fn block_number(&self) -> u64 {
        self.block
    }

    /// Returns the block number of the last block the bundle is valid for.
    #[inline]
    pub fn max_block_number(&self) -> Option<u64> {
        self.max_block.as_ref().map(|b| *b)
    }
}

/// A bundle tx, which can either be a transaction hash, or a full tx.
///
/// Decodes from an object, choosing the first variant whose fields are all present, in the order
/// below. Other fields and `null` values are ignored, and a known field that is repeated or has
/// the wrong type rejects the item.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum BundleItem {
    /// The hash of either a transaction or bundle we are trying to backrun.
    Hash {
        /// Tx hash.
        hash: TxHash,
    },
    /// A new signed transaction.
    #[serde(rename_all = "camelCase")]
    Tx {
        /// Bytes of the signed transaction.
        tx: Bytes,
        /// If true, the transaction can revert without the bundle being considered invalid.
        can_revert: bool,
    },
    /// A nested bundle request.
    Bundle {
        /// A bundle request of type MevSendBundle
        bundle: MevSendBundle,
    },
}

// The untagged derive buffers each item and copies it again at every nesting level, so a nested
// request would allocate many times its size. This decodes each field once, in a single pass.
impl<'de> Deserialize<'de> for BundleItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = deserializer.deserialize_map(RawBundleItemVisitor)?;
        if let Some(hash) = raw.hash {
            return Ok(Self::Hash { hash });
        }
        if let (Some(tx), Some(can_revert)) = (raw.tx, raw.can_revert) {
            return Ok(Self::Tx { tx, can_revert });
        }
        raw.bundle.map(|bundle| Self::Bundle { bundle }).ok_or_else(|| {
            D::Error::custom("data did not match any variant of untagged enum BundleItem")
        })
    }
}

// The fields of every `BundleItem` variant, each absent or `null` as `None`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawBundleItem {
    hash: Option<TxHash>,
    tx: Option<Bytes>,
    can_revert: Option<bool>,
    bundle: Option<MevSendBundle>,
}

// Reads a `RawBundleItem` from an object only. Its derive alone would also accept a positional
// array, which the untagged derive rejected.
struct RawBundleItemVisitor;

impl<'de> Visitor<'de> for RawBundleItemVisitor {
    type Value = RawBundleItem;

    fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("a bundle item object")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        RawBundleItem::deserialize(MapAccessDeserializer::new(map))
    }
}

/// Optional fields to override simulation state.
#[derive(Deserialize, Debug, Serialize, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SimBundleOverrides {
    /// Block used for simulation state. Defaults to latest block.
    /// Block header data will be derived from parent block by default.
    /// Specify other params to override the default values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_block: Option<BlockId>,
    /// Overrides for block environment values.
    #[serde(flatten, serialize_with = "serialize_sim_block_overrides")]
    pub block_overrides: BlockOverrides,
    /// Timeout in seconds, defaults to 5
    #[serde(
        default,
        deserialize_with = "alloy_serde::quantity::opt::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub timeout: Option<u64>,
}

/// Serializes [`BlockOverrides`] with the `blockNumber` and `timestamp` keys that mev-share
/// expects, instead of `number` and `time`.
fn serialize_sim_block_overrides<S: Serializer>(
    overrides: &BlockOverrides,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct SimBlockOverrides {
        #[serde(skip_serializing_if = "Option::is_none")]
        block_number: Option<U256>,
        #[serde(with = "alloy_serde::quantity::opt", skip_serializing_if = "Option::is_none")]
        timestamp: Option<u64>,
        #[serde(flatten)]
        overrides: BlockOverrides,
    }

    let mut overrides = overrides.clone();
    SimBlockOverrides {
        block_number: overrides.number.take(),
        timestamp: overrides.time.take(),
        overrides,
    }
    .serialize(serializer)
}

/// Response from the matchmaker after sending a simulation request.
#[derive(Deserialize, Debug, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SimBundleResponse {
    /// Whether the simulation was successful.
    pub success: bool,
    /// Error message if the simulation failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The block number of the simulated block.
    #[serde(with = "alloy_serde::quantity")]
    pub state_block: u64,
    /// The gas price of the simulated block.
    pub mev_gas_price: U256,
    /// The profit of the simulated block.
    pub profit: U256,
    /// The refundable value of the simulated block.
    pub refundable_value: U256,
    /// The gas used by the simulated block.
    #[serde(with = "alloy_serde::quantity")]
    pub gas_used: u64,
    /// Logs returned by `mev_simBundle`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<Vec<SimBundleLogs>>,
    /// Error message if the bundle execution failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_error: Option<String>,
    /// Contains the return data if the transaction reverted
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revert: Option<Bytes>,
}

/// Logs returned by `mev_simBundle`.
#[derive(Deserialize, Debug, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SimBundleLogs {
    /// Logs for transactions in bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_logs: Option<Vec<Log>>,
    /// Logs for bundles in bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_logs: Option<Vec<Self>>,
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use crate::{common::PrivacyHint, Refund, RefundConfig};
    use alloy_primitives::{Address, Bytes};
    use similar_asserts::assert_eq;

    use super::*;

    #[test]
    fn can_serialize_complex() {
        let str = r#"
        [{
            "version": "v0.1",
            "inclusion": {
                "block": "0x1"
            },
            "body": [{
                "tx": "0x02f86b0180843b9aca00852ecc889a0082520894c87037874aed04e51c29f582394217a0a2b89d808080c080a0a463985c616dd8ee17d7ef9112af4e6e06a27b071525b42182fe7b0b5c8b4925a00af5ca177ffef2ff28449292505d41be578bebb77110dfc09361d2fb56998260",
                "canRevert": false
            }],
            "privacy": {
                "hints": [
                  "calldata"
                ]
              },
              "validity": {
                "refundConfig": [
                  {
                    "address": "0x8EC1237b1E80A6adf191F40D4b7D095E21cdb18f",
                    "percent": 100
                  }
                ]
              }
        }]
        "#;
        let bundle_body = vec![BundleItem::Tx {
            tx: Bytes::from_str("0x02f86b0180843b9aca00852ecc889a0082520894c87037874aed04e51c29f582394217a0a2b89d808080c080a0a463985c616dd8ee17d7ef9112af4e6e06a27b071525b42182fe7b0b5c8b4925a00af5ca177ffef2ff28449292505d41be578bebb77110dfc09361d2fb56998260").unwrap(),
            can_revert: false,
        }];

        let validity = Some(Validity {
            refund_config: Some(vec![RefundConfig {
                address: "0x8EC1237b1E80A6adf191F40D4b7D095E21cdb18f".parse().unwrap(),
                percent: 100,
            }]),
            ..Default::default()
        });

        let privacy = Some(Privacy {
            hints: Some(PrivacyHint { calldata: true, ..Default::default() }),
            ..Default::default()
        });

        let bundle = MevSendBundle {
            protocol_version: ProtocolVersion::V0_1,
            inclusion: Inclusion { block: 1, max_block: None },
            bundle_body,
            validity,
            privacy,
        };
        let expected = serde_json::from_str::<Vec<MevSendBundle>>(str).unwrap();
        assert_eq!(bundle, expected[0]);
    }

    #[test]
    fn can_deserialize_nested_bundle_request() {
        let str = r#"
        [{
            "version": "v0.1",
            "inclusion": {
                "block": "0x1"
            },
            "body": [{
                "bundle": {
                    "version": "v0.1",
                    "inclusion": {
                        "block": "0x1"
                    },
                    "body": [{
                        "tx": "0x02f86b0180843b9aca00852ecc889a0082520894c87037874aed04e51c29f582394217a0a2b89d808080c080a0a463985c616dd8ee17d7ef9112af4e6e06a27b071525b42182fe7b0b5c8b4925a00af5ca177ffef2ff28449292505d41be578bebb77110dfc09361d2fb56998260",
                        "canRevert": false
                    }]
                }
            }]
        }]
        "#;
        let res: Result<Vec<MevSendBundle>, _> = serde_json::from_str(str);
        assert!(res.is_ok());
    }

    #[test]
    fn bundle_item_decodes_like_the_untagged_derive() {
        // The derive `BundleItem` used before its manual implementation.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Untagged {
            Hash {
                hash: TxHash,
            },
            #[serde(rename_all = "camelCase")]
            Tx {
                tx: Bytes,
                can_revert: bool,
            },
            Bundle {
                bundle: MevSendBundle,
            },
        }

        let hash = format!(r#""hash":"{}""#, TxHash::repeat_byte(1));
        let tx = r#""tx":"0x01","canRevert":true"#;
        let bundle = r#""bundle":{"version":"v0.1","inclusion":{"block":"0x1"},"body":[]}"#;
        for item in [
            format!("{{{bundle}}}"),
            format!("{{{tx},{hash}}}"),
            format!("{{{bundle},{tx}}}"),
            format!(r#"{{{tx},"other":[1,{{"a":2}}]}}"#),
            r#"{"tx":"0x01"}"#.to_string(),
            format!(r#"{{"hash":null,{tx},"bundle":null}}"#),
            format!(r#"{{{hash},"canRevert":null}}"#),
            format!(r#"["{}",null,null,null]"#, TxHash::repeat_byte(1)),
            format!("{{{bundle},{hash}}}"),
            format!(r#"{{"tx":null,"canRevert":true,{bundle}}}"#),
        ] {
            let expected = serde_json::from_str::<Untagged>(&item).map(|item| match item {
                Untagged::Hash { hash } => BundleItem::Hash { hash },
                Untagged::Tx { tx, can_revert } => BundleItem::Tx { tx, can_revert },
                Untagged::Bundle { bundle } => BundleItem::Bundle { bundle },
            });
            // The derive's error has no position, so only compare decoded items.
            assert_eq!(serde_json::from_str::<BundleItem>(&item).ok(), expected.ok(), "{item}");
        }
    }

    #[test]
    fn bundle_item_rejects_repeated_or_mistyped_fields() {
        // The untagged derive fell through to another variant here, with no error position.
        let tx = r#""tx":"0x01","canRevert":true"#;
        let hash = format!(r#""hash":"{}""#, TxHash::repeat_byte(1));
        for (item, expected) in [
            (
                format!(r#"{{{tx},"canRevert":false}}"#),
                "duplicate field `canRevert` at line 1 column 41",
            ),
            (format!("{{{tx},{hash},{hash}}}"), "duplicate field `hash` at line 1 column 112"),
            (format!(r#"{{"hash":"0x01",{tx}}}"#), "invalid string length at line 1 column 14"),
        ] {
            let err = serde_json::from_str::<BundleItem>(&item).unwrap_err();
            assert_eq!(err.to_string(), expected, "{item}");
        }
    }

    #[test]
    fn can_serialize_privacy_hint() {
        let hint = PrivacyHint {
            calldata: true,
            contract_address: true,
            logs: true,
            function_selector: true,
            hash: true,
            tx_hash: true,
            special_logs: true,
        };
        let expected = r#"["calldata","contract_address","logs","function_selector","hash","tx_hash","special_logs"]"#;
        let actual = serde_json::to_string(&hint).unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn can_deserialize_privacy_hint() {
        let hint = PrivacyHint {
            calldata: true,
            contract_address: false,
            logs: true,
            function_selector: false,
            hash: true,
            tx_hash: false,
            special_logs: false,
        };
        let expected = r#"["calldata","logs","hash"]"#;
        let actual: PrivacyHint = serde_json::from_str(expected).unwrap();
        assert_eq!(actual, hint);
    }

    #[test]
    fn can_deserialize_special_logs_privacy_hint() {
        // The MEV-Share node accepts both spellings and emits `special_logs`.
        for hint in ["special_logs", "default_logs"] {
            let actual: PrivacyHint = serde_json::from_str(&format!(r#"["{hint}"]"#)).unwrap();
            assert!(actual.has_special_logs(), "failed to parse {hint}");
            assert_eq!(serde_json::to_string(&actual).unwrap(), r#"["special_logs"]"#);
        }
    }

    #[test]
    fn can_deserialize_sim_response() {
        let expected = r#"
        {
            "success": true,
            "stateBlock": "0x8b8da8",
            "mevGasPrice": "0x74c7906005",
            "profit": "0x4bc800904fc000",
            "refundableValue": "0x4bc800904fc000",
            "gasUsed": "0xa620",
            "logs": [{},{}]
          }
        "#;
        let actual: SimBundleResponse = serde_json::from_str(expected).unwrap();
        assert!(actual.success);
    }

    #[test]
    fn serializes_refund_fields_as_numbers() {
        let validity = Validity {
            refund: Some(vec![Refund { body_idx: 0, percent: 90 }]),
            refund_config: Some(vec![RefundConfig { address: Address::ZERO, percent: 100 }]),
        };
        let json = serde_json::to_string(&validity).unwrap();
        assert_eq!(
            json,
            r#"{"refund":[{"bodyIdx":0,"percent":90}],"refundConfig":[{"address":"0x0000000000000000000000000000000000000000","percent":100}]}"#
        );
        assert_eq!(serde_json::from_str::<Validity>(&json).unwrap(), validity);

        // hex quantities are still accepted
        let hex = r#"{"refund":[{"bodyIdx":"0x0","percent":"0x5a"}],"refundConfig":[{"address":"0x0000000000000000000000000000000000000000","percent":"0x64"}]}"#;
        assert_eq!(serde_json::from_str::<Validity>(hex).unwrap(), validity);
    }

    #[test]
    fn can_serialize_sim_bundle_overrides() {
        let overrides = SimBundleOverrides {
            block_overrides: BlockOverrides {
                number: Some(U256::from(100)),
                time: Some(1234),
                gas_limit: Some(30_000_000),
                ..Default::default()
            },
            timeout: Some(5),
            ..Default::default()
        };
        let json = serde_json::to_string(&overrides).unwrap();
        assert_eq!(
            json,
            r#"{"blockNumber":"0x64","timestamp":"0x4d2","gasLimit":"0x1c9c380","timeout":5}"#
        );
        assert_eq!(serde_json::from_str::<SimBundleOverrides>(&json).unwrap(), overrides);
    }
}
