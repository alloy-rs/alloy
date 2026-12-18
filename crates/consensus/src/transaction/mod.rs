//! Transaction types.

use crate::Signed;
use alloc::{borrow::Cow, vec::Vec};
use alloy_eips::{eip2930::AccessList, eip4844::DATA_GAS_PER_BLOB, eip7702::SignedAuthorization};
use alloy_primitives::{keccak256, Address, Bytes, ChainId, Selector, TxHash, TxKind, B256, U256};
use auto_impl::auto_impl;
use core::{any, fmt};

mod eip1559;
pub use eip1559::TxEip1559;

mod eip2930;
pub use eip2930::TxEip2930;

mod eip7702;
pub use eip7702::TxEip7702;

/// Standalone [EIP-8141] frame transaction type.
///
/// This deliberately does not extend Alloy's general transaction-envelope enums.
///
/// [EIP-8141]: https://eips.ethereum.org/EIPS/eip-8141
pub mod eip8141;
pub use eip8141::{TxEip8141, TxEip8141ValidationError, TxEip8141Variant, TxEip8141WithSidecar};

mod envelope;
#[cfg(all(feature = "serde", feature = "serde-bincode-compat"))]
pub use envelope::serde_bincode_compat as envelope_serde_bincode_compat;
pub use envelope::{EthereumTxEnvelope, TxEnvelope, TxType};

#[cfg(feature = "serde")]
mod tagged_entries;
#[cfg(feature = "serde")]
pub use tagged_entries::TaggedEntries;

/// [EIP-4844] constants, helpers, and types.
pub mod eip4844;
pub use eip4844::{TxEip4844, TxEip4844Variant, TxEip4844WithSidecar};

mod eip4844_sidecar;
#[cfg(feature = "kzg")]
pub use eip4844_sidecar::BlobTransactionValidationError;
pub use eip4844_sidecar::TxEip4844Sidecar;

// Re-export 4844 helpers.
pub use alloy_eips::eip4844::{
    builder::{SidecarBuilder, SidecarCoder, SimpleCoder},
    utils as eip4844_utils, Blob, BlobTransactionSidecar, Bytes48,
};

pub mod pooled;
pub use pooled::PooledTransaction;

/// Re-export for convenience
pub use either::Either;

mod legacy;
pub use legacy::{from_eip155_value, to_eip155_value, TxLegacy};

mod rlp;
#[doc(hidden)]
pub use rlp::{RlpEcdsaDecodableTx, RlpEcdsaEncodableTx, RlpEcdsaTx};

mod typed;
pub use typed::{EthereumTypedTransaction, TypedTransaction};

mod tx_type;

mod delegate;
pub(crate) use delegate::delegate_transaction;

mod meta;
pub use meta::{TransactionInfo, TransactionMeta};

mod recovered;
pub use recovered::{Recovered, SignerRecoverable};

mod hashable;
pub use hashable::TxHashable;

#[cfg(feature = "serde")]
pub use legacy::{signed_legacy_serde, untagged_legacy_serde};

/// Bincode-compatible serde implementations for transaction types.
#[cfg(all(feature = "serde", feature = "serde-bincode-compat"))]
pub mod serde_bincode_compat {
    pub use super::{
        eip1559::serde_bincode_compat::*, eip2930::serde_bincode_compat::*,
        eip7702::serde_bincode_compat::*, eip8141::serde_bincode_compat::*,
        envelope::serde_bincode_compat::*, legacy::serde_bincode_compat::*,
        typed::serde_bincode_compat::*,
    };
}

use alloy_eips::Typed2718;

