//! Standalone EIP-8141 network wrappers for EIP-7594 blob sidecars.

use super::TxEip8141;
use crate::{transaction::delegate_transaction, Transaction};
use alloy_eips::{
    eip2718::{Decodable2718, Eip2718Error, Eip2718Result, Encodable2718, IsTyped2718},
    eip7594::{Decodable7594, Encodable7594},
    eip8141::FRAME_TX_TYPE,
    Typed2718,
};
use alloy_primitives::{Sealable, B256};
use alloy_rlp::{BufMut, Decodable, Encodable, Header};
use core::fmt;

/// An EIP-8141 frame transaction paired with its EIP-7594 blob sidecar.
///
/// The sidecar is network data and is excluded from the transaction hash. It is encoded after the
/// canonical frame transaction payload when the transaction is propagated over the network.
/// Construction and decoding do not validate blob hashes, sidecar cardinalities, or KZG proofs.
///
/// ```
/// use alloy_consensus::{BlobTransactionSidecarEip7594, TxEip8141, TxEip8141WithSidecar};
/// use alloy_primitives::Sealable;
///
/// let tx = TxEip8141::default();
/// let hash = tx.tx_hash();
/// let pooled = TxEip8141WithSidecar::new(tx, BlobTransactionSidecarEip7594::default());
/// assert_eq!(pooled.hash_slow(), hash);
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TxEip8141WithSidecar<T> {
    /// The canonical EIP-8141 transaction.
    pub tx: TxEip8141,
    /// The EIP-7594 blob sidecar.
    pub sidecar: T,
}

/// The EIP-8141 network representation, with an optional blob sidecar.
///
/// Transactions without blob hashes are propagated in their canonical form. Transactions with
/// blob hashes use the sidecar wrapper. Decoding rejects a form that does not match the
/// transaction's blob hashes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TxEip8141Variant<T> {
    /// A canonical EIP-8141 transaction without a sidecar.
    TxEip8141(TxEip8141),
    /// An EIP-8141 transaction with its network sidecar.
    TxEip8141WithSidecar(TxEip8141WithSidecar<T>),
}

impl<T> TxEip8141Variant<T> {
    /// Returns the canonical transaction.
    pub const fn tx(&self) -> &TxEip8141 {
        match self {
            Self::TxEip8141(tx) => tx,
            Self::TxEip8141WithSidecar(tx) => tx.tx(),
        }
    }

    /// Returns the sidecar, if present.
    pub const fn sidecar(&self) -> Option<&T> {
        match self {
            Self::TxEip8141(_) => None,
            Self::TxEip8141WithSidecar(tx) => Some(tx.sidecar()),
        }
    }

    /// Returns the sidecar mutably, if present.
    pub const fn sidecar_mut(&mut self) -> Option<&mut T> {
        match self {
            Self::TxEip8141(_) => None,
            Self::TxEip8141WithSidecar(tx) => Some(&mut tx.sidecar),
        }
    }
}

impl<T> From<TxEip8141> for TxEip8141Variant<T> {
    fn from(value: TxEip8141) -> Self {
        Self::TxEip8141(value)
    }
}

impl<T> From<TxEip8141WithSidecar<T>> for TxEip8141Variant<T> {
    fn from(value: TxEip8141WithSidecar<T>) -> Self {
        Self::TxEip8141WithSidecar(value)
    }
}

impl<T> Sealable for TxEip8141Variant<T> {
    fn hash_slow(&self) -> B256 {
        self.tx().tx_hash()
    }
}

impl<T> Typed2718 for TxEip8141Variant<T> {
    fn ty(&self) -> u8 {
        FRAME_TX_TYPE
    }
}

impl<T> IsTyped2718 for TxEip8141Variant<T> {
    fn is_type(type_id: u8) -> bool {
        type_id == FRAME_TX_TYPE
    }
}

impl<T: Encodable7594> Encodable for TxEip8141Variant<T> {
    fn encode(&self, out: &mut dyn BufMut) {
        match self {
            Self::TxEip8141(tx) => tx.encode(out),
            Self::TxEip8141WithSidecar(tx) => tx.encode(out),
        }
    }

    fn length(&self) -> usize {
        match self {
            Self::TxEip8141(tx) => tx.length(),
            Self::TxEip8141WithSidecar(tx) => tx.length(),
        }
    }
}

impl<T: Encodable7594 + Send + Sync> Encodable2718 for TxEip8141Variant<T> {
    fn encode_2718_len(&self) -> usize {
        self.length() + 1
    }

    fn encode_2718(&self, out: &mut dyn BufMut) {
        out.put_u8(FRAME_TX_TYPE);
        self.encode(out);
    }

    fn trie_hash(&self) -> B256 {
        self.tx().trie_hash()
    }

    fn canonical_hash(&self) -> B256 {
        self.tx().tx_hash()
    }
}

