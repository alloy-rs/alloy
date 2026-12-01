//! Hashing EIP-7685 execution requests.

use alloy_eips::{
    eip6110::DEPOSIT_REQUEST_TYPE, eip7002::WITHDRAWAL_REQUEST_TYPE,
    eip7251::CONSOLIDATION_REQUEST_TYPE, eip7685::Requests,
};
use alloy_primitives::Bytes;
use criterion::{criterion_group, criterion_main, Criterion};
use std::hint::black_box;

fn requests_hash(c: &mut Criterion) {
    // Each populated entry contains its type byte and one fixed-size request.
    let deposit = Bytes::from_static(&[DEPOSIT_REQUEST_TYPE; 193]);
    let withdrawal = Bytes::from_static(&[WITHDRAWAL_REQUEST_TYPE; 77]);
    let consolidation = Bytes::from_static(&[CONSOLIDATION_REQUEST_TYPE; 117]);
    let mut group = c.benchmark_group("requests_hash");
    for (name, requests) in [
        ("empty", Requests::default()),
        ("type_only", Requests::from_requests([[DEPOSIT_REQUEST_TYPE], [WITHDRAWAL_REQUEST_TYPE]])),
        ("one_populated", Requests::new(vec![withdrawal.clone()])),
        ("three_populated", Requests::new(vec![deposit, withdrawal, consolidation])),
    ] {
        group.bench_function(name, |b| b.iter(|| black_box(&requests).requests_hash()));
    }
    group.finish();
}

criterion_group!(benches, requests_hash);
criterion_main!(benches);
