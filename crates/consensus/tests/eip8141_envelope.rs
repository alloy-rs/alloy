//! Transaction identity and trie commitments in a custom derived frame envelope.
use alloy_consensus::{TransactionEnvelope, TxEip8141};
use alloy_eips::{eip8141::Frame, Encodable2718};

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
