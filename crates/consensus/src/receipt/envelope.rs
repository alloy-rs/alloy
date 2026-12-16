use crate::{
    Eip2718DecodableReceipt, Eip2718EncodableReceipt, Eip658Value, FrameReceiptEnvelope,
    InMemorySize, Receipt, ReceiptWithBloom, RlpDecodableReceipt, RlpEncodableReceipt, TxReceipt,
    TxType,
};
use alloc::vec::Vec;
use alloy_eips::{
    eip2718::{
        Decodable2718, Eip2718Error, Eip2718Result, Encodable2718, IsTyped2718, EIP1559_TX_TYPE_ID,
        EIP2930_TX_TYPE_ID, EIP4844_TX_TYPE_ID, EIP7702_TX_TYPE_ID, LEGACY_TX_TYPE_ID,
    },
    eip8141::{constants::FRAME_TX_TYPE, FrameReceiptPayload},
    Typed2718,
};
use alloy_primitives::{logs_bloom, Bloom, Log};
use alloy_rlp::{BufMut, Decodable, Encodable, Header};
use core::fmt;

#[cfg(feature = "serde")]
use {
    super::status::Eip658Fields,
    core::marker::PhantomData,
    serde::de::{Error, IgnoredAny, MapAccess, Visitor},
};

/// Receipt envelope, as defined in [EIP-2718].
///
/// Represents untagged legacy receipts and typed EIP-2718 variants. Binary decoding rejects a
/// literal `0x00` type prefix; legacy receipts use the untagged fallback encoding. JSON `type: 0x0`
/// is accepted as legacy.
///
/// Transaction receipt payloads are specified in their respective EIPs.
///
/// [EIP-2718]: https://eips.ethereum.org/EIPS/eip-2718
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(
    feature = "serde",
    serde(tag = "type", bound(serialize = "T: serde::Serialize + AsRef<Log>"))
)]
#[cfg_attr(feature = "borsh", derive(borsh::BorshSerialize, borsh::BorshDeserialize))]
#[doc(alias = "TransactionReceiptEnvelope", alias = "TxReceiptEnvelope")]
pub enum ReceiptEnvelope<T = Log> {
    /// Receipt envelope with no type flag.
    #[cfg_attr(feature = "serde", serde(rename = "0x0", alias = "0x00"))]
    Legacy(ReceiptWithBloom<Receipt<T>>),
    /// Receipt envelope with type flag 1, containing a [EIP-2930] receipt.
    ///
    /// [EIP-2930]: https://eips.ethereum.org/EIPS/eip-2930
    #[cfg_attr(feature = "serde", serde(rename = "0x1", alias = "0x01"))]
    Eip2930(ReceiptWithBloom<Receipt<T>>),
    /// Receipt envelope with type flag 2, containing a [EIP-1559] receipt.
    ///
    /// [EIP-1559]: https://eips.ethereum.org/EIPS/eip-1559
    #[cfg_attr(feature = "serde", serde(rename = "0x2", alias = "0x02"))]
    Eip1559(ReceiptWithBloom<Receipt<T>>),
    /// Receipt envelope with type flag 3, containing a [EIP-4844] receipt.
    ///
    /// [EIP-4844]: https://eips.ethereum.org/EIPS/eip-4844
    #[cfg_attr(feature = "serde", serde(rename = "0x3", alias = "0x03"))]
    Eip4844(ReceiptWithBloom<Receipt<T>>),
    /// Receipt envelope with type flag 4, containing a [EIP-7702] receipt.
    ///
    /// [EIP-7702]: https://eips.ethereum.org/EIPS/eip-7702
    #[cfg_attr(feature = "serde", serde(rename = "0x4", alias = "0x04"))]
    Eip7702(ReceiptWithBloom<Receipt<T>>),
    /// Receipt envelope with type flag 6, containing a [EIP-8141] frame receipt payload.
    ///
    /// [EIP-8141]: https://eips.ethereum.org/EIPS/eip-8141
    #[cfg_attr(feature = "serde", serde(rename = "0x6", alias = "0x06"))]
    Eip8141(
        #[cfg_attr(
            feature = "borsh",
            borsh(bound(deserialize = "T: borsh::BorshDeserialize + Clone"))
        )]
        FrameReceiptEnvelope<T>,
    ),
}

