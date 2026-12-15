//! RPC types for transactions

use alloy_consensus::{
    EthereumTxEnvelope, EthereumTypedTransaction, Signed, TxEip1559, TxEip2930, TxEip4844,
    TxEip4844Variant, TxEip7702, TxEnvelope, TxLegacy, Typed2718,
};
use alloy_eips::eip2718::Encodable2718;
use alloy_network_primitives::TransactionResponse;
use alloy_primitives::{Address, BlockHash, Bytes, ChainId, TxKind, B256, U256};

use alloy_consensus::transaction::Recovered;
pub use alloy_consensus::{
    transaction::TransactionInfo, BlobTransactionSidecar, BlobTransactionSidecarEip7594, Receipt,
    ReceiptEnvelope, ReceiptWithBloom, Transaction as TransactionTrait,
};
pub use alloy_consensus_any::AnyReceiptEnvelope;
pub use alloy_eips::{
    eip2930::{AccessList, AccessListItem, AccessListResult},
    eip7702::{Authorization, SignedAuthorization},
};

mod error;
pub use error::ConversionError;

mod receipt;
pub use receipt::TransactionReceipt;

pub mod request;
pub use request::{FillTransaction, TransactionInput, TransactionInputKind, TransactionRequest};

/// Serde-bincode-compat
#[cfg(all(feature = "serde", feature = "serde-bincode-compat"))]
pub mod serde_bincode_compat {
    pub use super::request::serde_bincode_compat::*;
}

/// Transaction object used in RPC.
///
/// This represents a transaction in RPC format (`eth_getTransactionByHash`) and contains the full
/// transaction object and additional block metadata if the transaction has been mined.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(all(any(test, feature = "arbitrary"), feature = "k256"), derive(arbitrary::Arbitrary))]
#[cfg_attr(
    feature = "serde",
    serde(
        try_from = "tx_serde::TransactionSerdeHelper<T>",
        bound = "T: TransactionTrait + Clone + serde::Serialize + serde::de::DeserializeOwned"
    )
)]
#[doc(alias = "Tx")]
pub struct Transaction<T = TxEnvelope> {
    /// The inner transaction object
    pub inner: Recovered<T>,

    /// Hash of block where transaction was included, `None` if pending
    pub block_hash: Option<BlockHash>,

    /// Number of block where transaction was included, `None` if pending
    pub block_number: Option<u64>,

    /// Transaction Index
    pub transaction_index: Option<u64>,

    /// Deprecated effective gas price value.
    pub effective_gas_price: Option<u128>,

    /// The Unix block_timestamp (in seconds) when the block containing this transaction was mined.
    ///
    /// `None` if the transaction is pending.
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub block_timestamp: Option<u64>,
}

impl<T> Default for Transaction<T>
where
    T: Default,
{
    fn default() -> Self {
        Self {
            inner: Recovered::new_unchecked(Default::default(), Default::default()),
            block_hash: Default::default(),
            block_number: Default::default(),
            transaction_index: Default::default(),
            effective_gas_price: Default::default(),
            block_timestamp: Default::default(),
        }
    }
}

impl<T> Transaction<T> {
    /// Consumes the type and returns the wrapped transaction.
    pub fn into_inner(self) -> T {
        self.inner.into_inner()
    }

    /// Consumes the type and returns a [`Recovered`] transaction with the sender
    pub fn into_recovered(self) -> Recovered<T> {
        self.inner
    }

    /// Returns a `Recovered<&T>` with the transaction and the sender.
    pub const fn as_recovered(&self) -> Recovered<&T> {
        self.inner.as_recovered_ref()
    }

    /// Converts the transaction type to the given alternative that is `From<T>`
    pub fn convert<U>(self) -> Transaction<U>
    where
        U: From<T>,
    {
        self.map(U::from)
    }

    /// Converts the transaction to the given alternative that is `TryFrom<T>`
    ///
    /// Returns the transaction with the new transaction type if all conversions were successful.
    pub fn try_convert<U>(self) -> Result<Transaction<U>, U::Error>
    where
        U: TryFrom<T>,
    {
        self.try_map(U::try_from)
    }

    /// Applies the given closure to the inner transaction type.
    pub fn map<Tx>(self, f: impl FnOnce(T) -> Tx) -> Transaction<Tx> {
        let Self {
            inner,
            block_hash,
            block_number,
            transaction_index,
            effective_gas_price,
            block_timestamp,
        } = self;
        Transaction {
            inner: inner.map(f),
            block_hash,
            block_number,
            transaction_index,
            effective_gas_price,
            block_timestamp,
        }
    }

