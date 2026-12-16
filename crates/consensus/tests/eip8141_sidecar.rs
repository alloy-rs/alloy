//! Standalone frame sidecar wire formats, hash invariants, and public API regressions.

use alloy_consensus::{
    transaction::{Either, Recovered},
    Extended, TxEip8141, TxEip8141Variant, TxEip8141WithSidecar,
};
use alloy_eips::{
    eip2718::{Decodable2718, Eip2718Error, Encodable2718, IsTyped2718},
    eip4844::{Blob, Bytes48},
    eip7594::{BlobTransactionSidecarEip7594, Decodable7594, CELLS_PER_EXT_BLOB},
    eip8141::{Frame, FrameMode, FRAME_TX_TYPE},
    Typed2718,
};
use alloy_primitives::{Address, Sealable, B256, U256};
use alloy_rlp::{Decodable, Encodable, Header};
use std::borrow::Cow;

type Sidecar = BlobTransactionSidecarEip7594;
type Variant = TxEip8141Variant<Sidecar>;
type WithSidecar = TxEip8141WithSidecar<Sidecar>;

fn transaction() -> TxEip8141 {
    let mut claim = vec![0x55; 32];
    claim.extend_from_slice(&[0x66; 32]);
    claim.extend_from_slice(&[0x77; 32]);
    let mut tx = TxEip8141 {
        chain_id: 1,
        sender: Address::repeat_byte(0x11),
        nonce: 7,
        frames: vec![
            Frame { mode: FrameMode::Proof, data: claim.into(), ..Default::default() },
            Frame::default(),
        ],
        blob_versioned_hashes: vec![B256::repeat_byte(1)],
        ..Default::default()
    };
    tx.fees.max_fee = U256::MAX;
    tx.fees.max_priority_fee_per_gas = U256::MAX;
    tx
}

fn sidecar() -> Sidecar {
    Sidecar::new(
        vec![Blob::default()],
        vec![Bytes48::repeat_byte(0x22)],
        vec![Bytes48::repeat_byte(0x33); CELLS_PER_EXT_BLOB],
    )
}

#[test]
fn sidecar_rlp_and_typed_roundtrip() {
    let wrapped = WithSidecar::new(transaction(), sidecar());
    let encoded = alloy_rlp::encode(&wrapped);
    assert_eq!(wrapped.length(), encoded.len());
    assert_eq!(WithSidecar::decode(&mut encoded.as_slice()).unwrap(), wrapped);
    assert_eq!(Variant::decode(&mut encoded.as_slice()).unwrap(), wrapped.clone().into());

    // The inner payload is the unchanged canonical transaction, followed by the
    // EIP-7594 field-level encoding, rather than a second transaction type byte.
    let mut input = encoded.as_slice();
    let mut fields = Header::decode_bytes(&mut input, true).unwrap();
    assert_eq!(TxEip8141::decode(&mut fields).unwrap(), wrapped.tx);
    assert_eq!(Sidecar::decode_7594(&mut fields).unwrap(), wrapped.sidecar);
    assert!(fields.is_empty());
    assert!(input.is_empty());

    assert_eq!(wrapped.ty(), FRAME_TX_TYPE);
    let typed = wrapped.encoded_2718();
    assert_eq!(typed[0], FRAME_TX_TYPE);
    assert_eq!(&typed[1..], encoded);
    assert_eq!(wrapped.encode_2718_len(), typed.len());
    assert_eq!(WithSidecar::decode_2718_exact(&typed).unwrap(), wrapped);
    let variant = Variant::from(wrapped);
    assert_eq!(variant.ty(), FRAME_TX_TYPE);
    assert!(<Variant as IsTyped2718>::is_type(FRAME_TX_TYPE));
    assert_eq!(variant.encoded_2718(), typed);
    assert_eq!(variant.encode_2718_len(), typed.len());
    assert_eq!(Variant::decode_2718_exact(&typed).unwrap(), variant);
}

#[test]
fn bare_variant_preserves_main_encoding() {
    for chain_id in [0, 1, 0x7f, 0x80, u64::MAX] {
        for nonce_keys in [vec![], vec![U256::from(1)]] {
            let tx = TxEip8141 {
                chain_id,
                nonce_keys,
                frames: vec![Frame::default()],
                ..Default::default()
            };
            let variant = Variant::from(tx.clone());
            assert_eq!(alloy_rlp::encode(&variant), alloy_rlp::encode(&tx));
            assert_eq!(variant.encoded_2718(), tx.encoded_2718());
            assert_eq!(variant.trie_hash(), tx.trie_hash());
            assert_eq!(variant.canonical_hash(), tx.tx_hash());
            assert_eq!(Encodable2718::seal(variant.clone()).hash(), tx.tx_hash());
            assert_eq!(Variant::decode_2718_exact(&variant.encoded_2718()).unwrap(), variant);
            assert!(variant.sidecar().is_none());
        }
    }
}