/// Deserializes a receipt, treating a missing `type` field as [`TxType::Legacy`].
///
/// The `type` field is required by the JSON-RPC specification, but some
/// Ethereum-compatible nodes omit it entirely. A receipt without a type flag is a
/// pre-[EIP-2718] receipt, which is unambiguously legacy, so it is accepted rather
/// than rejected.
///
/// [EIP-2718]: https://eips.ethereum.org/EIPS/eip-2718
#[cfg(feature = "serde")]
impl<'de, T: serde::Deserialize<'de> + Clone> serde::Deserialize<'de> for ReceiptEnvelope<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(field_identifier, rename_all = "camelCase")]
        enum Field {
            Type,
            Status,
            Root,
            CumulativeGasUsed,
            Logs,
            LogsBloom,
            Payer,
            FrameReceipts,
            #[serde(other)]
            Ignore,
        }

        #[derive(serde::Deserialize)]
        struct TypeValue(#[serde(with = "alloy_serde::quantity::opt")] Option<u8>);

        #[derive(serde::Deserialize)]
        struct GasValue(#[serde(with = "alloy_serde::quantity")] u64);

        struct EnvelopeVisitor<T>(PhantomData<fn() -> T>);

        impl<'de, T: serde::Deserialize<'de> + Clone> Visitor<'de> for EnvelopeVisitor<T> {
            type Value = ReceiptEnvelope<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a receipt object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut ty = None;
                let mut payer: Option<Option<alloy_primitives::Address>> = None;
                let mut frame_receipts: Option<Option<Vec<crate::RpcFrameReceipt<T>>>> = None;
                let mut status = Eip658Fields::default();
                let mut cumulative_gas_used = None;
                let mut logs = None;
                let mut logs_bloom = None;

                while let Some(key) = map.next_key()? {
                    match key {
                        Field::Type => read_once(&mut ty, "type", &mut map)?,
                        Field::Status => status.status.read(&mut map)?,
                        Field::Root => status.root.read(&mut map)?,
                        Field::CumulativeGasUsed => {
                            read_once(&mut cumulative_gas_used, "cumulativeGasUsed", &mut map)?
                        }
                        Field::Logs => read_once(&mut logs, "logs", &mut map)?,
                        Field::LogsBloom => read_once(&mut logs_bloom, "logsBloom", &mut map)?,
                        Field::Payer => read_once(&mut payer, "payer", &mut map)?,
                        Field::FrameReceipts => {
                            read_once(&mut frame_receipts, "frameReceipts", &mut map)?
                        }
                        Field::Ignore => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }

                let GasValue(cumulative_gas_used) =
                    cumulative_gas_used.ok_or_else(|| Error::missing_field("cumulativeGasUsed"))?;

                let ty = ty.and_then(|TypeValue(ty)| ty).unwrap_or(LEGACY_TX_TYPE_ID);
                let ty = TxType::try_from(ty).map_err(Error::custom)?;
                if ty == TxType::Eip8141 {
                    let payer =
                        payer.flatten().ok_or_else(|| serde::de::Error::missing_field("payer"))?;
                    let frame_receipts = frame_receipts
                        .flatten()
                        .ok_or_else(|| serde::de::Error::missing_field("frameReceipts"))?;
                    let frame_receipts = frame_receipts
                        .into_iter()
                        .map(TryInto::try_into)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(serde::de::Error::custom)?;
                    let payload =
                        FrameReceiptPayload { cumulative_gas_used, payer, frame_receipts };
                    return Ok(ReceiptEnvelope::Eip8141(payload.into()));
                }

                let logs_bloom = logs_bloom.ok_or_else(|| Error::missing_field("logsBloom"))?;
                let logs = logs.ok_or_else(|| Error::missing_field("logs"))?;
                let status = status.finish()?;
                ReceiptEnvelope::from_typed(
                    ty,
                    ReceiptWithBloom {
                        receipt: Receipt { status, cumulative_gas_used, logs },
                        logs_bloom,
                    },
                )
                .map_err(Error::custom)
            }
        }

        fn read_once<'de, V: serde::Deserialize<'de>, A: MapAccess<'de>>(
            slot: &mut Option<V>,
            name: &'static str,
            map: &mut A,
        ) -> Result<(), A::Error> {
            if slot.is_some() {
                return Err(Error::duplicate_field(name));
            }
            *slot = Some(map.next_value()?);
            Ok(())
        }

        deserializer.deserialize_map(EnvelopeVisitor(PhantomData))
    }
}

impl<T> ReceiptEnvelope<T> {
    /// Creates the envelope for a supported receipt type. Frame receipts require a frame payload
    /// instead of a conventional receipt.
    pub fn from_typed<R>(tx_type: TxType, receipt: R) -> Eip2718Result<Self>
    where
        R: Into<ReceiptWithBloom<Receipt<T>>>,
    {
        match tx_type {
            TxType::Legacy => Ok(Self::Legacy(receipt.into())),
            TxType::Eip2930 => Ok(Self::Eip2930(receipt.into())),
            TxType::Eip1559 => Ok(Self::Eip1559(receipt.into())),
            TxType::Eip4844 => Ok(Self::Eip4844(receipt.into())),
            TxType::Eip7702 => Ok(Self::Eip7702(receipt.into())),
            TxType::Eip8141 => Err(Eip2718Error::UnexpectedType(6)),
        }
    }

    /// Converts the receipt's log type by applying a function to each log.
    ///
    /// Returns the receipt with the new log type.
    pub fn map_logs<U: Clone>(self, f: impl FnMut(T) -> U) -> ReceiptEnvelope<U> {
        match self {
            Self::Legacy(r) => ReceiptEnvelope::Legacy(r.map_logs(f)),
            Self::Eip2930(r) => ReceiptEnvelope::Eip2930(r.map_logs(f)),
            Self::Eip1559(r) => ReceiptEnvelope::Eip1559(r.map_logs(f)),
            Self::Eip4844(r) => ReceiptEnvelope::Eip4844(r.map_logs(f)),
            Self::Eip7702(r) => ReceiptEnvelope::Eip7702(r.map_logs(f)),
            Self::Eip8141(r) => ReceiptEnvelope::Eip8141(r.map_logs(f)),
        }
    }

    /// Converts a [`ReceiptEnvelope`] with a custom log type into a [`ReceiptEnvelope`] with the
    /// primitives [`Log`] type by converting the logs.
    ///
    /// This is useful if log types that embed the primitives log type, e.g. the log receipt rpc
    /// type.
    pub fn into_primitives_receipt(self) -> ReceiptEnvelope<Log>
    where
        T: Into<Log>,
    {
        self.map_logs(Into::into)
    }

    /// Return the [`TxType`] of the inner receipt.
    #[doc(alias = "transaction_type")]
    pub const fn tx_type(&self) -> TxType {
        match self {
            Self::Legacy(_) => TxType::Legacy,
            Self::Eip2930(_) => TxType::Eip2930,
            Self::Eip1559(_) => TxType::Eip1559,
            Self::Eip4844(_) => TxType::Eip4844,
            Self::Eip7702(_) => TxType::Eip7702,
            Self::Eip8141(_) => TxType::Eip8141,
        }
    }