    /// Applies the given fallible closure to the inner transactions.
    pub fn try_map<Tx, E>(self, f: impl FnOnce(T) -> Result<Tx, E>) -> Result<Transaction<Tx>, E> {
        let Self {
            inner,
            block_hash,
            block_number,
            transaction_index,
            effective_gas_price,
            block_timestamp,
        } = self;
        Ok(Transaction {
            inner: inner.try_map(f)?,
            block_hash,
            block_number,
            transaction_index,
            effective_gas_price,
            block_timestamp,
        })
    }
}

impl<T> AsRef<T> for Transaction<T> {
    fn as_ref(&self) -> &T {
        &self.inner
    }
}

impl<T> Transaction<T>
where
    T: TransactionTrait,
{
    /// Returns true if the transaction is a legacy or 2930 transaction.
    pub fn is_legacy_gas(&self) -> bool {
        self.inner.gas_price().is_some()
    }

    /// Converts a consensus `tx` with an additional context `tx_info` into an RPC [`Transaction`].
    ///
    /// The gas price is derived from the transaction's fee helpers. For shared fee budgets
    /// (EIP-8141), this is a compatibility estimate: this context lacks the blob base fee and
    /// charged gas needed for protocol `GASPRICE` and realized receipt pricing, respectively.
    pub fn from_transaction(tx: Recovered<T>, tx_info: TransactionInfo) -> Self {
        let TransactionInfo {
            block_hash,
            block_number,
            index: transaction_index,
            base_fee,
            block_timestamp,
            ..
        } = tx_info;
        let effective_gas_price = base_fee
            .map(|base_fee| {
                tx.effective_tip_per_gas(base_fee)
                    .unwrap_or_default()
                    .saturating_add(base_fee as u128)
            })
            .unwrap_or_else(|| tx.max_fee_per_gas());

        Self {
            inner: tx,
            block_hash,
            block_number,
            transaction_index,
            effective_gas_price: Some(effective_gas_price),
            block_timestamp,
        }
    }
}

impl<T> Transaction<T>
where
    T: TransactionTrait + Encodable2718,
{
    /// Returns the [`TransactionInfo`] for this transaction.
    ///
    /// This contains various metadata about the transaction and block context if available.
    pub fn info(&self) -> TransactionInfo {
        TransactionInfo {
            hash: Some(self.tx_hash()),
            index: self.transaction_index,
            block_hash: self.block_hash,
            block_number: self.block_number,
            // We don't know the base fee of the block when we're constructing this from
            // `Transaction`
            base_fee: None,
            block_timestamp: self.block_timestamp,
        }
    }
}

impl<T> Transaction<T>
where
    T: Into<TransactionRequest>,
{
    /// Converts [Transaction] into [TransactionRequest].
    ///
    /// During this conversion data for [TransactionRequest::sidecar] is not
    /// populated as it is not part of [Transaction].
    pub fn into_request(self) -> TransactionRequest {
        self.inner.into_inner().into()
    }
}

impl<Eip4844> Transaction<EthereumTxEnvelope<Eip4844>> {
    /// Consumes the transaction and returns it as [`Signed`] with [`EthereumTypedTransaction`] as
    /// the transaction type.
    /// Returns an error for frame transactions, which have no outer ECDSA signature.
    pub fn into_signed(
        self,
    ) -> Result<
        Signed<EthereumTypedTransaction<Eip4844>>,
        alloy_consensus::error::ValueError<EthereumTxEnvelope<Eip4844>>,
    >
    where
        EthereumTypedTransaction<Eip4844>: From<Eip4844>,
    {
        self.inner.into_inner().into_signed()
    }

    /// Consumes the transaction and returns it a [`Recovered`] signed [`EthereumTypedTransaction`].
    /// Returns an error for frame transactions, which have no outer ECDSA signature.
    pub fn into_signed_recovered(
        self,
    ) -> Result<
        Recovered<Signed<EthereumTypedTransaction<Eip4844>>>,
        alloy_consensus::error::ValueError<EthereumTxEnvelope<Eip4844>>,
    >
    where
        EthereumTypedTransaction<Eip4844>: From<Eip4844>,
    {
        self.inner.try_map(|tx| tx.into_signed())
    }
}

