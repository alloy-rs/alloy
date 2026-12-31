use alloy_primitives::Address;
use serde::{ser::SerializeSeq, Deserialize, Deserializer, Serialize, Serializer};

/// The version of the MEV-share API to use.
#[derive(Deserialize, Debug, Serialize, Clone, Default, PartialEq, Eq)]
pub enum ProtocolVersion {
    #[default]
    #[serde(rename = "beta-1")]
    /// The beta-1 version of the API.
    Beta1,
    /// The 0.1 version of the API.
    #[serde(rename = "v0.1")]
    V0_1,
}

/// Represents information about when a bundle was considered by a builder.
#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsideredByBuildersAt {
    /// The public key of the builder.
    pub pubkey: String,
    /// The timestamp indicating when the bundle was considered by the builder.
    pub timestamp: String,
}

/// Represents information about when a bundle was sealed by a builder.
#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedByBuildersAt {
    /// The public key of the builder.
    pub pubkey: String,
    /// The timestamp indicating when the bundle was sealed by the builder.
    pub timestamp: String,
}

/// Requirements for the bundle to be included in the block.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Validity {
    /// Specifies the minimum percent of a given bundle's earnings to redistribute
    /// for it to be included in a builder's block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refund: Option<Vec<Refund>>,
    /// Specifies what addresses should receive what percent of the overall refund for this bundle,
    /// if it is enveloped by another bundle (eg. a searcher backrun).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refund_config: Option<Vec<RefundConfig>>,
}

impl Validity {
    /// Sets refund
    pub fn with_refund(mut self, refund: Option<Vec<Refund>>) -> Self {
        self.refund = refund;
        self
    }

    /// Sets refund config
    pub fn with_refund_config(mut self, refund_config: Option<Vec<RefundConfig>>) -> Self {
        self.refund_config = refund_config;
        self
    }
}

/// Preferences on what data should be shared about the bundle and its transactions
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Privacy {
    /// Hints on what data should be shared about the bundle and its transactions
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hints: Option<PrivacyHint>,
    /// Names of the builders that should be allowed to see the bundle/transaction.
    /// <https://github.com/flashbots/dowg/blob/main/builder-registrations.json>
    #[serde(skip_serializing_if = "Option::is_none")]
    pub builders: Option<Vec<String>>,
}

impl Privacy {
    /// Sets hints
    pub const fn with_hints(mut self, hints: Option<PrivacyHint>) -> Self {
        self.hints = hints;
        self
    }

    /// Sets builders
    pub fn with_builders(mut self, builders: Option<Vec<String>>) -> Self {
        self.builders = builders;
        self
    }
}

/// Hints on what data should be shared about the bundle and its transactions
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivacyHint {
    /// The calldata of the bundle's transactions should be shared.
    pub calldata: bool,
    /// The address of the bundle's transactions should be shared.
    pub contract_address: bool,
    /// The logs of the bundle's transactions should be shared.
    pub logs: bool,
    /// The function selector of the bundle's transactions should be shared.
    pub function_selector: bool,
    /// The hash of the bundle's transactions should be shared.
    pub hash: bool,
    /// The hash of the bundle should be shared.
    pub tx_hash: bool,
    /// The swap logs of the bundle's transactions (Uniswap V2/V3, Curve and Balancer) should be
    /// shared, stripped down to the pool and the swap event signature.
    ///
    /// Serialized as `special_logs`; `default_logs` is accepted as an alias.
    pub special_logs: bool,
}

impl PrivacyHint {
    /// Sets the flag indicating inclusion of calldata and returns the modified `PrivacyHint`
    /// instance.
    pub const fn with_calldata(mut self) -> Self {
        self.calldata = true;
        self
    }

    /// Sets the flag indicating inclusion of contract address and returns the modified
    /// `PrivacyHint` instance.
    pub const fn with_contract_address(mut self) -> Self {
        self.contract_address = true;
        self
    }

    /// Sets the flag indicating inclusion of logs and returns the modified `PrivacyHint` instance.
    pub const fn with_logs(mut self) -> Self {
        self.logs = true;
        self
    }

    /// Sets the flag indicating inclusion of function selector and returns the modified
    /// `PrivacyHint` instance.
    pub const fn with_function_selector(mut self) -> Self {
        self.function_selector = true;
        self
    }

    /// Sets the flag indicating inclusion of hash and returns the modified `PrivacyHint` instance.
    pub const fn with_hash(mut self) -> Self {
        self.hash = true;
        self
    }

    /// Sets the flag indicating inclusion of transaction hash and returns the modified
    /// `PrivacyHint` instance.
    pub const fn with_tx_hash(mut self) -> Self {
        self.tx_hash = true;
        self
    }

