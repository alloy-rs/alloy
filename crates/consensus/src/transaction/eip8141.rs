//! EIP-8141 frame transaction encoding and validation.

mod sidecar;
pub use sidecar::{TxEip8141Variant, TxEip8141WithSidecar};

use alloc::vec::Vec;
use alloy_eips::{
    eip2718::{Decodable2718, Eip2718Error, Eip2718Result, Encodable2718, IsTyped2718},
    eip4844::VERSIONED_HASH_VERSION_KZG,
    eip7594::MAX_BLOBS_PER_TX_FUSAKA,
    eip7623::tokens_in_calldata,
    eip7825::MAX_TX_GAS_LIMIT_OSAKA,
    eip8141::{
        constants::{
            FRAME_TX_DATA_TOKEN_STANDARD_COST, FRAME_TX_FLOOR_GAS_PER_BYTE,
            FRAME_TX_INTRINSIC_COST, FRAME_TX_PER_FRAME_COST, FRAME_TX_TYPE, MAX_FRAMES,
            TX_VALUE_COST,
        },
        validate_proof_prefix, ApprovalScope, Eip8141Error, Frame, FrameLimits, FrameMode,
        TransactionFees, PROOF_CLAIM_LENGTH,
    },
    Typed2718,
};
use alloy_primitives::{
    keccak256, Address, Bytes, ChainId, Keccak256, Sealable, TxKind, B256, U256,
};
use alloy_rlp::{BufMut, Decodable, Encodable, Header};

use super::Transaction;

/// An [EIP-8141] frame transaction.
///
/// Leading PROOF frames carry claims and their witnesses. RLP encodes the payload, while
/// [`Encodable2718`] adds the transaction type byte. Decoding does not validate the transaction;
/// call [`Self::validate`] to check its structural constraints.
///
/// [`Self::tx_hash`] and [`Encodable2718::canonical_hash`] return the identifying transaction hash.
/// [`Encodable2718::trie_hash`] hashes the encoded payload stored in the transaction trie.
///
/// The [`Transaction`] implementation represents the transaction as a call to [`Self::sender`],
/// with zero value and empty input. Individual call targets, values, and inputs belong to the
/// frames. Its derived per-gas fee accessors are compatibility estimates: they divide the total fee
/// budget by the execution and state gas reservation, ignoring the budget consumed by blobs.
/// Arithmetic uses [`U256`] and results saturate at [`u128::MAX`].
///
/// These estimates do not generally give the protocol `GASPRICE` or the realized receipt price.
/// For an affordable transaction with reservation `G`, base fee `b`, priority cap `p`, total
/// budget `F`, and blob charge `B`, the reserved tip is `min(p * G, F - (G * b + B))`.
/// `GASPRICE` is `b + reserved_tip / G`, rounded down. At settlement, unused gas can back a
/// larger tip per unit of charged gas, so the receipt price can exceed `GASPRICE`; blob charges
/// are reported separately. Exact pricing requires the block's blob base fee and, for receipts,
/// charged gas and the escrowed budget. Affordability is checked by the execution client, not
/// by decoding or [`Self::validate`].
///
/// This is the type-6 payload in [`super::TxEnvelope`] and [`super::TypedTransaction`].
///
/// ```
/// use alloy_consensus::TxEip8141;
/// use alloy_eips::{eip2718::Encodable2718, eip8141::Frame};
///
/// let tx = TxEip8141 { chain_id: 1, frames: vec![Frame::default()], ..Default::default() };
/// tx.validate()?;
/// let encoded = tx.encoded_2718();
/// assert_eq!(encoded[0], TxEip8141::tx_type());
/// # Ok::<(), alloy_consensus::TxEip8141ValidationError>(())
/// ```
///
/// [EIP-8141]: https://eips.ethereum.org/EIPS/eip-8141
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(any(test, feature = "arbitrary"), derive(arbitrary::Arbitrary))]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "borsh", derive(borsh::BorshSerialize, borsh::BorshDeserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[doc(alias = "Eip8141Transaction", alias = "TransactionEip8141", alias = "Eip8141Tx")]
pub struct TxEip8141 {
    /// EIP-155 replay-protection chain ID.
    #[cfg_attr(feature = "serde", serde(with = "alloy_serde::quantity"))]
    pub chain_id: ChainId,
    /// Sender nonce.
    #[cfg_attr(feature = "serde", serde(with = "alloy_serde::quantity"))]
    pub nonce: u64,
    /// Reserved nonce domains. This list must be empty.
    #[cfg_attr(feature = "serde", serde(default))]
    pub nonce_keys: Vec<U256>,
    /// Intended transaction sender.
    pub sender: Address,
    /// Ordered frames to execute.
    pub frames: Vec<Frame>,
    /// Fee parameters.
    pub fees: TransactionFees,
    /// Blob versioned hashes.
    pub blob_versioned_hashes: Vec<B256>,
}

impl TxEip8141 {
    pub(super) fn rlp_payload_length(&self) -> usize {
        self.chain_id.length()
            + self.nonce_keys.length()
            + self.nonce.length()
            + self.sender.length()
            + self.frames.length()
            + self.fees.length()
            + self.blob_versioned_hashes.length()
    }

    pub(super) fn encode_rlp_fields(&self, out: &mut dyn BufMut) {
        self.chain_id.encode(out);
        self.nonce_keys.encode(out);
        self.nonce.encode(out);
        self.sender.encode(out);
        self.frames.encode(out);
        self.fees.encode(out);
        self.blob_versioned_hashes.encode(out);
    }

    /// EIP-2718 transaction type byte.
    pub const fn tx_type() -> u8 {
        FRAME_TX_TYPE
    }

    /// Calculates a heuristic for the in-memory size of the transaction.
    pub fn size(&self) -> usize {
        size_of::<Self>()
            + self.nonce_keys.capacity() * size_of::<U256>()
            + self.frames.capacity() * size_of::<Frame>()
            + self.frames.iter().map(|frame| frame.data.len()).sum::<usize>()
            + self.blob_versioned_hashes.capacity() * size_of::<B256>()
    }

    /// Validates the transaction's structural constraints.
    ///
    /// This checks frame and blob fields, the proof prefix, reserved nonce keys, and the
    /// execution gas cap. It does not verify proofs cryptographically, execute frames, or
    /// check chain state, block capacity, base fees, or blob sidecars.
    pub fn validate(&self) -> Result<(), TxEip8141ValidationError> {
        if !self.nonce_keys.is_empty() {
            return Err(TxEip8141ValidationError::ReservedNonceKeys);
        }
        validate_frame_count(self.frames.len())?;
        if self.nonce == u64::MAX {
            return Err(TxEip8141ValidationError::ExhaustedNonce);
        }
        validate_blobs(&self.blob_versioned_hashes)?;
        validate_frames(&self.frames, self.sender)?;
        validate_execution_gas(self.gas_limits().execution)
    }

    /// Returns the execution and state gas reservations of the transaction.
    ///
    /// Execution gas includes intrinsic costs and the calldata floor. State gas is the sum of
    /// the frames' state gas limits and is not subject to the execution gas cap. Arithmetic
    /// saturates at [`u64::MAX`]; use [`Self::validate`] to reject overflowing frame budgets.
    pub fn gas_limits(&self) -> FrameLimits {
        let mut limits = FrameLimits::default();
        let mut fixed = FRAME_TX_INTRINSIC_COST;
        for frame in &self.frames {
            fixed = fixed.saturating_add(FRAME_TX_PER_FRAME_COST);
            if !frame.value.is_zero() && frame.resolved_target(self.sender) != self.sender {
                fixed = fixed.saturating_add(TX_VALUE_COST);
            }
            limits.execution = limits.execution.saturating_add(frame.limits.execution);
            limits.state = limits.state.saturating_add(frame.limits.state);
        }
        let (tokens, bytes) = self.frames.iter().fold((0u64, 0u64), |(tokens, bytes), frame| {
            let frame_tokens = if frame.mode.is_proof() {
                let (claim, proof) = frame.data.split_at(frame.data.len().min(PROOF_CLAIM_LENGTH));
                tokens_in_calldata(claim).saturating_add((proof.len() as u64).saturating_mul(4))
            } else {
                tokens_in_calldata(&frame.data)
            };
            (tokens.saturating_add(frame_tokens), bytes.saturating_add(frame.length() as u64))
        });
        let intrinsic =
            fixed.saturating_add(tokens.saturating_mul(FRAME_TX_DATA_TOKEN_STANDARD_COST));
        let floor = FRAME_TX_INTRINSIC_COST
            .saturating_add(bytes.saturating_mul(FRAME_TX_FLOOR_GAS_PER_BYTE));
        limits.execution = intrinsic.saturating_add(limits.execution).max(floor);
        limits
    }

    /// Returns the total gas reservation, including intrinsic gas and the calldata floor.
    ///
    /// The execution and state reservations are added with saturation at [`u64::MAX`].
    pub fn gas_limit(&self) -> u64 {
        let limits = self.gas_limits();
        limits.execution.saturating_add(limits.state)
    }

    /// Canonical signature hash, with the proof bytes of every PROOF frame replaced by their
    /// length.
    pub fn signature_hash(&self) -> B256 {
        let header = self.signing_header();
        let mut out = Vec::with_capacity(header.length_with_payload() + 1);
        self.encode_signing_payload(header, &mut out);
        keccak256(out)
    }

    pub(super) fn signing_header(&self) -> Header {
        let frames = SigningFrames(&self.frames);
        let payload_length = self.chain_id.length()
            + self.nonce_keys.length()
            + self.nonce.length()
            + self.sender.length()
            + frames.length()
            + self.fees.length()
            + self.blob_versioned_hashes.length();
        Header { list: true, payload_length }
    }

    pub(super) fn encode_signing_payload(&self, header: Header, out: &mut dyn BufMut) {
        out.put_u8(FRAME_TX_TYPE);
        header.encode(out);
        self.chain_id.encode(out);
        self.nonce_keys.encode(out);
        self.nonce.encode(out);
        self.sender.encode(out);
        SigningFrames(&self.frames).encode(out);
        self.fees.encode(out);
        self.blob_versioned_hashes.encode(out);
    }

    /// Identifying transaction hash, which commits to [`Self::signature_hash`] and to the proof
    /// bytes of every PROOF frame.
    ///
    /// This differs from the hash of the encoded transaction, see [`Encodable2718::trie_hash`].
    pub fn tx_hash(&self) -> B256 {
        let mut witnesses = Keccak256::new();
        for frame in self.frames.iter().filter(|frame| frame.mode.is_proof()) {
            witnesses.update(keccak256(&frame.data[frame.data.len().min(PROOF_CLAIM_LENGTH)..]));
        }
        let mut preimage = Vec::with_capacity(69);
        preimage.put_u8(FRAME_TX_TYPE);
        alloy_rlp::encode_list::<_, B256>(
            &[self.signature_hash(), witnesses.finalize()],
            &mut preimage,
        );
        keccak256(preimage)
    }
}

impl Typed2718 for TxEip8141 {
    fn ty(&self) -> u8 {
        FRAME_TX_TYPE
    }
}

impl IsTyped2718 for TxEip8141 {
    fn is_type(ty: u8) -> bool {
        ty == FRAME_TX_TYPE
    }
}

impl Sealable for TxEip8141 {
    fn hash_slow(&self) -> B256 {
        self.tx_hash()
    }
}

impl Encodable2718 for TxEip8141 {
    fn encode_2718_len(&self) -> usize {
        self.length() + 1
    }

    fn encode_2718(&self, out: &mut dyn BufMut) {
        out.put_u8(FRAME_TX_TYPE);
        self.encode(out);
    }

    fn canonical_hash(&self) -> B256 {
        self.tx_hash()
    }
}

impl Decodable2718 for TxEip8141 {
    fn typed_decode(ty: u8, buf: &mut &[u8]) -> Eip2718Result<Self> {
        if ty == FRAME_TX_TYPE {
            Self::decode(buf).map_err(Into::into)
        } else {
            Err(Eip2718Error::UnexpectedType(ty))
        }
    }

    fn fallback_decode(_: &mut &[u8]) -> Eip2718Result<Self> {
        Err(Eip2718Error::UnexpectedType(FRAME_TX_TYPE))
    }
}

impl Encodable for TxEip8141 {
    fn encode(&self, out: &mut dyn BufMut) {
        Header { list: true, payload_length: self.rlp_payload_length() }.encode(out);
        self.encode_rlp_fields(out);
    }

    fn length(&self) -> usize {
        Header { list: true, payload_length: self.rlp_payload_length() }.length_with_payload()
    }
}

impl Decodable for TxEip8141 {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let mut fields = Header::decode_bytes(buf, true)?;
        let chain_id = Decodable::decode(&mut fields)?;
        let nonce_keys = Vec::<U256>::decode(&mut fields)?;
        let nonce = u64::decode(&mut fields)?;
        let tx = Self {
            chain_id,
            nonce,
            nonce_keys,
            sender: Decodable::decode(&mut fields)?,
            frames: Decodable::decode(&mut fields)?,
            fees: Decodable::decode(&mut fields)?,
            blob_versioned_hashes: Decodable::decode(&mut fields)?,
        };
        if !fields.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(tx)
    }
}