impl<T> From<&Transaction<T>> for TransactionInfo
where
    T: TransactionTrait + Encodable2718,
{
    fn from(tx: &Transaction<T>) -> Self {
        tx.info()
    }
}

impl<T> From<Transaction<T>> for Recovered<T> {
    fn from(tx: Transaction<T>) -> Self {
        tx.into_recovered()
    }
}

impl<Eip4844> TryFrom<Transaction<EthereumTxEnvelope<Eip4844>>> for Signed<TxLegacy> {
    type Error = ConversionError;

    fn try_from(tx: Transaction<EthereumTxEnvelope<Eip4844>>) -> Result<Self, Self::Error> {
        match tx.inner.into_inner() {
            EthereumTxEnvelope::Legacy(tx) => Ok(tx),
            tx => Err(ConversionError::Custom(format!("expected Legacy, got {}", tx.tx_type()))),
        }
    }
}

impl<Eip4844> TryFrom<Transaction<EthereumTxEnvelope<Eip4844>>> for Signed<TxEip1559> {
    type Error = ConversionError;

    fn try_from(tx: Transaction<EthereumTxEnvelope<Eip4844>>) -> Result<Self, Self::Error> {
        match tx.inner.into_inner() {
            EthereumTxEnvelope::Eip1559(tx) => Ok(tx),
            tx => Err(ConversionError::Custom(format!("expected Eip1559, got {}", tx.tx_type()))),
        }
    }
}

impl<Eip4844> TryFrom<Transaction<EthereumTxEnvelope<Eip4844>>> for Signed<TxEip2930> {
    type Error = ConversionError;

    fn try_from(tx: Transaction<EthereumTxEnvelope<Eip4844>>) -> Result<Self, Self::Error> {
        match tx.inner.into_inner() {
            EthereumTxEnvelope::Eip2930(tx) => Ok(tx),
            tx => Err(ConversionError::Custom(format!("expected Eip2930, got {}", tx.tx_type()))),
        }
    }
}

impl TryFrom<Transaction> for Signed<TxEip4844> {
    type Error = ConversionError;

    fn try_from(tx: Transaction) -> Result<Self, Self::Error> {
        let tx: Signed<TxEip4844Variant> = tx.try_into()?;

        let (tx, sig, hash) = tx.into_parts();

        Ok(Self::new_unchecked(tx.into(), sig, hash))
    }
}

impl TryFrom<Transaction> for Signed<TxEip4844Variant> {
    type Error = ConversionError;

    fn try_from(tx: Transaction) -> Result<Self, Self::Error> {
        match tx.inner.into_inner() {
            TxEnvelope::Eip4844(tx) => Ok(tx),
            tx => Err(ConversionError::Custom(format!(
                "expected TxEip4844Variant, got {}",
                tx.tx_type()
            ))),
        }
    }
}

impl<Eip4844> TryFrom<Transaction<EthereumTxEnvelope<Eip4844>>> for Signed<TxEip7702> {
    type Error = ConversionError;

    fn try_from(tx: Transaction<EthereumTxEnvelope<Eip4844>>) -> Result<Self, Self::Error> {
        match tx.inner.into_inner() {
            EthereumTxEnvelope::Eip7702(tx) => Ok(tx),
            tx => Err(ConversionError::Custom(format!("expected Eip7702, got {}", tx.tx_type()))),
        }
    }
}

impl<Eip4844, Other> From<Transaction<EthereumTxEnvelope<Eip4844>>> for EthereumTxEnvelope<Other>
where
    Self: From<EthereumTxEnvelope<Eip4844>>,
{
    fn from(tx: Transaction<EthereumTxEnvelope<Eip4844>>) -> Self {
        tx.inner.into_inner().into()
    }
}

impl<Eip4844, Other> From<Transaction<EthereumTypedTransaction<Eip4844>>>
    for EthereumTypedTransaction<Other>
where
    Self: From<EthereumTypedTransaction<Eip4844>>,
{
    fn from(tx: Transaction<EthereumTypedTransaction<Eip4844>>) -> Self {
        tx.inner.into_inner().into()
    }
}

impl<Eip4844> TryFrom<Transaction<EthereumTxEnvelope<Eip4844>>>
    for Signed<EthereumTypedTransaction<Eip4844>>
where
    EthereumTypedTransaction<Eip4844>: From<Eip4844>,
{
    type Error = alloy_consensus::error::ValueError<EthereumTxEnvelope<Eip4844>>;

    fn try_from(tx: Transaction<EthereumTxEnvelope<Eip4844>>) -> Result<Self, Self::Error> {
        tx.into_signed()
    }
}

