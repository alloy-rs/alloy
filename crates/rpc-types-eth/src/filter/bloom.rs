//! Cached Ethereum bloom positions for log filter alternatives.

use alloy_primitives::{keccak256, Bloom, BLOOM_SIZE_BITS, BLOOM_SIZE_BYTES};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum BloomMatcher {
    Linear(Vec<[BloomBit; 3]>),
    Indexed {
        words: Box<[BloomWord; BLOOM_SIZE_BITS / 64]>,
        starts: Vec<usize>,
        pairs: Vec<[BloomBit; 2]>,
    },
}

impl BloomMatcher {
    pub(super) fn new<T: AsRef<[u8]>>(values: impl Iterator<Item = T>) -> Self {
        let mut positions = values
            .map(|value| {
                let hash = keccak256(value.as_ref());
                [0, 2, 4].map(|i| BloomBit::new(u16::from_be_bytes([hash[i], hash[i + 1]])))
            })
            .collect::<Vec<_>>();

        // For short lists, scanning costs less than walking the header's set bits.
        if positions.len() < MIN_INDEXED_VALUES {
            return Self::Linear(positions);
        }

        // A bucket holds the remaining two bits of every alternative with the same first bit.
        // Store buckets in bit order so a population count maps each occupied bit to its bucket.
        positions.sort_unstable_by_key(|[first, ..]| u16::from_be_bytes([first.byte, first.mask]));
        let mut words = Box::new([BloomWord::default(); BLOOM_SIZE_BITS / 64]);
        let mut starts = Vec::with_capacity(positions.len().min(BLOOM_SIZE_BITS) + 1);
        let mut pairs = Vec::with_capacity(positions.len());
        for [first, second, third] in positions {
            let word = &mut words[usize::from(first.byte) / 8];
            let mask = u64::from(first.mask) << (8 * (first.byte % 8));
            if word.mask == 0 {
                word.first_bucket = starts.len();
            }
            if word.mask & mask == 0 {
                word.mask |= mask;
                starts.push(pairs.len());
            }
            pairs.push([second, third]);
        }
        starts.push(pairs.len());
        Self::Indexed { words, starts, pairs }
    }

    pub(super) fn matches(&self, header: &Bloom) -> bool {
        match self {
            Self::Linear(entries) => entries
                .iter()
                .any(|&[a, b, c]| a.is_set(header) && b.is_set(header) && c.is_set(header)),
            Self::Indexed { words, starts, pairs } => {
                // The first wire byte is the low byte of each index word.
                for (word, bytes) in words.iter().zip(header.data().as_chunks::<8>().0) {
                    let mut bits = word.mask & u64::from_le_bytes(*bytes);
                    while bits != 0 {
                        let lower_bits = (1u64 << bits.trailing_zeros()) - 1;
                        let bucket =
                            word.first_bucket + (word.mask & lower_bits).count_ones() as usize;
                        if pairs[starts[bucket]..starts[bucket + 1]]
                            .iter()
                            .any(|&[b, c]| b.is_set(header) && c.is_set(header))
                        {
                            return true;
                        }
                        bits &= bits - 1;
                    }
                }
                false
            }
        }
    }
}

/// Crossover for repeated matching against both sparse and busy header blooms.
const MIN_INDEXED_VALUES: usize = 256;

/// Occupied first bits in one header word and the bucket number of its lowest occupied bit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BloomWord {
    mask: u64,
    first_bucket: usize,
}

/// The byte and mask of a Keccak-derived bit in the header's wire byte order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BloomBit {
    byte: u8,
    mask: u8,
}

impl BloomBit {
    fn new(hash_word: u16) -> Self {
        let bit = usize::from(hash_word) % BLOOM_SIZE_BITS;
        Self { byte: (BLOOM_SIZE_BYTES - 1 - bit / 8) as u8, mask: 1 << (bit % 8) }
    }

    fn is_set(self, header: &Bloom) -> bool {
        header.data()[usize::from(self.byte)] & self.mask != 0
    }
}