impl<T: Decodable7594> Decodable for TxEip8141Variant<T> {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        // Inspect only this list's payload, so truncated wrappers cannot read into the
        // next transaction. A nested first list distinguishes sidecars from chain IDs.
        let mut remaining = *buf;
        let fields = Header::decode_bytes(&mut remaining, true)?;
        if fields.first().is_some_and(|byte| *byte >= 0xc0) {
            let tx = TxEip8141WithSidecar::decode(buf)?;
            if tx.tx.blob_versioned_hashes.is_empty() {
                return Err(alloy_rlp::Error::Custom(
                    "pooled frame transaction without blobs must not carry a sidecar",
                ));
            }
            return Ok(Self::TxEip8141WithSidecar(tx));
        }
        let tx = TxEip8141::decode(buf)?;
        if !tx.blob_versioned_hashes.is_empty() {
            return Err(alloy_rlp::Error::Custom(
                "pooled frame transaction requires a blob sidecar",
            ));
        }
        Ok(Self::TxEip8141(tx))
    }
}

impl<T: Decodable7594> Decodable2718 for TxEip8141Variant<T> {
    fn typed_decode(ty: u8, buf: &mut &[u8]) -> Eip2718Result<Self> {
        if ty != FRAME_TX_TYPE {
            return Err(Eip2718Error::UnexpectedType(ty));
        }
        Self::decode(buf).map_err(Into::into)
    }

    fn fallback_decode(_buf: &mut &[u8]) -> Eip2718Result<Self> {
        Err(Eip2718Error::UnexpectedType(FRAME_TX_TYPE))
    }
}

impl<T> TxEip8141WithSidecar<T> {
    /// Creates a frame transaction with a network sidecar.
    pub const fn new(tx: TxEip8141, sidecar: T) -> Self {
        Self { tx, sidecar }
    }

    /// Returns the canonical transaction.
    pub const fn tx(&self) -> &TxEip8141 {
        &self.tx
    }

    /// Returns the sidecar.
    pub const fn sidecar(&self) -> &T {
        &self.sidecar
    }

    /// Splits the transaction and sidecar.
    pub fn into_parts(self) -> (TxEip8141, T) {
        (self.tx, self.sidecar)
    }
}

impl<T> Sealable for TxEip8141WithSidecar<T> {
    fn hash_slow(&self) -> B256 {
        self.tx.tx_hash()
    }
}

impl<T> Typed2718 for TxEip8141WithSidecar<T> {
    fn ty(&self) -> u8 {
        FRAME_TX_TYPE
    }
}

impl<T: Encodable7594> Encodable for TxEip8141WithSidecar<T> {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_length = self.tx.length() + self.sidecar.encode_7594_len();
        Header { list: true, payload_length }.encode(out);
        self.tx.encode(out);
        self.sidecar.encode_7594(out);
    }

    fn length(&self) -> usize {
        let payload_length = self.tx.length() + self.sidecar.encode_7594_len();
        Header { list: true, payload_length }.length_with_payload()
    }
}

impl<T: Encodable7594 + Send + Sync> Encodable2718 for TxEip8141WithSidecar<T> {
    fn encode_2718_len(&self) -> usize {
        self.length() + 1
    }

    fn encode_2718(&self, out: &mut dyn BufMut) {
        out.put_u8(FRAME_TX_TYPE);
        self.encode(out);
    }

    fn trie_hash(&self) -> B256 {
        self.tx.trie_hash()
    }

    fn canonical_hash(&self) -> B256 {
        self.tx.tx_hash()
    }
}

impl<T: Decodable7594> Decodable for TxEip8141WithSidecar<T> {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let mut fields = Header::decode_bytes(buf, true)?;
        let tx = TxEip8141::decode(&mut fields)?;
        let sidecar = T::decode_7594(&mut fields)?;
        if !fields.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(Self { tx, sidecar })
    }
}

impl<T: Decodable7594> Decodable2718 for TxEip8141WithSidecar<T> {
    fn typed_decode(ty: u8, buf: &mut &[u8]) -> Eip2718Result<Self> {
        if ty != FRAME_TX_TYPE {
            return Err(Eip2718Error::UnexpectedType(ty));
        }
        Self::decode(buf).map_err(Into::into)
    }

    fn fallback_decode(_buf: &mut &[u8]) -> Eip2718Result<Self> {
        Err(Eip2718Error::UnexpectedType(FRAME_TX_TYPE))
    }
}

impl<T: fmt::Debug + Send + Sync + 'static> Transaction for TxEip8141Variant<T> {
    delegate_transaction!(self => self.tx());
}

impl<T: fmt::Debug + Send + Sync + 'static> Transaction for TxEip8141WithSidecar<T> {
    delegate_transaction!(self => &self.tx);
}