/// Represents a minimal EVM transaction.
/// Currently, EIP-1559, EIP-4844, and EIP-7702 support dynamic fees.
/// We call these transactions "dynamic fee transactions".
/// We call non dynamic fee transactions(EIP-155, EIP-2930) "legacy fee transactions".
#[doc(alias = "Tx")]
#[auto_impl::auto_impl(&, Arc)]
pub trait Transaction: Typed2718 + fmt::Debug + any::Any + Send + Sync + 'static {
    /// Get `chain_id`.
    fn chain_id(&self) -> Option<ChainId>;

    /// Get `nonce`.
    fn nonce(&self) -> u64;

    /// Get `gas_limit`.
    ///
    /// Under [EIP-8037](https://eips.ethereum.org/EIPS/eip-8037) this single limit funds both execution
    /// and state gas via the reservoir model.
    fn gas_limit(&self) -> u64;

    /// Get `gas_price`.
    fn gas_price(&self) -> Option<u128>;

    /// For dynamic fee transactions returns the maximum fee per gas the caller is willing to pay.
    ///
    /// For legacy fee transactions this is `gas_price`.
    ///
    /// This is also commonly referred to as the "Gas Fee Cap".
    ///
    /// [`TxEip8141`] derives a compatibility estimate from its shared total fee budget;
    /// it has no signed per-gas fee cap. See that type's documentation for pricing limits.
    fn max_fee_per_gas(&self) -> u128;

    /// For dynamic fee transactions returns the maximum priority fee per gas the caller is willing
    /// to pay to the block author.
    ///
    /// This will return `None` for legacy fee transactions
    fn max_priority_fee_per_gas(&self) -> Option<u128>;

    /// Max fee per blob gas for EIP-4844 transaction.
    ///
    /// Returns `None` for non-eip4844 transactions.
    ///
    /// This is also commonly referred to as the "Blob Gas Fee Cap".
    fn max_fee_per_blob_gas(&self) -> Option<u128>;

    /// Return the max priority fee per gas if the transaction is a dynamic fee transaction, and
    /// otherwise return the gas price.
    ///
    /// # Warning
    ///
    /// This is different than the `max_priority_fee_per_gas` method, which returns `None` for
    /// legacy fee transactions.
    fn priority_fee_or_price(&self) -> u128;

    /// Returns the effective gas price for the given base fee.
    ///
    /// If the transaction is a legacy fee transaction, the gas price is returned.
    ///
    /// Implementations with shared fee budgets, such as [`TxEip8141`], can only provide a
    /// compatibility estimate here. This interface has no blob base fee or charged gas input;
    /// it does not in general determine protocol `GASPRICE` or a realized receipt price.
    fn effective_gas_price(&self, base_fee: Option<u64>) -> u128;

    /// Returns the effective tip for this transaction.
    ///
    /// For dynamic fee transactions: `min(max_fee_per_gas - base_fee, max_priority_fee_per_gas)`.
    /// For legacy fee transactions: `gas_price - base_fee`.
    ///
    /// Returns `None` if the per-gas cap is below the base fee. For [`TxEip8141`] this is a
    /// compatibility estimate ignoring blob charges and settlement gas usage; `Some` does not
    /// establish affordability of the shared budget at the block's base fees.
    fn effective_tip_per_gas(&self, base_fee: u64) -> Option<u128> {
        let base_fee = base_fee as u128;

        let max_fee_per_gas = self.max_fee_per_gas();

        // Check if max_fee_per_gas is less than base_fee
        if max_fee_per_gas < base_fee {
            return None;
        }

        // Calculate the difference between max_fee_per_gas and base_fee
        let fee = max_fee_per_gas - base_fee;

        // Compare the fee with max_priority_fee_per_gas (or gas price for legacy fee transactions)
        self.max_priority_fee_per_gas()
            .map_or(Some(fee), |priority_fee| Some(fee.min(priority_fee)))
    }

    /// Returns `true` if the transaction supports dynamic fees.
    fn is_dynamic_fee(&self) -> bool;

    /// Returns the transaction kind.
    fn kind(&self) -> TxKind;

    /// Returns true if the transaction is a contract creation.
    /// We don't provide a default implementation via `kind` as it copies the 21-byte
    /// [`TxKind`] for this simple check. A proper implementation shouldn't allocate.
    fn is_create(&self) -> bool;

    /// Get the transaction's address of the contract that will be called, or the address that will
    /// receive the transfer.
    ///
    /// Returns `None` if this is a `CREATE` transaction.
    fn to(&self) -> Option<Address> {
        self.kind().into_to()
    }

    /// Get `value`.
    fn value(&self) -> U256;

    /// Get `data`.
    fn input(&self) -> &Bytes;

    /// Returns the first 4bytes of the calldata for a function call.
    ///
    /// The selector specifies the function to be called.
    fn function_selector(&self) -> Option<&Selector> {
        if self.kind().is_call() {
            self.input().get(..4).and_then(|s| TryFrom::try_from(s).ok())
        } else {
            None
        }
    }

    /// Returns the EIP-2930 `access_list` for the particular transaction type. Returns `None` for
    /// older transaction types.
    fn access_list(&self) -> Option<&AccessList>;

    /// Blob versioned hashes for eip4844 transaction. For previous transaction types this is
    /// `None`.
    fn blob_versioned_hashes(&self) -> Option<&[B256]>;

    /// Returns the number of blobs of this transaction.
    ///
    /// This is convenience function for `len(blob_versioned_hashes)`.
    ///
    /// Returns `None` for non-eip4844 transactions.
    fn blob_count(&self) -> Option<u64> {
        self.blob_versioned_hashes().map(|h| h.len() as u64)
    }

    /// Returns the total gas for all blobs in this transaction.
    ///
    /// Returns `None` for non-eip4844 transactions.
    #[inline]
    fn blob_gas_used(&self) -> Option<u64> {
        // SAFETY: we don't expect u64::MAX / DATA_GAS_PER_BLOB hashes in a single transaction
        self.blob_count().map(|blobs| blobs * DATA_GAS_PER_BLOB)
    }

    /// Returns the [`SignedAuthorization`] list of the transaction.
    ///
    /// Returns `None` if this transaction is not EIP-7702.
    fn authorization_list(&self) -> Option<&[SignedAuthorization]>;

    /// Returns the number of [`SignedAuthorization`]s in this transactions
    ///
    /// This is convenience function for `len(authorization_list)`.
    ///
    /// Returns `None` for non-eip7702 transactions.
    fn authorization_count(&self) -> Option<u64> {
        self.authorization_list().map(|auths| auths.len() as u64)
    }
}