impl<T: TransactionTrait> TransactionTrait for Transaction<T> {
    fn chain_id(&self) -> Option<ChainId> {
        self.inner.chain_id()
    }

    fn nonce(&self) -> u64 {
        self.inner.nonce()
    }

    fn gas_limit(&self) -> u64 {
        self.inner.gas_limit()
    }

    fn gas_price(&self) -> Option<u128> {
        self.inner.gas_price()
    }

    fn max_fee_per_gas(&self) -> u128 {
        self.inner.max_fee_per_gas()
    }

    fn max_priority_fee_per_gas(&self) -> Option<u128> {
        self.inner.max_priority_fee_per_gas()
    }

    fn max_fee_per_blob_gas(&self) -> Option<u128> {
        self.inner.max_fee_per_blob_gas()
    }

    fn priority_fee_or_price(&self) -> u128 {
        self.inner.priority_fee_or_price()
    }

    fn effective_gas_price(&self, base_fee: Option<u64>) -> u128 {
        self.inner.effective_gas_price(base_fee)
    }

    fn effective_tip_per_gas(&self, base_fee: u64) -> Option<u128> {
        self.inner.effective_tip_per_gas(base_fee)
    }

    fn is_dynamic_fee(&self) -> bool {
        self.inner.is_dynamic_fee()
    }

    fn kind(&self) -> TxKind {
        self.inner.kind()
    }

    fn is_create(&self) -> bool {
        self.inner.is_create()
    }

    fn value(&self) -> U256 {
        self.inner.value()
    }

    fn input(&self) -> &Bytes {
        self.inner.input()
    }

    fn access_list(&self) -> Option<&AccessList> {
        self.inner.access_list()
    }

    fn blob_versioned_hashes(&self) -> Option<&[B256]> {
        self.inner.blob_versioned_hashes()
    }

    fn authorization_list(&self) -> Option<&[SignedAuthorization]> {
        self.inner.authorization_list()
    }
}

impl<T: TransactionTrait + Encodable2718> TransactionResponse for Transaction<T> {
    fn tx_hash(&self) -> B256 {
        self.inner.canonical_hash()
    }

    fn block_hash(&self) -> Option<BlockHash> {
        self.block_hash
    }

    fn block_number(&self) -> Option<u64> {
        self.block_number
    }

    fn transaction_index(&self) -> Option<u64> {
        self.transaction_index
    }

    fn from(&self) -> Address {
        self.inner.signer()
    }
}

impl<T: Typed2718> Typed2718 for Transaction<T> {
    fn ty(&self) -> u8 {
        self.inner.ty()
    }
}

#[cfg(feature = "serde")]
mod tx_serde {
    //! Helper module for serializing and deserializing OP [`Transaction`].
    //!
    //! This is needed because we might need to deserialize the `gasPrice` field into both
    //! [`crate::Transaction::effective_gas_price`] and [`alloy_consensus::TxLegacy::gas_price`].
    //!
    //! Additionally, during deserialization this module handles the case where the `gasPrice` field
    //! is larger than `u128::MAX` by saturating it to `u128::MAX`. This is known to happen on
    //! some networks.
    //!
    //! See <https://github.com/alloy-rs/alloy/issues/2842> for example.

    use super::*;
    use alloy_primitives::U256;
    use serde::{Deserialize, Serialize};

    /// Helper struct which will be flattened into the transaction and will only contain `gasPrice`
    /// field if inner [`TxEnvelope`] did not consume it.
    #[derive(Serialize, Deserialize)]
    struct MaybeGasPrice {
        #[serde(default, rename = "gasPrice", skip_serializing_if = "Option::is_none")]
        pub effective_gas_price: Option<U256>,
    }

