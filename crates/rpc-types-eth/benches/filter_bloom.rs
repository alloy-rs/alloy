//! Header bloom prefiltering with the same filter reused across a block range.

use alloy_primitives::{keccak256, Address, Bloom, B256};
use alloy_rpc_types_eth::Filter;
use criterion::{criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion, Throughput};
use std::hint::black_box;

fn address(id: u64) -> Address {
    Address::from_word(B256::left_padding_from(&id.to_be_bytes()))
}

fn headers(log_count: u64) -> Vec<Bloom> {
    (0u64..64)
        .map(|block| {
            let mut bloom = Bloom::ZERO;
            for index in 0..log_count {
                let id = 100_000 + block * log_count + index;
                let emitter = if index == 0 && block % 4 == 0 { address(0) } else { address(id) };
                bloom.accrue_raw_log(
                    emitter,
                    &[B256::with_last_byte(42), keccak256(id.to_be_bytes())],
                );
            }
            bloom
        })
        .collect()
}

fn scan(filter: &Filter, headers: &[Bloom]) {
    for header in headers {
        black_box(filter.matches_bloom(*black_box(header)));
    }
}

fn filter_bloom(c: &mut Criterion) {
    let mut group = c.benchmark_group("matches_bloom");
    for (label, log_count) in [("empty", 0), ("light", 3), ("busy", 80)] {
        let headers = headers(log_count);
        group.throughput(Throughput::Elements(headers.len() as u64));
        for count in [0, 1, 16, 256, 4096] {
            let filter = Filter::new().address((0..count).map(address).collect::<Vec<_>>());
            group.bench_function(BenchmarkId::new(label, count), |b| {
                b.iter(|| scan(&filter, &headers))
            });
        }
    }
    let busy_headers = headers(80);
    let topics =
        (0u64..256).map(|id| B256::left_padding_from(&id.to_be_bytes())).collect::<Vec<_>>();
    let topics_only = Filter::new().event_signature(topics);
    let combined = topics_only.clone().address((0..16).map(address).collect::<Vec<_>>());
    for (label, filter) in [("topics", topics_only), ("addresses_and_topics", combined)] {
        group.bench_function(label, |b| b.iter(|| scan(&filter, &busy_headers)));
    }
    group.finish();

    let header = headers(3)[0];
    let mut cold = c.benchmark_group("first_bloom_match");
    for count in [1, 256, 4096] {
        let filter = Filter::new().address((0..count).map(address).collect::<Vec<_>>());
        cold.bench_function(BenchmarkId::from_parameter(count), |b| {
            b.iter_batched_ref(
                || filter.clone(),
                |f| f.matches_bloom(black_box(header)),
                BatchSize::SmallInput,
            )
        });
    }
    cold.finish();
}

criterion_group!(benches, filter_bloom);
criterion_main!(benches);
