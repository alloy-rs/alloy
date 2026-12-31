use alloy_consensus::transaction::SignerRecoverable;
use alloy_consensus::TxEnvelope;
use alloy_eips::eip2718::Decodable2718;
use alloy_primitives::{address, hex};

const RAW: &str = "04f9012c0180841dcd6500842d4cae0082ea60948ad1ed2f24582dff6d5deb15e56a2fd5ad2a240e8891627a77bb058a8180c0f8b8f85a01948bf7ef9275d25c3cc97795d429bbeee3fa93491c8080a079be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798a0048a2eeb9cee23679e17e8f21790a353768acdbc0decf41f8199727a2c75fccbf85a01948bf7ef9275d25c3cc97795d429bbeee3fa93491c8080a079be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798a0048a2eeb9cee23679e17e8f21790a353768acdbc0decf41f8199727a2c75fccb01a079be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798a03fd7c2d263cab97a2542c9fd1fc8daf7990d86fae0c3949fc16d8bfab71c9725";
const ESPERADO: alloy_primitives::Address = address!("0x3f17f1962B36e491b30A40b2405849e597Ba5FB5");

#[test]
fn emisor_del_infinito_por_la_cadena_completa() {
    let bytes = hex::decode(RAW).expect("hex");
    let mut slice: &[u8] = &bytes;
    let envelope = TxEnvelope::decode_2718(&mut slice).expect("decodificar");
    assert!(matches!(envelope, TxEnvelope::Eip7702(_)), "debe ser tipo 4");
    let recuperada = envelope.try_into_recovered().expect("recuperar emisor");
    assert_eq!(recuperada.signer(), ESPERADO);
}