impl Transaction for TxEip8141 {
    fn chain_id(&self) -> Option<ChainId> {
        Some(self.chain_id)
    }

    fn nonce(&self) -> u64 {
        self.nonce
    }

    fn gas_limit(&self) -> u64 {
        self.gas_limit()
    }

    fn gas_price(&self) -> Option<u128> {
        None
    }

    /// Compatibility cap: `max_fee / max(gas_limit, 1)`, rounded down and saturated to `u128`.
    /// This allocates the entire shared budget to non-blob gas, ignoring blob charges.
    fn max_fee_per_gas(&self) -> u128 {
        (self.fees.max_fee / U256::from(self.gas_limit().max(1))).saturating_to()
    }

    /// Returns the signed priority cap saturated to `u128`, not the tip actually paid.
    fn max_priority_fee_per_gas(&self) -> Option<u128> {
        Some(self.fees.max_priority_fee_per_gas.saturating_to())
    }

    /// Returns `Some(u128::MAX)` for blob-bearing transactions as a compatibility sentinel.
    /// There is no signed per-blob cap; this value does not establish blob affordability.
    fn max_fee_per_blob_gas(&self) -> Option<u128> {
        // Blobs share the total fee budget; there is no independent blob fee cap.
        (!self.blob_versioned_hashes.is_empty()).then_some(u128::MAX)
    }

    /// Returns the signed priority cap saturated to `u128`, not the tip actually paid.
    fn priority_fee_or_price(&self) -> u128 {
        self.fees.max_priority_fee_per_gas.saturating_to()
    }

    /// Compatibility estimate ignoring blob charges and settlement gas usage.
    ///
    /// With a base fee, returns `min(base_fee + priority_cap, max_fee / max(gas_limit, 1))`,
    /// saturated to `u128`. Without one, returns the compatibility cap. For affordable no-blob
    /// transactions this agrees with reserved `GASPRICE` before saturation, but the realized
    /// receipt price can still differ. This method does not check affordability.
    fn effective_gas_price(&self, base_fee: Option<u64>) -> u128 {
        let max_fee_per_gas = self.fees.max_fee / U256::from(self.gas_limit().max(1));
        base_fee
            .map_or(max_fee_per_gas, |base_fee| {
                U256::from(base_fee)
                    .saturating_add(self.fees.max_priority_fee_per_gas)
                    .min(max_fee_per_gas)
            })
            .saturating_to()
    }

    /// Compatibility tip ignoring blob charges and settlement gas usage.
    ///
    /// Subtracts the base fee from the full-width compatibility cap before applying the priority
    /// cap and saturating to `u128`. Returns `None` if that cap cannot cover the base fee;
    /// `Some` does not establish affordability when blobs share the budget.
    fn effective_tip_per_gas(&self, base_fee: u64) -> Option<u128> {
        let cap = self.fees.max_fee / U256::from(self.gas_limit().max(1));
        let available = cap.checked_sub(U256::from(base_fee))?;
        Some(available.min(self.fees.max_priority_fee_per_gas).saturating_to())
    }

    fn is_dynamic_fee(&self) -> bool {
        true
    }

    fn kind(&self) -> TxKind {
        TxKind::Call(self.sender)
    }

    fn is_create(&self) -> bool {
        false
    }

    fn value(&self) -> U256 {
        U256::ZERO
    }

    fn input(&self) -> &Bytes {
        &EMPTY_INPUT
    }

    fn access_list(&self) -> Option<&alloy_eips::eip2930::AccessList> {
        None
    }

    fn blob_versioned_hashes(&self) -> Option<&[B256]> {
        Some(&self.blob_versioned_hashes)
    }

    fn authorization_list(&self) -> Option<&[alloy_eips::eip7702::SignedAuthorization]> {
        None
    }
}