    /// Return true if the transaction was successful.
    pub fn is_success(&self) -> bool {
        self.status()
    }

    /// Returns the success status of the receipt's transaction.
    pub fn status(&self) -> bool {
        match self {
            Self::Legacy(t)
            | Self::Eip2930(t)
            | Self::Eip1559(t)
            | Self::Eip4844(t)
            | Self::Eip7702(t) => t.receipt.status.coerce_status(),
            Self::Eip8141(t) => t.status(),
        }
    }

    /// Returns the cumulative gas used at this receipt.
    pub const fn cumulative_gas_used(&self) -> u64 {
        match self {
            Self::Legacy(t)
            | Self::Eip2930(t)
            | Self::Eip1559(t)
            | Self::Eip4844(t)
            | Self::Eip7702(t) => t.receipt.cumulative_gas_used,
            Self::Eip8141(t) => t.payload().cumulative_gas_used,
        }
    }

    /// Return the receipt logs.
    pub fn logs(&self) -> &[T] {
        match self {
            Self::Legacy(t)
            | Self::Eip2930(t)
            | Self::Eip1559(t)
            | Self::Eip4844(t)
            | Self::Eip7702(t) => &t.receipt.logs,
            Self::Eip8141(t) => t.logs(),
        }
    }

    /// Consumes the type and returns the logs.
    pub fn into_logs(self) -> Vec<T> {
        match self {
            Self::Legacy(t)
            | Self::Eip2930(t)
            | Self::Eip1559(t)
            | Self::Eip4844(t)
            | Self::Eip7702(t) => t.receipt.logs,
            Self::Eip8141(t) => t.into_parts().1,
        }
    }

    /// Return the receipt's bloom.
    pub fn logs_bloom(&self) -> Bloom
    where
        T: AsRef<Log>,
    {
        match self.as_receipt_with_bloom() {
            Some(receipt) => receipt.logs_bloom,
            None => logs_bloom(self.logs().iter().map(AsRef::as_ref)),
        }
    }

    /// Return the inner receipt with bloom for normal receipt types.
    pub const fn as_receipt_with_bloom(&self) -> Option<&ReceiptWithBloom<Receipt<T>>> {
        match self {
            Self::Legacy(t)
            | Self::Eip2930(t)
            | Self::Eip1559(t)
            | Self::Eip4844(t)
            | Self::Eip7702(t) => Some(t),
            Self::Eip8141(_) => None,
        }
    }

    /// Return the mutable inner receipt with bloom for normal receipt types.
    pub const fn as_receipt_with_bloom_mut(&mut self) -> Option<&mut ReceiptWithBloom<Receipt<T>>> {
        match self {
            Self::Legacy(t)
            | Self::Eip2930(t)
            | Self::Eip1559(t)
            | Self::Eip4844(t)
            | Self::Eip7702(t) => Some(t),
            Self::Eip8141(_) => None,
        }
    }

    /// Consumes the type and returns the underlying [`Receipt`].
    /// Returns the original envelope on error for a frame receipt.
    pub fn into_receipt(self) -> Result<Receipt<T>, crate::error::ValueError<Self>> {
        Ok(match self {
            Self::Legacy(t)
            | Self::Eip2930(t)
            | Self::Eip1559(t)
            | Self::Eip4844(t)
            | Self::Eip7702(t) => t.receipt,
            Self::Eip8141(_) => {
                return Err(crate::error::ValueError::new_static(
                    self,
                    "EIP-8141 receipts use FrameReceiptPayload",
                ));
            }
        })
    }

    /// Return the inner receipt for normal receipt types.
    pub const fn as_receipt(&self) -> Option<&Receipt<T>> {
        match self {
            Self::Legacy(t)
            | Self::Eip2930(t)
            | Self::Eip1559(t)
            | Self::Eip4844(t)
            | Self::Eip7702(t) => Some(&t.receipt),
            Self::Eip8141(_) => None,
        }
    }

    /// Return the inner EIP-8141 frame receipt payload.
    pub const fn as_eip8141(&self) -> Option<&FrameReceiptPayload<T>> {
        match self {
            Self::Eip8141(t) => Some(t.payload()),
            _ => None,
        }
    }
}

impl<T> TxReceipt for ReceiptEnvelope<T>
where
    T: Clone + fmt::Debug + PartialEq + Eq + Send + Sync + AsRef<Log>,
{
    type Log = T;

    fn status_or_post_state(&self) -> Eip658Value {
        match self.as_receipt() {
            Some(receipt) => receipt.status,
            None => self.status().into(),
        }
    }

    fn status(&self) -> bool {
        Self::status(self)
    }

    /// Return the receipt's bloom.
    fn bloom(&self) -> Bloom {
        self.logs_bloom()
    }

    fn bloom_cheap(&self) -> Option<Bloom> {
        self.as_receipt_with_bloom().map(|receipt| receipt.logs_bloom)
    }

    /// Returns the cumulative gas used at this receipt.
    fn cumulative_gas_used(&self) -> u64 {
        Self::cumulative_gas_used(self)
    }

    /// Return the receipt logs.
    fn logs(&self) -> &[T] {
        Self::logs(self)
    }

    fn into_logs(self) -> Vec<Self::Log>
    where
        Self::Log: Clone,
    {
        Self::into_logs(self)
    }
}

impl<T: Encodable> ReceiptEnvelope<T> {
    /// Get the length of the inner receipt in the 2718 encoding.
    pub fn inner_length(&self) -> usize {
        match self {
            Self::Legacy(t)
            | Self::Eip2930(t)
            | Self::Eip1559(t)
            | Self::Eip4844(t)
            | Self::Eip7702(t) => t.length(),
            Self::Eip8141(t) => t.payload().length(),
        }
    }