/// A typed transaction envelope.
pub trait TransactionEnvelope: Transaction {
    /// The enum of transaction types.
    type TxType: Typed2718;

    /// Returns the transaction type.
    fn tx_type(&self) -> Self::TxType;
}

/// A signable transaction.
///
/// A transaction can have multiple signature types. This is usually
/// [`alloy_primitives::Signature`], however, it may be different for future EIP-2718
/// transaction types, or in other networks. For example, in Optimism, the deposit transaction
/// signature is the unit type `()`.
#[doc(alias = "SignableTx", alias = "TxSignable")]
pub trait SignableTransaction<Signature>: Transaction {
    /// Sets `chain_id`.
    ///
    /// Prefer [`set_chain_id_checked`](Self::set_chain_id_checked).
    fn set_chain_id(&mut self, chain_id: ChainId);

    /// Set `chain_id` if it is not already set. Checks that the provided `chain_id` matches the
    /// existing `chain_id` if it is already set, returning `false` if they do not match.
    fn set_chain_id_checked(&mut self, chain_id: ChainId) -> bool {
        match self.chain_id() {
            Some(tx_chain_id) => {
                if tx_chain_id != chain_id {
                    return false;
                }
                // Chain ID already matches, no need to set it again
            }
            None => {
                self.set_chain_id(chain_id);
            }
        }
        true
    }

    /// RLP-encodes the transaction for signing.
    fn encode_for_signing(&self, out: &mut dyn alloy_rlp::BufMut);

    /// Returns the length of the RLP-encoded transaction for signing.
    fn payload_len_for_signature(&self) -> usize;

    /// RLP-encodes the transaction for signing it. Used to calculate `signature_hash`.
    ///
    /// See [`SignableTransaction::encode_for_signing`].
    fn encoded_for_signing(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(self.payload_len_for_signature());
        self.encode_for_signing(&mut buf);
        buf
    }

    /// Calculate the signing hash for the transaction.
    fn signature_hash(&self) -> B256 {
        keccak256(self.encoded_for_signing())
    }

    /// Convert to a [`Signed`] object.
    fn into_signed(self, signature: Signature) -> Signed<Self, Signature>
    where
        Self: Sized,
    {
        Signed::new_unhashed(self, signature)
    }
}

#[cfg(feature = "serde")]
impl<T: Transaction> Transaction for alloy_serde::WithOtherFields<T> {
    delegate_transaction!(self => &self.inner);
}

impl<L, R> Transaction for either::Either<L, R>
where
    L: Transaction,
    R: Transaction,
{
    delegate_transaction!(self => match Self::Left, Self::Right);
}

/// Trait for types that provide access to a transaction hash reference.
///
/// This trait is implemented by types that contain or can provide a reference to a
/// transaction hash ([`TxHash`]). It provides a standard interface for accessing
/// transaction hashes without requiring ownership.
#[auto_impl(&, &mut, Box)]
pub trait TxHashRef {
    /// Returns a reference to the transaction hash.
    ///
    /// This assumes the implementing type already owns or has computed the transaction hash.
    fn tx_hash(&self) -> &TxHash;
}