/// A structural validation error in an EIP-8141 transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TxEip8141ValidationError {
    /// Nonempty nonce domains are reserved for a future extension.
    #[error("reserved nonce keys must be empty")]
    ReservedNonceKeys,
    /// The number of frames is outside the permitted range.
    #[error("expected between 1 and {MAX_FRAMES} frames, got {0}")]
    FrameCount(usize),
    /// The sender's account nonce is exhausted.
    #[error("sender nonce is exhausted")]
    ExhaustedNonce,
    /// The transaction exceeds the per-transaction blob limit.
    #[error("expected at most {MAX_BLOBS_PER_TX_FUSAKA} blobs, got {0}")]
    BlobCount(usize),
    /// A blob hash uses an unsupported version.
    #[error("blob {index} has unsupported version {version}")]
    BlobVersion {
        /// Index of the blob hash.
        index: usize,
        /// Version byte of the blob hash.
        version: u8,
    },
    /// A proof frame is malformed or follows an ordinary frame.
    #[error("invalid EIP-8141 proof prefix: {0}")]
    Proof(#[source] Eip8141Error),
    /// A frame sets reserved flags.
    #[error("frame {index} has reserved flags: {flags}")]
    ReservedFlags {
        /// Index of the frame.
        index: usize,
        /// Frame flags.
        flags: u8,
    },
    /// Only sender frames may carry value.
    #[error("frame {index} carries value outside sender mode")]
    ValueOutsideSenderFrame {
        /// Index of the frame.
        index: usize,
    },
    /// Execution approval is only allowed at the transaction sender.
    #[error("frame {index} allows execution approval at a target other than the sender")]
    ExecutionApprovalTarget {
        /// Index of the frame.
        index: usize,
    },
    /// An atomic batch flag is unterminated or includes a frame outside DEFAULT and SENDER.
    #[error("invalid atomic batch flag on frame {index}")]
    AtomicBatch {
        /// Index of the frame.
        index: usize,
    },
    /// Frames in an atomic batch cannot approve execution or payment.
    #[error("frame {index} allows approval inside an atomic batch")]
    ApprovalInAtomicBatch {
        /// Index of the frame, including the terminating frame of a batch.
        index: usize,
    },
    /// An expiry verifier has invalid fields or follows another expiry verifier.
    #[error("invalid or duplicate expiry verifier at frame {index}")]
    ExpiryVerifier {
        /// Index of the frame.
        index: usize,
    },
    /// The sum of frame execution and state budgets overflows a `u64`.
    #[error("total frame gas overflows u64")]
    FrameGasOverflow,
    /// The execution reservation exceeds the transaction execution gas cap.
    #[error("execution gas {0} exceeds {MAX_TX_GAS_LIMIT_OSAKA}")]
    ExecutionGasLimit(u64),
}

static EMPTY_INPUT: Bytes = Bytes::new();

/// The signing encoding replaces proof bytes with their length, while retaining the claim.
struct SigningFrame<'a>(&'a Frame);

impl SigningFrame<'_> {
    fn data_length(&self) -> usize {
        if !self.0.mode.is_proof() {
            return self.0.data.length();
        }
        let (claim, proof) = self.0.data.split_at(self.0.data.len().min(PROOF_CLAIM_LENGTH));
        Header { list: true, payload_length: claim.length() + proof.len().length() }
            .length_with_payload()
    }

    fn payload_length(&self) -> usize {
        self.0.mode.length()
            + self.0.flags.length()
            + self.0.target.length()
            + self.0.limits.length()
            + self.0.value.length()
            + self.data_length()
    }
}

impl Encodable for SigningFrame<'_> {
    fn encode(&self, out: &mut dyn BufMut) {
        let frame = self.0;
        Header { list: true, payload_length: self.payload_length() }.encode(out);
        frame.mode.encode(out);
        frame.flags.encode(out);
        frame.target.encode(out);
        frame.limits.encode(out);
        frame.value.encode(out);
        if !frame.mode.is_proof() {
            frame.data.encode(out);
            return;
        }
        // Hashing malformed short claims must not panic; validation rejects them separately.
        let (claim, proof) = frame.data.split_at(frame.data.len().min(PROOF_CLAIM_LENGTH));
        Header { list: true, payload_length: claim.length() + proof.len().length() }.encode(out);
        claim.encode(out);
        proof.len().encode(out);
    }

    fn length(&self) -> usize {
        Header { list: true, payload_length: self.payload_length() }.length_with_payload()
    }
}

struct SigningFrames<'a>(&'a [Frame]);

impl Encodable for SigningFrames<'_> {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_length = self.0.iter().map(|frame| SigningFrame(frame).length()).sum();
        Header { list: true, payload_length }.encode(out);
        for frame in self.0 {
            SigningFrame(frame).encode(out);
        }
    }

    fn length(&self) -> usize {
        let payload_length = self.0.iter().map(|frame| SigningFrame(frame).length()).sum();
        Header { list: true, payload_length }.length_with_payload()
    }
}

const fn validate_frame_count(count: usize) -> Result<(), TxEip8141ValidationError> {
    if count == 0 || count > MAX_FRAMES {
        return Err(TxEip8141ValidationError::FrameCount(count));
    }
    Ok(())
}

fn validate_blobs(hashes: &[B256]) -> Result<(), TxEip8141ValidationError> {
    use TxEip8141ValidationError as Error;

    if hashes.len() as u64 > MAX_BLOBS_PER_TX_FUSAKA {
        return Err(Error::BlobCount(hashes.len()));
    }
    for (index, hash) in hashes.iter().enumerate() {
        if hash[0] != VERSIONED_HASH_VERSION_KZG {
            return Err(Error::BlobVersion { index, version: hash[0] });
        }
    }
    Ok(())
}

/// Checks frame fields and the rules that depend on surrounding frames.
fn validate_frames(frames: &[Frame], sender: Address) -> Result<(), TxEip8141ValidationError> {
    validate_proof_prefix(frames).map_err(TxEip8141ValidationError::Proof)?;
    let mut frame_gas = 0;
    let mut seen_expiry_verifier = false;
    let mut previous_atomic = false;
    for (index, frame) in frames.iter().enumerate() {
        validate_frame_fields(frame, sender, index)?;
        validate_atomic_batch(frame, frames.get(index + 1), previous_atomic, index)?;
        validate_expiry_verifier(frame, seen_expiry_verifier, index)?;
        frame_gas = checked_frame_gas(frame_gas, frame.limits)?;
        previous_atomic = frame.is_atomic_batch();
        seen_expiry_verifier |= frame.is_expiry_verifier();
    }
    Ok(())
}

fn validate_frame_fields(
    frame: &Frame,
    sender: Address,
    index: usize,
) -> Result<(), TxEip8141ValidationError> {
    use TxEip8141ValidationError as Error;

    if frame.has_reserved_flags() {
        return Err(Error::ReservedFlags { index, flags: frame.flags });
    }
    if !frame.value.is_zero() && frame.mode != FrameMode::Sender {
        return Err(Error::ValueOutsideSenderFrame { index });
    }
    if matches!(
        frame.allowed_scope(),
        ApprovalScope::Execution | ApprovalScope::ExecutionAndPayment
    ) && frame.resolved_target(sender) != sender
    {
        return Err(Error::ExecutionApprovalTarget { index });
    }
    Ok(())
}

fn validate_atomic_batch(
    frame: &Frame,
    next: Option<&Frame>,
    previous_atomic: bool,
    index: usize,
) -> Result<(), TxEip8141ValidationError> {
    use TxEip8141ValidationError as Error;

    let atomic = frame.is_atomic_batch();
    if atomic
        && (matches!(frame.mode, FrameMode::Verify | FrameMode::Proof)
            || next.is_none_or(|next| matches!(next.mode, FrameMode::Verify | FrameMode::Proof)))
    {
        return Err(Error::AtomicBatch { index });
    }
    if (atomic || previous_atomic) && frame.allowed_scope() != ApprovalScope::None {
        return Err(Error::ApprovalInAtomicBatch { index });
    }
    Ok(())
}

fn validate_expiry_verifier(
    frame: &Frame,
    seen_expiry_verifier: bool,
    index: usize,
) -> Result<(), TxEip8141ValidationError> {
    if frame.is_expiry_verifier()
        && (seen_expiry_verifier || !frame.has_valid_expiry_verifier_fields())
    {
        return Err(TxEip8141ValidationError::ExpiryVerifier { index });
    }
    Ok(())
}

fn checked_frame_gas(total: u64, limits: FrameLimits) -> Result<u64, TxEip8141ValidationError> {
    total
        .checked_add(limits.execution)
        .and_then(|gas| gas.checked_add(limits.state))
        .ok_or(TxEip8141ValidationError::FrameGasOverflow)
}

const fn validate_execution_gas(execution: u64) -> Result<(), TxEip8141ValidationError> {
    if execution > MAX_TX_GAS_LIMIT_OSAKA {
        return Err(TxEip8141ValidationError::ExecutionGasLimit(execution));
    }
    Ok(())
}