    /// Calculate the length of the rlp payload of the network encoded receipt.
    pub fn rlp_payload_length(&self) -> usize {
        let length = self.inner_length();
        match self {
            Self::Legacy(_) => length,
            _ => length + 1,
        }
    }
}

impl Encodable for ReceiptEnvelope {
    fn encode(&self, out: &mut dyn alloy_rlp::BufMut) {
        self.network_encode(out)
    }

    fn length(&self) -> usize {
        self.network_len()
    }
}

impl Decodable for ReceiptEnvelope {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        Ok(Self::network_decode(buf)?)
    }
}

impl RlpEncodableReceipt for ReceiptEnvelope {
    fn rlp_encoded_length_with_bloom(&self, bloom: &Bloom) -> usize {
        let payload_length = self.eip2718_encoded_length_with_bloom(bloom);
        if self.is_legacy() {
            payload_length
        } else {
            Header { list: false, payload_length }.length() + payload_length
        }
    }

    fn rlp_encode_with_bloom(&self, bloom: &Bloom, out: &mut dyn BufMut) {
        if !self.is_legacy() {
            Header { list: false, payload_length: self.eip2718_encoded_length_with_bloom(bloom) }
                .encode(out);
        }
        self.eip2718_encode_with_bloom(bloom, out);
    }
}

impl RlpDecodableReceipt for ReceiptEnvelope {
    fn rlp_decode_with_bloom(buf: &mut &[u8]) -> alloy_rlp::Result<ReceiptWithBloom<Self>> {
        let receipt = Self::decode(buf)?;
        let logs_bloom = TxReceipt::bloom(&receipt);
        Ok(ReceiptWithBloom { receipt, logs_bloom })
    }
}

impl Eip2718EncodableReceipt for ReceiptEnvelope {
    fn eip2718_encoded_length_with_bloom(&self, bloom: &Bloom) -> usize {
        let type_len = usize::from(!self.is_legacy());
        type_len
            + match self {
                Self::Legacy(receipt)
                | Self::Eip2930(receipt)
                | Self::Eip1559(receipt)
                | Self::Eip4844(receipt)
                | Self::Eip7702(receipt) => receipt.receipt.rlp_encoded_length_with_bloom(bloom),
                Self::Eip8141(receipt) => receipt.payload().length(),
            }
    }

    fn eip2718_encode_with_bloom(&self, bloom: &Bloom, out: &mut dyn BufMut) {
        if !self.is_legacy() {
            out.put_u8(self.ty());
        }
        match self {
            Self::Legacy(receipt)
            | Self::Eip2930(receipt)
            | Self::Eip1559(receipt)
            | Self::Eip4844(receipt)
            | Self::Eip7702(receipt) => receipt.receipt.rlp_encode_with_bloom(bloom, out),
            Self::Eip8141(receipt) => receipt.payload().encode(out),
        }
    }
}

impl Eip2718DecodableReceipt for ReceiptEnvelope {
    fn typed_decode_with_bloom(ty: u8, buf: &mut &[u8]) -> Eip2718Result<ReceiptWithBloom<Self>> {
        let receipt = Self::typed_decode(ty, buf)?;
        let logs_bloom = TxReceipt::bloom(&receipt);
        Ok(ReceiptWithBloom { receipt, logs_bloom })
    }

    fn fallback_decode_with_bloom(buf: &mut &[u8]) -> Eip2718Result<ReceiptWithBloom<Self>> {
        let receipt = Self::fallback_decode(buf)?;
        let logs_bloom = TxReceipt::bloom(&receipt);
        Ok(ReceiptWithBloom { receipt, logs_bloom })
    }
}

impl InMemorySize for ReceiptEnvelope {
    fn size(&self) -> usize {
        core::mem::size_of::<Self>()
            + match self {
                Self::Legacy(receipt)
                | Self::Eip2930(receipt)
                | Self::Eip1559(receipt)
                | Self::Eip4844(receipt)
                | Self::Eip7702(receipt) => {
                    receipt.receipt.logs.iter().map(InMemorySize::size).sum::<usize>()
                }
                Self::Eip8141(receipt) => {
                    receipt.logs().iter().map(InMemorySize::size).sum::<usize>()
                        + receipt
                            .payload()
                            .frame_receipts
                            .iter()
                            .map(|frame| {
                                core::mem::size_of_val(frame)
                                    + frame.logs.iter().map(InMemorySize::size).sum::<usize>()
                            })
                            .sum::<usize>()
                }
            }
    }
}

impl Typed2718 for ReceiptEnvelope {
    fn ty(&self) -> u8 {
        match self {
            Self::Legacy(_) => LEGACY_TX_TYPE_ID,
            Self::Eip2930(_) => EIP2930_TX_TYPE_ID,
            Self::Eip1559(_) => EIP1559_TX_TYPE_ID,
            Self::Eip4844(_) => EIP4844_TX_TYPE_ID,
            Self::Eip7702(_) => EIP7702_TX_TYPE_ID,
            Self::Eip8141(_) => FRAME_TX_TYPE,
        }
    }
}

impl IsTyped2718 for ReceiptEnvelope {
    fn is_type(type_id: u8) -> bool {
        <TxType as IsTyped2718>::is_type(type_id)
    }
}

impl Encodable2718 for ReceiptEnvelope {
    fn encode_2718_len(&self) -> usize {
        self.inner_length() + !self.is_legacy() as usize
    }