#[test]
fn sidecar_mutation_preserves_canonical_hash_and_transaction() {
    let tx = transaction();
    let hash = tx.tx_hash();
    let trie_hash = tx.trie_hash();
    assert_ne!(hash, trie_hash);
    assert_eq!(tx.validate(), Ok(()));
    assert_eq!(Recovered::new_unchecked(tx.clone(), tx.sender).canonical_hash(), hash);
    assert_eq!(Cow::Borrowed(&tx).canonical_hash(), hash);
    assert_eq!(Cow::<TxEip8141>::Owned(tx.clone()).canonical_hash(), hash);
    assert_eq!(Either::<TxEip8141, TxEip8141>::Left(tx.clone()).canonical_hash(), hash);
    assert_eq!(Either::<TxEip8141, TxEip8141>::Right(tx.clone()).canonical_hash(), hash);
    assert_eq!(Extended::<TxEip8141, TxEip8141>::BuiltIn(tx.clone()).canonical_hash(), hash);
    assert_eq!(Extended::<TxEip8141, TxEip8141>::Other(tx.clone()).canonical_hash(), hash);
    let mut variant = Variant::from(WithSidecar::new(tx.clone(), sidecar()));
    let encoded = variant.encoded_2718();
    assert_eq!(variant.hash_slow(), hash);
    assert_eq!(variant.trie_hash(), trie_hash);
    assert_eq!(variant.canonical_hash(), hash);
    assert_eq!(Encodable2718::seal(variant.clone()).hash(), hash);
    assert_eq!(variant.tx(), &tx);
    variant.sidecar_mut().unwrap().cell_proofs[0] = Bytes48::repeat_byte(0x44);
    assert_ne!(variant.encoded_2718(), encoded);
    assert_eq!(variant.hash_slow(), hash);
    assert_eq!(variant.trie_hash(), trie_hash);
    assert_eq!(variant.canonical_hash(), hash);
    assert_eq!(Encodable2718::seal(variant.clone()).hash(), hash);
    assert_eq!(variant.tx(), &tx);
    let Variant::TxEip8141WithSidecar(wrapped) = variant else { panic!("missing sidecar") };
    assert_eq!(wrapped.hash_slow(), hash);
    assert_eq!(wrapped.trie_hash(), trie_hash);
    assert_eq!(wrapped.canonical_hash(), hash);
    assert_eq!(Encodable2718::seal(wrapped.clone()).hash(), hash);
    assert_eq!(wrapped.tx(), &tx);
    assert_eq!(wrapped.sidecar().cell_proofs[0], Bytes48::repeat_byte(0x44));
    let (inner, sidecar) = wrapped.into_parts();
    assert_eq!(inner, tx);
    assert_eq!(sidecar.cell_proofs[0], Bytes48::repeat_byte(0x44));
}

#[test]
fn bare_pooled_transaction_requires_sidecar_for_blobs() {
    let tx = transaction();
    assert!(TxEip8141::decode_2718_exact(&tx.encoded_2718()).is_ok());
    assert!(matches!(
        Variant::decode_2718_exact(&tx.encoded_2718()),
        Err(Eip2718Error::RlpError(alloy_rlp::Error::Custom(
            "pooled frame transaction requires a blob sidecar"
        )))
    ));
}

#[test]
fn rejects_wrong_type_and_untyped_fallback() {
    let wrapped = WithSidecar::new(transaction(), sidecar());
    let rlp = alloy_rlp::encode(&wrapped);
    assert!(matches!(
        WithSidecar::typed_decode(3, &mut rlp.as_slice()),
        Err(Eip2718Error::UnexpectedType(3))
    ));
    assert!(matches!(
        Variant::typed_decode(3, &mut rlp.as_slice()),
        Err(Eip2718Error::UnexpectedType(3))
    ));
    assert!(WithSidecar::fallback_decode(&mut rlp.as_slice()).is_err());
    assert!(Variant::fallback_decode(&mut rlp.as_slice()).is_err());
    assert!(WithSidecar::decode(&mut [0x80].as_slice()).is_err());
    assert!(Variant::decode(&mut [0x80].as_slice()).is_err());
}

#[test]
fn decoding_leaves_following_transaction_untouched() {
    let wrapped = WithSidecar::new(transaction(), sidecar());
    let mut bytes = alloy_rlp::encode(&wrapped);
    let following = alloy_rlp::encode(TxEip8141::default());
    bytes.extend_from_slice(&following);
    let mut input = bytes.as_slice();
    assert_eq!(WithSidecar::decode(&mut input).unwrap(), wrapped);
    assert_eq!(input, following);
    let mut input = bytes.as_slice();
    assert_eq!(Variant::decode(&mut input).unwrap(), wrapped.into());
    assert_eq!(input, following);
}

#[test]
fn decoder_is_bounded_by_outer_payload() {
    let encoded = alloy_rlp::encode(WithSidecar::new(transaction(), sidecar()));
    let mut fields = encoded.as_slice();
    let header = Header::decode(&mut fields).unwrap();
    let mut malformed = Vec::new();
    Header { list: true, payload_length: header.payload_length - 1 }.encode(&mut malformed);
    malformed.extend_from_slice(fields);
    let mut input = malformed.as_slice();
    assert!(WithSidecar::decode(&mut input).is_err());
    assert_eq!(input, &fields[fields.len() - 1..]);
    let mut input = malformed.as_slice();
    assert!(Variant::decode(&mut input).is_err());
    assert_eq!(input, &fields[fields.len() - 1..]);
}

#[test]
fn rejects_extra_fields_inside_wrapper() {
    let encoded = alloy_rlp::encode(WithSidecar::new(transaction(), sidecar()));
    let mut fields = encoded.as_slice();
    let header = Header::decode(&mut fields).unwrap();
    let mut malformed = Vec::new();
    Header { list: true, payload_length: header.payload_length + 1 }.encode(&mut malformed);
    malformed.extend_from_slice(fields);
    malformed.push(0x80);
    assert_eq!(
        WithSidecar::decode(&mut malformed.as_slice()),
        Err(alloy_rlp::Error::UnexpectedLength)
    );
    assert!(Variant::decode(&mut malformed.as_slice()).is_err());
}
