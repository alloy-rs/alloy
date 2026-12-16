//! Transaction identity and trie commitments through derived and canonical envelopes.
use alloy_consensus::{TransactionEnvelope, TxEip8141, TxEnvelope, TxType, TypedTransaction};
use alloy_eips::{
    eip8141::{Frame, FrameMode},
    Decodable2718, Encodable2718,
};
use alloy_primitives::{B256, U256};

#[derive(Clone, Debug, TransactionEnvelope)]
#[envelope(arbitrary_cfg(feature = "arbitrary"))]
enum CustomFrameEnvelope {
    #[envelope(ty = 6)]
    Frame(TxEip8141),
}

#[test]
fn derived_frame_envelope_preserves_transaction_identity() {
    let tx = TxEip8141 { chain_id: 1, frames: vec![Frame::default()], ..Default::default() };
    tx.validate().unwrap();
    let identity = tx.tx_hash();
    let commitment = tx.trie_hash();
    assert_ne!(identity, commitment);
    let envelope = CustomFrameEnvelope::Frame(tx);
    assert_eq!(envelope.trie_hash(), commitment);
    assert_eq!(envelope.canonical_hash(), identity);
    let sealed = Encodable2718::seal(envelope);
    assert_eq!(sealed.hash(), identity);
    assert_eq!(sealed.trie_hash(), commitment);
}

fn frame_transaction() -> TxEip8141 {
    let mut claim = B256::repeat_byte(1).to_vec();
    claim.extend_from_slice(B256::ZERO.as_slice());
    claim.extend_from_slice(&[1, 2, 3]);
    TxEip8141 {
        chain_id: 1,
        frames: vec![
            Frame { mode: FrameMode::Proof, data: claim.into(), ..Default::default() },
            Frame::default(),
        ],
        ..Default::default()
    }
}

#[test]
fn pooled_frame_envelope_requires_sidecars_only_for_blobs() {
    use alloy_consensus::{
        transaction::PooledTransaction, EthereumTxEnvelope, TxEip4844, TxEip4844WithSidecar,
    };
    use alloy_eips::eip7594::BlobTransactionSidecarVariant;
    type CrossForkPooled = EthereumTxEnvelope<TxEip4844WithSidecar<BlobTransactionSidecarVariant>>;

    for has_blobs in [true, false] {
        let tx = TxEip8141 {
            blob_versioned_hashes: if has_blobs { vec![B256::repeat_byte(1)] } else { vec![] },
            ..frame_transaction()
        };
        tx.validate().unwrap();
        let envelope = TxEnvelope::from(tx.clone());
        let bytes = envelope.encoded_2718();
        let network = alloy_rlp::encode(&envelope);
        assert_eq!(TxEnvelope::decode_2718_exact(&bytes).unwrap(), envelope);
        assert_eq!(TxEnvelope::network_decode(&mut network.as_slice()).unwrap(), envelope);
        let plain = EthereumTxEnvelope::<TxEip4844>::decode_2718_exact(&bytes).unwrap();
        assert_eq!(plain, tx.into());
        let converted = envelope.clone().try_into_pooled();
        let converted_plain: Result<PooledTransaction, _> = plain.try_into_pooled();
        let decoded = PooledTransaction::decode_2718_exact(&bytes);
        let decoded_network = PooledTransaction::network_decode(&mut network.as_slice());
        let decoded_rlp = alloy_rlp::decode_exact::<PooledTransaction>(&network);
        let cross_fork = CrossForkPooled::decode_2718_exact(&bytes);
        let cross_fork_network = CrossForkPooled::network_decode(&mut network.as_slice());
        if has_blobs {
            assert!(converted.is_err());
            assert!(converted_plain.is_err());
            assert!(decoded.is_err());
            assert!(decoded_network.is_err());
            assert!(decoded_rlp.is_err());
            assert!(cross_fork.is_err());
            assert!(cross_fork_network.is_err());
        } else {
            let decoded = decoded.unwrap();
            assert_eq!(decoded_network.unwrap(), decoded);
            assert_eq!(decoded_rlp.unwrap(), decoded);
            assert_eq!(converted_plain.unwrap(), decoded);
            assert_eq!(converted.unwrap().canonical_hash(), envelope.canonical_hash());
            assert_eq!(decoded.canonical_hash(), envelope.canonical_hash());
            assert_eq!(decoded.trie_hash(), envelope.trie_hash());
            let cross_fork = cross_fork.unwrap();
            assert_eq!(cross_fork_network.unwrap(), cross_fork);
            assert_eq!(cross_fork.canonical_hash(), envelope.canonical_hash());
        }
    }
}

