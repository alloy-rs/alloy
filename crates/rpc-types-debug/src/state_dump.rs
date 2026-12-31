use alloc::{collections::btree_map::BTreeMap, string::String};
use alloy_primitives::{hex, Address, Bytes, StorageKey, StorageValue, B256, U256};
use serde::{de, de::IntoDeserializer, Deserialize, Deserializer, Serialize};
use serde_with::{base64::Base64, serde_as, DeserializeAs};

/// Represents the state of an account in the Ethereum state trie.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountState {
    /// The balance of the account
    pub balance: U256,
    /// The nonce of the account
    pub nonce: u64,
    /// The root hash of the account
    pub root: B256,
    /// The code hash of the account
    pub code_hash: B256,
    /// The code of the account
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<Bytes>,
    /// A map of storage slots, indexed by storage key
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_storage"
    )]
    pub storage: Option<BTreeMap<StorageKey, StorageValue>>,
    /// Address only present in iterative (line-by-line) mode
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<Address>,
    /// If we don't have address, we can output the key
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "key")]
    pub address_hash: Option<B256>,
}

/// Represents a state dump, which includes the root hash of the state trie,
/// Note: There are some differences in JSON serialization compared to geth's output, such as:
/// - The root field in geth doesn't have a 0x prefix, while here it does
/// - The balance field of accounts in geth is a decimal string, while here it's a hexadecimal
///   string
/// - The value field of storage in geth doesn't have a 0x prefix, while here it does
#[serde_as]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateDump {
    /// The root hash of the state trie
    pub root: B256,
    /// A map of accounts, indexed by address
    pub accounts: BTreeMap<Address, AccountState>,
    /// Next can be set to represent that this dump is only partial, and Next
    /// is where an iterator should be positioned in order to continue the dump.
    ///
    /// Note: this serializes as base64, like older go-ethereum releases <https://github.com/ethereum/go-ethereum/blob/85077be58edea572f29c3b1a6a055077f1a56a8b/core/state/dump.go#L66-L68>.
    /// Deserialization also accepts the `0x` hex string of newer releases.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde_as(serialize_as = "Option<Base64>", deserialize_as = "Option<NextKey>")]
    pub next: Option<Bytes>,
}

/// Geth encodes storage values as hex without the `0x` prefix, which `U256` would read as decimal.
fn deserialize_storage<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<BTreeMap<StorageKey, StorageValue>>, D::Error> {
    if !deserializer.is_human_readable() {
        return Option::deserialize(deserializer);
    }
    Option::<BTreeMap<StorageKey, String>>::deserialize(deserializer)?
        .map(|storage| {
            storage
                .into_iter()
                .map(|(key, value)| {
                    let digits = value.strip_prefix("0x").unwrap_or(&value);
                    let value =
                        StorageValue::from_str_radix(digits, 16).map_err(de::Error::custom)?;
                    Ok((key, value))
                })
                .collect()
        })
        .transpose()
}

/// Reads [`StateDump::next`] from base64 or `0x` hex.
struct NextKey;

