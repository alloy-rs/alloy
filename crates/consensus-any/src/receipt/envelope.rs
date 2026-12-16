use alloc::vec::Vec;
use alloy_consensus::{Eip658Value, Receipt, ReceiptEnvelope, ReceiptWithBloom, TxReceipt, TxType};
use alloy_eips::{
    eip2718::{Decodable2718, Eip2718Error, Eip2718Result, Encodable2718},
    Typed2718,
};
use alloy_primitives::{bytes::BufMut, Bloom, Log};
use alloy_rlp::{Decodable, Encodable};
use core::fmt;

/// A lossless Ethereum receipt, or a conventional receipt from another network.
/// Unknown transaction types retain their type byte and conventional receipt payload.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(
    feature = "serde",
    serde(untagged, bound(serialize = "T: serde::Serialize + AsRef<Log>"))
)]
#[doc(alias = "AnyTransactionReceiptEnvelope", alias = "AnyTxReceiptEnvelope")]
pub enum AnyReceiptEnvelope<T = Log> {
    /// A known Ethereum receipt, including EIP-8141 frame receipts.
    Ethereum(ReceiptEnvelope<T>),
    /// A network-specific conventional receipt.
    Other {
        /// Receipt fields and bloom.
        #[cfg_attr(feature = "serde", serde(flatten))]
        inner: ReceiptWithBloom<Receipt<T>>,
        /// Transaction type.
        #[cfg_attr(feature = "serde", serde(rename = "type", with = "alloy_serde::quantity"))]
        r#type: u8,
    },
}

impl<T> From<ReceiptEnvelope<T>> for AnyReceiptEnvelope<T> {
    fn from(receipt: ReceiptEnvelope<T>) -> Self {
        Self::Ethereum(receipt)
    }
}

#[cfg(feature = "serde")]
impl<'de, T: serde::Deserialize<'de> + Clone> serde::Deserialize<'de> for AnyReceiptEnvelope<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Fields<T> {
            #[serde(rename = "type", with = "alloy_serde::quantity")]
            ty: u8,
            #[serde(flatten)]
            status: Option<Eip658Value>,
            #[serde(with = "alloy_serde::quantity")]
            cumulative_gas_used: u64,
            logs: Option<Vec<T>>,
            logs_bloom: Option<Bloom>,
            payer: Option<alloy_primitives::Address>,
            frame_receipts: Option<Vec<alloy_consensus::RpcFrameReceipt<T>>>,
        }
        let fields = Fields::<T>::deserialize(deserializer)?;
        if fields.ty == TxType::Eip8141 as u8 {
            let frame_receipts = fields
                .frame_receipts
                .ok_or_else(|| serde::de::Error::missing_field("frameReceipts"))?
                .into_iter()
                .map(TryInto::try_into)
                .collect::<Result<Vec<_>, _>>()
                .map_err(serde::de::Error::custom)?;
            let payload = alloy_eips::eip8141::FrameReceiptPayload {
                cumulative_gas_used: fields.cumulative_gas_used,
                payer: fields.payer.ok_or_else(|| serde::de::Error::missing_field("payer"))?,
                frame_receipts,
            };
            return Ok(Self::Ethereum(ReceiptEnvelope::Eip8141(payload.into())));
        }
        let receipt = ReceiptWithBloom {
            receipt: Receipt {
                status: fields
                    .status
                    .ok_or_else(|| serde::de::Error::missing_field("status or root"))?,
                cumulative_gas_used: fields.cumulative_gas_used,
                logs: fields.logs.ok_or_else(|| serde::de::Error::missing_field("logs"))?,
            },
            logs_bloom: fields
                .logs_bloom
                .ok_or_else(|| serde::de::Error::missing_field("logsBloom"))?,
        };
        match TxType::try_from(fields.ty) {
            Ok(ty) => ReceiptEnvelope::from_typed(ty, receipt)
                .map(Self::Ethereum)
                .map_err(|_| serde::de::Error::custom("frame receipt requires a frame payload")),
            Err(_) => Ok(Self::Other { inner: receipt, r#type: fields.ty }),
        }
    }
}