    fn encode_2718(&self, out: &mut dyn BufMut) {
        match self.type_flag() {
            None => {}
            Some(ty) => out.put_u8(ty),
        }
        match self {
            Self::Legacy(t)
            | Self::Eip2930(t)
            | Self::Eip1559(t)
            | Self::Eip4844(t)
            | Self::Eip7702(t) => t.encode(out),
            Self::Eip8141(t) => t.payload().encode(out),
        }
    }
}

impl Decodable2718 for ReceiptEnvelope {
    fn typed_decode(ty: u8, buf: &mut &[u8]) -> Eip2718Result<Self> {
        match ty.try_into().map_err(|_| alloy_rlp::Error::Custom("Unexpected type"))? {
            TxType::Eip2930 => Ok(Self::Eip2930(Decodable::decode(buf)?)),
            TxType::Eip1559 => Ok(Self::Eip1559(Decodable::decode(buf)?)),
            TxType::Eip4844 => Ok(Self::Eip4844(Decodable::decode(buf)?)),
            TxType::Eip7702 => Ok(Self::Eip7702(Decodable::decode(buf)?)),
            TxType::Eip8141 => Ok(Self::Eip8141(Decodable::decode(buf)?)),
            TxType::Legacy => Err(Eip2718Error::UnexpectedType(0)),
        }
    }

    fn fallback_decode(buf: &mut &[u8]) -> Eip2718Result<Self> {
        Ok(Self::Legacy(Decodable::decode(buf)?))
    }
}

#[cfg(any(test, feature = "arbitrary"))]
impl<'a, T> arbitrary::Arbitrary<'a> for ReceiptEnvelope<T>
where
    T: arbitrary::Arbitrary<'a> + Clone,
{
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        match u.int_in_range(0..=5)? {
            0 => Ok(Self::Legacy(ReceiptWithBloom::<Receipt<T>>::arbitrary(u)?)),
            1 => Ok(Self::Eip2930(ReceiptWithBloom::<Receipt<T>>::arbitrary(u)?)),
            2 => Ok(Self::Eip1559(ReceiptWithBloom::<Receipt<T>>::arbitrary(u)?)),
            3 => Ok(Self::Eip4844(ReceiptWithBloom::<Receipt<T>>::arbitrary(u)?)),
            4 => Ok(Self::Eip7702(ReceiptWithBloom::<Receipt<T>>::arbitrary(u)?)),
            5 => Ok(Self::Eip8141(FrameReceiptPayload::<T>::arbitrary(u)?.into())),
            _ => unreachable!(),
        }
    }
}

/// Bincode-compatible [`ReceiptEnvelope`] serde implementation.
#[cfg(all(feature = "serde", feature = "serde-bincode-compat"))]
pub(crate) mod serde_bincode_compat {
    use super::FrameReceiptEnvelope;
    use crate::{Receipt, ReceiptWithBloom, TxType};
    use alloc::borrow::Cow;
    use alloy_eips::eip8141::{FrameReceipt, FrameReceiptPayload};
    use alloy_primitives::{Address, Bloom, Log, U8};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use serde_with::{DeserializeAs, SerializeAs};

