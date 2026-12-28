//! RLP encoding and hashing of Ethereum block headers.

use alloy_consensus::Header;
use criterion::{criterion_group, criterion_main, Criterion};
use std::hint::black_box;

fn header_hash(c: &mut Criterion) {
    let sepolia =
        serde_json::from_str(include_str!("../../rpc-types-eth/testdata/tenderly.sepolia.json"))
            .unwrap();
    let mut group = c.benchmark_group("header_hash");
    for (name, header) in [("default", Header::default()), ("sepolia", sepolia)] {
        group.bench_function(name, |b| b.iter(|| black_box(&header).hash_slow()));
    }
    group.finish();
}

criterion_group!(benches, header_hash);
criterion_main!(benches);