    /// Serializes with `T = &Inner` to avoid cloning the transaction, deserializes with an owned
    /// `T`.
    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub(crate) struct TransactionSerdeHelper<T> {
        #[serde(flatten)]
        inner: T,
        #[serde(default)]
        block_hash: Option<BlockHash>,
        #[serde(default, with = "alloy_serde::quantity::opt")]
        block_number: Option<u64>,
        #[serde(default, with = "alloy_serde::quantity::opt")]
        transaction_index: Option<u64>,
        /// Sender
        from: Address,

        #[serde(flatten)]
        gas_price: MaybeGasPrice,
        #[serde(
            default,
            with = "alloy_serde::quantity::opt",
            skip_serializing_if = "Option::is_none"
        )]
        block_timestamp: Option<u64>,
    }

    impl<T: TransactionTrait + Serialize> Serialize for Transaction<T> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let inner = self.inner.inner();

            // If inner transaction has its own `gasPrice` don't serialize it in the helper.
            let effective_gas_price = if inner.gas_price().is_none() {
                self.effective_gas_price.map(U256::from)
            } else {
                None
            };

            TransactionSerdeHelper {
                inner,
                block_hash: self.block_hash,
                block_number: self.block_number,
                transaction_index: self.transaction_index,
                from: self.inner.signer(),
                gas_price: MaybeGasPrice { effective_gas_price },
                block_timestamp: self.block_timestamp,
            }
            .serialize(serializer)
        }
    }

    impl<T: TransactionTrait> TryFrom<TransactionSerdeHelper<T>> for Transaction<T> {
        type Error = serde_json::Error;

        fn try_from(value: TransactionSerdeHelper<T>) -> Result<Self, Self::Error> {
            let TransactionSerdeHelper {
                inner,
                block_hash,
                block_number,
                transaction_index,
                from,
                gas_price,
                block_timestamp,
            } = value;

            // Try to get `gasPrice` field from inner envelope or from `MaybeGasPrice` (making
            // sure to saturate when converting to u128), otherwise return error.
            let effective_gas_price = inner
                .gas_price()
                .or_else(|| gas_price.effective_gas_price.map(|g| g.saturating_to()));

            Ok(Self {
                inner: Recovered::new_unchecked(inner, from),
                block_hash,
                block_number,
                transaction_index,
                effective_gas_price,
                block_timestamp,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_transaction_saturates_full_width_frame_fee_estimate() {
        use alloy_consensus::TxEip8141;
        use alloy_eips::eip8141::Frame;
        use alloy_primitives::U256;

        let mut tx = TxEip8141 { frames: vec![Frame::default()], ..Default::default() };
        tx.fees.max_fee = (U256::from(u128::MAX) + U256::from(1)) * U256::from(tx.gas_limit());
        tx.fees.max_priority_fee_per_gas = U256::MAX;
        let expected = tx.effective_gas_price(Some(1));
        let expected_hash = tx.tx_hash();
        assert_ne!(tx.trie_hash(), expected_hash);
        assert_eq!(tx.effective_tip_per_gas(1), Some(u128::MAX));
        let rpc = Transaction::from_transaction(
            Recovered::new_unchecked(tx, Address::ZERO),
            TransactionInfo::default().with_base_fee(1),
        );
        assert_eq!(rpc.effective_gas_price, Some(expected));
        assert_eq!(expected, u128::MAX);
        assert_eq!(rpc.effective_tip_per_gas(1), Some(u128::MAX));
        assert_eq!(rpc.tx_hash(), expected_hash);
    }

    #[test]
    fn from_transaction_preserves_ordinary_fee_prices() {
        use alloy_consensus::{TxEip1559, TxLegacy};

        for (base, expected) in [(None, 100), (Some(80), 90), (Some(95), 100), (Some(101), 101)] {
            let info = TransactionInfo { base_fee: base, ..Default::default() };
            let tx = TxEip1559 {
                max_fee_per_gas: 100,
                max_priority_fee_per_gas: 10,
                ..Default::default()
            };
            let rpc =
                Transaction::from_transaction(Recovered::new_unchecked(tx, Address::ZERO), info);
            assert_eq!(rpc.effective_gas_price, Some(expected));
            let tx = TxLegacy { gas_price: 100, ..Default::default() };
            let rpc =
                Transaction::from_transaction(Recovered::new_unchecked(tx, Address::ZERO), info);
            assert_eq!(rpc.effective_gas_price, Some(base.map_or(100, |b| u128::from(b).max(100))));
        }
        let tx = TxEip1559 {
            max_fee_per_gas: u128::MAX,
            max_priority_fee_per_gas: u128::MAX,
            ..Default::default()
        };
        let rpc = Transaction::from_transaction(
            Recovered::new_unchecked(tx, Address::ZERO),
            TransactionInfo::default().with_base_fee(u64::MAX),
        );
        assert_eq!(rpc.effective_gas_price, Some(u128::MAX));
    }

    #[allow(unused)]
    fn assert_convert_into_envelope(tx: Transaction) -> TxEnvelope {
        tx.into()
    }
    #[allow(unused)]
    fn assert_convert_into_consensus(tx: Transaction) -> EthereumTxEnvelope<TxEip4844> {
        tx.into()
    }

    #[allow(unused)]
    fn assert_convert_into_typed(
        tx: Transaction<EthereumTypedTransaction<TxEip4844>>,
    ) -> EthereumTypedTransaction<TxEip4844> {
        tx.into()
    }

    #[test]
    #[cfg(feature = "serde")]
    fn into_request_legacy() {
        // cast rpc eth_getTransactionByHash
        // 0xe9e91f1ee4b56c0df2e9f06c2b8c27c6076195a88a7b8537ba8313d80e6f124e --rpc-url mainnet
        let rpc_tx = r#"{"blockHash":"0x8e38b4dbf6b11fcc3b9dee84fb7986e29ca0a02cecd8977c161ff7333329681e","blockNumber":"0xf4240","hash":"0xe9e91f1ee4b56c0df2e9f06c2b8c27c6076195a88a7b8537ba8313d80e6f124e","transactionIndex":"0x1","type":"0x0","nonce":"0x43eb","input":"0x","r":"0x3b08715b4403c792b8c7567edea634088bedcd7f60d9352b1f16c69830f3afd5","s":"0x10b9afb67d2ec8b956f0e1dbc07eb79152904f3a7bf789fc869db56320adfe09","chainId":"0x0","v":"0x1c","gas":"0xc350","from":"0x32be343b94f860124dc4fee278fdcbd38c102d88","to":"0xdf190dc7190dfba737d7777a163445b7fff16133","value":"0x6113a84987be800","gasPrice":"0xdf8475800"}"#;

        let tx = serde_json::from_str::<Transaction>(rpc_tx).unwrap();
        let request = tx.into_request();
        assert!(request.gas_price.is_some());
        assert!(request.max_fee_per_gas.is_none());
    }

    #[test]
    #[cfg(feature = "serde")]
    fn into_request_eip1559() {
        // cast rpc eth_getTransactionByHash
        // 0x0e07d8b53ed3d91314c80e53cf25bcde02084939395845cbb625b029d568135c --rpc-url mainnet
        let rpc_tx = r#"{"blockHash":"0x883f974b17ca7b28cb970798d1c80f4d4bb427473dc6d39b2a7fe24edc02902d","blockNumber":"0xe26e6d","hash":"0x0e07d8b53ed3d91314c80e53cf25bcde02084939395845cbb625b029d568135c","accessList":[],"transactionIndex":"0xad","type":"0x2","nonce":"0x16d","input":"0x5ae401dc00000000000000000000000000000000000000000000000000000000628ced5b000000000000000000000000000000000000000000000000000000000000004000000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000000000000000040000000000000000000000000000000000000000000000000000000000000016000000000000000000000000000000000000000000000000000000000000000e442712a6700000000000000000000000000000000000000000000b3ff1489674e11c40000000000000000000000000000000000000000000000000000004a6ed55bbcc18000000000000000000000000000000000000000000000000000000000000000800000000000000000000000003cf412d970474804623bb4e3a42de13f9bca54360000000000000000000000000000000000000000000000000000000000000002000000000000000000000000c02aaa39b223fe8d0a0e5c4f27ead9083c756cc20000000000000000000000003a75941763f31c930b19c041b709742b0b31ebb600000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000412210e8a00000000000000000000000000000000000000000000000000000000","r":"0x7f2153019a74025d83a73effdd91503ceecefac7e35dd933adc1901c875539aa","s":"0x334ab2f714796d13c825fddf12aad01438db3a8152b2fe3ef7827707c25ecab3","chainId":"0x1","v":"0x0","gas":"0x46a02","maxPriorityFeePerGas":"0x59682f00","from":"0x3cf412d970474804623bb4e3a42de13f9bca5436","to":"0x68b3465833fb72a70ecdf485e0e4c7bd8665fc45","maxFeePerGas":"0x7fc1a20a8","value":"0x4a6ed55bbcc180","gasPrice":"0x50101df3a"}"#;

        let tx = serde_json::from_str::<Transaction>(rpc_tx).unwrap();
        let request = tx.into_request();
        assert!(request.gas_price.is_none());
        assert!(request.max_fee_per_gas.is_some());
    }

    #[test]
    #[cfg(feature = "serde")]
    fn serde_tx_from_contract_mod() {
        let rpc_tx = r#"{"hash":"0x018b2331d461a4aeedf6a1f9cc37463377578244e6a35216057a8370714e798f","nonce":"0x1","blockHash":"0x6e4e53d1de650d5a5ebed19b38321db369ef1dc357904284ecf4d89b8834969c","blockNumber":"0x2","transactionIndex":"0x0","from":"0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266","to":"0x5fbdb2315678afecb367f032d93f642f64180aa3","value":"0x0","gasPrice":"0x3a29f0f8","gas":"0x1c9c380","maxFeePerGas":"0xba43b7400","maxPriorityFeePerGas":"0x5f5e100","input":"0xd09de08a","r":"0xd309309a59a49021281cb6bb41d164c96eab4e50f0c1bd24c03ca336e7bc2bb7","s":"0x28a7f089143d0a1355ebeb2a1b9f0e5ad9eca4303021c1400d61bc23c9ac5319","v":"0x0","yParity":"0x0","chainId":"0x7a69","accessList":[],"type":"0x2"}"#;

        let tx = serde_json::from_str::<Transaction>(rpc_tx).unwrap();
        assert_eq!(tx.block_number, Some(2));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn test_gas_price_present() {
        let blob_rpc_tx = r#"{"blockHash":"0x1732a5fe86d54098c431fa4fea34387b650e41dbff65ca554370028172fcdb6a","blockNumber":"0x3","from":"0x7435ed30a8b4aeb0877cef0c6e8cffe834eb865f","gas":"0x186a0","gasPrice":"0x281d620e","maxFeePerGas":"0x281d620e","maxPriorityFeePerGas":"0x1","maxFeePerBlobGas":"0x20000","hash":"0xb0ebf0d8fca6724d5111d0be9ac61f0e7bf174208e0fafcb653f337c72465b83","input":"0xdc4c8669df128318656d6974","nonce":"0x8","to":"0x7dcd17433742f4c0ca53122ab541d0ba67fc27df","transactionIndex":"0x0","value":"0x3","type":"0x3","accessList":[{"address":"0x7dcd17433742f4c0ca53122ab541d0ba67fc27df","storageKeys":["0x0000000000000000000000000000000000000000000000000000000000000000","0x462708a3c1cd03b21605715d090136df64e227f7e7792f74bb1bd7a8288f8801"]}],"chainId":"0xc72dd9d5e883e","blobVersionedHashes":["0x015a4cab4911426699ed34483de6640cf55a568afc5c5edffdcbd8bcd4452f68"],"v":"0x0","r":"0x478385a47075dd6ba56300b623038052a6e4bb03f8cfc53f367712f1c1d3e7de","s":"0x2f79ed9b154b0af2c97ddfc1f4f76e6c17725713b6d44ea922ca4c6bbc20775c","yParity":"0x0"}"#;
        let legacy_rpc_tx = r#"{"blockHash":"0x7e5d03caac4eb2b613ae9c919ef3afcc8ed0e384f31ee746381d3c8739475d2a","blockNumber":"0x4","from":"0x7435ed30a8b4aeb0877cef0c6e8cffe834eb865f","gas":"0x5208","gasPrice":"0x23237dee","hash":"0x3f38cdc805c02e152bfed34471a3a13a786fed436b3aec0c3eca35d23e2cdd2c","input":"0x","nonce":"0xc","to":"0x4dde844b71bcdf95512fb4dc94e84fb67b512ed8","transactionIndex":"0x0","value":"0x1","type":"0x0","chainId":"0xc72dd9d5e883e","v":"0x18e5bb3abd10a0","r":"0x3d61f5d7e93eecd0669a31eb640ab3349e9e5868a44c2be1337c90a893b51990","s":"0xc55f44ba123af37d0e73ed75e578647c3f473805349936f64ea902ea9e03bc7"}"#;

        let blob_tx = serde_json::from_str::<Transaction>(blob_rpc_tx).unwrap();
        assert_eq!(blob_tx.block_number, Some(3));
        assert_eq!(blob_tx.effective_gas_price, Some(0x281d620e));

        let legacy_tx = serde_json::from_str::<Transaction>(legacy_rpc_tx).unwrap();
        assert_eq!(legacy_tx.block_number, Some(4));
        assert_eq!(legacy_tx.effective_gas_price, Some(0x23237dee));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn serialize_gas_price() {
        // Legacy: `gasPrice` comes from the inner transaction.
        let legacy = r#"{"blockHash":"0x7e5d03caac4eb2b613ae9c919ef3afcc8ed0e384f31ee746381d3c8739475d2a","blockNumber":"0x4","transactionIndex":"0x0","from":"0x7435ed30a8b4aeb0877cef0c6e8cffe834eb865f","gas":"0x5208","gasPrice":"0x23237dee","hash":"0x3f38cdc805c02e152bfed34471a3a13a786fed436b3aec0c3eca35d23e2cdd2c","input":"0x","nonce":"0xc","to":"0x4dde844b71bcdf95512fb4dc94e84fb67b512ed8","value":"0x1","type":"0x0","chainId":"0xc72dd9d5e883e","v":"0x18e5bb3abd10a0","r":"0x3d61f5d7e93eecd0669a31eb640ab3349e9e5868a44c2be1337c90a893b51990","s":"0xc55f44ba123af37d0e73ed75e578647c3f473805349936f64ea902ea9e03bc7"}"#;
        let tx = serde_json::from_str::<Transaction>(legacy).unwrap();
        assert_eq!(tx.effective_gas_price, Some(0x23237dee));
        let value = serde_json::to_value(&tx).unwrap();
        assert_eq!(value, serde_json::from_str::<serde_json::Value>(legacy).unwrap());

        // EIP-1559: `gasPrice` is the effective gas price.
        let eip1559 = r#"{"blockHash":"0x883f974b17ca7b28cb970798d1c80f4d4bb427473dc6d39b2a7fe24edc02902d","blockNumber":"0xe26e6d","transactionIndex":"0xad","from":"0x3cf412d970474804623bb4e3a42de13f9bca5436","gas":"0x46a02","gasPrice":"0x50101df3a","maxFeePerGas":"0x7fc1a20a8","maxPriorityFeePerGas":"0x59682f00","hash":"0x0e07d8b53ed3d91314c80e53cf25bcde02084939395845cbb625b029d568135c","input":"0x","nonce":"0x16d","to":"0x68b3465833fb72a70ecdf485e0e4c7bd8665fc45","value":"0x4a6ed55bbcc180","type":"0x2","accessList":[],"chainId":"0x1","v":"0x0","r":"0x7f2153019a74025d83a73effdd91503ceecefac7e35dd933adc1901c875539aa","s":"0x334ab2f714796d13c825fddf12aad01438db3a8152b2fe3ef7827707c25ecab3","yParity":"0x0"}"#;
        let tx = serde_json::from_str::<Transaction>(eip1559).unwrap();
        assert_eq!(tx.effective_gas_price, Some(0x50101df3a));
        let value = serde_json::to_value(&tx).unwrap();
        assert_eq!(value, serde_json::from_str::<serde_json::Value>(eip1559).unwrap());
    }

    // <https://github.com/alloy-rs/alloy/issues/1643>
    #[test]
    #[cfg(feature = "serde")]
    fn deserialize_7702_v() {
        let raw = r#"{"blockHash":"0xb14eac260f0cb7c3bbf4c9ff56034defa4f566780ed3e44b7a79b6365d02887c","blockNumber":"0xb022","from":"0x6d2d4e1c2326a069f36f5d6337470dc26adb7156","gas":"0xf8ac","gasPrice":"0xe07899f","maxFeePerGas":"0xe0789a0","maxPriorityFeePerGas":"0xe078998","hash":"0xadc3f24d05f05f1065debccb1c4b033eaa35917b69b343d88d9062cdf8ecad83","input":"0x","nonce":"0x1a","to":"0x6d2d4e1c2326a069f36f5d6337470dc26adb7156","transactionIndex":"0x0","value":"0x0","type":"0x4","accessList":[],"chainId":"0x1a5ee289c","authorizationList":[{"chainId":"0x1a5ee289c","address":"0x529f773125642b12a44bd543005650989eceaa2a","nonce":"0x1a","v":"0x0","r":"0x9b3de20cf8bd07f3c5c55c38c920c146f081bc5ab4580d0c87786b256cdab3c2","s":"0x74841956f4832bace3c02aed34b8f0a2812450da3728752edbb5b5e1da04497"}],"v":"0x1","r":"0xb3bf7d6877864913bba04d6f93d98009a5af16ee9c12295cd634962a2346b67c","s":"0x31ca4a874afa964ec7643e58c6b56b35b1bcc7698eb1b5e15e61e78b353bd42d","yParity":"0x1"}"#;
        let tx = serde_json::from_str::<Transaction>(raw).unwrap();
        assert!(tx.inner.is_eip7702());
    }
}
