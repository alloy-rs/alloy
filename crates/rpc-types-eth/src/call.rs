use crate::{request::TransactionRequest, BlockId, BlockOverrides};
use alloc::{
    string::{String, ToString},
    vec::Vec,
};
use alloy_primitives::Bytes;

#[cfg(feature = "serde")]
mod limited;
#[cfg(feature = "serde")]
pub use limited::{CallManyLimitExceeded, CallManyList, CallManySeed};
#[cfg(feature = "serde")]
mod raw;
#[cfg(feature = "serde")]
pub use raw::{RawCallMany, RawCallManyError};

/// Bundle of transactions
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct Bundle<TxReq = TransactionRequest> {
    /// All transactions to execute
    pub transactions: Vec<TxReq>,
    /// Block overrides to apply
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub block_override: Option<BlockOverrides>,
}

impl<TxReq> Default for Bundle<TxReq> {
    fn default() -> Self {
        Self { transactions: Vec::new(), block_override: None }
    }
}

impl<TxReq> From<Vec<TxReq>> for Bundle<TxReq> {
    /// Converts `tx_request`s into a `Bundle`.
    fn from(tx_request: Vec<TxReq>) -> Self {
        Self { transactions: tx_request, block_override: None }
    }
}

/// State context for callMany
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct StateContext {
    /// Block Number
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub block_number: Option<BlockId>,
    /// Inclusive number of tx to replay in block. -1 means replay all
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    #[doc(alias = "tx_index")]
    pub transaction_index: Option<TransactionIndex>,
}

/// CallResponse for eth_callMany
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct EthCallResponse {
    /// eth_call output (if no error)
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub value: Option<Bytes>,
    /// eth_call output (if error)
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub error: Option<String>,
    /// The data the call reverted with, which `error` only describes.
    ///
    /// `None` if the call did not revert, or if the node does not report it. Also read from
    /// `error.data` when a node reports the error as a `{message, data}` object.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub revert_data: Option<Bytes>,
}

impl EthCallResponse {
    /// Returns the value if present, otherwise returns the error.
    pub fn ensure_ok(self) -> Result<Bytes, String> {
        match self.value {
            Some(output) => Ok(output),
            None => Err(self.error.unwrap_or_else(|| "Unknown error".to_string())),
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for EthCallResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum CallError {
            Message(String),
            Revert { message: String, data: Option<Bytes> },
        }

        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Response {
            value: Option<Bytes>,
            error: Option<CallError>,
            revert_data: Option<Bytes>,
        }

        let Response { value, error, revert_data } = Response::deserialize(deserializer)?;
        let (error, data) = match error {
            Some(CallError::Message(message)) => (Some(message), None),
            Some(CallError::Revert { message, data }) => (Some(message), data),
            None => (None, None),
        };
        Ok(Self { value, error, revert_data: revert_data.or(data) })
    }
}

/// Represents a transaction index where -1 means all transactions
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransactionIndex {
    /// -1 means all transactions
    #[default]
    All,
    /// Transaction index
    Index(usize),
}

impl TransactionIndex {
    /// Returns true if this is the all variant
    pub const fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    /// Returns true if this is the index variant
    pub const fn is_index(&self) -> bool {
        matches!(self, Self::Index(_))
    }

    /// Returns the index if this is the index variant
    pub const fn index(&self) -> Option<usize> {
        match self {
            Self::All => None,
            Self::Index(idx) => Some(*idx),
        }
    }
}

impl From<usize> for TransactionIndex {
    fn from(index: usize) -> Self {
        Self::Index(index)
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for TransactionIndex {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::All => serializer.serialize_i8(-1),
            Self::Index(idx) => idx.serialize(serializer),
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for TransactionIndex {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match isize::deserialize(deserializer)? {
            -1 => Ok(Self::All),
            idx if idx < -1 => Err(serde::de::Error::custom(format!(
                "Invalid transaction index, expected -1 or positive integer, got {idx}"
            ))),
            idx => Ok(Self::Index(idx as usize)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BlockNumberOrTag;
    use similar_asserts::assert_eq;

    #[test]
    #[cfg(feature = "serde")]
    fn transaction_index() {
        let s = "-1";
        let idx = serde_json::from_str::<TransactionIndex>(s).unwrap();
        assert_eq!(idx, TransactionIndex::All);

        let s = "5";
        let idx = serde_json::from_str::<TransactionIndex>(s).unwrap();
        assert_eq!(idx, TransactionIndex::Index(5));

        let s = "-2";
        let res = serde_json::from_str::<TransactionIndex>(s);
        assert!(res.is_err());
    }

    #[test]
    #[cfg(feature = "serde")]
    fn serde_state_context() {
        let s = r#"{"blockNumber":"pending"}"#;
        let state_context = serde_json::from_str::<StateContext>(s).unwrap();
        assert_eq!(state_context.block_number, Some(BlockId::Number(BlockNumberOrTag::Pending)));
        let state_context = serde_json::from_str::<Option<StateContext>>(s).unwrap().unwrap();
        assert_eq!(state_context.block_number, Some(BlockId::Number(BlockNumberOrTag::Pending)));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn serde_bundle() {
        let s = r#"{"transactions":[{"data":"0x70a08231000000000000000000000000000000dbc80bf780c6dc0ca16ed071b1f00cc000","to":"0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"}],"blockOverride":{"timestamp":1711546233}}"#;
        let bundle = serde_json::from_str::<Bundle>(s).unwrap();
        assert_eq!(bundle.transactions.len(), 1);
        assert_eq!(bundle.block_override.unwrap().time.unwrap(), 1711546233);
    }

    #[test]
    #[cfg(feature = "serde")]
    fn full_bundle() {
        // <https://github.com/paradigmxyz/reth/issues/7542>
        let s = r#"{"transactions":[{"from":"0x0000000000000011110000000000000000000000","to":"0x1100000000000000000000000000000000000000","value":"0x1111111","maxFeePerGas":"0x3a35294400","maxPriorityFeePerGas":"0x3b9aca00"}]}"#;
        let bundle = serde_json::from_str::<Bundle>(s).unwrap();
        assert_eq!(bundle.transactions.len(), 1);
        assert_eq!(
            bundle.transactions[0].from,
            Some("0x0000000000000011110000000000000000000000".parse().unwrap())
        );
        assert_eq!(bundle.transactions[0].value, Some("0x1111111".parse().unwrap()));
        assert_eq!(bundle.transactions[0].max_priority_fee_per_gas, Some(1000000000));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn serde_call_response_revert_data() {
        let s = r#"{"error":"execution reverted","revertData":"0x82b42900"}"#;
        let response = serde_json::from_str::<EthCallResponse>(s).unwrap();
        assert_eq!(response.revert_data, Some(Bytes::from_static(&[0x82, 0xb4, 0x29, 0x00])));
        assert_eq!(serde_json::to_string(&response).unwrap(), s);

        let s = r#"{"error":"execution reverted"}"#;
        let response = serde_json::from_str::<EthCallResponse>(s).unwrap();
        assert_eq!(response.revert_data, None);
        assert_eq!(serde_json::to_string(&response).unwrap(), s);

        let s = r#"{"error":{"message":"execution reverted","data":"0x82b42900"}}"#;
        let response = serde_json::from_str::<EthCallResponse>(s).unwrap();
        assert_eq!(response.error.as_deref(), Some("execution reverted"));
        assert_eq!(response.revert_data, Some(Bytes::from_static(&[0x82, 0xb4, 0x29, 0x00])));
    }
}