/// Bincode-compatible [`TxEip8141`] serde implementation.
#[cfg(all(feature = "serde", feature = "serde-bincode-compat"))]
pub(super) mod serde_bincode_compat {
    use alloc::borrow::Cow;
    use alloy_eips::eip8141::{Frame, TransactionFees};
    use alloy_primitives::{Address, ChainId, B256, U256};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use serde_with::{DeserializeAs, SerializeAs};

    /// Bincode-compatible [`super::TxEip8141`] serde implementation.
    ///
    /// Intended to use with the [`serde_with::serde_as`] macro in the following way:
    /// ```rust
    /// use alloy_consensus::{serde_bincode_compat, TxEip8141};
    /// use serde::{Deserialize, Serialize};
    /// use serde_with::serde_as;
    ///
    /// #[serde_as]
    /// #[derive(Serialize, Deserialize)]
    /// struct Data {
    ///     #[serde_as(as = "serde_bincode_compat::transaction::TxEip8141")]
    ///     transaction: TxEip8141,
    /// }
    /// ```
    #[derive(Debug, Serialize, Deserialize)]
    pub struct TxEip8141<'a> {
        chain_id: ChainId,
        nonce: u64,
        nonce_keys: Cow<'a, [U256]>,
        sender: Address,
        frames: Cow<'a, [Frame]>,
        fees: TransactionFees,
        blob_versioned_hashes: Cow<'a, [B256]>,
    }

    impl<'a> From<&'a super::TxEip8141> for TxEip8141<'a> {
        fn from(value: &'a super::TxEip8141) -> Self {
            Self {
                chain_id: value.chain_id,
                nonce: value.nonce,
                nonce_keys: Cow::Borrowed(&value.nonce_keys),
                sender: value.sender,
                frames: Cow::Borrowed(&value.frames),
                fees: value.fees,
                blob_versioned_hashes: Cow::Borrowed(&value.blob_versioned_hashes),
            }
        }
    }

    impl<'a> From<TxEip8141<'a>> for super::TxEip8141 {
        fn from(value: TxEip8141<'a>) -> Self {
            Self {
                chain_id: value.chain_id,
                nonce: value.nonce,
                nonce_keys: value.nonce_keys.into_owned(),
                sender: value.sender,
                frames: value.frames.into_owned(),
                fees: value.fees,
                blob_versioned_hashes: value.blob_versioned_hashes.into_owned(),
            }
        }
    }

    impl SerializeAs<super::TxEip8141> for TxEip8141<'_> {
        fn serialize_as<S>(source: &super::TxEip8141, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: Serializer,
        {
            TxEip8141::from(source).serialize(serializer)
        }
    }

    impl<'de> DeserializeAs<'de, super::TxEip8141> for TxEip8141<'de> {
        fn deserialize_as<D>(deserializer: D) -> Result<super::TxEip8141, D::Error>
        where
            D: Deserializer<'de>,
        {
            TxEip8141::deserialize(deserializer).map(Into::into)
        }
    }

    #[cfg(test)]
    mod tests {
        use alloy_eips::eip8141::{Frame, FrameAddress, FrameMode};
        use alloy_primitives::Address;
        use arbitrary::Arbitrary;
        use bincode::config;
        use rand::Rng;
        use serde::{Deserialize, Serialize};
        use serde_with::serde_as;

        use super::super::{serde_bincode_compat, TxEip8141};

        #[test]
        fn test_tx_eip8141_bincode_roundtrip() {
            #[serde_as]
            #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
            struct Data {
                #[serde_as(as = "serde_bincode_compat::TxEip8141")]
                transaction: TxEip8141,
            }

            let mut bytes = [0u8; 1024];
            rand::thread_rng().fill(bytes.as_mut_slice());
            let mut transaction =
                TxEip8141::arbitrary(&mut arbitrary::Unstructured::new(&bytes)).unwrap();

            // Cover both forms of the optional frame fields regardless of the random input.
            transaction.frames.extend([
                Frame { target: FrameAddress::Empty, ..Default::default() },
                Frame { target: Address::repeat_byte(0x11).into(), ..Default::default() },
            ]);
            transaction.frames.push(Frame { mode: FrameMode::Proof, ..Default::default() });
            let data = Data { transaction };
            let encoded = bincode::serde::encode_to_vec(&data, config::legacy()).unwrap();
            let (decoded, _) =
                bincode::serde::decode_from_slice::<Data, _>(&encoded, config::legacy()).unwrap();
            assert_eq!(decoded, data);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_eips::{
        eip2718::{Decodable2718, Encodable2718},
        eip8141::{FrameAddress, EXPIRY_VERIFIER},
    };

    use alloy_primitives::hex;
    use arbitrary::{Arbitrary, Unstructured};
    use rand::{rngs::StdRng, RngCore, SeedableRng};

    fn valid_tx() -> TxEip8141 {
        TxEip8141 { chain_id: 1, frames: vec![Frame::default()], ..Default::default() }
    }

    fn proof_frame(proof: &[u8]) -> Frame {
        let mut data = B256::repeat_byte(1).to_vec();
        data.extend_from_slice(B256::ZERO.as_slice());
        data.extend_from_slice(proof);
        Frame { mode: FrameMode::Proof, data: data.into(), ..Default::default() }
    }

    #[test]
    fn reserved_nonce_keys_and_sender_nonce_are_validated() {
        let mut tx = valid_tx();
        assert_eq!(tx.validate(), Ok(()));
        assert_eq!(TxEip8141::decode_2718_exact(&tx.encoded_2718()).unwrap(), tx);
        tx.nonce_keys.push(U256::ZERO);
        assert_eq!(tx.validate(), Err(TxEip8141ValidationError::ReservedNonceKeys));
        tx.nonce_keys.clear();
        tx.nonce = u64::MAX;
        assert_eq!(tx.validate(), Err(TxEip8141ValidationError::ExhaustedNonce));
        assert_eq!(FrameMode::try_from_u8(3), Some(FrameMode::Proof));
        assert_eq!(FrameMode::try_from_u8(4), None);
    }

    #[test]
    fn decoder_cannot_read_fields_outside_the_declared_list() {
        let encoded = alloy_rlp::encode(valid_tx());
        let mut fields = encoded.as_slice();
        let header = Header::decode(&mut fields).unwrap();
        let mut malformed = Vec::new();
        Header { list: true, payload_length: header.payload_length - 1 }.encode(&mut malformed);
        malformed.extend_from_slice(fields);
        let mut input = malformed.as_slice();
        assert!(TxEip8141::decode(&mut input).is_err());
        assert_eq!(input, &fields[fields.len() - 1..]);
    }

    fn arbitrary_tx(seed: u64) -> TxEip8141 {
        let mut bytes = [0u8; 16 * 1024];
        StdRng::seed_from_u64(seed).fill_bytes(&mut bytes);
        TxEip8141::arbitrary(&mut Unstructured::new(&bytes)).unwrap()
    }

    /// Exercise wire representations even when the transaction is not structurally valid.
    fn populated_tx() -> TxEip8141 {
        let targets =
            [FrameAddress::Empty, Address::ZERO.into(), Address::repeat_byte(0x22).into()];
        let modes = [FrameMode::Default, FrameMode::Verify, FrameMode::Sender];
        let lengths = [0, 1, 55, 56, 255, 256];
        TxEip8141 {
            chain_id: u64::MAX,
            nonce: u64::MAX,
            nonce_keys: vec![],
            sender: Address::repeat_byte(0x11),
            frames: (0..MAX_FRAMES)
                .map(|index| Frame {
                    mode: modes[index % modes.len()],
                    flags: (index % 8) as u8,
                    target: targets[index % targets.len()],
                    limits: FrameLimits { execution: u64::MAX, state: u64::MAX },
                    value: U256::MAX,
                    data: vec![index as u8; lengths[index % lengths.len()]].into(),
                })
                .collect(),
            fees: TransactionFees {
                max_priority_fee_per_gas: U256::from(1) << 128,
                max_fee: U256::MAX,
            },
            blob_versioned_hashes: vec![B256::repeat_byte(VERSIONED_HASH_VERSION_KZG); 6],
        }
    }

    fn roundtrip_transactions() -> impl Iterator<Item = TxEip8141> {
        [TxEip8141::default(), populated_tx()].into_iter().chain((0..512).map(arbitrary_tx))
    }

    #[test]
    fn arbitrary_rlp_roundtrip() {
        for (case, tx) in roundtrip_transactions().enumerate() {
            let mut encoded = alloy_rlp::encode(&tx);
            assert_eq!(tx.length(), encoded.len(), "case {case}");
            let decoded: TxEip8141 = alloy_rlp::decode_exact(&encoded).unwrap();
            assert_eq!(decoded, tx, "case {case}");
            assert_eq!(alloy_rlp::encode(&decoded), encoded, "case {case}");

            // The streaming decoder must consume exactly one transaction.
            encoded.extend_from_slice(&[0x80, 0xc0]);
            let mut buf = encoded.as_slice();
            assert_eq!(TxEip8141::decode(&mut buf).unwrap(), tx, "case {case}");
            assert_eq!(buf, &[0x80, 0xc0], "case {case}");
            assert!(alloy_rlp::decode_exact::<TxEip8141>(&encoded).is_err(), "case {case}");
        }
    }

    #[test]
    fn arbitrary_2718_and_network_roundtrip() {
        for (case, tx) in roundtrip_transactions().enumerate() {
            let mut encoded = tx.encoded_2718();
            assert_eq!(tx.encode_2718_len(), encoded.len(), "case {case}");
            let decoded = TxEip8141::decode_2718_exact(&encoded).unwrap();
            assert_eq!(decoded, tx, "case {case}");
            assert_eq!(decoded.encoded_2718(), encoded, "case {case}");
            assert_eq!(tx.trie_hash(), keccak256(&encoded), "case {case}");
            assert_eq!(decoded.signature_hash(), tx.signature_hash(), "case {case}");

            encoded.extend_from_slice(&[0x80, 0xc0]);
            let mut buf = encoded.as_slice();
            assert_eq!(TxEip8141::decode_2718(&mut buf).unwrap(), tx, "case {case}");
            assert_eq!(buf, &[0x80, 0xc0], "case {case}");
            assert!(TxEip8141::decode_2718_exact(&encoded).is_err(), "case {case}");

            let mut network = Vec::new();
            tx.network_encode(&mut network);
            assert_eq!(tx.network_len(), network.len(), "case {case}");
            let mut buf = network.as_slice();
            assert_eq!(TxEip8141::network_decode(&mut buf).unwrap(), tx, "case {case}");
            assert!(buf.is_empty(), "case {case}");
            network.extend_from_slice(&[0x80, 0xc0]);
            let mut buf = network.as_slice();
            assert_eq!(TxEip8141::network_decode(&mut buf).unwrap(), tx, "case {case}");
            assert_eq!(buf, &[0x80, 0xc0], "case {case}");
        }
    }

    #[test]
    #[cfg(feature = "serde")]
    fn arbitrary_serde_roundtrip() {
        for (case, tx) in roundtrip_transactions().enumerate() {
            let json = serde_json::to_string(&tx).unwrap();
            let decoded: TxEip8141 = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, tx, "case {case}");
            assert_eq!(serde_json::to_string(&decoded).unwrap(), json, "case {case}");
            // JSON must preserve the exact transaction and signing commitments.
            assert_eq!(decoded.encoded_2718(), tx.encoded_2718(), "case {case}");
            assert_eq!(decoded.tx_hash(), tx.tx_hash(), "case {case}");
            assert_eq!(decoded.signature_hash(), tx.signature_hash(), "case {case}");

            let value = serde_json::to_value(&tx).unwrap();
            assert_eq!(serde_json::from_value::<TxEip8141>(value).unwrap(), tx, "case {case}");
        }
    }

    #[test]
    #[cfg(feature = "serde")]
    fn serde_preserves_nested_quantities_and_optional_bytes() {
        let tx = populated_tx();
        let json = serde_json::to_value(&tx).unwrap();
        assert_eq!(json["chainId"], "0xffffffffffffffff");
        assert_eq!(json["nonce"], "0xffffffffffffffff");
        assert_eq!(json["frames"][0]["limits"]["execution"], "0xffffffffffffffff");
        assert_eq!(json["frames"][0]["limits"]["state"], "0xffffffffffffffff");
        assert_eq!(
            json["frames"][0]["value"],
            "0xffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
        );
        assert_eq!(json["fees"]["maxPriorityFeePerGas"], "0x100000000000000000000000000000000");
        assert_eq!(
            json["fees"]["maxFee"],
            "0xffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
        );
        assert_eq!(json["frames"][0]["target"], "0x");
        assert_eq!(json["frames"][1]["target"], "0x0000000000000000000000000000000000000000");
        assert_eq!(json["nonceKeys"], serde_json::json!([]));
        assert!(json.get("signatures").is_none());
        assert_eq!(serde_json::from_value::<TxEip8141>(json).unwrap(), tx);
    }

    #[test]
    fn proof_prefix_errors_are_preserved() {
        let mut tx = valid_tx();
        tx.frames.insert(0, proof_frame(&[]));
        assert_eq!(tx.validate(), Ok(()));
        tx.frames.swap(0, 1);
        assert_eq!(
            tx.validate(),
            Err(TxEip8141ValidationError::Proof(Eip8141Error::InvalidProof(
                "proof frames must form a leading prefix"
            )))
        );
        tx.frames.swap(0, 1);
        tx.frames[0].flags = 8;
        assert_eq!(
            tx.validate(),
            Err(TxEip8141ValidationError::Proof(Eip8141Error::InvalidProof(
                "flags are not valid for PROOF"
            )))
        );
    }

    #[test]
    fn proof_bytes_contribute_to_calldata_floor() {
        let mut tx = valid_tx();
        tx.frames.insert(0, proof_frame(&[0; 100]));
        assert_eq!(tx.validate(), Ok(()));
        assert_eq!(tx.gas_limit(), 12_000 + (175 + 9) * 64);
    }

    #[test]
    fn calldata_floor_prices_encoded_frames_at_rlp_boundaries() {
        for length in [0, 1, 47, 48, 55, 56, 255, 256, 65_535, 65_536] {
            let mut tx = valid_tx();
            tx.frames[0].data = vec![0x80; length].into();
            let encoded_length = alloy_rlp::encode(&tx.frames[0]).len() as u64;
            let expected = FRAME_TX_INTRINSIC_COST + encoded_length * FRAME_TX_FLOOR_GAS_PER_BYTE;
            assert_eq!(tx.gas_limit(), expected);
            tx.blob_versioned_hashes = vec![B256::repeat_byte(1); 6];
            assert_eq!(tx.gas_limit(), expected);
        }
    }

    #[test]
    fn proof_floor_can_exceed_execution_cap() {
        let mut tx = valid_tx();
        tx.frames.insert(0, proof_frame(&vec![0; 262_144]));
        assert!(matches!(tx.validate(), Err(TxEip8141ValidationError::ExecutionGasLimit(_))));
    }

    #[test]
    fn state_gas_is_not_subject_to_execution_cap() {
        let mut tx = valid_tx();
        tx.frames[0].limits.execution = 100;
        tx.frames[0].limits.state = MAX_TX_GAS_LIMIT_OSAKA;
        assert_eq!(tx.validate(), Ok(()));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn serde_uses_alloy_field_names_and_quantities() {
        let json = serde_json::to_value(valid_tx()).unwrap();
        assert_eq!(json["chainId"], "0x1", "serialized {json}");
        assert_eq!(json["nonce"], "0x0");
        assert_eq!(json["blobVersionedHashes"], serde_json::json!([]));
    }

    #[test]
    fn fee_estimates_ignore_blob_budget_and_settlement() {
        let mut tx = valid_tx();
        // A funded sender contract can approve execution and payment in this frame.
        tx.sender = Address::repeat_byte(0x11);
        tx.frames[0].mode = FrameMode::Verify;
        tx.frames[0].flags = ApprovalScope::ExecutionAndPayment as u8;
        // Include intrinsic gas in G, and reserve both execution and state gas.
        tx.frames[0].limits.state = 10_000;
        tx.frames[0].limits.execution =
            100_000 - FRAME_TX_INTRINSIC_COST - FRAME_TX_PER_FRAME_COST - 10_000;
        tx.fees = TransactionFees {
            max_fee: U256::from(300_000),
            max_priority_fee_per_gas: U256::from(2),
        };
        let mut hash = B256::ZERO;
        hash[0] = VERSIONED_HASH_VERSION_KZG;
        tx.blob_versioned_hashes.push(hash);
        assert_eq!(tx.validate(), Ok(()));
        assert_eq!(tx.gas_limit(), 100_000);

        // EIP-8141 devnet-2 / EELS: escrow first, then settle using charged gas.
        let gas = U256::from(tx.gas_limit());
        let base = U256::from(1);
        let blob_fee = U256::from(tx.blob_gas_used().unwrap()); // blob base fee = 1
        assert_eq!(blob_fee, U256::from(131_072));
        let required = gas * base + blob_fee;
        let reserved_tip = (tx.fees.max_priority_fee_per_gas * gas).min(tx.fees.max_fee - required);
        let escrow = required + reserved_tip;
        let gasprice = base + reserved_tip / gas;
        assert_eq!(required, U256::from(231_072));
        assert_eq!(reserved_tip, U256::from(68_928));
        assert_eq!(escrow, tx.fees.max_fee);
        assert_eq!(gasprice, U256::from(1));

        let used = U256::from(20_000);
        let actual_tip =
            (tx.fees.max_priority_fee_per_gas * used).min(escrow - (used * base + blob_fee));
        let realized_price = base + actual_tip / used;
        assert_eq!(realized_price, U256::from(3));
        assert_ne!(gasprice, realized_price);

        // The transaction-only compatibility estimate has neither missing input.
        assert_eq!(tx.effective_gas_price(Some(1)), 3);
        assert_eq!(tx.effective_tip_per_gas(1), Some(2));
        // At full gas usage, the realized price instead agrees with GASPRICE.
        assert_eq!(base + (escrow - required) / gas, gasprice);
    }

    #[test]
    fn fee_estimates_without_blobs_match_reserved_price() {
        let mut tx = valid_tx();
        let gas = U256::from(tx.gas_limit());
        tx.fees.max_priority_fee_per_gas = U256::from(2);
        for (budget_per_gas, price, tip) in [(1, 1, 0), (2, 2, 1), (3, 3, 2), (4, 3, 2)] {
            tx.fees.max_fee = gas * U256::from(budget_per_gas);
            assert_eq!(tx.validate(), Ok(()));
            let reserved_tip = (tx.fees.max_priority_fee_per_gas * gas).min(tx.fees.max_fee - gas);
            assert_eq!(U256::from(price), U256::from(1) + reserved_tip / gas);
            assert_eq!(tx.effective_gas_price(Some(1)), price);
            assert_eq!(tx.effective_tip_per_gas(1), Some(tip));
            assert_eq!(tx.effective_gas_price(None), budget_per_gas);
        }
        // Division rounds down even when the signed budget is not a multiple of G.
        tx.fees.max_fee = gas * U256::from(2) - U256::from(1);
        assert_eq!(tx.effective_gas_price(Some(1)), 1);
        assert_eq!(tx.effective_tip_per_gas(1), Some(0));
    }

    #[test]
    fn effective_tip_keeps_full_width_until_return() {
        let mut tx = valid_tx();
        let gas = U256::from(tx.gas_limit());
        tx.fees.max_fee = (U256::from(u128::MAX) + U256::from(1)) * gas;
        tx.fees.max_priority_fee_per_gas = U256::MAX;
        // A priority product would overflow U256 before the signed budget caps it.
        assert!(tx.fees.max_priority_fee_per_gas.checked_mul(gas).is_none());
        assert_eq!(tx.validate(), Ok(()));
        assert_eq!(tx.max_fee_per_gas(), u128::MAX);
        assert_eq!(tx.effective_gas_price(Some(1)), u128::MAX);
        assert_eq!(tx.effective_tip_per_gas(1), Some(u128::MAX));
        tx.fees.max_fee = U256::MAX;
        assert_eq!(tx.effective_tip_per_gas(u64::MAX), Some(u128::MAX));
        tx.fees.max_fee = U256::from(100) * gas;
        assert_eq!(tx.effective_tip_per_gas(1), Some(99));
    }

    #[test]
    fn fee_estimates_do_not_validate_affordability() {
        let mut tx = valid_tx();
        tx.fees.max_priority_fee_per_gas = U256::MAX;
        assert_eq!(tx.effective_gas_price(Some(1)), 0);
        assert_eq!(tx.effective_tip_per_gas(1), None);
        assert_eq!(tx.effective_tip_per_gas(0), Some(0));
        assert_eq!(tx.validate(), Ok(()));
        assert_eq!(TxEip8141::decode_2718_exact(&tx.encoded_2718()).unwrap(), tx);
        let mut hash = B256::ZERO;
        hash[0] = VERSIONED_HASH_VERSION_KZG;
        tx.blob_versioned_hashes.push(hash);
        tx.fees.max_fee = U256::from(tx.gas_limit());
        // Covers execution at base fee 1, but cannot also pay any positive blob fee.
        assert_eq!(tx.effective_tip_per_gas(1), Some(0));
        assert_eq!(tx.validate(), Ok(()));
        assert_eq!(TxEip8141::decode_2718_exact(&tx.encoded_2718()).unwrap(), tx);
        // Even an invalid empty frame list still reserves intrinsic gas; no zero divisor.
        tx.frames.clear();
        tx.fees.max_fee = U256::ZERO;
        assert!(tx.gas_limit() > 0);
        assert_eq!(tx.effective_gas_price(None), 0);
        assert_eq!(tx.effective_tip_per_gas(1), None);
    }

    #[test]
    fn effective_gas_price_does_not_overflow() {
        let mut tx = valid_tx();
        let gas = U256::from(tx.gas_limit());
        tx.fees.max_fee = U256::MAX;
        tx.fees.max_priority_fee_per_gas = U256::MAX;
        assert_eq!(tx.validate(), Ok(()));
        assert_eq!(tx.effective_gas_price(Some(u64::MAX)), u128::MAX);
        assert_eq!(tx.effective_gas_price(None), u128::MAX);
        tx.fees.max_fee = U256::from(100) * gas;
        tx.fees.max_priority_fee_per_gas = U256::from(10);
        assert_eq!(tx.max_fee_per_gas(), 100);
        assert_eq!(tx.effective_gas_price(None), 100);
        assert_eq!(tx.effective_gas_price(Some(80)), 90);
        assert_eq!(tx.effective_gas_price(Some(95)), 100);
        tx.fees.max_priority_fee_per_gas = U256::from(101);
        assert_eq!(tx.validate(), Ok(()));
        assert_eq!(tx.effective_gas_price(Some(1)), 100);
    }

    #[test]
    fn proof_claim_rejects_zero_key_and_resolves_zero_message() {
        let mut tx = valid_tx();
        tx.frames.insert(0, proof_frame(&[]));
        assert_eq!(
            tx.frames[0].proof().unwrap().resolved_message(tx.signature_hash()),
            tx.signature_hash()
        );
        tx.frames[0].data = vec![0; 64].into();
        assert_eq!(
            tx.validate(),
            Err(TxEip8141ValidationError::Proof(Eip8141Error::InvalidProof("key must be nonzero")))
        );
    }

    #[test]
    fn canonical_rlp_fixture() {
        let mut tx = valid_tx();
        tx.sender = Address::repeat_byte(0x11);
        // Independently assembled: type 6; seven-field list; one six-field frame.
        let expected = hex!(
            "06e601c080941111111111111111111111111111111111111111c9c8808080c280808080c28080c0"
        );
        assert_eq!(tx.encoded_2718(), expected);
        assert_eq!(tx.encode_2718_len(), expected.len());
        assert_eq!(tx.trie_hash(), keccak256(expected));
        assert_eq!(TxEip8141::decode_2718_exact(&expected).unwrap(), tx);
    }

    #[test]
    fn canonical_proof_hash_vectors() {
        // EIP-8141 vectors retained by the Hegota devnet-0 pin at 2a8d5a46.
        for (raw, signature_hash, transaction_hash) in [
            (
                "0x06f85b01c007941111111111111111111111111111111111111111f2cf010380c58301388080808412345678e10280943333333333333333333333333333333333333333c48275308080830080ffce880de0b6b3a7640000843b9aca00c0",
                "0xafa279cff409f933fc1c7551c08bf7ec5f7cc35124f6d8ac62ccb7aa8578aa8d",
                "0x4a9d8f6d79d68cce3718e08df2317e39e5422098d54fbd4faa4fa37102d415a0",
            ),
            (
                "0x06f8bd01c007941111111111111111111111111111111111111111f893f85f0380942222222222222222222222222222222222222222c4821f408080b84000000000000000000000000000000000000000000000000000000000000000010000000000000000000000000000000000000000000000000000000000000000cf010380c58301388080808412345678e10280943333333333333333333333333333333333333333c48275308080830080ffce880de0b6b3a7640000843b9aca00c0",
                "0x4204634a76c3462cbf6e5f52c6dc7136f0ee942c0df47a21d669eb4827a1bca4",
                "0x0a120eec750116dcba2c8c001d20ea388199c761339319ae48f17847923ed974",
            ),
            (
                "0x06f9014301c007941111111111111111111111111111111111111111f8f8f8610380942222222222222222222222222222222222222222c4821f408080b842000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000000001f8610380942222222222222222222222222222222222222222c4821f408080b842000000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000000000000000000030002cf010380c58301388080808412345678e10280943333333333333333333333333333333333333333c48275308080830080ffce880de0b6b3a7640000843b9aca00e1a0010657f37554c781402a22917dee2f75def7ab966d7b770905398eba3c444014",
                "0x0359a55e5b1a9adf3d23ce51ddbcb28730d019f2baf784adc420c0f634871cd6",
                "0x917901eaab808f576364c038681fc7b3ce5e222611c6e93ba8156b2dafb89095",
            ),
            (
                "0x06f9014301c007941111111111111111111111111111111111111111f8f8f8610380942222222222222222222222222222222222222222c4821f408080b842000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000000002f8610380942222222222222222222222222222222222222222c4821f408080b842000000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000000000000000000030002cf010380c58301388080808412345678e10280943333333333333333333333333333333333333333c48275308080830080ffce880de0b6b3a7640000843b9aca00e1a0010657f37554c781402a22917dee2f75def7ab966d7b770905398eba3c444014",
                "0x0359a55e5b1a9adf3d23ce51ddbcb28730d019f2baf784adc420c0f634871cd6",
                "0x827665a287b0f8b41bd0627f4900f6fa63d77fecc6b450773d9208221001aef6",
            ),
            (
                "0x06f9014301c007941111111111111111111111111111111111111111f8f8f8610380942222222222222222222222222222222222222222c4821f408080b842000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000000001f8610380942222222222222222222222222222222222222222c4821f408080b842000000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000000000000000000030001cf010380c58301388080808412345678e10280943333333333333333333333333333333333333333c48275308080830080ffce880de0b6b3a7640000843b9aca00e1a0010657f37554c781402a22917dee2f75def7ab966d7b770905398eba3c444014",
                "0x0359a55e5b1a9adf3d23ce51ddbcb28730d019f2baf784adc420c0f634871cd6",
                "0xf757c8496517b98f9f179b953c0294f0ac24655095317a5c5c7a7728eb9372f0",
            ),
        ] {
            let raw = raw.parse::<Bytes>().unwrap();
            let transaction = TxEip8141::decode_2718_exact(&raw).unwrap();
            assert_eq!(transaction.validate(), Ok(()));
            assert_eq!(transaction.encoded_2718(), raw.as_ref());
            assert_eq!(transaction.signature_hash(), signature_hash.parse::<B256>().unwrap());
            assert_eq!(transaction.tx_hash(), transaction_hash.parse::<B256>().unwrap());
            assert_eq!(transaction.canonical_hash(), transaction_hash.parse::<B256>().unwrap());
            assert_eq!(transaction.trie_hash(), keccak256(&raw));
            assert_eq!(Encodable2718::seal(transaction.clone()).hash(), transaction.tx_hash());
            let sealed = transaction.seal_slow();
            assert_eq!(sealed.hash(), transaction_hash.parse::<B256>().unwrap());
            assert_eq!(sealed.trie_hash(), keccak256(&raw));
        }
    }

    #[test]
    fn rlp_boundaries_and_signing_elision() {
        for len in [0, 1, 54, 55, 56, 255, 256, 65_535] {
            let mut tx = valid_tx();
            tx.frames[0].data = vec![0x81; len].into();
            tx.frames.splice(0..0, [proof_frame(&vec![0x82; len]), proof_frame(&vec![0x84; len])]);
            let encoded = tx.encoded_2718();
            assert_eq!(tx.encode_2718_len(), encoded.len());
            assert_eq!(TxEip8141::decode_2718_exact(&encoded).unwrap(), tx);
            let hash = tx.signature_hash();
            let gas = tx.gas_limits();
            let mut changed = tx.clone();
            for frame in &mut changed.frames[..2] {
                let mut data = frame.data.to_vec();
                data[PROOF_CLAIM_LENGTH..].fill(0);
                frame.data = data.into();
            }
            assert_eq!(changed.signature_hash(), hash);
            assert_eq!(changed.gas_limits(), gas);
            changed.frames[0] = proof_frame(&vec![0; len + 1]);
            assert_ne!(changed.signature_hash(), hash);
            let mut network = Vec::new();
            tx.network_encode(&mut network);
            assert_eq!(network.len(), tx.network_len());
            assert_eq!(TxEip8141::network_decode(&mut network.as_slice()).unwrap(), tx);
        }
    }

    #[test]
    fn malformed_rlp_is_rejected() {
        let encoded = valid_tx().encoded_2718();
        for len in 0..encoded.len() {
            assert!(TxEip8141::decode_2718_exact(&encoded[..len]).is_err());
        }
        let mut extra = encoded.clone();
        extra.push(0x80);
        assert!(TxEip8141::decode_2718_exact(&extra).is_err());
        let mut body = &encoded[1..];
        let header = Header::decode(&mut body).unwrap();
        for adjustment in [-1, 1] {
            let mut malformed = Vec::new();
            Header {
                list: true,
                payload_length: (header.payload_length as isize + adjustment) as usize,
            }
            .encode(&mut malformed);
            malformed.extend_from_slice(body);
            malformed.push(0x80);
            assert!(TxEip8141::decode(&mut malformed.as_slice()).is_err());
        }
    }

    #[test]
    fn validates_frame_counts() {
        for count in [0, 1, MAX_FRAMES, MAX_FRAMES + 1] {
            let expected = if count == 1 || count == MAX_FRAMES {
                Ok(())
            } else {
                Err(TxEip8141ValidationError::FrameCount(count))
            };
            assert_eq!(validate_frame_count(count), expected);
        }
    }

    #[test]
    fn total_fee_budget_is_independent_of_the_tip_cap() {
        for max_fee in [U256::ZERO, U256::from(1), U256::MAX] {
            let tx = TxEip8141 {
                fees: TransactionFees { max_fee, max_priority_fee_per_gas: U256::MAX },
                ..valid_tx()
            };
            assert_eq!(tx.validate(), Ok(()));
        }
    }

    #[test]
    fn validates_reserved_frame_flags() {
        use TxEip8141ValidationError as Error;
        for flags in 0..=u8::MAX {
            let frame = Frame { flags, ..Default::default() };
            let expected =
                if flags < 8 { Ok(()) } else { Err(Error::ReservedFlags { index: 3, flags }) };
            assert_eq!(validate_frame_fields(&frame, Address::ZERO, 3), expected);
        }
    }

    #[test]
    fn validates_frame_value() {
        use TxEip8141ValidationError as Error;
        for mode in [FrameMode::Default, FrameMode::Verify, FrameMode::Sender] {
            let mut frame = Frame { mode, ..Default::default() };
            assert_eq!(validate_frame_fields(&frame, Address::ZERO, 2), Ok(()));
            frame.value = U256::from(1);
            let expected = if mode == FrameMode::Sender {
                Ok(())
            } else {
                Err(Error::ValueOutsideSenderFrame { index: 2 })
            };
            assert_eq!(validate_frame_fields(&frame, Address::ZERO, 2), expected);
        }
    }

    #[test]
    fn validates_execution_approval_target() {
        use TxEip8141ValidationError as Error;
        let sender = Address::repeat_byte(2);
        let mut frame = Frame::default();
        for scope in [ApprovalScope::Execution, ApprovalScope::ExecutionAndPayment] {
            frame.flags = scope as u8;
            for target in [FrameAddress::default(), sender.into()] {
                frame.target = target;
                assert_eq!(validate_frame_fields(&frame, sender, 1), Ok(()));
            }
            for target in [Address::ZERO, Address::repeat_byte(1)] {
                frame.target = target.into();
                assert_eq!(
                    validate_frame_fields(&frame, sender, 1),
                    Err(Error::ExecutionApprovalTarget { index: 1 })
                );
            }
        }
        // Payment approval may target a paymaster, and VERIFY does not require an approval scope.
        frame.flags = ApprovalScope::Payment as u8;
        assert_eq!(validate_frame_fields(&frame, sender, 1), Ok(()));
        frame.mode = FrameMode::Verify;
        frame.flags = 0;
        assert_eq!(validate_frame_fields(&frame, sender, 1), Ok(()));
    }

    #[test]
    fn validates_atomic_batch_context() {
        use TxEip8141ValidationError as Error;
        let next = Frame::default();
        let verify = Frame { mode: FrameMode::Verify, ..Default::default() };
        let mut frame = Frame { flags: 4, ..Default::default() };
        assert_eq!(validate_atomic_batch(&frame, Some(&next), false, 2), Ok(()));
        for next in [None, Some(&verify)] {
            assert_eq!(
                validate_atomic_batch(&frame, next, false, 2),
                Err(Error::AtomicBatch { index: 2 })
            );
        }
        frame.mode = FrameMode::Verify;
        assert_eq!(
            validate_atomic_batch(&frame, Some(&next), false, 2),
            Err(Error::AtomicBatch { index: 2 })
        );
        frame.mode = FrameMode::Default;
        for scope in
            [ApprovalScope::Execution, ApprovalScope::Payment, ApprovalScope::ExecutionAndPayment]
        {
            frame.flags = 4 | scope as u8;
            assert_eq!(
                validate_atomic_batch(&frame, Some(&next), false, 2),
                Err(Error::ApprovalInAtomicBatch { index: 2 })
            );
            // The unflagged terminator is still part of the preceding batch.
            frame.flags = scope as u8;
            assert_eq!(
                validate_atomic_batch(&frame, None, true, 2),
                Err(Error::ApprovalInAtomicBatch { index: 2 })
            );
            assert_eq!(validate_atomic_batch(&frame, None, false, 2), Ok(()));
        }
        frame.flags = 0;
        assert_eq!(validate_atomic_batch(&frame, None, true, 2), Ok(()));
    }

    #[test]
    fn validates_atomic_batch_boundaries() {
        use TxEip8141ValidationError as Error;
        let mut tx = valid_tx();
        tx.frames[0].flags = 4;
        assert_eq!(tx.validate(), Err(Error::AtomicBatch { index: 0 }));
        tx.frames.push(Frame::default());
        assert_eq!(tx.validate(), Ok(()));
        for index in 0..2 {
            tx.frames[index].mode = FrameMode::Verify;
            assert_eq!(tx.validate(), Err(Error::AtomicBatch { index: 0 }));
            tx.frames[index].mode = FrameMode::Sender;
        }
        // A terminating frame belongs to its batch, but the next frame does not.
        tx.frames[1].flags = 1;
        assert_eq!(tx.validate(), Err(Error::ApprovalInAtomicBatch { index: 1 }));
        tx.frames[1].flags = 0;
        tx.frames.push(Frame { flags: 1, ..Default::default() });
        assert_eq!(tx.validate(), Ok(()));
        // Consecutive batches are independently terminated.
        tx.frames[2].flags = 4;
        tx.frames.push(Frame::default());
        assert_eq!(tx.validate(), Ok(()));
    }

    #[test]
    fn validates_expiry_verifiers() {
        use TxEip8141ValidationError as Error;
        let expiry = Frame {
            mode: FrameMode::Verify,
            target: EXPIRY_VERIFIER.into(),
            data: Bytes::from(1_000u64.to_be_bytes().to_vec()),
            ..Default::default()
        };
        assert_eq!(validate_expiry_verifier(&expiry, false, 3), Ok(()));
        assert_eq!(
            validate_expiry_verifier(&expiry, true, 3),
            Err(Error::ExpiryVerifier { index: 3 })
        );
        assert_eq!(validate_expiry_verifier(&Frame::default(), true, 3), Ok(()));
        let mut frame = expiry.clone();
        frame.flags = 1;
        assert_eq!(
            validate_expiry_verifier(&frame, false, 3),
            Err(Error::ExpiryVerifier { index: 3 })
        );
        frame = expiry.clone();
        frame.limits.state = 1;
        assert_eq!(
            validate_expiry_verifier(&frame, false, 3),
            Err(Error::ExpiryVerifier { index: 3 })
        );
        for len in [0, 7, 9] {
            frame = expiry.clone();
            frame.data = vec![0; len].into();
            assert_eq!(
                validate_expiry_verifier(&frame, false, 3),
                Err(Error::ExpiryVerifier { index: 3 })
            );
        }
        let frames = [expiry.clone(), Frame::default(), expiry];
        assert_eq!(
            validate_frames(&frames, Address::ZERO),
            Err(Error::ExpiryVerifier { index: 2 })
        );
    }

    #[test]
    fn validates_blob_fields() {
        use TxEip8141ValidationError as Error;
        assert_eq!(validate_blobs(&[]), Ok(()));
        let mut hashes = vec![B256::repeat_byte(VERSIONED_HASH_VERSION_KZG); 6];
        assert_eq!(validate_blobs(&hashes), Ok(()));
        hashes.push(B256::repeat_byte(VERSIONED_HASH_VERSION_KZG));
        assert_eq!(validate_blobs(&hashes), Err(Error::BlobCount(7)));
        hashes.pop();
        hashes[1] = B256::ZERO;
        assert_eq!(validate_blobs(&hashes), Err(Error::BlobVersion { index: 1, version: 0 }));
    }

    #[test]
    fn validates_frame_gas_sum() {
        use TxEip8141ValidationError as Error;
        assert_eq!(checked_frame_gas(10, FrameLimits { execution: 20, state: 30 }), Ok(60));
        assert_eq!(
            checked_frame_gas(0, FrameLimits { execution: 0, state: u64::MAX }),
            Ok(u64::MAX)
        );
        assert_eq!(
            checked_frame_gas(0, FrameLimits { execution: 1, state: u64::MAX }),
            Err(Error::FrameGasOverflow)
        );
        assert_eq!(
            checked_frame_gas(u64::MAX, FrameLimits { execution: 1, state: 0 }),
            Err(Error::FrameGasOverflow)
        );
    }

    #[test]
    fn validation_reports_first_failure() {
        use TxEip8141ValidationError as Error;
        let mut tx = TxEip8141 {
            fees: TransactionFees { max_priority_fee_per_gas: U256::from(1), ..Default::default() },
            blob_versioned_hashes: vec![B256::ZERO],
            ..Default::default()
        };
        assert_eq!(tx.validate(), Err(Error::FrameCount(0)));
        tx.frames = vec![
            Frame {
                flags: 8,
                limits: FrameLimits { execution: 1, state: u64::MAX },
                ..Default::default()
            },
            Frame { flags: 16, ..Default::default() },
        ];
        tx.fees = TransactionFees::default();
        assert_eq!(tx.validate(), Err(Error::BlobVersion { index: 0, version: 0 }));
        tx.blob_versioned_hashes.clear();
        assert_eq!(tx.validate(), Err(Error::ReservedFlags { index: 0, flags: 8 }));
        tx.frames[0].flags = 0;
        // An overflowing frame is reported before a malformed later frame.
        assert_eq!(tx.validate(), Err(Error::FrameGasOverflow));
        tx.frames[0].limits = FrameLimits { execution: MAX_TX_GAS_LIMIT_OSAKA, state: 0 };
        assert_eq!(tx.validate(), Err(Error::ReservedFlags { index: 1, flags: 16 }));
        tx.frames[1].flags = 0;
        // The execution cap is checked after all frame fields and budgets.
        assert_eq!(tx.validate(), Err(Error::ExecutionGasLimit(MAX_TX_GAS_LIMIT_OSAKA + 12_950)));
        tx.frames[0].limits.execution = 0;
        assert_eq!(tx.validate(), Ok(()));
    }

    #[test]
    fn validates_gas_boundaries() {
        use TxEip8141ValidationError as Error;
        let mut tx = valid_tx();
        tx.frames[0].limits.execution = MAX_TX_GAS_LIMIT_OSAKA - 12_475;
        assert_eq!(tx.gas_limits().execution, MAX_TX_GAS_LIMIT_OSAKA);
        assert_eq!(tx.validate(), Ok(()));
        tx.frames[0].limits.execution += 1;
        assert_eq!(tx.validate(), Err(Error::ExecutionGasLimit(MAX_TX_GAS_LIMIT_OSAKA + 1)));
        tx.frames[0].limits = FrameLimits { execution: 1, state: u64::MAX };
        assert_eq!(tx.validate(), Err(Error::FrameGasOverflow));
        tx.frames[0].limits = FrameLimits { execution: 0, state: u64::MAX };
        tx.frames
            .push(Frame { limits: FrameLimits { execution: 0, state: 1 }, ..Default::default() });
        assert_eq!(tx.validate(), Err(Error::FrameGasOverflow));
        assert_eq!(tx.gas_limit(), u64::MAX);
    }

    #[test]
    fn gas_counts_encoded_frames_and_keeps_state_outside_floor() {
        let mut tx = valid_tx();
        tx.frames[0].data = vec![0, 1].into();
        tx.frames[0].limits = FrameLimits { execution: 0, state: 1_000 };
        tx.frames.insert(0, proof_frame(&[3; 65]));
        let fixed = 12_000 + 2 * 475;
        let floor = 12_000 + 153 * 64;
        assert_eq!(tx.gas_limits(), FrameLimits { execution: floor, state: 1_000 });
        assert_eq!(tx.gas_limit(), floor + 1_000);
        // Once execution dominates, only the standard intrinsic byte costs apply.
        tx.frames[1].limits.execution = 100_000;
        let intrinsic = fixed + 32 * 16 + 32 * 4 + 65 * 16 + 4 + 16;
        assert_eq!(tx.gas_limit(), intrinsic + 100_000 + 1_000);
    }

    #[test]
    fn gas_charges_value_transfers_only_to_other_accounts() {
        let mut tx = valid_tx();
        tx.frames[0].mode = FrameMode::Sender;
        tx.frames[0].value = U256::from(1);
        for (target, expected) in [(FrameAddress::default(), 12_576), (tx.sender.into(), 13_856)] {
            tx.frames[0].target = target;
            assert_eq!(tx.gas_limit(), expected);
        }
        tx.frames[0].target = Address::repeat_byte(1).into();
        assert_eq!(tx.gas_limit(), 18_475);
    }
}