    /// Sets the flag indicating inclusion of special logs and returns the modified `PrivacyHint`
    /// instance.
    pub const fn with_special_logs(mut self) -> Self {
        self.special_logs = true;
        self
    }

    /// Checks if calldata inclusion flag is set.
    pub const fn has_calldata(&self) -> bool {
        self.calldata
    }

    /// Checks if contract address inclusion flag is set.
    pub const fn has_contract_address(&self) -> bool {
        self.contract_address
    }

    /// Checks if logs inclusion flag is set.
    pub const fn has_logs(&self) -> bool {
        self.logs
    }

    /// Checks if function selector inclusion flag is set.
    pub const fn has_function_selector(&self) -> bool {
        self.function_selector
    }

    /// Checks if hash inclusion flag is set.
    pub const fn has_hash(&self) -> bool {
        self.hash
    }

    /// Checks if transaction hash inclusion flag is set.
    pub const fn has_tx_hash(&self) -> bool {
        self.tx_hash
    }

    /// Checks if special logs inclusion flag is set.
    pub const fn has_special_logs(&self) -> bool {
        self.special_logs
    }

    /// Returns the hint flags in [`PRIVACY_HINT_VARIANTS`] order.
    const fn flags(&self) -> [bool; 7] {
        [
            self.calldata,
            self.contract_address,
            self.logs,
            self.function_selector,
            self.hash,
            self.tx_hash,
            self.special_logs,
        ]
    }

    /// Returns mutable references to the hint flags in [`PRIVACY_HINT_VARIANTS`] order.
    const fn flags_mut(&mut self) -> [&mut bool; 7] {
        [
            &mut self.calldata,
            &mut self.contract_address,
            &mut self.logs,
            &mut self.function_selector,
            &mut self.hash,
            &mut self.tx_hash,
            &mut self.special_logs,
        ]
    }
}

impl Serialize for PrivacyHint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let flags = self.flags();
        let mut seq = serializer.serialize_seq(Some(flags.iter().filter(|set| **set).count()))?;
        for (name, set) in PRIVACY_HINT_VARIANTS.iter().zip(flags) {
            if set {
                seq.serialize_element(name)?;
            }
        }
        seq.end()
    }
}

/// All supported privacy hint variants.
const PRIVACY_HINT_VARIANTS: &[&str] = &[
    "calldata",
    "contract_address",
    "logs",
    "function_selector",
    "hash",
    "tx_hash",
    "special_logs",
];

/// Alias the MEV-Share node accepts for the `special_logs` hint.
const DEFAULT_LOGS_HINT: &str = "default_logs";

impl<'de> Deserialize<'de> for PrivacyHint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let hints = Vec::<String>::deserialize(deserializer)?;
        let mut privacy_hint = Self::default();
        for hint in hints {
            let name = if hint == DEFAULT_LOGS_HINT { "special_logs" } else { hint.as_str() };
            let Some(idx) = PRIVACY_HINT_VARIANTS.iter().position(|variant| *variant == name)
            else {
                return Err(serde::de::Error::unknown_variant(&hint, PRIVACY_HINT_VARIANTS));
            };
            *privacy_hint.flags_mut()[idx] = true;
        }
        Ok(privacy_hint)
    }
}

/// Specifies the minimum percent of a given bundle's earnings to redistribute for it to be included
/// in a builder's block.
///
/// Related endpoint: `mev_sendBundle`, `mev_simBundle`, `eth_sendPrivateTransaction`,
/// `eth_sendPrivateRawTransaction`
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Refund {
    /// The index of the transaction in the bundle.
    #[serde(
        serialize_with = "serialize_number",
        deserialize_with = "alloy_serde::quantity::deserialize"
    )]
    pub body_idx: u64,
    /// The minimum percent of the bundle's earnings to redistribute.
    #[serde(
        serialize_with = "serialize_number",
        deserialize_with = "alloy_serde::quantity::deserialize"
    )]
    pub percent: u64,
}

/// Specifies what addresses should receive what percent of the overall refund for this bundle,
/// if it is enveloped by another bundle (eg. a searcher backrun).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RefundConfig {
    /// The address to refund.
    pub address: Address,
    /// The minimum percent of the bundle's earnings to redistribute.
    #[serde(
        serialize_with = "serialize_number",
        deserialize_with = "alloy_serde::quantity::deserialize"
    )]
    pub percent: u64,
}

/// Serializes a `u64` as a JSON number, because mev-share rejects hex quantities for these fields.
///
/// Other formats keep the quantity encoding that [`alloy_serde::quantity::deserialize`] expects.
fn serialize_number<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    if serializer.is_human_readable() {
        serializer.serialize_u64(*value)
    } else {
        alloy_serde::quantity::serialize(value, serializer)
    }
}