    /// Bincode-compatible [`super::ReceiptEnvelope`] serde implementation.
    ///
    /// This representation adds frame fields and changes the previous binary layout.
    /// Previously stored receipts require migration.
    ///
    /// Intended to use with the [`serde_with::serde_as`] macro in the following way:
    /// ```rust
    /// use alloy_consensus::{serde_bincode_compat, ReceiptEnvelope};
    /// use serde::{de::DeserializeOwned, Deserialize, Serialize};
    /// use serde_with::serde_as;
    ///
    /// #[serde_as]
    /// #[derive(Serialize, Deserialize)]
    /// struct Data<T: Serialize + DeserializeOwned + Clone + 'static> {
    ///     #[serde_as(as = "serde_bincode_compat::ReceiptEnvelope<'_, T>")]
    ///     receipt: ReceiptEnvelope<T>,
    /// }
    /// ```
    #[derive(Debug, Serialize, Deserialize)]
    pub struct ReceiptEnvelope<'a, T: Clone = Log> {
        #[serde(deserialize_with = "deserde_txtype")]
        tx_type: TxType,
        success: bool,
        cumulative_gas_used: u64,
        logs_bloom: Cow<'a, Bloom>,
        logs: Cow<'a, [T]>,
        payer: Option<Address>,
        frame_receipts: Option<Cow<'a, [FrameReceipt<T>]>>,
    }

    /// Ensures that txtype is deserialized symmetrically as U8
    fn deserde_txtype<'de, D>(deserializer: D) -> Result<TxType, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = U8::deserialize(deserializer)?;
        value.to::<u8>().try_into().map_err(serde::de::Error::custom)
    }

    impl<'a, T: Clone> From<&'a super::ReceiptEnvelope<T>> for ReceiptEnvelope<'a, T> {
        fn from(value: &'a super::ReceiptEnvelope<T>) -> Self {
            match value {
                super::ReceiptEnvelope::Eip8141(receipt) => Self {
                    tx_type: value.tx_type(),
                    success: value.status(),
                    cumulative_gas_used: receipt.payload().cumulative_gas_used,
                    logs_bloom: Cow::Owned(Default::default()),
                    logs: Cow::Borrowed(&[]),
                    payer: Some(receipt.payload().payer),
                    frame_receipts: Some(Cow::Borrowed(&receipt.payload().frame_receipts)),
                },
                super::ReceiptEnvelope::Legacy(receipt)
                | super::ReceiptEnvelope::Eip2930(receipt)
                | super::ReceiptEnvelope::Eip1559(receipt)
                | super::ReceiptEnvelope::Eip4844(receipt)
                | super::ReceiptEnvelope::Eip7702(receipt) => Self {
                    tx_type: value.tx_type(),
                    success: value.status(),
                    cumulative_gas_used: value.cumulative_gas_used(),
                    logs_bloom: Cow::Borrowed(&receipt.logs_bloom),
                    logs: Cow::Borrowed(value.logs()),
                    payer: None,
                    frame_receipts: None,
                },
            }
        }
    }

    impl<'a, T: Clone> TryFrom<ReceiptEnvelope<'a, T>> for super::ReceiptEnvelope<T> {
        type Error = &'static str;

        fn try_from(value: ReceiptEnvelope<'a, T>) -> Result<Self, Self::Error> {
            let ReceiptEnvelope {
                tx_type,
                success,
                cumulative_gas_used,
                logs_bloom,
                logs,
                payer,
                frame_receipts,
            } = value;
            if tx_type == TxType::Eip8141 {
                return Ok(Self::Eip8141(FrameReceiptEnvelope::from(FrameReceiptPayload {
                    cumulative_gas_used,
                    payer: payer.ok_or("missing frame receipt payer")?,
                    frame_receipts: frame_receipts.ok_or("missing frame receipts")?.into_owned(),
                })));
            }
            let receipt = ReceiptWithBloom {
                receipt: Receipt {
                    status: success.into(),
                    cumulative_gas_used,
                    logs: logs.into_owned(),
                },
                logs_bloom: logs_bloom.into_owned(),
            };
            Self::from_typed(tx_type, receipt).map_err(|_| "invalid receipt type")
        }
    }

    impl<T: Serialize + Clone> SerializeAs<super::ReceiptEnvelope<T>> for ReceiptEnvelope<'_, T> {
        fn serialize_as<S>(
            source: &super::ReceiptEnvelope<T>,
            serializer: S,
        ) -> Result<S::Ok, S::Error>
        where
            S: Serializer,
        {
            ReceiptEnvelope::<'_, T>::from(source).serialize(serializer)
        }
    }

    impl<'de, T: Deserialize<'de> + Clone> DeserializeAs<'de, super::ReceiptEnvelope<T>>
        for ReceiptEnvelope<'de, T>
    {
        fn deserialize_as<D>(deserializer: D) -> Result<super::ReceiptEnvelope<T>, D::Error>
        where
            D: Deserializer<'de>,
        {
            ReceiptEnvelope::<'_, T>::deserialize(deserializer)?
                .try_into()
                .map_err(serde::de::Error::custom)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::super::{serde_bincode_compat, ReceiptEnvelope};
        use alloy_primitives::Log;
        use arbitrary::Arbitrary;
        use bincode::config;
        use rand::Rng;
        use serde::{Deserialize, Serialize};
        use serde_with::serde_as;

        #[test]
        fn test_receipt_envelope_bincode_roundtrip() {
            #[serde_as]
            #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
            struct Data {
                #[serde_as(as = "serde_bincode_compat::ReceiptEnvelope<'_>")]
                transaction: ReceiptEnvelope<Log>,
            }

            let mut bytes = [0u8; 1024];
            rand::thread_rng().fill(bytes.as_mut_slice());
            let mut data = Data {
                transaction: ReceiptEnvelope::arbitrary(&mut arbitrary::Unstructured::new(&bytes))
                    .unwrap(),
            };

            // ensure we have proper roundtrip data
            if let Some(receipt) = data.transaction.as_receipt_with_bloom_mut() {
                receipt.receipt.status = true.into();
            }

            let frame = Data {
                transaction: ReceiptEnvelope::Eip8141(
                    alloy_eips::eip8141::FrameReceiptPayload {
                        cumulative_gas_used: 42,
                        payer: alloy_primitives::Address::repeat_byte(1),
                        frame_receipts: alloc::vec![alloy_eips::eip8141::FrameReceipt {
                            status: alloy_eips::eip8141::FrameStatus::SkippedAtomicBatch,
                            gas_used: alloy_eips::eip8141::FrameGasUsed { execution: 21, state: 1 },
                            logs: alloc::vec![Log::default()],
                        }],
                    }
                    .into(),
                ),
            };
            for data in [data, frame] {
                let encoded = bincode::serde::encode_to_vec(&data, config::legacy()).unwrap();
                let (decoded, used) =
                    bincode::serde::decode_from_slice::<Data, _>(&encoded, config::legacy())
                        .unwrap();
                assert_eq!(used, encoded.len());
                assert_eq!(decoded, data);
            }

            let envelope = ReceiptEnvelope::<Log>::Eip8141(
                alloy_eips::eip8141::FrameReceiptPayload::default().into(),
            );
            let missing = super::ReceiptEnvelope::from(&envelope);
            let missing = super::ReceiptEnvelope { payer: None, ..missing };
            let encoded = bincode::serde::encode_to_vec(&missing, config::legacy()).unwrap();
            assert!(
                bincode::serde::decode_from_slice::<Data, _>(&encoded, config::legacy()).is_err()
            );
        }
    }
}

#[cfg(test)]
mod test {
    use crate::{
        Receipt, ReceiptEnvelope, RlpDecodableReceipt, RlpEncodableReceipt, TxReceipt, TxType,
    };
    use alloc::{vec, vec::Vec};
    use alloy_eips::{
        eip2718::{Decodable2718, Eip2718Error, Encodable2718},
        eip8141::{
            constants::FRAME_TX_TYPE, FrameGasUsed, FrameReceipt, FrameReceiptPayload, FrameStatus,
        },
    };
    use alloy_primitives::{Address, Bloom, Log};
    use alloy_rlp::{Decodable, Header};