impl<T: TxHashRef> TxHashRef for Recovered<T> {
    fn tx_hash(&self) -> &TxHash {
        self.inner().tx_hash()
    }
}

impl<T: TxHashRef> TxHashRef for alloy_eips::eip2718::WithEncoded<T> {
    fn tx_hash(&self) -> &TxHash {
        self.value().tx_hash()
    }
}

impl<T: TxHashRef + Clone> TxHashRef for Cow<'_, T> {
    fn tx_hash(&self) -> &TxHash {
        (**self).tx_hash()
    }
}

#[cfg(all(test, feature = "serde"))]
mod tests {
    use crate::{Signed, TransactionEnvelope, TxEip1559, TxEip2930, TxEnvelope, TxType};
    use alloy_primitives::Signature;
    use serde::{Serialize, Serializer};

    #[test]
    fn test_flatten_only_envelope() {
        #[derive(Debug, Clone, TransactionEnvelope)]
        #[envelope(alloy_consensus = crate, tx_type_name = WrapperTxType)]
        enum Wrapper {
            #[envelope(flatten)]
            Ethereum(TxEnvelope),
        }

        let tx: TxEnvelope = Signed::new_unhashed(
            TxEip1559 { chain_id: 1, gas_limit: 21000, ..Default::default() },
            Signature::new(Default::default(), Default::default(), Default::default()),
        )
        .into();

        let json = serde_json::to_string(&tx).unwrap();
        assert_eq!(serde_json::to_string(&Wrapper::Ethereum(tx.clone())).unwrap(), json);
        let Wrapper::Ethereum(decoded) = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, tx);