impl<'de> DeserializeAs<'de, Bytes> for NextKey {
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Bytes, D::Error> {
        let next = String::deserialize(deserializer)?;
        // A base64 trie key can start with `0x` too, but it ends in `=`, which is not hex.
        if let Some(Ok(bytes)) = next.strip_prefix("0x").map(hex::decode) {
            return Ok(bytes.into());
        }
        <Base64 as DeserializeAs<'de, Bytes>>::deserialize_as(next.into_deserializer())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{address, b256};
    use serde_json::json;

    #[test]
    fn test_state_dump_serialization() {
        let json_input = json!({
            "root": "0x5a1f70040e967bef6a32ee65e7fa2c3ea580e277e42cf3e3daf60a677ef18127",
            "accounts": {
                "0x000baa01f2a21d29dce20b88032752b990dac124": {
                    "balance": "0x10000000000000000000",
                    "nonce": 0,
                    "root": "0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421",
                    "codeHash": "0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470",
                    "address": "0x000baa01f2a21d29dce20b88032752b990dac124",
                    "key": "0x000108a52c8b050f1098144f89e0b8e7e41310ea139f020b690b56e424508f4c"
                },
                "0x201d43c399f2495e19a591eab93fa3384ec6c72e": {
                    "balance": "0x0",
                    "nonce": 1,
                    "root": "0x297c068574a50ffef03843dda4075c3b6b5790be78b30e3c9df4e02e4ba9125c",
                    "codeHash": "0xbe6e2f7cdf118a0b2092927e0a0cf4a54316165ac5172bcda327939e04c9818f",
                    "code": "0x36602c57343d527f9e4ac34f21c619cefc926c8bd93b54bf5a39c7ab2127a895af1cc0691d7e3dff593da1005b363d3d373d3d3d3d610076806062363936013d732efa42b7d7591cbf436cce4973f900d8314c86dd5af43d3d93803e606057fd5bf34ad30ecfb92b9311a853d296c515fb0d6505d89c68db32372fd77e57b0879f97224bb89dac59e267486b38ee20309c8cc1acfb854eb9303a31c50a42f48a8fcc63b84d60abf8c5408ea569569af66c0cc3a76f6e00000000000000000000000000000000000000000000000000000000000af9ac0076",
                    "storage": {
                        "0x0000000000000000000000000000000000000000000000000000000000000000": "0x100000000000000000000000000686f559c",
                        "0x0000000000000000000000000000000000000000000000000000000000000002": "0x1",
                        "0x0000000000000000000000000000000000000000000000000000000000000008": "0xdead000000000000000000000000000000000000000000000000000000000000",
                        "0x000000000000000000000000000000000000000000000000000000000000000a": "0x1",
                        "0x405787fa12a823e0f2b7631cc41b3ba8828b3321ca811111fa75cd3aa3bb5ace": "0xffffffff",
                        "0x405787fa12a823e0f2b7631cc41b3ba8828b3321ca811111fa75cd3aa3bb5acf": "0x4ad30ecfb92b9311a853d296c515fb0d6505d89c",
                        "0x405787fa12a823e0f2b7631cc41b3ba8828b3321ca811111fa75cd3aa3bb5ad1": "0x68db32372fd77e57b0879f97224bb89dac59e267486b38ee20309c8cc1acfb85",
                        "0x405787fa12a823e0f2b7631cc41b3ba8828b3321ca811111fa75cd3aa3bb5ad2": "0x686f559c00000000000000000000000000000001"
                    },
                    "address": "0x201d43c399f2495e19a591eab93fa3384ec6c72e",
                    "key": "0x0000e65fdfaa2681656a211a55bc6fdcfe918f34cc037407ba12874c16cd7da9"
                }
            },
            "next": "AAEx7TCXUlkysLMMJcS/W974Ue7bbhgSK3EUHVNFCtQ="
        });

        let parsed: StateDump = serde_json::from_value(json_input.clone()).unwrap();
        let output = serde_json::to_value(&parsed).unwrap();
        assert_eq!(json_input, output);
    }

    // geth omits `0x` on the dump root and storage values, and newer releases send `next` as hex
    #[test]
    fn test_state_dump_deserialize_geth() {
        let address = address!("0x201d43c399f2495e19a591eab93fa3384ec6c72e");
        let next = b256!("0x000131ecc25d4964b0b2cc2425c4bf5bdef851eedb6e18122b711417533450ad");
        let json_input = json!({
            "root": "5a1f70040e967bef6a32ee65e7fa2c3ea580e277e42cf3e3daf60a677ef18127",
            "accounts": {
                "0x201d43c399f2495e19a591eab93fa3384ec6c72e": {
                    "balance": "1000000000000000000",
                    "nonce": 1,
                    "root": "0x297c068574a50ffef03843dda4075c3b6b5790be78b30e3c9df4e02e4ba9125c",
                    "codeHash": "0xbe6e2f7cdf118a0b2092927e0a0cf4a54316165ac5172bcda327939e04c9818f",
                    "storage": {
                        "0x0000000000000000000000000000000000000000000000000000000000000000": "10",
                        "0x0000000000000000000000000000000000000000000000000000000000000002": "686f559c"
                    },
                    "address": "0x201d43c399f2495e19a591eab93fa3384ec6c72e"
                }
            },
            "next": next
        });

        let parsed: StateDump = serde_json::from_value(json_input).unwrap();
        let account = &parsed.accounts[&address];
        assert_eq!(account.balance, U256::from(1_000_000_000_000_000_000u64));
        let storage = account.storage.as_ref().unwrap();
        assert_eq!(storage[&B256::ZERO], U256::from(0x10));
        assert_eq!(storage[&B256::with_last_byte(2)], U256::from(0x686f559c_u64));
        assert_eq!(parsed.next.unwrap().as_ref(), next.as_slice());
    }
}