impl<T> AnyReceiptEnvelope<T> {
    /// Returns the transaction type.
    pub const fn tx_type(&self) -> u8 {
        match self {
            Self::Ethereum(receipt) => receipt.tx_type() as u8,
            Self::Other { r#type, .. } => *r#type,
        }
    }

    /// Returns whether this is a legacy receipt.
    pub const fn is_legacy(&self) -> bool {
        self.tx_type() == 0
    }

    /// Returns the derived transaction status.
    pub fn is_success(&self) -> bool {
        self.status()
    }

    /// Returns the transaction status; frame receipts succeed when every frame succeeds.
    pub fn status(&self) -> bool {
        match self {
            Self::Ethereum(receipt) => receipt.status(),
            Self::Other { inner, .. } => inner.receipt.status.coerce_status(),
        }
    }

    /// Returns the bloom, computing it for frame receipts.
    pub fn bloom(&self) -> Bloom
    where
        T: AsRef<Log>,
    {
        match self {
            Self::Ethereum(receipt) => receipt.logs_bloom(),
            Self::Other { inner, .. } => inner.logs_bloom,
        }
    }

    /// Returns a cached bloom when the receipt carries one.
    pub const fn bloom_ref(&self) -> Option<&Bloom> {
        match self {
            Self::Ethereum(receipt) => match receipt.as_receipt_with_bloom() {
                Some(receipt) => Some(&receipt.logs_bloom),
                None => None,
            },
            Self::Other { inner, .. } => Some(&inner.logs_bloom),
        }
    }

    /// Returns cumulative gas used.
    pub const fn cumulative_gas_used(&self) -> u64 {
        match self {
            Self::Ethereum(receipt) => receipt.cumulative_gas_used(),
            Self::Other { inner, .. } => inner.receipt.cumulative_gas_used,
        }
    }

    /// Returns the receipt logs.
    pub fn logs(&self) -> &[T] {
        match self {
            Self::Ethereum(receipt) => receipt.logs(),
            Self::Other { inner, .. } => &inner.receipt.logs,
        }
    }
}

impl<T> TxReceipt for AnyReceiptEnvelope<T>
where
    T: Clone + fmt::Debug + PartialEq + Eq + Send + Sync + AsRef<Log>,
{
    type Log = T;
    fn status_or_post_state(&self) -> Eip658Value {
        match self {
            Self::Ethereum(receipt) => receipt.status_or_post_state(),
            Self::Other { inner, .. } => inner.receipt.status,
        }
    }
    fn status(&self) -> bool {
        Self::status(self)
    }
    fn bloom(&self) -> Bloom {
        Self::bloom(self)
    }
    fn bloom_cheap(&self) -> Option<Bloom> {
        self.bloom_ref().copied()
    }
    fn cumulative_gas_used(&self) -> u64 {
        Self::cumulative_gas_used(self)
    }
    fn logs(&self) -> &[T] {
        Self::logs(self)
    }
    fn into_logs(self) -> Vec<T> {
        match self {
            Self::Ethereum(receipt) => receipt.into_logs(),
            Self::Other { inner, .. } => inner.receipt.logs,
        }
    }
}

impl Typed2718 for AnyReceiptEnvelope {
    fn ty(&self) -> u8 {
        self.tx_type()
    }
}

impl<T: Encodable> AnyReceiptEnvelope<T> {
    /// Returns the RLP payload length of the network encoding.
    pub fn rlp_payload_length(&self) -> usize {
        match self {
            Self::Ethereum(receipt) => receipt.rlp_payload_length(),
            Self::Other { inner, .. } => inner.length() + usize::from(!self.is_legacy()),
        }
    }
}

impl Encodable2718 for AnyReceiptEnvelope {
    fn encode_2718_len(&self) -> usize {
        match self {
            Self::Ethereum(receipt) => receipt.encode_2718_len(),
            Self::Other { inner, .. } => inner.length() + usize::from(!self.is_legacy()),
        }
    }
    fn encode_2718(&self, out: &mut dyn BufMut) {
        match self {
            Self::Ethereum(receipt) => receipt.encode_2718(out),
            Self::Other { inner, .. } => {
                if let Some(ty) = self.type_flag() {
                    out.put_u8(ty);
                }
                inner.encode(out);
            }
        }
    }
}

impl Decodable2718 for AnyReceiptEnvelope {
    fn typed_decode(ty: u8, buf: &mut &[u8]) -> Eip2718Result<Self> {
        match TxType::try_from(ty) {
            Ok(TxType::Legacy) => Err(Eip2718Error::UnexpectedType(ty)),
            Ok(_) => ReceiptEnvelope::typed_decode(ty, buf).map(Self::Ethereum),
            Err(_) => Ok(Self::Other { inner: Decodable::decode(buf)?, r#type: ty }),
        }
    }
    fn fallback_decode(buf: &mut &[u8]) -> Eip2718Result<Self> {
        ReceiptEnvelope::fallback_decode(buf).map(Self::Ethereum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloy_rlp::Header;

    fn envelope(ty: u8) -> AnyReceiptEnvelope {
        match TxType::try_from(ty) {
            Ok(ty) => ReceiptEnvelope::from_typed(ty, ReceiptWithBloom::<Receipt<Log>>::default())
                .unwrap()
                .into(),
            Err(_) => AnyReceiptEnvelope::Other { inner: Default::default(), r#type: ty },
        }
    }

    /// Wraps an EIP-2718 payload in the RLP string header used by the network encoding of typed
    /// receipts.
    fn network_framed(payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        Header { list: false, payload_length: payload.len() }.encode(&mut out);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn legacy_receipt_roundtrips_untagged() {
        let envelope = envelope(0);
        let encoded = envelope.encoded_2718();
        assert!(encoded[0] >= 0xc0, "sanity: legacy receipts are encoded as a bare RLP list");
        // The network encoding of a legacy receipt is the bare list as well, without a header.
        let mut network = Vec::new();
        envelope.network_encode(&mut network);
        assert_eq!(network, encoded);

        assert_eq!(AnyReceiptEnvelope::decode_2718_exact(&encoded).unwrap(), envelope);
        assert_eq!(AnyReceiptEnvelope::network_decode(&mut encoded.as_slice()).unwrap(), envelope);
    }

    #[test]
    fn typed_receipt_roundtrips() {
        // A non-Ethereum type id, since this envelope is the catch-all for unknown networks.
        let envelope = envelope(0x7e);
        let encoded = envelope.encoded_2718();
        assert_eq!(encoded[0], 0x7e, "sanity: typed receipts are prefixed with their type byte");
        let mut network = Vec::new();
        envelope.network_encode(&mut network);
        assert_eq!(network, network_framed(&encoded));

        assert_eq!(AnyReceiptEnvelope::decode_2718_exact(&encoded).unwrap(), envelope);
        assert_eq!(AnyReceiptEnvelope::network_decode(&mut network.as_slice()).unwrap(), envelope);
    }

    #[test]
    fn tagged_legacy_receipt_is_rejected() {
        // Per EIP-2718, legacy receipts are untagged and `0x00` is not an assigned type. The
        // encoder never emits a `0x00` prefix, so accepting one on decode would re-encode the
        // receipt differently from the bytes that were decoded.
        let mut tagged = vec![0x00];
        tagged.extend_from_slice(&envelope(0).encoded_2718());
        let tagged_network = network_framed(&tagged);

        assert!(matches!(
            AnyReceiptEnvelope::decode_2718_exact(&tagged),
            Err(Eip2718Error::UnexpectedType(0))
        ));
        assert!(matches!(
            AnyReceiptEnvelope::network_decode(&mut tagged_network.as_slice()),
            Err(Eip2718Error::UnexpectedType(0))
        ));
    }

    #[cfg(feature = "serde")]
    #[test]
    fn conventional_json_still_requires_aggregate_fields() {
        for ty in [0u8, 0x7e] {
            let json = serde_json::to_value(envelope(ty)).unwrap();
            for field in ["status", "logs", "logsBloom"] {
                let mut missing = json.clone();
                missing.as_object_mut().unwrap().remove(field);
                assert!(serde_json::from_value::<AnyReceiptEnvelope>(missing).is_err());
            }
            let mut historical = json;
            historical.as_object_mut().unwrap().remove("status");
            historical["root"] = alloy_primitives::B256::repeat_byte(1).to_string().into();
            let parsed: AnyReceiptEnvelope = serde_json::from_value(historical.clone()).unwrap();
            assert_eq!(serde_json::to_value(parsed).unwrap(), historical);
        }
    }

    #[test]
    fn frame_receipt_roundtrip_preserves_payload_and_commitment() {
        use alloy_eips::eip8141::{FrameGasUsed, FrameReceipt, FrameReceiptPayload, FrameStatus};
        let receipt = ReceiptEnvelope::Eip8141(
            FrameReceiptPayload {
                cumulative_gas_used: 42,
                payer: alloy_primitives::Address::repeat_byte(1),
                frame_receipts: vec![FrameReceipt {
                    status: FrameStatus::SkippedAtomicBatch,
                    gas_used: FrameGasUsed { execution: 21, state: 1 },
                    logs: vec![Log::default()],
                }],
            }
            .into(),
        );
        let envelope = AnyReceiptEnvelope::from(receipt.clone());
        let encoded = receipt.encoded_2718();
        assert_eq!(envelope.encoded_2718(), encoded);
        assert_eq!(envelope.trie_hash(), receipt.trie_hash());
        assert_eq!(AnyReceiptEnvelope::decode_2718_exact(&encoded).unwrap(), envelope);
        assert_eq!(envelope.status(), receipt.status());
        assert_eq!(envelope.logs(), receipt.logs());
        assert_eq!(envelope.bloom(), receipt.logs_bloom());
        assert_eq!(envelope.bloom_cheap(), None);
        #[cfg(feature = "serde")]
        for envelope in [envelope, self::envelope(0x7e)] {
            let json = serde_json::to_string(&envelope).unwrap();
            assert_eq!(serde_json::from_str::<AnyReceiptEnvelope>(&json).unwrap(), envelope);
        }
    }
}