        // An envelope with flattened variants always buffers its input.
        let fields = json.strip_prefix(r#"{"type":"0x2","#).unwrap().strip_suffix('}').unwrap();
        let Wrapper::Ethereum(decoded) =
            serde_json::from_str(&format!(r#"{{{fields},"type":"0x2"}}"#)).unwrap();
        assert_eq!(decoded, tx);

        let decode_error = |json: &str| {
            let err = serde_json::from_str::<Wrapper>(json).unwrap_err().to_string();
            err.split(" at line ").next().unwrap().to_string()
        };
        // `2` is the position of the EIP-1559 variant of the flattened envelope.
        assert_eq!(
            decode_error(&format!(r#"{{"type":2,{fields}}}"#)),
            "invalid type: integer `2`, expected variant identifier"
        );
        // The error is the one of the wrapper's own tagged variants, of which there are none.
        assert_eq!(
            decode_error(&format!(r#"{{"type":"0x2",{fields},"type":"0x2"}}"#)),
            "unknown variant `0x2`, there are no variants"
        );
    }

    #[test]
    fn test_envelope_item_names() {
        // Names the generated serde code could use for its own items.
        type Tag = Signed<TxEip1559>;

        #[derive(Debug, Clone, TransactionEnvelope)]
        #[envelope(alloy_consensus = crate, tx_type_name = TypedNamesTxType)]
        enum TypedNames {
            #[envelope(ty = 10)]
            Tag(Tag),
        }

        #[derive(Debug, Clone, TransactionEnvelope)]
        #[envelope(alloy_consensus = crate, tx_type_name = FlattenedNamesTxType)]
        enum FlattenedNames {
            #[envelope(flatten)]
            Failed(TxEnvelope),
        }

        #[derive(Debug, Clone, TransactionEnvelope)]
        #[envelope(alloy_consensus = crate, tx_type_name = GenericNamesTxType)]
        enum GenericNames<M, A> {
            #[envelope(ty = 10)]
            First(Signed<M>),
            #[envelope(ty = 11)]
            Second(Signed<A>),
        }

        let tx = Signed::new_unhashed(
            TxEip1559::default(),
            Signature::new(Default::default(), Default::default(), Default::default()),
        );
        let json = serde_json::to_string(&TypedNames::Tag(tx.clone())).unwrap();
        let TypedNames::Tag(decoded) = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, tx);

        let json = serde_json::to_string(&TxEnvelope::from(tx.clone())).unwrap();
        let FlattenedNames::Failed(decoded) = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, tx.clone().into());

        let json = serde_json::to_string(&GenericNames::<TxEip1559, TxEip1559>::Second(tx.clone()))
            .unwrap();
        let GenericNames::<TxEip1559, TxEip1559>::Second(decoded) =
            serde_json::from_str(&json).unwrap()
        else {
            panic!("decoded the other variant")
        };
        assert_eq!(decoded, tx);
    }

    #[test]
    fn test_serde_attributed_variants_ignore_type_position() {
        #[derive(Debug, Clone, TransactionEnvelope)]
        #[envelope(alloy_consensus = crate, tx_type_name = AliasedTxType)]
        enum Aliased {
            #[envelope(ty = 10)]
            #[serde(alias = "0xb")]
            First(Signed<TxEip1559>),
            #[envelope(ty = 11)]
            Second(Signed<TxEip1559>),
        }

        #[derive(Debug, Clone, TransactionEnvelope)]
        #[envelope(alloy_consensus = crate, tx_type_name = FallbackTxType)]
        enum Fallback {
            #[envelope(ty = 10)]
            Typed(Signed<TxEip1559>),
            #[envelope(ty = 11)]
            #[serde(untagged)]
            Untagged(Signed<TxEip2930>),
        }

        let signature = Signature::new(Default::default(), Default::default(), Default::default());
        let tx = Signed::new_unhashed(TxEip1559::default(), signature);
        let json = serde_json::to_string(&Aliased::Second(tx.clone())).unwrap();
        let fields = json.strip_prefix(r#"{"type":"0xb","#).unwrap().strip_suffix('}').unwrap();
        // serde matches a tag against the variants in the order they are declared.
        let expected = Aliased::First(tx);
        assert_eq!(serde_json::from_str::<Aliased>(&json).unwrap(), expected);
        assert_eq!(
            serde_json::from_str::<Aliased>(&format!(r#"{{{fields},"type":"0xb"}}"#)).unwrap(),
            expected
        );

        // An object that is no `Typed` transaction falls back to the untagged variant.
        let tx = Signed::new_unhashed(TxEip2930::default(), signature);
        let json = serde_json::to_string(&tx).unwrap();
        let fields = json.strip_prefix('{').unwrap().strip_suffix('}').unwrap();
        let expected = Fallback::Untagged(tx);
        assert_eq!(
            serde_json::from_str::<Fallback>(&format!(r#"{{"type":"0xa",{fields}}}"#)).unwrap(),
            expected
        );
        assert_eq!(
            serde_json::from_str::<Fallback>(&format!(r#"{{{fields},"type":"0xa"}}"#)).unwrap(),
            expected
        );
    }

    #[test]
    fn test_custom_envelope() {
        fn serialize_with<S: Serializer>(
            tx: &Signed<TxEip1559>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            #[derive(Serialize)]
            struct WithExtra<'a> {
                #[serde(flatten)]
                inner: &'a Signed<TxEip1559>,
                extra: &'a str,
            }
            WithExtra { inner: tx, extra: "extra" }.serialize(serializer)
        }

        #[derive(Debug, Clone, TransactionEnvelope)]
        #[envelope(alloy_consensus = crate, tx_type_name = MyTxType)]
        enum MyEnvelope {
            #[envelope(flatten)]
            Ethereum(TxEnvelope),
            #[envelope(ty = 10)]
            MyTx(Signed<TxEip1559>),
            #[envelope(ty = 11)]
            #[serde(serialize_with = "serialize_with")]
            AnotherMyTx(Signed<TxEip1559>),
        }

        assert_eq!(u8::from(MyTxType::Ethereum(TxType::Eip1559)), 2);
        assert_eq!(u8::from(MyTxType::MyTx), 10);
        assert_eq!(MyTxType::try_from(2u8).unwrap(), MyTxType::Ethereum(TxType::Eip1559));
        assert_eq!(MyTxType::try_from(10u8).unwrap(), MyTxType::MyTx);

        let tx = Signed::new_unhashed(
            TxEip1559 {
                chain_id: 1,
                gas_limit: 21000,
                max_fee_per_gas: 1000,
                max_priority_fee_per_gas: 1000,
                ..Default::default()
            },
            Signature::new(Default::default(), Default::default(), Default::default()),
        );

        let my_tx = serde_json::to_string(&MyEnvelope::MyTx(tx.clone())).unwrap();
        let another_my_tx = serde_json::to_string(&MyEnvelope::AnotherMyTx(tx)).unwrap();

        assert_eq!(
            my_tx,
            r#"{"type":"0xa","chainId":"0x1","nonce":"0x0","gas":"0x5208","maxFeePerGas":"0x3e8","maxPriorityFeePerGas":"0x3e8","to":null,"value":"0x0","accessList":[],"input":"0x","r":"0x0","s":"0x0","yParity":"0x0","v":"0x0","hash":"0x2eaaca5609601faae806f5147abb8f51ae91cba12604bedc23a16f2776d5a97b"}"#
        );
        assert_eq!(
            another_my_tx,
            r#"{"type":"0xb","chainId":"0x1","nonce":"0x0","gas":"0x5208","maxFeePerGas":"0x3e8","maxPriorityFeePerGas":"0x3e8","to":null,"value":"0x0","accessList":[],"input":"0x","r":"0x0","s":"0x0","yParity":"0x0","v":"0x0","hash":"0x2eaaca5609601faae806f5147abb8f51ae91cba12604bedc23a16f2776d5a97b","extra":"extra"}"#
        );
    }
}

/// Regression coverage for the `fallback_decode_arms` fix in `alloy-tx-macros`
/// (`crates/tx-macros/src/expand.rs`): `#[envelope(flatten)]` composes another
/// `TransactionEnvelope`-derived type into a larger envelope, and that flattened variant may be
/// the *only* place a legacy transaction is reachable from (as below: `MyEnvelope` declares no
/// `#[envelope(ty = 0)]` variant of its own). A fix that restricts `fallback_decode` to
/// `ProcessedVariant::is_legacy()` alone -- dropping `Flattened` variants outright -- would
/// silently break decoding of untagged legacy transactions for every envelope built this way.
/// The correct restriction (mirroring `generate_untagged_variants`'s serde untagged path, which
/// tries flattened variants and the legacy variant, and only those) keeps `Flattened` variants
/// eligible for fallback decode alongside the legacy variant.
#[cfg(test)]
mod flatten_decode_tests {
    use crate::{
        SignableTransaction, Signed, TransactionEnvelope, TxEip1559, TxEnvelope, TxLegacy,
    };
    use alloc::vec;
    use alloy_eips::eip2718::{Decodable2718, Eip2718Error, Encodable2718};
    use alloy_primitives::{Address, Signature, U256};

    #[derive(Debug, Clone, TransactionEnvelope)]
    #[envelope(alloy_consensus = crate, tx_type_name = MyTxType)]
    enum MyEnvelope {
        #[envelope(flatten)]
        Ethereum(TxEnvelope),
        #[envelope(ty = 10)]
        MyTx(Signed<TxEip1559>),
    }

    #[test]
    fn flattened_variant_still_decodes_untagged_legacy() {
        let legacy = TxLegacy {
            chain_id: None,
            nonce: 2,
            gas_limit: 1_000_000,
            gas_price: 10_000_000_000,
            to: Address::left_padding_from(&[6]).into(),
            value: U256::from(7_u64),
            ..Default::default()
        }
        .into_signed(Signature::test_signature().with_parity(true));

        let ethereum_envelope: TxEnvelope = legacy.into();
        let encoded = ethereum_envelope.encoded_2718();
        // Sanity: legacy transactions have no EIP-2718 type-byte prefix on the wire, so decoding
        // this necessarily goes through `fallback_decode`, not `typed_decode`.
        assert!(encoded[0] >= 0xc0);

        let my_envelope = MyEnvelope::decode_2718_exact(&encoded)
            .expect("untagged legacy tx must still decode through the flattened variant");
        match my_envelope {
            MyEnvelope::Ethereum(TxEnvelope::Legacy(_)) => {}
            other => panic!("expected Ethereum(Legacy(..)), got {other:?}"),
        }
    }

    #[test]
    fn flattened_variant_rejects_tagged_legacy() {
        let legacy = TxLegacy {
            chain_id: None,
            nonce: 2,
            gas_limit: 1_000_000,
            gas_price: 10_000_000_000,
            to: Address::left_padding_from(&[6]).into(),
            value: U256::from(7_u64),
            ..Default::default()
        }
        .into_signed(Signature::test_signature().with_parity(true));

        let ethereum_envelope: TxEnvelope = legacy.into();
        let mut tagged = vec![0x00];
        tagged.extend_from_slice(&ethereum_envelope.encoded_2718());

        // `MyTxType::try_from(0)` resolves to the flattened `Ethereum(TxType::Legacy)` variant, so
        // the literal `0x00` type byte is dispatched to the inner envelope's `typed_decode`,
        // which must reject it just like the top-level `TxEnvelope` does.
        assert!(matches!(
            MyEnvelope::decode_2718_exact(&tagged),
            Err(Eip2718Error::UnexpectedType(0))
        ));
    }
}