    #[cfg(feature = "serde")]
    #[test]
    fn deser_receipt_envelope_without_type() {
        let inner = super::ReceiptWithBloom::<Receipt<()>> {
            receipt: Receipt {
                status: super::Eip658Value::Eip658(true),
                cumulative_gas_used: 0xc3b68,
                logs: Default::default(),
            },
            logs_bloom: Default::default(),
        };
        let mut json = serde_json::to_value(&inner).unwrap();
        assert!(json.get("type").is_none());

        let envelope: ReceiptEnvelope<()> = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(envelope, ReceiptEnvelope::Legacy(inner.clone()));

        // An explicit type flag is still honored.
        json["type"] = "0x2".into();
        let envelope: ReceiptEnvelope<()> = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(envelope, ReceiptEnvelope::Eip1559(inner));

        // An unknown type flag is still rejected.
        json["type"] = "0x7f".into();
        serde_json::from_value::<ReceiptEnvelope<()>>(json).unwrap_err();
    }

    #[cfg(feature = "serde")]
    #[test]
    fn eip8141_receipt_json_roundtrip() {
        let envelope = ReceiptEnvelope::Eip8141(
            FrameReceiptPayload {
                cumulative_gas_used: 42,
                payer: Address::repeat_byte(0x11),
                frame_receipts: alloc::vec![FrameReceipt {
                    status: FrameStatus::Success,
                    gas_used: FrameGasUsed { execution: 21, state: 1 },
                    logs: alloc::vec![Log::default()],
                }],
            }
            .into(),
        );

        let json = serde_json::to_value(&envelope).unwrap();
        assert_eq!(json["type"], "0x6");
        assert_eq!(json["status"], "0x1");
        assert_eq!(json["cumulativeGasUsed"], "0x2a");
        assert_eq!(json["frameReceipts"][0]["gasUsed"], "0x16");
        assert_eq!(json["frameReceipts"][0]["executionGasUsed"], "0x15");
        assert_eq!(json["frameReceipts"][0]["stateGasUsed"], "0x1");
        assert!(json.get("payload").is_none());

        let decoded: ReceiptEnvelope<Log> = serde_json::from_value(json).unwrap();
        assert_eq!(decoded, envelope);
    }

