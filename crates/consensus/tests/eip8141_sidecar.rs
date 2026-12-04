//! Standalone frame sidecar wire formats, hash invariants, and public API regressions.

use alloy_consensus::{Transaction, TxEip8141, TxEip8141Variant, TxEip8141WithSidecar};
use alloy_eips::{
    eip2718::{Decodable2718, Eip2718Error, Encodable2718, IsTyped2718},
    eip4844::{Blob, Bytes48},
    eip7594::{BlobTransactionSidecarEip7594, Decodable7594, CELLS_PER_EXT_BLOB},
    eip8141::{Frame, FrameSignature, SignatureMessage, SignatureScheme, FRAME_TX_TYPE},
    Typed2718,
};
use alloy_primitives::{Address, Sealable, B256, U256};
use alloy_rlp::{Decodable, Encodable, Header};

type Sidecar = BlobTransactionSidecarEip7594;
type Variant = TxEip8141Variant<Sidecar>;
type WithSidecar = TxEip8141WithSidecar<Sidecar>;

fn transaction() -> TxEip8141 {
    let mut tx = TxEip8141 {
        chain_id: 1,
        sender: Address::repeat_byte(0x11),
        nonce: 7,
        nonce_keys: Some(vec![U256::from(1)]),
        frames: vec![Frame::default()],
        signatures: vec![FrameSignature {
            scheme: SignatureScheme::Arbitrary,
            signer: Address::repeat_byte(0x55).into(),
            msg: SignatureMessage::Explicit(B256::repeat_byte(0x66)),
            signature: vec![0x77; 32].into(),
        }],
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

    let typed = wrapped.encoded_2718();
    assert_eq!(typed[0], FRAME_TX_TYPE);
    assert_eq!(&typed[1..], encoded);
    assert_eq!(wrapped.encode_2718_len(), typed.len());
    assert_eq!(WithSidecar::decode_2718_exact(&typed).unwrap(), wrapped);
    let variant = Variant::from(wrapped);
    assert_eq!(variant.encoded_2718(), typed);
    assert_eq!(variant.encode_2718_len(), typed.len());
    assert_eq!(Variant::decode_2718_exact(&typed).unwrap(), variant);
}

#[test]
fn bare_variant_preserves_main_encoding() {
    for chain_id in [0, 1, 0x7f, 0x80, u64::MAX] {
        for nonce_keys in [None, Some(vec![]), Some(vec![U256::from(1)])] {
            let tx = TxEip8141 {
                chain_id,
                nonce_keys,
                frames: vec![Frame::default()],
                signatures: vec![FrameSignature {
                    scheme: SignatureScheme::Arbitrary,
                    signer: Address::repeat_byte(0x55).into(),
                    msg: SignatureMessage::Explicit(B256::repeat_byte(0x66)),
                    signature: vec![0x77; 32].into(),
                }],
                ..Default::default()
            };
            let variant = Variant::from(tx.clone());
            assert_eq!(alloy_rlp::encode(&variant), alloy_rlp::encode(&tx));
            assert_eq!(variant.encoded_2718(), tx.encoded_2718());
            assert_eq!(Variant::decode_2718_exact(&variant.encoded_2718()).unwrap(), variant);
            assert!(variant.sidecar().is_none());
        }
    }
}

#[test]
fn sidecar_mutation_preserves_canonical_hash_and_transaction() {
    let tx = transaction();
    let hash = tx.tx_hash();
    let mut variant = Variant::from(WithSidecar::new(tx.clone(), sidecar()));
    let encoded = variant.encoded_2718();
    assert_eq!(variant.hash_slow(), hash);
    assert_eq!(variant.tx(), &tx);
    variant.sidecar_mut().unwrap().cell_proofs[0] = Bytes48::repeat_byte(0x44);
    assert_ne!(variant.encoded_2718(), encoded);
    assert_eq!(variant.hash_slow(), hash);
    assert_eq!(variant.tx(), &tx);
    let Variant::TxEip8141WithSidecar(wrapped) = variant else { panic!("missing sidecar") };
    assert_eq!(wrapped.hash_slow(), hash);
    assert_eq!(wrapped.tx(), &tx);
    assert_eq!(wrapped.sidecar().cell_proofs[0], Bytes48::repeat_byte(0x44));
    let (inner, sidecar) = wrapped.into_parts();
    assert_eq!(inner, tx);
    assert_eq!(sidecar.cell_proofs[0], Bytes48::repeat_byte(0x44));
}

#[test]
fn wrappers_preserve_transaction_fee_and_gas_accessors() {
    let tx = transaction();
    let wrapped = WithSidecar::new(tx.clone(), sidecar());
    let variant = Variant::from(wrapped.clone());
    for delegated in [&wrapped as &dyn Transaction, &variant as &dyn Transaction] {
        assert_eq!(delegated.chain_id(), tx.chain_id());
        assert_eq!(delegated.nonce(), tx.nonce());
        assert_eq!(delegated.gas_limit(), tx.gas_limit());
        assert_eq!(delegated.max_fee_per_gas(), tx.max_fee_per_gas());
        assert_eq!(delegated.effective_gas_price(Some(1)), tx.effective_gas_price(Some(1)));
        // The inner override subtracts the base fee before narrowing to u128.
        assert_eq!(delegated.effective_tip_per_gas(1), Some(u128::MAX));
        assert_eq!(delegated.blob_versioned_hashes(), tx.blob_versioned_hashes());
        assert_eq!(delegated.kind(), tx.kind());
        assert_eq!(delegated.input(), tx.input());
    }
    assert_eq!(wrapped.ty(), FRAME_TX_TYPE);
    assert_eq!(variant.ty(), FRAME_TX_TYPE);
    assert!(<Variant as IsTyped2718>::is_type(FRAME_TX_TYPE));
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

// A decoding-only sidecar need not implement Clone.
#[derive(Debug, PartialEq)]
struct DecodeOnly;

impl Decodable7594 for DecodeOnly {
    fn decode_7594(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        u8::decode(buf)?;
        Ok(Self)
    }
}

#[test]
fn decoding_does_not_require_clone() {
    let tx = transaction();
    let mut encoded = Vec::new();
    Header { list: true, payload_length: tx.length() + 1 }.encode(&mut encoded);
    tx.encode(&mut encoded);
    1u8.encode(&mut encoded);
    let decoded = TxEip8141WithSidecar::<DecodeOnly>::decode(&mut encoded.as_slice()).unwrap();
    assert_eq!(decoded.tx, tx);
    assert!(TxEip8141Variant::<DecodeOnly>::decode(&mut encoded.as_slice()).is_ok());
}

#[cfg(feature = "serde")]
#[test]
fn serde_preserves_bare_and_sidecar_variants() {
    let mut bare = transaction();
    bare.blob_versioned_hashes.clear();
    for variant in [Variant::from(bare), WithSidecar::new(transaction(), sidecar()).into()] {
        let json = serde_json::to_value(&variant).unwrap();
        let decoded: Variant = serde_json::from_value(json).unwrap();
        assert_eq!(decoded, variant);
    }
}