#[test]
fn canonical_frame_envelope_roundtrip_and_identity() {
    let tx = frame_transaction();
    let identity = tx.tx_hash();
    let commitment = tx.trie_hash();
    let bytes = tx.encoded_2718();
    let mut envelope = TxEnvelope::from(tx.clone());
    assert_eq!(TxType::try_from(6u8).unwrap(), TxType::Eip8141);
    assert!(envelope.tx_type().is_eip8141());
    assert_eq!(envelope.encoded_2718(), bytes);
    assert_eq!(envelope.encode_2718_len(), bytes.len());
    assert_eq!(*envelope.hash(), identity);
    assert_eq!(envelope.canonical_hash(), identity);
    assert_eq!(envelope.trie_hash(), commitment);
    assert_ne!(identity, commitment);
    assert_eq!(envelope.signature_hash(), tx.signature_hash());
    assert!(envelope.signature().is_none());
    assert!(envelope.input_mut().is_none());
    assert!(envelope.clone().into_signed().is_err());

    let decoded = TxEnvelope::decode_2718_exact(&bytes).unwrap();
    assert_eq!(decoded, envelope);
    assert_eq!(*decoded.tx_hash(), identity);
    let typed = TypedTransaction::from(decoded);
    assert_eq!(typed, TypedTransaction::Eip8141(tx.clone()));
    assert_eq!(TypedTransaction::decode_unsigned(&mut bytes.as_slice()).unwrap(), typed);
    assert_eq!(alloy_consensus::SignableTransaction::signature_hash(&typed), tx.signature_hash());
    let signed =
        alloy_consensus::Signed::new_unhashed(typed, alloy_primitives::Signature::test_signature());
    assert_eq!(*signed.hash(), identity);
    assert_eq!(signed.canonical_hash(), identity);
    assert_eq!(signed.trie_hash(), commitment);
    assert_eq!(TxEnvelope::from(signed), envelope);
    let mapped = envelope.clone().map_eip4844(alloy_consensus::TxEip4844::from);
    assert_eq!(*mapped.hash(), identity);
    assert_eq!(mapped.trie_hash(), commitment);
    let sealed = Encodable2718::seal(envelope.clone());
    assert_eq!(sealed.hash(), identity);
    assert_eq!(sealed.trie_hash(), commitment);

    let network = alloy_rlp::encode(&envelope);
    let mut input = network.as_slice();
    assert_eq!(<TxEnvelope as alloy_rlp::Decodable>::decode(&mut input).unwrap(), envelope);
    assert!(input.is_empty());
    let mut concatenated = bytes.clone();
    concatenated.extend_from_slice(&bytes);
    let mut input = concatenated.as_slice();
    assert_eq!(TxEnvelope::decode_2718(&mut input).unwrap(), envelope);
    assert_eq!(input, bytes);
    assert!(TxEnvelope::decode_2718_exact(&concatenated).is_err());
    for length in 0..bytes.len() {
        assert!(TxEnvelope::decode_2718_exact(&bytes[..length]).is_err());
    }

    // Canonical envelope decoding retains the standalone structural-decode/validate boundary.
    let mut reserved = tx;
    reserved.nonce_keys.push(U256::ZERO);
    let decoded = TxEnvelope::decode_2718_exact(&reserved.encoded_2718()).unwrap();
    let TxEnvelope::Eip8141(decoded) = decoded else { panic!("expected frame transaction") };
    assert!(decoded.validate().is_err());
}

#[cfg(any(feature = "secp256k1", feature = "k256"))]
#[test]
fn frames_do_not_recover_an_ecdsa_signer() {
    use alloy_consensus::transaction::SignerRecoverable;
    let envelope = TxEnvelope::from(frame_transaction());
    assert!(envelope.recover_signer().is_err());
    assert!(envelope.recover_signer_unchecked().is_err());
    let mut buffer = Vec::new();
    assert!(envelope.recover_with_buf(&mut buffer).is_err());
    assert!(envelope.recover_unchecked_with_buf(&mut buffer).is_err());
    let typed = TypedTransaction::from(envelope);
    let signed =
        alloy_consensus::Signed::new_unhashed(typed, alloy_primitives::Signature::test_signature());
    assert!(signed.recover_signer().is_err());
    assert!(signed.recover_signer_unchecked().is_err());
    assert!(signed.recover_with_buf(&mut buffer).is_err());
    assert!(signed.recover_unchecked_with_buf(&mut buffer).is_err());
}

#[cfg(feature = "serde")]
#[test]
fn canonical_frame_envelope_serde_preserves_identity() {
    let envelope = TxEnvelope::from(frame_transaction());
    let json = serde_json::to_string(&envelope).unwrap();
    let decoded: TxEnvelope = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, envelope);
    assert_eq!(decoded.hash(), envelope.hash());
    assert_eq!(decoded.trie_hash(), envelope.trie_hash());
    let typed = TypedTransaction::from(envelope);
    assert_eq!(
        serde_json::from_str::<TypedTransaction>(&serde_json::to_string(&typed).unwrap()).unwrap(),
        typed
    );
}

#[cfg(all(feature = "serde", feature = "serde-bincode-compat"))]
#[test]
fn canonical_frame_envelope_bincode_preserves_identity() {
    use serde::{Deserialize, Serialize};
    use serde_with::serde_as;

    #[serde_as]
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Data {
        #[serde_as(as = "alloy_consensus::serde_bincode_compat::EthereumTxEnvelope<'_>")]
        envelope: alloy_consensus::EthereumTxEnvelope<alloy_consensus::TxEip4844>,
    }
    let data = Data { envelope: frame_transaction().into() };
    let encoded = bincode::serde::encode_to_vec(&data, bincode::config::legacy()).unwrap();
    let (decoded, used): (Data, _) =
        bincode::serde::decode_from_slice(&encoded, bincode::config::legacy()).unwrap();
    assert_eq!(used, encoded.len());
    assert_eq!(decoded, data);
    assert_eq!(decoded.envelope.hash(), data.envelope.hash());
    assert_eq!(decoded.envelope.trie_hash(), data.envelope.trie_hash());
}