    /// Accepted and rejected JSON shapes, as text and as a `Value`, alone and flattened.
    #[cfg(feature = "serde")]
    #[test]
    fn deser_receipt_envelope_shapes() {
        use crate::{Eip658Value, ReceiptWithBloom};
        use alloy_primitives::{b256, Bloom, B256};

        const ROOT: B256 =
            b256!("284d35bf53b82ef480ab4208527325477439c64fb90ef518450f05ee151c8e10");

        let bloom = Bloom::default();
        let ok = Eip658Value::Eip658(true);
        let failed = Eip658Value::Eip658(false);
        let root = Eip658Value::PostState(ROOT);
        let legacy = TxType::Legacy;

        // Fields added to a receipt with `cumulativeGasUsed`, `logs` and `logsBloom`, and the
        // expected result. `ROOT` stands for a valid state root.
        let cases: &[(&str, Option<(TxType, Eip658Value)>)] = &[
            // status vs root
            (r#""status":"0x1""#, Some((legacy, ok))),
            (r#""status":"0x0""#, Some((legacy, failed))),
            (r#""root":"ROOT""#, Some((legacy, root))),
            (r#""status":"0x1","root":"ROOT""#, Some((legacy, ok))),
            (r#""root":"ROOT","status":"0x0""#, Some((legacy, failed))),
            ("", None),
            (r#""status":null"#, None),
            (r#""status":"0x2""#, None),
            (r#""root":"0x1""#, None),
            // an invalid status falls back to a valid root, and a valid status ignores the root
            (r#""status":"0x2","root":"ROOT""#, Some((legacy, root))),
            (r#""status":[1],"root":"ROOT""#, Some((legacy, root))),
            (r#""status":"0x1","root":{"a":1}"#, Some((legacy, ok))),
            (r#""status":"0x2","root":"0x1""#, None),
            // `type`
            (r#""type":null,"status":"0x1""#, Some((legacy, ok))),
            (r#""type":"0x0","status":"0x1""#, Some((legacy, ok))),
            (r#""type":"0x1","status":"0x1""#, Some((TxType::Eip2930, ok))),
            (r#""type":"0x2","status":"0x1""#, Some((TxType::Eip1559, ok))),
            (r#""type":"0x5","status":"0x1""#, None),
            (r#""type":"0x7f","status":"0x1""#, None),
            (r#""type":true,"status":"0x1""#, None),
            // unknown keys are ignored
            (
                r#""blockHash":"ROOT","status":"0x1","transactionIndex":"0x0","other":{"status":"0x0"}"#,
                Some((legacy, ok)),
            ),
            (
                r#""type":"0x2","gasUsed":"0x5208","status":"0x1","effectiveGasPrice":[1,2]"#,
                Some((TxType::Eip1559, ok)),
            ),
            // escaped keys
            (r#""\u0073tatus":"0x1","\u0074ype":"0x2""#, Some((TxType::Eip1559, ok))),
        ];

        // A `Value` keeps only the last of repeated keys, so these are only parsed from text.
        let repeated: &[(&str, Option<(TxType, Eip658Value)>)] = &[
            (r#""status":"0x1","status":"0x1""#, None),
            (r#""status":"0x1","status":"0x1","root":"ROOT""#, Some((legacy, root))),
            (r#""root":"ROOT","root":"ROOT""#, None),
            (r#""status":"0x0","root":"ROOT","root":"0x1""#, Some((legacy, failed))),
            (r#""type":"0x1","type":"0x1","status":"0x1""#, None),
            (r#""cumulativeGasUsed":"0x1","status":"0x1""#, None),
            (r#""logs":[],"status":"0x1""#, None),
            (r#""logsBloom":"BLOOM","status":"0x1""#, None),
        ];

        #[derive(serde::Deserialize)]
        struct Outer {
            #[serde(flatten)]
            receipt: ReceiptEnvelope<()>,
            #[serde(rename = "blockHash")]
            _block_hash: Option<B256>,
        }

        let check = |fields: &str, expected: Option<(TxType, Eip658Value)>, from_value: bool| {
            let sep = if fields.is_empty() { "" } else { "," };
            let json = format!(
                r#"{{"cumulativeGasUsed":"0x1","logs":[],"logsBloom":"BLOOM"{sep}{fields}}}"#
            )
            .replace("BLOOM", &bloom.to_string())
            .replace("ROOT", &ROOT.to_string());
            let expected = expected.map(|(ty, status)| {
                let receipt = Receipt { status, cumulative_gas_used: 1, logs: Vec::<()>::new() };
                ReceiptEnvelope::from_typed(ty, ReceiptWithBloom { receipt, logs_bloom: bloom })
                    .unwrap()
            });

            let envelope = serde_json::from_str::<ReceiptEnvelope<()>>(&json).ok();
            assert_eq!(envelope, expected, "{json}");

            // The receipt may be flattened into a larger object, which passes down all its keys.
            let outer = serde_json::from_str::<Outer>(&json).ok().map(|outer| outer.receipt);
            assert_eq!(outer, expected, "{json}");

            if from_value {
                let value = serde_json::from_str::<serde_json::Value>(&json).unwrap();
                let envelope = serde_json::from_value::<ReceiptEnvelope<()>>(value).ok();
                assert_eq!(envelope, expected, "{json}");
            }
        };

        for &(fields, expected) in cases {
            check(fields, expected, true);
        }
        for &(fields, expected) in repeated {
            check(fields, expected, false);
        }
    }

    #[test]
    fn convert_envelope() {
        let receipt = Receipt::<Log>::default();
        let envelope = ReceiptEnvelope::from_typed(TxType::Eip7702, receipt).unwrap();
        assert!(matches!(envelope, ReceiptEnvelope::Eip7702(_)));
    }

    #[test]
    fn eip8141_receipt_roundtrip_uses_frame_payload() {
        let envelope = ReceiptEnvelope::Eip8141(
            FrameReceiptPayload {
                cumulative_gas_used: 42,
                payer: Address::repeat_byte(0x11),
                frame_receipts: alloc::vec![FrameReceipt {
                    status: FrameStatus::Success,
                    gas_used: FrameGasUsed { execution: 21, state: 0 },
                    logs: alloc::vec![Log::default()],
                }],
            }
            .into(),
        );

        let mut encoded = Vec::new();
        envelope.encode_2718(&mut encoded);
        assert_eq!(encoded[0], FRAME_TX_TYPE);

        let mut payload = encoded[1..].as_ref();
        let decoded = ReceiptEnvelope::typed_decode(FRAME_TX_TYPE, &mut payload).unwrap();
        assert_eq!(decoded, envelope);
        assert!(decoded.as_receipt_with_bloom().is_none());
        assert_eq!(decoded.as_eip8141().unwrap().frame_receipts.len(), 1);

        let logs_bloom = TxReceipt::bloom(&decoded);
        assert_ne!(logs_bloom, Bloom::default());

        let mut network_encoded = Vec::new();
        decoded.rlp_encode_with_bloom(&logs_bloom, &mut network_encoded);
        assert_eq!(network_encoded.len(), decoded.rlp_encoded_length_with_bloom(&logs_bloom));
        let decoded_with_bloom =
            ReceiptEnvelope::rlp_decode_with_bloom(&mut network_encoded.as_slice()).unwrap();
        assert_eq!(decoded_with_bloom.receipt, decoded);
        assert_eq!(decoded_with_bloom.logs_bloom, logs_bloom);
    }

    #[test]
    fn tagged_legacy_receipt_envelope_is_rejected() {
        let envelope = ReceiptEnvelope::<Log>::Legacy(Default::default());
        let encoded = envelope.encoded_2718();
        assert!(encoded[0] >= 0xc0, "sanity: legacy receipts are encoded as a bare RLP list");
        assert_eq!(ReceiptEnvelope::decode_2718_exact(&encoded).unwrap(), envelope);
        assert_eq!(ReceiptEnvelope::network_decode(&mut encoded.as_slice()).unwrap(), envelope);
        assert_eq!(ReceiptEnvelope::decode(&mut encoded.as_slice()).unwrap(), envelope);

        // A literal `0x00` type byte is rejected in both the raw EIP-2718 and the network framing.
        let mut tagged = vec![0x00];
        tagged.extend_from_slice(&encoded);
        let mut tagged_network = Vec::new();
        Header { list: false, payload_length: tagged.len() }.encode(&mut tagged_network);
        tagged_network.extend_from_slice(&tagged);

        assert!(matches!(
            ReceiptEnvelope::decode_2718_exact(&tagged),
            Err(Eip2718Error::UnexpectedType(0))
        ));
        assert!(matches!(
            ReceiptEnvelope::network_decode(&mut tagged_network.as_slice()),
            Err(Eip2718Error::UnexpectedType(0))
        ));
        assert_eq!(
            ReceiptEnvelope::decode(&mut tagged_network.as_slice()),
            Err(alloy_rlp::Error::Custom("Unexpected type flag"))
        );
    }

    #[test]
    fn decodable_preserves_rlp_error() {
        let mut encoded = Vec::new();
        ReceiptEnvelope::<Log>::Eip1559(Default::default()).network_encode(&mut encoded);
        encoded.truncate(encoded.len() - 5);
        assert_eq!(
            ReceiptEnvelope::decode(&mut encoded.as_slice()),
            Err(alloy_rlp::Error::InputTooShort)
        );
    }
}
