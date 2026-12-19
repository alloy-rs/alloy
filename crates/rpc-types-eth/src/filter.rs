use crate::{BlockNumberOrTag, Log as RpcLog, Transaction};
use alloc::{borrow::Cow, string::String, vec::Vec};
use alloy_eips::BlockNumHash;
use alloy_primitives::{
    keccak256,
    map::{hash_set, HashSet},
    Address, BlockHash, Bloom, BloomInput, Log, LogData, B256, U256, U64,
};
use core::{
    hash::Hash,
    ops::{RangeFrom, RangeInclusive, RangeToInclusive},
};
use itertools::Itertools;

#[cfg(feature = "serde")]
pub(crate) use de::{read_field, FilterFields};
#[cfg(feature = "std")]
use std::sync::{Arc, OnceLock};

#[cfg(feature = "std")]
mod bloom;

/// A set of values used to filter logs.
///
/// Values in the set are ORed. An empty set is a wildcard and matches every value. When used in a
/// [`Filter`], an empty address set is omitted. The [`Filter`] deserializer treats
/// `null`, an empty array, or an array containing `null` as a wildcard that requires a topic at
/// that position. Such wildcards serialize as `null`, including at the end of the topic list.
#[derive(Clone, Debug, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(from = "HashSet<T>"))]
pub struct FilterSet<T: Eq + Hash> {
    set: HashSet<T>,

    // Only Filter uses this distinction. Empty sets still match every value.
    explicit_wildcard: bool,

    // Only callers requesting the individual 256-byte masks need this cache.
    #[cfg(feature = "std")]
    #[cfg_attr(feature = "serde", serde(skip, default))]
    bloom_filter: OnceLock<Arc<BloomFilter>>,

    #[cfg(feature = "std")]
    #[cfg_attr(feature = "serde", serde(skip, default))]
    bloom_matcher: OnceLock<Arc<bloom::BloomMatcher>>,
}

impl<T: Eq + Hash> PartialEq for FilterSet<T> {
    fn eq(&self, other: &Self) -> bool {
        // Filter compares the number of required positions separately.
        self.set == other.set
    }
}

/// Hashes the values in sorted order, so equal sets hash equally regardless of their iteration
/// order.
impl<T: Eq + Hash + Ord> Hash for FilterSet<T> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        let mut values = self.set.iter().collect::<Vec<_>>();
        values.sort_unstable();
        values.hash(state);
    }
}

impl<T: Eq + Hash> Default for FilterSet<T> {
    fn default() -> Self {
        Self {
            set: Default::default(),
            explicit_wildcard: false,
            #[cfg(feature = "std")]
            bloom_filter: Default::default(),
            #[cfg(feature = "std")]
            bloom_matcher: Default::default(),
        }
    }
}

impl<T: Eq + Hash> From<T> for FilterSet<T> {
    fn from(src: T) -> Self {
        Self { set: core::iter::once(src).collect(), ..Default::default() }
    }
}

impl<T: Eq + Hash> From<HashSet<T>> for FilterSet<T> {
    fn from(src: HashSet<T>) -> Self {
        Self { set: src, ..Default::default() }
    }
}

impl<T: Eq + Hash> From<Vec<T>> for FilterSet<T> {
    fn from(src: Vec<T>) -> Self {
        src.into_iter().collect::<HashSet<_>>().into()
    }
}

impl<T: Eq + Hash> From<ValueOrArray<T>> for FilterSet<T> {
    fn from(src: ValueOrArray<T>) -> Self {
        match src {
            ValueOrArray::Value(val) => val.into(),
            ValueOrArray::Array(arr) => arr.into(),
        }
    }
}

impl<T: Eq + Hash> From<ValueOrArray<Option<T>>> for FilterSet<T> {
    fn from(src: ValueOrArray<Option<T>>) -> Self {
        match src {
            ValueOrArray::Value(None) => Default::default(),
            ValueOrArray::Value(Some(val)) => val.into(),
            ValueOrArray::Array(arr) => {
                // If the array contains at least one `null` (ie. None), as it's considered
                // a "wildcard" value, the whole filter should be treated as matching everything,
                // thus is empty.
                if arr.iter().contains(&None) {
                    Default::default()
                } else {
                    // Otherwise, we flatten the array, knowing there are no `None` values
                    arr.into_iter().flatten().collect()
                }
            }
        }
    }
}

impl<T: Eq + Hash> IntoIterator for FilterSet<T> {
    type Item = T;
    type IntoIter = hash_set::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.set.into_iter()
    }
}

impl<T: Eq + Hash> FromIterator<T> for FilterSet<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        HashSet::from_iter(iter).into()
    }
}

impl<T: Eq + Hash> FilterSet<T> {
    /// Returns whether the filter is empty
    pub fn is_empty(&self) -> bool {
        self.set.is_empty()
    }

    /// Returns the number of values in the filter
    pub fn len(&self) -> usize {
        self.set.len()
    }

    /// Returns whether the given value matches the filter. If the filter is empty
    /// any value matches. Otherwise, the filter must include the value
    pub fn matches(&self, value: &T) -> bool {
        self.is_empty() || self.set.contains(value)
    }

    /// Returns an iterator over the underlying HashSet. Values are visited
    /// in an arbitrary order.
    pub fn iter(&self) -> hash_set::Iter<'_, T> {
        self.set.iter()
    }

    /// Check if the filter contains the given value
    pub fn contains(&self, value: &T) -> bool {
        self.set.contains(value)
    }

    /// Drop the bloom caches if initialized. This should be invoked by any
    /// method taking `&mut self`.
    fn unseal(&mut self) {
        #[cfg(feature = "std")]
        {
            self.bloom_filter.take();
            self.bloom_matcher.take();
        }
    }

    /// Insert a value into the filter
    pub fn insert(&mut self, value: T) -> bool {
        self.unseal();
        self.set.insert(value)
    }

    /// Remove a value from the filter (if present)
    pub fn remove(&mut self, value: &T) -> bool {
        if self.contains(value) {
            self.unseal();
            self.set.remove(value)
        } else {
            false
        }
    }
}

impl<T: AsRef<[u8]> + Eq + Hash> FilterSet<T> {
    /// Get a reference to the BloomFilter.
    #[cfg(feature = "std")]
    pub fn bloom_filter_ref(&self) -> &BloomFilter {
        if self.is_empty() {
            static EMPTY: BloomFilter = BloomFilter(Vec::new());
            return &EMPTY;
        }
        self.bloom_filter.get_or_init(|| Arc::new(self.make_bloom_filter()))
    }

    /// Returns a list of Bloom (BloomFilter) corresponding to the filter's values
    pub fn bloom_filter(&self) -> Cow<'_, BloomFilter> {
        #[cfg(feature = "std")]
        {
            Cow::Borrowed(self.bloom_filter_ref())
        }

        #[cfg(not(feature = "std"))]
        {
            Cow::Owned(self.make_bloom_filter())
        }
    }

    /// Returns a list of Bloom (BloomFilter) corresponding to the filter's values
    fn make_bloom_filter(&self) -> BloomFilter {
        self.set.iter().map(|a| BloomInput::Raw(a.as_ref()).into()).collect::<Vec<Bloom>>().into()
    }

    /// Tests a nonzero header bloom. An empty set is a wildcard.
    fn matches_bloom(&self, header: &Bloom) -> bool {
        if self.is_empty() {
            return true;
        }
        #[cfg(feature = "std")]
        {
            self.bloom_matcher
                .get_or_init(|| Arc::new(bloom::BloomMatcher::new(self.iter())))
                .matches(header)
        }
        #[cfg(not(feature = "std"))]
        {
            self.iter().any(|value| header.contains_input(BloomInput::Raw(value.as_ref())))
        }
    }
}

impl<T: Clone + Eq + Hash> FilterSet<T> {
    /// Returns a ValueOrArray inside an Option, so that:
    /// - If the filter is empty, it returns None
    /// - If the filter has only 1 value, it returns the single value
    /// - Otherwise it returns an array of values
    pub fn to_value_or_array(&self) -> Option<ValueOrArray<T>> {
        match self.set.len() {
            0 => None,
            1 => self.set.iter().next().cloned().map(ValueOrArray::Value),
            _ => Some(ValueOrArray::Array(self.set.iter().cloned().collect())),
        }
    }
}

/// A single topic
pub type Topic = FilterSet<B256>;

impl Topic {
    /// Extends the topic with a value that can be converted into a Topic
    pub fn extend<T: Into<Self>>(mut self, value: T) -> Self {
        self.unseal();
        self.set.extend(value.into());
        self
    }
}

impl From<U256> for Topic {
    fn from(src: U256) -> Self {
        Into::<B256>::into(src).into()
    }
}

impl From<Address> for Topic {
    fn from(address: Address) -> Self {
        address.into_word().into()
    }
}

impl From<bool> for Topic {
    fn from(value: bool) -> Self {
        B256::with_last_byte(value as u8).into()
    }
}

impl From<[u8; 32]> for Topic {
    fn from(bytes: [u8; 32]) -> Self {
        B256::from(bytes).into()
    }
}

/// Represents errors that can occur when setting block filters in `FilterBlockOption`.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FilterBlockError {
    /// Error indicating that the `from_block` is greater than the `to_block`.
    #[error("`from_block` ({from}) is greater than `to_block` ({to})")]
    FromBlockGreaterThanToBlock {
        /// The starting block number, which is greater than `to`.
        from: u64,
        /// The ending block number, which is less than `from`.
        to: u64,
    },
}

/// Represents the target range of blocks for the filter
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilterBlockOption {
    /// Represents a range of blocks with optional from and to blocks
    ///
    /// Note: ranges are considered to be __inclusive__
    Range {
        /// The block number or tag this filter should start at.
        from_block: Option<BlockNumberOrTag>,
        /// The block number or that this filter should end at.
        to_block: Option<BlockNumberOrTag>,
    },
    /// The hash of the block if the filter only targets a single block
    AtBlockHash(BlockHash),
}

impl FilterBlockOption {
    /// Returns the `to_block` value, if any
    pub const fn get_to_block(&self) -> Option<&BlockNumberOrTag> {
        match self {
            Self::Range { to_block, .. } => to_block.as_ref(),
            Self::AtBlockHash(_) => None,
        }
    }

    /// Returns the `from_block` value, if any
    pub const fn get_from_block(&self) -> Option<&BlockNumberOrTag> {
        match self {
            Self::Range { from_block, .. } => from_block.as_ref(),
            Self::AtBlockHash(_) => None,
        }
    }

    /// Returns the range (`from_block`, `to_block`) if this is a range filter.
    pub const fn as_range(&self) -> (Option<&BlockNumberOrTag>, Option<&BlockNumberOrTag>) {
        match self {
            Self::Range { from_block, to_block } => (from_block.as_ref(), to_block.as_ref()),
            Self::AtBlockHash(_) => (None, None),
        }
    }

    /// Returns the block hash if this is a block hash filter.
    pub const fn as_block_hash(&self) -> Option<&BlockHash> {
        match self {
            Self::AtBlockHash(hash) => Some(hash),
            Self::Range { .. } => None,
        }
    }

    /// Returns true if this is a range filter.
    pub const fn is_range(&self) -> bool {
        matches!(self, Self::Range { .. })
    }

    /// Returns true if this is a block hash filter.
    pub const fn is_block_hash(&self) -> bool {
        matches!(self, Self::AtBlockHash(_))
    }

    /// Ensure block range validity
    pub fn ensure_valid_block_range(&self) -> Result<(), FilterBlockError> {
        // Check if from_block is greater than to_block
        if let (Some(from), Some(to)) = (
            self.get_from_block().and_then(|from| from.as_number()),
            self.get_to_block().and_then(|to| to.as_number()),
        ) {
            if from > to {
                return Err(FilterBlockError::FromBlockGreaterThanToBlock { from, to });
            }
        }
        Ok(())
    }

    /// Sets the block number this range filter should start at.
    #[must_use]
    pub const fn with_from_block(&self, block: BlockNumberOrTag) -> Self {
        Self::Range { from_block: Some(block), to_block: self.get_to_block().copied() }
    }

    /// Sets the block number this range filter should end at.
    #[must_use]
    pub const fn with_to_block(&self, block: BlockNumberOrTag) -> Self {
        Self::Range { from_block: self.get_from_block().copied(), to_block: Some(block) }
    }

    /// Pins the block hash this filter should target.
    #[must_use]
    pub const fn with_block_hash(&self, hash: B256) -> Self {
        Self::AtBlockHash(hash)
    }
}

impl From<BlockNumberOrTag> for FilterBlockOption {
    fn from(block: BlockNumberOrTag) -> Self {
        let block = Some(block);
        Self::Range { from_block: block, to_block: block }
    }
}

impl From<U64> for FilterBlockOption {
    fn from(block: U64) -> Self {
        BlockNumberOrTag::from(block).into()
    }
}

impl From<u64> for FilterBlockOption {
    fn from(block: u64) -> Self {
        BlockNumberOrTag::from(block).into()
    }
}

impl<T: Into<BlockNumberOrTag>> From<RangeInclusive<T>> for FilterBlockOption {
    fn from(r: RangeInclusive<T>) -> Self {
        let (start, end) = r.into_inner();
        let from_block = Some(start.into());
        let to_block = Some(end.into());
        Self::Range { from_block, to_block }
    }
}

impl<T: Into<BlockNumberOrTag>> From<RangeToInclusive<T>> for FilterBlockOption {
    fn from(r: RangeToInclusive<T>) -> Self {
        let to_block = Some(r.end.into());
        Self::Range { from_block: Some(BlockNumberOrTag::Earliest), to_block }
    }
}

impl<T: Into<BlockNumberOrTag>> From<RangeFrom<T>> for FilterBlockOption {
    fn from(r: RangeFrom<T>) -> Self {
        let from_block = Some(r.start.into());
        Self::Range { from_block, to_block: Some(BlockNumberOrTag::Latest) }
    }
}

impl From<B256> for FilterBlockOption {
    fn from(hash: B256) -> Self {
        Self::AtBlockHash(hash)
    }
}

impl Default for FilterBlockOption {
    fn default() -> Self {
        Self::Range { from_block: None, to_block: None }
    }
}

/// Filter for logs.
///
/// Addresses use OR semantics. Values within one topic position use OR semantics, while populated
/// topic positions use AND semantics. Empty address and topic sets are wildcards. Block ranges are
/// inclusive, and a block hash is mutually exclusive with `fromBlock` and `toBlock`.
#[derive(Clone, Debug, Default, Eq)]
pub struct Filter {
    /// Filter block options, specifying on which blocks the filter should match.
    // https://eips.ethereum.org/EIPS/eip-234
    pub block_option: FilterBlockOption,
    /// Contract addresses to match.
    ///
    /// Multiple addresses are ORed. An empty set is a wildcard and is omitted during
    /// serialization.
    pub address: FilterSet<Address>,
    /// Topic filters, with at most four positions.
    ///
    /// Values within a position use OR semantics; populated positions use AND semantics. An empty
    /// position matches any value. Trailing default positions are omitted, but explicit
    /// wildcards from JSON require a topic and serialize as `null`.
    pub topics: [Topic; 4],
}

impl PartialEq for Filter {
    fn eq(&self, other: &Self) -> bool {
        self.block_option == other.block_option
            && self.address == other.address
            && self.required_topics() == other.required_topics()
    }
}

impl Hash for Filter {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.block_option.hash(state);
        self.address.hash(state);
        self.required_topics().hash(state);
    }
}

impl Filter {
    /// Creates a new, empty filter
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the inner filter object
    ///
    /// *NOTE:* ranges are always inclusive
    ///
    /// # Examples
    ///
    /// Match only a specific block
    ///
    /// ```rust
    /// # use alloy_rpc_types_eth::Filter;
    /// # fn main() {
    /// let filter = Filter::new().select(69u64);
    /// # }
    /// ```
    /// This is the same as `Filter::new().from_block(1337u64).to_block(1337u64)`
    ///
    /// Match the latest block only
    ///
    /// ```rust
    /// # use alloy_rpc_types_eth::BlockNumberOrTag;
    /// # use alloy_rpc_types_eth::Filter;
    /// # fn main() {
    /// let filter = Filter::new().select(BlockNumberOrTag::Latest);
    /// # }
    /// ```
    ///
    /// Match a block by its hash
    ///
    /// ```rust
    /// # use alloy_primitives::B256;
    /// # use alloy_rpc_types_eth::Filter;
    /// # fn main() {
    /// let filter = Filter::new().select(B256::ZERO);
    /// # }
    /// ```
    /// This is the same as `at_block_hash`
    ///
    /// Match a range of blocks
    ///
    /// ```rust
    /// # use alloy_rpc_types_eth::Filter;
    /// # fn main() {
    /// let filter = Filter::new().select(0u64..=100u64);
    /// # }
    /// ```
    ///
    /// Match all blocks in range `(1337..BlockNumberOrTag::Latest)`
    ///
    /// ```rust
    /// # use alloy_rpc_types_eth::Filter;
    /// # fn main() {
    /// let filter = Filter::new().select(1337u64..);
    /// # }
    /// ```
    ///
    /// Match all blocks in range `(BlockNumberOrTag::Earliest..1337)`
    ///
    /// ```rust
    /// # use alloy_rpc_types_eth::Filter;
    /// # fn main() {
    /// let filter = Filter::new().select(..=1337u64);
    /// # }
    /// ```
    #[must_use]
    pub fn select(mut self, filter: impl Into<FilterBlockOption>) -> Self {
        self.block_option = filter.into();
        self
    }

    /// Sets the from block number
    #[must_use]
    pub fn from_block<T: Into<BlockNumberOrTag>>(mut self, block: T) -> Self {
        self.block_option = self.block_option.with_from_block(block.into());
        self
    }

    /// Sets the to block number
    #[must_use]
    pub fn to_block<T: Into<BlockNumberOrTag>>(mut self, block: T) -> Self {
        self.block_option = self.block_option.with_to_block(block.into());
        self
    }

    /// Return `true` if filter configured to match pending block.
    /// This means that both from_block and to_block are set to the pending tag.
    pub fn is_pending_block_filter(&self) -> bool {
        self.block_option.get_from_block().is_some_and(BlockNumberOrTag::is_pending)
            && self.block_option.get_to_block().is_some_and(BlockNumberOrTag::is_pending)
    }

    /// Extracts the block number range from the filter, if applicable.
    ///
    /// Returns a tuple of `(from_block, to_block)` where each element is `Some(block_number)`
    /// if the corresponding block in the filter is a specific number, or `None` otherwise.
    ///
    /// This method only works with `FilterBlockOption::Range` variants. For
    /// `FilterBlockOption::AtBlockHash` variants, it returns `(None, None)`.
    ///
    /// Block numbers are extracted only from `BlockNumberOrTag::Number(_)` variants.
    /// Other variants like `BlockNumberOrTag::Latest`, `BlockNumberOrTag::Pending`, etc.
    /// are treated as `None`.
    pub fn extract_block_range(&self) -> (Option<u64>, Option<u64>) {
        let FilterBlockOption::Range { from_block, to_block } = &self.block_option else {
            return (None, None);
        };

        (from_block.and_then(|b| b.as_number()), to_block.and_then(|b| b.as_number()))
    }

    /// Pins the block hash for the filter
    #[must_use]
    pub fn at_block_hash<T: Into<B256>>(mut self, hash: T) -> Self {
        self.block_option = self.block_option.with_block_hash(hash.into());
        self
    }

    /// Sets the address to query with this filter.
    ///
    /// # Examples
    ///
    /// Match only a specific address `("0xAc4b3DacB91461209Ae9d41EC517c2B9Cb1B7DAF")`
    ///
    /// ```rust
    /// # use alloy_primitives::Address;
    /// # use alloy_rpc_types_eth::Filter;
    /// # fn main() {
    /// let filter = Filter::new()
    ///     .address("0xAc4b3DacB91461209Ae9d41EC517c2B9Cb1B7DAF".parse::<Address>().unwrap());
    /// # }
    /// ```
    ///
    /// Match all addresses in array `(vec!["0xAc4b3DacB91461209Ae9d41EC517c2B9Cb1B7DAF",
    /// "0x8ad599c3A0ff1De082011EFDDc58f1908eb6e6D8"])`
    ///
    /// ```rust
    /// # use alloy_primitives::Address;
    /// # use alloy_rpc_types_eth::Filter;
    /// # fn main() {
    /// let addresses = vec![
    ///     "0xAc4b3DacB91461209Ae9d41EC517c2B9Cb1B7DAF".parse::<Address>().unwrap(),
    ///     "0x8ad599c3A0ff1De082011EFDDc58f1908eb6e6D8".parse::<Address>().unwrap(),
    /// ];
    /// let filter = Filter::new().address(addresses);
    /// # }
    /// ```
    #[must_use]
    pub fn address<T: Into<ValueOrArray<Address>>>(mut self, address: T) -> Self {
        self.address = address.into().into();
        self
    }

    /// Hashes a canonical event signature and sets it as topic 0.
    ///
    /// Pass the complete signature, for example `Transfer(address,address,uint256)`, rather than
    /// only the event name. The exact UTF-8 bytes are hashed with Keccak-256.
    #[must_use]
    pub fn event(self, event_name: &str) -> Self {
        let hash = keccak256(event_name.as_bytes());
        self.event_signature(hash)
    }

    /// Hashes canonical event signatures and sets them as alternatives for topic 0.
    ///
    /// Each item must include the event name and canonical parameter types.
    #[must_use]
    pub fn events(self, events: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Self {
        let events = events.into_iter().map(|e| keccak256(e.as_ref())).collect::<Topic>();
        self.event_signature(events)
    }

    /// Sets event_signature(topic0) (the event name for non-anonymous events)
    #[must_use]
    pub fn event_signature<T: Into<Topic>>(mut self, topic: T) -> Self {
        self.topics[0] = topic.into();
        self
    }

    /// Sets the 1st indexed topic
    #[must_use]
    pub fn topic1<T: Into<Topic>>(mut self, topic: T) -> Self {
        self.topics[1] = topic.into();
        self
    }

    /// Sets the 2nd indexed topic
    #[must_use]
    pub fn topic2<T: Into<Topic>>(mut self, topic: T) -> Self {
        self.topics[2] = topic.into();
        self
    }

    /// Sets the 3rd indexed topic
    #[must_use]
    pub fn topic3<T: Into<Topic>>(mut self, topic: T) -> Self {
        self.topics[3] = topic.into();
        self
    }

    /// Returns true if this is a range filter and has a from block
    pub fn is_paginatable(&self) -> bool {
        self.get_from_block().is_some()
    }

    /// Returns the numeric value of the `toBlock` field
    pub fn get_to_block(&self) -> Option<u64> {
        self.block_option.get_to_block().and_then(|b| b.as_number())
    }

    /// Returns the numeric value of the `fromBlock` field
    pub fn get_from_block(&self) -> Option<u64> {
        self.block_option.get_from_block().and_then(|b| b.as_number())
    }

    /// Returns the value of the `blockHash` field
    pub const fn get_block_hash(&self) -> Option<B256> {
        match self.block_option {
            FilterBlockOption::AtBlockHash(hash) => Some(hash),
            FilterBlockOption::Range { .. } => None,
        }
    }

    /// Returns the required prefix, including explicit trailing wildcards.
    fn required_topics(&self) -> &[Topic] {
        let len = self
            .topics
            .iter()
            .rposition(|t| t.explicit_wildcard || !t.is_empty())
            .map_or(0, |i| i + 1);
        &self.topics[..len]
    }

    /// Returns `true` if at least one topic has a concrete value to check against the bloom.
    pub fn has_topics(&self) -> bool {
        self.topics.iter().any(|t| !t.is_empty())
    }

    /// Create the [`BloomFilter`] for the addresses.
    pub fn address_bloom_filter(&self) -> Cow<'_, BloomFilter> {
        self.address.bloom_filter()
    }

    /// Create a [`BloomFilter`] for each topic filter.
    pub fn topics_bloom_filter(&self) -> [Cow<'_, BloomFilter>; 4] {
        self.topics.each_ref().map(|t| t.bloom_filter())
    }

    /// Check whether the provided bloom contains all topics and the address we
    /// wish to filter on.
    #[inline]
    pub fn matches_bloom(&self, bloom: Bloom) -> bool {
        if bloom == Bloom::ZERO {
            return self.address.is_empty() && !self.has_topics();
        }
        self.address.matches_bloom(&bloom)
            && self.topics.iter().all(|topic| topic.matches_bloom(&bloom))
    }

    /// Returns `true` if the filter matches the given topics.
    pub fn matches_topics(&self, topics: &[B256]) -> bool {
        topics.len() <= self.topics.len() && self.matches_topic_prefix(topics)
    }

    fn matches_topic_prefix(&self, topics: &[B256]) -> bool {
        let required = self.required_topics();
        topics.len() >= required.len()
            && required.iter().zip(topics).all(|(filter, topic)| filter.matches(topic))
    }

    /// Returns `true` if the filter matches the given address.
    pub fn matches_address(&self, address: Address) -> bool {
        self.address.matches(&address)
    }

    /// Returns `true` if the block number matches the locally evaluable range.
    ///
    /// Numeric bounds are inclusive. Dynamic tags such as `latest`, `safe`, and `pending` are not
    /// resolved here and therefore do not impose a numeric bound.
    pub const fn matches_block_range(&self, block_number: u64) -> bool {
        if let Some(BlockNumberOrTag::Number(num)) = self.block_option.get_from_block() {
            if *num > block_number {
                return false;
            }
        }

        match self.block_option.get_to_block() {
            Some(BlockNumberOrTag::Number(num)) => *num >= block_number,
            Some(BlockNumberOrTag::Earliest) => false,
            _ => true,
        }
    }

    /// Returns `true` if the filter matches the given block hash.
    pub fn matches_block_hash(&self, block_hash: B256) -> bool {
        match self.block_option {
            FilterBlockOption::AtBlockHash(hash) => hash == block_hash,
            FilterBlockOption::Range { .. } => false,
        }
    }

    /// Returns `true` if the filter matches the given block.
    ///
    /// For [`FilterBlockOption::AtBlockHash`] filters, only the block hash is checked.
    /// For [`FilterBlockOption::Range`] filters, only the block number range is checked.
    pub fn matches_block(&self, block: &BlockNumHash) -> bool {
        match self.block_option {
            FilterBlockOption::AtBlockHash(_) => self.matches_block_hash(block.hash),
            FilterBlockOption::Range { .. } => self.matches_block_range(block.number),
        }
    }

    /// Returns `true` if either of the following is true:
    /// - the filter and log are both pending
    /// - the filter matches the block in the log. I.e. [`Self::matches_block`] returns true when
    ///   called with the block number and hash from the log.
    pub fn matches_log_block<T>(&self, log: &crate::Log<T>) -> bool {
        if self.is_pending_block_filter() {
            // We skip checking block_hash, as a mismatch here would indicate
            // invalid log data
            return log.block_number.is_none();
        }

        // If the data is invalid, we'll shortcut return false
        let Some(number) = log.block_number else { return false };
        let Some(hash) = log.block_hash else { return false };
        let num_hash = BlockNumHash { number, hash };

        self.matches_block(&num_hash)
    }

    /// Check if a [`Log`] matches the filter. This will check topics and
    /// address.
    ///
    /// This checks [`Log<LogData>`], the raw, primitive type carrying un-parsed
    /// [`LogData`].
    ///
    /// - For un-parsed RPC logs [`crate::Log<LogData>`] see [`Self::rpc_matches`].
    /// - For parsed [`Log<T>`]s (e.g. those returned by a contract), see [`Self::matches_parsed`].
    /// - For parsed RPC [`crate::Log<T>`]s see [`Self::rpc_matches_parsed`].
    pub fn matches(&self, log: &Log) -> bool {
        if !self.matches_address(log.address) {
            return false;
        }

        self.matches_topics(log.topics())
    }

    /// Prepares the address and topic constraints for matching many logs against this filter.
    /// The matcher borrows the filter and allocates no memory.
    pub fn matcher(&self) -> LogFilterMatcher<'_> {
        self.into()
    }

    /// Check if a [`crate::Log`] matches the filter. This will check topics,
    /// address, and block option.
    ///
    /// This function checks [`crate::Log<LogData>`], the RPC type carrying
    /// un-parsed [`LogData`].
    ///
    /// - For un-parsed [`Log<LogData>`] see [`Self::matches`].
    /// - For parsed [`Log<T>`]s (e.g. those returned by a contract), see [`Self::matches_parsed`].
    /// - For parsed RPC [`crate::Log<T>`]s see [`Self::rpc_matches_parsed`].
    pub fn rpc_matches(&self, log: &crate::Log) -> bool {
        self.matches_log_block(log) && self.matches(&log.inner)
    }

    /// Check if a parsed [`Log<T>`] matches the filter. This will check
    /// topics and address.
    ///
    /// This function checks [`Log<T>`], the primitive `Log` type carrying
    /// some parsed `T`, usually implementing [`SolEvent`].
    ///
    /// - For un-parsed [`Log<LogData>`] see [`Self::matches`].
    /// - For un-parsed RPC logs [`crate::Log<LogData>`] see [`Self::rpc_matches`].
    /// - For parsed RPC [`crate::Log<T>`]s (e.g. those returned by a contract), see
    ///   [`Self::rpc_matches_parsed`].
    ///
    /// [`SolEvent`]: alloy_sol_types::SolEvent
    pub fn matches_parsed<T, U>(&self, log: &T) -> bool
    where
        T: AsRef<Log<U>>,
        for<'a> &'a U: Into<LogData>,
    {
        let log = log.as_ref().reserialize();
        self.matches(&log)
    }

    /// Check if a parsed rpc log [`crate::Log<T>`] matches the filter. This
    /// will check topics, address, and block option.
    ///
    /// If the RPC log block hash or number is `None` (indicating an uncled
    /// block), this function will return `false`.
    ///
    /// This function checks [`crate::Log<T>`], the RPC type carrying some
    /// parsed `T`, usually implementing [`SolEvent`].
    ///
    /// - For un-parsed [`Log<LogData>`] see [`Self::matches`].
    /// - For parsed [`Log<T>`]s (e.g. those returned by a contract), see [`Self::matches_parsed`].
    /// - For un-parsed RPC logs [`crate::Log<LogData>`] see [`Self::rpc_matches`].
    ///
    /// [`SolEvent`]: alloy_sol_types::SolEvent
    pub fn rpc_matches_parsed<U>(&self, log: &crate::Log<U>) -> bool
    where
        for<'a> &'a U: Into<LogData>,
    {
        self.matches_log_block(log) && self.matches_parsed(log)
    }

    /// Appends logs matching the filter from a block's receipts.
    ///
    /// Iterates through receipts, filters logs, and appends them with
    /// block metadata. Includes block number/hash matching.
    ///
    /// # Arguments
    ///
    /// * `all_logs` - Vector to append matching logs to
    /// * `block_num_hash` - Block number and hash of the block
    /// * `block_timestamp` - Block timestamp
    /// * `tx_hashes_and_receipts` - Iterator of (transaction_hash, receipt) pairs
    /// * `removed` - Whether logs are from a removed block (reorg)
    pub fn append_matching_block_logs<'a, I, R>(
        &self,
        all_logs: &mut Vec<crate::Log>,
        block_num_hash: BlockNumHash,
        block_timestamp: u64,
        tx_hashes_and_receipts: I,
        removed: bool,
    ) where
        I: IntoIterator<Item = (B256, &'a R)>,
        R: alloy_consensus::TxReceipt<Log = alloy_primitives::Log> + 'a,
    {
        // Early return if block doesn't match filter
        if !self.matches_block(&block_num_hash) {
            return;
        }

        let matcher = self.matcher();

        // Tracks the index of a log in the entire block
        let mut log_index: u64 = 0;

        // Iterate over receipts and append matching logs
        for (receipt_idx, (tx_hash, receipt)) in tx_hashes_and_receipts.into_iter().enumerate() {
            for log in receipt.logs() {
                if matcher.matches(log) {
                    let log = crate::Log {
                        inner: log.clone(),
                        block_hash: Some(block_num_hash.hash),
                        block_number: Some(block_num_hash.number),
                        transaction_hash: Some(tx_hash),
                        // The transaction and receipt index is always the same
                        transaction_index: Some(receipt_idx as u64),
                        log_index: Some(log_index),
                        removed,
                        block_timestamp: Some(block_timestamp),
                    };
                    all_logs.push(log);
                }

                log_index += 1;
            }
        }
    }

    /// Returns matching logs from a block's receipts grouped by transaction hashes.
    ///
    /// # Arguments
    ///
    /// * `block_num_hash` - Block number and hash of the block
    /// * `block_timestamp` - Block timestamp
    /// * `tx_hashes_and_receipts` - Iterator of (transaction_hash, receipt) pairs
    /// * `removed` - Whether logs are from a removed block (reorg)
    pub fn matching_block_logs<'a, I, R>(
        &self,
        block_num_hash: BlockNumHash,
        block_timestamp: u64,
        tx_hashes_and_receipts: I,
        removed: bool,
    ) -> Vec<crate::Log>
    where
        I: IntoIterator<Item = (B256, &'a R)>,
        R: alloy_consensus::TxReceipt<Log = alloy_primitives::Log> + 'a,
    {
        let mut logs = Vec::new();
        self.append_matching_block_logs(
            &mut logs,
            block_num_hash,
            block_timestamp,
            tx_hashes_and_receipts,
            removed,
        );
        logs
    }

    /// Creates an iterator that filters receipts for matching logs.
    ///
    /// This method takes an iterator of blocks (where each block is an iterator of receipts)
    /// and returns an iterator that yields all logs matching this filter.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use alloy_rpc_types_eth::Filter;
    /// # use alloy_consensus::Receipt;
    /// # use alloy_primitives::{Address, Log, B256};
    /// # fn example(receipts: Vec<Vec<Receipt>>) {
    /// let filter = Filter::new()
    ///     .address("0x1234...".parse::<Address>().unwrap())
    ///     .event_signature(B256::from([0x01; 32]));
    ///
    /// let logs: Vec<Log> = filter.filter_receipts(receipts).collect();
    /// # }
    /// ```
    pub fn filter_receipts<I, R>(&self, receipts: I) -> FilterReceiptsIter<'_, I::IntoIter, R>
    where
        I: IntoIterator,
        I::Item: IntoIterator<Item = R>,
        R: alloy_consensus::TxReceipt<Log = alloy_primitives::Log>,
    {
        FilterReceiptsIter {
            matcher: self.matcher(),
            blocks_iter: receipts.into_iter(),
            current_block: None,
            current_logs: None,
        }
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Filter {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;

        struct SerializeFilterSetValue<'a, T: Eq + Hash>(&'a FilterSet<T>);

        impl<T: Eq + Hash + serde::Serialize> serde::Serialize for SerializeFilterSetValue<'_, T> {
            #[inline]
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                if self.0.len() == 1 {
                    if let Some(val) = self.0.iter().next() {
                        return val.serialize(serializer);
                    }
                }
                serializer.collect_seq(self.0.iter())
            }
        }

        struct SerializeFilterSetOpt<'a, T: Eq + Hash>(&'a FilterSet<T>);

        impl<T: Eq + Hash + serde::Serialize> serde::Serialize for SerializeFilterSetOpt<'_, T> {
            #[inline]
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                if self.0.is_empty() {
                    serializer.serialize_none()
                } else {
                    serializer.serialize_some(&SerializeFilterSetValue(self.0))
                }
            }
        }

        struct SerializeTopics<'a>(&'a [Topic]);

        impl serde::Serialize for SerializeTopics<'_> {
            #[inline]
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                serializer.collect_seq(self.0.iter().map(SerializeFilterSetOpt))
            }
        }

        let mut s = serializer.serialize_struct("Filter", 5)?;
        match self.block_option {
            FilterBlockOption::Range { from_block, to_block } => {
                if let Some(ref from_block) = from_block {
                    s.serialize_field("fromBlock", from_block)?;
                }

                if let Some(ref to_block) = to_block {
                    s.serialize_field("toBlock", to_block)?;
                }
            }

            FilterBlockOption::AtBlockHash(ref h) => s.serialize_field("blockHash", h)?,
        }

        if !self.address.is_empty() {
            s.serialize_field("address", &SerializeFilterSetValue(&self.address))?;
        }

        s.serialize_field("topics", &SerializeTopics(self.required_topics()))?;

        s.end()
    }
}

/// Decoding of the fields of a [`Filter`].
#[cfg(feature = "serde")]
mod de {
    use super::*;
    use core::marker::PhantomData;
    use serde::de::{
        value::{BytesDeserializer, SeqAccessDeserializer},
        Deserialize as _, DeserializeSeed, Error, IntoDeserializer, MapAccess, SeqAccess,
        Unexpected,
    };

    /// The values of one address or topic criterion: one value or an array of values.
    ///
    /// The values go into the set as they are read. A repeated value or a `null` takes no
    /// memory, so the size of the set stays within the size of the input.
    pub(super) struct Criterion<T: Eq + Hash>(pub(super) FilterSet<T>);

    impl<'de, T> serde::Deserialize<'de> for Criterion<T>
    where
        T: serde::Deserialize<'de> + Eq + Hash,
    {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(CriterionVisitor(PhantomData))
        }
    }

    struct CriterionVisitor<T>(PhantomData<T>);

    impl<'de, T> serde::de::Visitor<'de> for CriterionVisitor<T>
    where
        T: serde::Deserialize<'de> + Eq + Hash,
    {
        type Value = Criterion<T>;

        fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("a value or an array of values")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            T::deserialize(value.into_deserializer()).map(|value| Criterion(value.into()))
        }

        fn visit_bytes<E>(self, value: &[u8]) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            T::deserialize(BytesDeserializer::new(value)).map(|value| Criterion(value.into()))
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut set = HashSet::default();
            // A `null` in the array makes the criterion match every value.
            let mut wildcard = false;
            let mut first = true;
            while let Some(member) = seq.next_element::<Option<Member<T>>>()? {
                match member {
                    // An array of integers is one value made of bytes, such as an address, as
                    // `ValueOrArray` tries a single value first.
                    Some(Member::Byte(byte)) if first => {
                        let seq = Prepended { byte: Some(byte), seq };
                        return StrictSeq::decode(seq).map(|value: T| Criterion(value.into()));
                    }
                    Some(Member::Byte(byte)) => {
                        return Err(A::Error::invalid_type(
                            Unexpected::Unsigned(byte.into()),
                            &"a value or null",
                        ));
                    }
                    Some(Member::Value(value)) if !wildcard => {
                        set.insert(value);
                    }
                    Some(Member::Value(_)) => {}
                    None => {
                        wildcard = true;
                        set = HashSet::default();
                    }
                }
                first = false;
            }
            Ok(Criterion(set.into()))
        }
    }

    /// One value in the array of a criterion.
    ///
    /// The value is decoded from the input directly, so an array that the value decodes from
    /// reaches the value's visitor without being parsed first. The visitor of `FixedBytes` ignores
    /// the error of its check for an extra byte, such as a trailing comma. [`StrictSeq`] makes the
    /// value fail after all.
    ///
    /// An integer is a byte of an array that is one value.
    enum Member<T> {
        Value(T),
        Byte(u8),
    }

    impl<'de, T> serde::Deserialize<'de> for Member<T>
    where
        T: serde::Deserialize<'de>,
    {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(MemberVisitor(PhantomData))
        }
    }

    struct MemberVisitor<T>(PhantomData<T>);

    impl<'de, T> serde::de::Visitor<'de> for MemberVisitor<T>
    where
        T: serde::Deserialize<'de>,
    {
        type Value = Member<T>;

        fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("a value")
        }

        fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            u8::deserialize(value.into_deserializer()).map(Member::Byte)
        }

        fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            u8::deserialize(value.into_deserializer()).map(Member::Byte)
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            T::deserialize(value.into_deserializer()).map(Member::Value)
        }

        fn visit_bytes<E>(self, value: &[u8]) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            T::deserialize(BytesDeserializer::new(value)).map(Member::Value)
        }

        fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            StrictSeq::decode(seq).map(Member::Value)
        }
    }

    /// An array whose first element, a byte, has been read already.
    struct Prepended<A> {
        byte: Option<u8>,
        seq: A,
    }

    impl<'de, A> SeqAccess<'de> for Prepended<A>
    where
        A: SeqAccess<'de>,
    {
        type Error = A::Error;

        fn next_element_seed<S>(&mut self, seed: S) -> Result<Option<S::Value>, A::Error>
        where
            S: DeserializeSeed<'de>,
        {
            match self.byte.take() {
                Some(byte) => seed.deserialize(byte.into_deserializer()).map(Some),
                None => self.seq.next_element_seed(seed),
            }
        }

        fn size_hint(&self) -> Option<usize> {
            self.seq.size_hint().map(|len| len.saturating_add(self.byte.is_some().into()))
        }
    }

    /// Records an error of the input, even if the visitor that reads the array ignores it.
    ///
    /// The error is replaced with a short one: the error of an element, such as a string where a
    /// byte is expected, can contain all of the element.
    struct StrictSeq<A> {
        seq: A,
        failed: bool,
    }

    impl<'de, A> StrictSeq<A>
    where
        A: SeqAccess<'de>,
    {
        fn error() -> A::Error {
            A::Error::custom("invalid byte array")
        }

        /// Decodes a value from the array.
        fn decode<T>(seq: A) -> Result<T, A::Error>
        where
            T: serde::Deserialize<'de>,
        {
            let mut seq = Self { seq, failed: false };
            let value = T::deserialize(SeqAccessDeserializer::new(&mut seq));
            if seq.failed {
                return Err(Self::error());
            }
            value
        }
    }

    impl<'de, A> SeqAccess<'de> for StrictSeq<A>
    where
        A: SeqAccess<'de>,
    {
        type Error = A::Error;

        fn next_element_seed<S>(&mut self, seed: S) -> Result<Option<S::Value>, A::Error>
        where
            S: DeserializeSeed<'de>,
        {
            self.seq.next_element_seed(seed).map_err(|_| {
                self.failed = true;
                Self::error()
            })
        }

        fn size_hint(&self) -> Option<usize> {
            self.seq.size_hint()
        }
    }

    /// The topic criteria of a filter: an array of at most four criteria.
    pub(super) struct Topics(pub(super) [Topic; 4]);

    impl<'de> serde::Deserialize<'de> for Topics {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_seq(TopicsVisitor)
        }
    }

    struct TopicsVisitor;

    impl<'de> serde::de::Visitor<'de> for TopicsVisitor {
        type Value = Topics;

        fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("an array of at most four topic criteria")
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut topics: [Topic; 4] = Default::default();
            for topic in &mut topics {
                match seq.next_element::<Option<Criterion<B256>>>()? {
                    Some(criterion) => {
                        *topic = criterion.map(|criterion| criterion.0).unwrap_or_default();
                        topic.explicit_wildcard = topic.is_empty();
                    }
                    None => return Ok(Topics(topics)),
                }
            }
            // Reject a fifth criterion where it starts, before any of it is read.
            seq.next_element_seed(TooManyTopics)?;
            Ok(Topics(topics))
        }
    }

    /// Fails for any value without reading it.
    struct TooManyTopics;

    impl<'de> DeserializeSeed<'de> for TooManyTopics {
        type Value = ();

        fn deserialize<D>(self, _deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            Err(D::Error::custom("exceeded maximum topics len"))
        }
    }

    /// The fields of a filter object, read one key at a time.
    ///
    /// It owns the field names, the duplicate check, and the check that `blockHash` excludes a
    /// block range, for every decoder that reads a filter object.
    #[derive(Default)]
    pub(crate) struct FilterFields {
        from_block: Option<Option<BlockNumberOrTag>>,
        to_block: Option<Option<BlockNumberOrTag>>,
        block_hash: Option<Option<B256>>,
        address: Option<Option<Criterion<Address>>>,
        topics: Option<Option<Topics>>,
    }

    impl FilterFields {
        /// The names of the fields.
        const NAMES: &'static [&'static str] =
            &["fromBlock", "toBlock", "address", "topics", "blockHash"];

        /// Returns the error for a key that is not a field of a filter.
        pub(crate) fn unknown_field<E: Error>(key: &str) -> E {
            E::unknown_field(key, Self::NAMES)
        }

        /// Reads the value of the field `key` from `map`.
        ///
        /// Returns `false` and reads nothing if `key` is not a field of a filter.
        pub(crate) fn read_value<'de, A>(
            &mut self,
            key: &str,
            map: &mut A,
        ) -> Result<bool, A::Error>
        where
            A: MapAccess<'de>,
        {
            match key {
                "fromBlock" => read_field(&mut self.from_block, "fromBlock", map)?,
                "toBlock" => read_field(&mut self.to_block, "toBlock", map)?,
                "blockHash" => read_field(&mut self.block_hash, "blockHash", map)?,
                "address" => read_field(&mut self.address, "address", map)?,
                "topics" => read_field(&mut self.topics, "topics", map)?,
                _ => return Ok(false),
            }
            Ok(true)
        }

        /// Builds the filter from the fields that were read.
        pub(crate) fn build<E: Error>(self) -> Result<Filter, E> {
            let Self { from_block, to_block, block_hash, address, topics } = self;

            // conflict check between block_hash and from_block/to_block
            let (block_hash, from_block, to_block) = if let Some(Some(hash)) = block_hash {
                if from_block.is_some_and(|inner| inner.is_some())
                    || to_block.is_some_and(|inner| inner.is_some())
                {
                    return Err(Error::custom(
                        "cannot specify both blockHash and fromBlock/toBlock, choose one or the other",
                    ));
                }
                (Some(hash), None, None)
            } else {
                (None, from_block.unwrap_or_default(), to_block.unwrap_or_default())
            };

            let address = address.flatten().map(|address| address.0).unwrap_or_default();
            let topics = topics.flatten().map(|topics| topics.0).unwrap_or_default();

            let block_option = block_hash
                .map_or(FilterBlockOption::Range { from_block, to_block }, |block_hash| {
                    FilterBlockOption::AtBlockHash(block_hash)
                });

            Ok(Filter { block_option, address, topics })
        }
    }

    /// Reads the value of the field `name` from `map` into `field`.
    ///
    /// Fails if the field was already read.
    pub(crate) fn read_field<'de, T, A>(
        field: &mut Option<T>,
        name: &'static str,
        map: &mut A,
    ) -> Result<(), A::Error>
    where
        T: serde::Deserialize<'de>,
        A: MapAccess<'de>,
    {
        if field.is_some() {
            return Err(Error::duplicate_field(name));
        }
        *field = Some(map.next_value()?);
        Ok(())
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Filter {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct FilterVisitor;

        impl<'de> serde::de::Visitor<'de> for FilterVisitor {
            type Value = Filter;

            fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                formatter.write_str("Filter object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut fields = FilterFields::default();
                while let Some(key) = map.next_key::<String>()? {
                    if !fields.read_value(&key, &mut map)? {
                        return Err(FilterFields::unknown_field(&key));
                    }
                }
                fields.build()
            }
        }

        deserializer.deserialize_any(FilterVisitor)
    }
}

/// Union type for representing a single value or a vector of values inside a
/// filter.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ValueOrArray<T> {
    /// A single value
    Value(T),
    /// A vector of values
    Array(Vec<T>),
}

impl<T> ValueOrArray<T> {
    /// Get the value if present.
    pub const fn as_value(&self) -> Option<&T> {
        if let Self::Value(value) = self {
            Some(value)
        } else {
            None
        }
    }

    /// Get the array if present.
    pub fn as_array(&self) -> Option<&[T]> {
        if let Self::Array(array) = self {
            Some(array)
        } else {
            None
        }
    }

    /// Check if the enum is a single value.
    pub const fn is_value(&self) -> bool {
        matches!(self, Self::Value(_))
    }

    /// Check if the enum is an array.
    pub const fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }
}

impl From<Address> for ValueOrArray<Address> {
    fn from(src: Address) -> Self {
        Self::Value(src)
    }
}

impl From<Vec<Address>> for ValueOrArray<Address> {
    fn from(src: Vec<Address>) -> Self {
        Self::Array(src)
    }
}

impl From<Vec<B256>> for ValueOrArray<B256> {
    fn from(src: Vec<B256>) -> Self {
        Self::Array(src)
    }
}

#[cfg(feature = "serde")]
impl<T> serde::Serialize for ValueOrArray<T>
where
    T: serde::Serialize,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Value(inner) => inner.serialize(serializer),
            Self::Array(inner) => inner.serialize(serializer),
        }
    }
}

#[cfg(feature = "serde")]
impl<'de, T> serde::Deserialize<'de> for ValueOrArray<T>
where
    T: serde::Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Variadic<T> {
            Value(T),
            Array(Vec<T>),
        }

        match Option::<Variadic<T>>::deserialize(deserializer).map_err(|err| {
            serde::de::Error::custom(format!("Invalid variadic value or array type: {err}"))
        })? {
            None => Ok(Self::Array(Vec::new())),
            Some(Variadic::Value(val)) => Ok(Self::Value(val)),
            Some(Variadic::Array(arr)) => Ok(Self::Array(arr)),
        }
    }
}

/// Response of the `eth_getFilterChanges` RPC.
///
/// `T` is the transaction response type and `L` is the log response type.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(untagged))]
pub enum FilterChanges<T = Transaction, L = RpcLog> {
    /// Empty result.
    #[cfg_attr(feature = "serde", serde(with = "empty_array"))]
    #[default]
    Empty,
    /// New logs.
    Logs(Vec<L>),
    /// New hashes (block or transactions).
    Hashes(Vec<B256>),
    /// New transactions.
    Transactions(Vec<T>),
}

impl From<Vec<RpcLog>> for FilterChanges {
    fn from(logs: Vec<RpcLog>) -> Self {
        Self::Logs(logs)
    }
}

impl From<Vec<B256>> for FilterChanges {
    fn from(hashes: Vec<B256>) -> Self {
        Self::Hashes(hashes)
    }
}

impl From<Vec<Transaction>> for FilterChanges {
    fn from(transactions: Vec<Transaction>) -> Self {
        Self::Transactions(transactions)
    }
}

impl<T, L> FilterChanges<T, L> {
    /// Get the hashes if present.
    pub fn as_hashes(&self) -> Option<&[B256]> {
        if let Self::Hashes(hashes) = self {
            Some(hashes)
        } else {
            None
        }
    }

    /// Get the logs if present.
    pub fn as_logs(&self) -> Option<&[L]> {
        if let Self::Logs(logs) = self {
            Some(logs)
        } else {
            None
        }
    }

    /// Get the transactions if present.
    pub fn as_transactions(&self) -> Option<&[T]> {
        if let Self::Transactions(transactions) = self {
            Some(transactions)
        } else {
            None
        }
    }

    /// Check if the filter changes are empty.
    pub const fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    /// Check if the filter changes contain logs.
    pub const fn is_logs(&self) -> bool {
        matches!(self, Self::Logs(_))
    }

    /// Check if the filter changes contain hashes.
    pub const fn is_hashes(&self) -> bool {
        matches!(self, Self::Hashes(_))
    }

    /// Check if the filter changes contain transactions.
    pub const fn is_transactions(&self) -> bool {
        matches!(self, Self::Transactions(_))
    }
}

#[cfg(feature = "serde")]
mod empty_array {
    use serde::{Serialize, Serializer};

    pub(super) fn serialize<S>(s: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        (&[] as &[()]).serialize(s)
    }
}

#[cfg(feature = "serde")]
impl<'de, T, L> serde::Deserialize<'de> for FilterChanges<T, L>
where
    T: serde::Deserialize<'de>,
    L: serde::Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Changes<T, L> {
            Hashes(Vec<B256>),
            Logs(Vec<L>),
            Transactions(Vec<T>),
        }

        // `Hashes` is tried first, so an empty array always ends up there.
        Ok(match Changes::<T, L>::deserialize(deserializer)? {
            Changes::Hashes(vals) if vals.is_empty() => Self::Empty,
            Changes::Hashes(vals) => Self::Hashes(vals),
            Changes::Logs(vals) => Self::Logs(vals),
            Changes::Transactions(vals) => Self::Transactions(vals),
        })
    }
}

/// Owned equivalent of a `SubscriptionId`
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(untagged))]
pub enum FilterId {
    /// Numeric id
    Num(u64),
    /// String id
    Str(String),
}

impl From<u64> for FilterId {
    fn from(num: u64) -> Self {
        Self::Num(num)
    }
}

impl From<String> for FilterId {
    fn from(str: String) -> Self {
        Self::Str(str)
    }
}

/// Specifies the kind of information you wish to receive from the `eth_newPendingTransactionFilter`
/// RPC endpoint.
///
/// When this type is used in a request, it determines whether the client wishes to receive:
/// - Only the transaction hashes (`Hashes` variant), or
/// - Full transaction details (`Full` variant).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PendingTransactionFilterKind {
    /// Receive only the hashes of the transactions.
    #[default]
    Hashes,
    /// Receive full details of the transactions.
    Full,
}

#[cfg(feature = "serde")]
impl serde::Serialize for PendingTransactionFilterKind {
    /// Serializes the `PendingTransactionFilterKind` into a boolean value:
    /// - `false` for `Hashes`
    /// - `true` for `Full`
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Hashes => false.serialize(serializer),
            Self::Full => true.serialize(serializer),
        }
    }
}

#[cfg(feature = "serde")]
impl<'a> serde::Deserialize<'a> for PendingTransactionFilterKind {
    /// Deserializes a boolean value into `PendingTransactionFilterKind`:
    /// - `false` becomes `Hashes`
    /// - `true` becomes `Full`
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'a>,
    {
        let val = Option::<bool>::deserialize(deserializer)?;
        match val {
            Some(true) => Ok(Self::Full),
            _ => Ok(Self::Hashes),
        }
    }
}

/// Helper type to represent a bloom filter used for matching logs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BloomFilter(Vec<Bloom>);

impl From<Vec<Bloom>> for BloomFilter {
    fn from(src: Vec<Bloom>) -> Self {
        Self(src)
    }
}

impl BloomFilter {
    /// Returns whether the given bloom matches the list of Blooms in the current filter.
    /// If the filter is empty (the list is empty), then any bloom matches
    /// Otherwise, there must be at least one match for the BloomFilter to match.
    pub fn matches(&self, bloom: Bloom) -> bool {
        self.0.is_empty() || self.0.iter().any(|a| bloom.contains(a))
    }
}

/// Support for matching [Filter]s
#[derive(Debug, Default)]
pub struct FilteredParams {
    /// The original filter, if any
    pub filter: Option<Filter>,
}

impl FilteredParams {
    /// Creates a new wrapper type for a [Filter], if any with flattened topics, that can be used
    /// for matching
    pub fn new(filter: Option<Filter>) -> Self {
        filter.map_or_else(Default::default, |filter| Self { filter: Some(filter) })
    }

    /// Returns the [BloomFilter] for the given address
    pub fn address_filter(address: &FilterSet<Address>) -> BloomFilter {
        address.make_bloom_filter()
    }

    /// Returns the [BloomFilter] for the given topics
    pub fn topics_filter(topics: &[FilterSet<B256>]) -> Vec<BloomFilter> {
        topics.iter().map(|t| t.make_bloom_filter()).collect()
    }

    /// Returns `true` if the bloom matches the topics
    pub fn matches_topics(bloom: Bloom, topic_filters: &[BloomFilter]) -> bool {
        // the given `bloom` must match at least one bloom of each non-empty `BloomFilter`
        topic_filters.iter().all(|filter| filter.matches(bloom))
    }

    /// Returns `true` if the bloom contains one of the address blooms, or the address blooms
    /// list is empty (thus, no filters)
    pub fn matches_address(bloom: Bloom, address_filter: &BloomFilter) -> bool {
        address_filter.matches(bloom)
    }

    /// Returns true if the filter matches the given block number
    pub const fn filter_block_range(&self, block_number: u64) -> bool {
        match &self.filter {
            Some(filter) => filter.matches_block_range(block_number),
            None => true,
        }
    }

    /// Returns `true` if the filter matches the given block hash.
    pub fn filter_block_hash(&self, block_hash: B256) -> bool {
        if let Some(h) = self.filter.as_ref().and_then(|f| f.get_block_hash()) {
            if h != block_hash {
                return false;
            }
        }
        true
    }

    /// Return `true` if the filter configured to match pending block.
    /// This means that both from_block and to_block are set to the pending tag.
    /// It calls [`Filter::is_pending_block_filter`] undercover.
    pub fn is_pending_block_filter(&self) -> bool {
        self.filter.as_ref().is_some_and(|f| f.is_pending_block_filter())
    }

    /// Returns `true` if the filter matches the given address.
    pub fn filter_address(&self, address: &Address) -> bool {
        self.filter.as_ref().map(|f| f.address.matches(address)).unwrap_or(true)
    }

    /// Returns `true` if the log matches the given topics
    pub fn filter_topics(&self, log_topics: &[B256]) -> bool {
        self.filter.as_ref().is_none_or(|filter| filter.matches_topic_prefix(log_topics))
    }
}

/// Borrowed address and topic constraints for repeated exact log matching.
///
/// Construct this once per receipt scan with [`Filter::matcher`]. Block constraints and bloom
/// checks can be applied separately using the original [`Filter`].
#[derive(Clone, Copy, Debug)]
pub struct LogFilterMatcher<'a> {
    filter: &'a Filter,
    address: SetMatcher<'a, Address>,
    topics: [SetMatcher<'a, B256>; 4],
    required_topics: usize,
}

impl<'a> From<&'a Filter> for LogFilterMatcher<'a> {
    fn from(filter: &'a Filter) -> Self {
        Self {
            filter,
            address: SetMatcher::new(&filter.address),
            topics: filter.topics.each_ref().map(SetMatcher::new),
            required_topics: filter.required_topics().len(),
        }
    }
}

impl<'a> LogFilterMatcher<'a> {
    /// Returns the original filter, including its block constraints.
    pub const fn filter(&self) -> &'a Filter {
        self.filter
    }

    /// Returns the same result as [`Filter::matches`] for the log's address and topics.
    #[inline]
    pub fn matches(&self, log: &Log) -> bool {
        let topics = log.topics();
        self.address.matches(&log.address)
            && topics.len() >= self.required_topics
            && topics.len() <= self.topics.len()
            && self.topics[..self.required_topics]
                .iter()
                .zip(topics)
                .all(|(set, topic)| set.matches(topic))
    }
}

#[derive(Clone, Copy, Debug)]
enum SetMatcher<'a, T: Eq + Hash> {
    Any,
    One(&'a T),
    Many(&'a FilterSet<T>),
}

impl<'a, T: Eq + Hash> SetMatcher<'a, T> {
    fn new(set: &'a FilterSet<T>) -> Self {
        if set.len() > 1 {
            Self::Many(set)
        } else if let Some(value) = set.iter().next() {
            Self::One(value)
        } else {
            Self::Any
        }
    }

    #[inline]
    fn matches(&self, value: &T) -> bool {
        match self {
            Self::Any => true,
            Self::One(single) => *single == value,
            Self::Many(set) => set.contains(value),
        }
    }
}

/// Iterator that yields logs from receipts that match a filter.
///
/// This iterator processes blocks of receipts, yielding all logs that match
/// the provided filter criteria.
pub struct FilterReceiptsIter<'a, I, R>
where
    I: Iterator,
    I::Item: IntoIterator<Item = R>,
    R: alloy_consensus::TxReceipt<Log = alloy_primitives::Log>,
{
    matcher: LogFilterMatcher<'a>,
    blocks_iter: I,
    current_block: Option<<I::Item as IntoIterator>::IntoIter>,
    current_logs: Option<alloc::vec::IntoIter<alloy_primitives::Log>>,
}

impl<'a, I, R> core::fmt::Debug for FilterReceiptsIter<'a, I, R>
where
    I: Iterator,
    I::Item: IntoIterator<Item = R>,
    R: alloy_consensus::TxReceipt<Log = alloy_primitives::Log>,
{
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FilterReceiptsIter")
            .field("filter", self.matcher.filter())
            .field("has_current_block", &self.current_block.is_some())
            .field("has_current_logs", &self.current_logs.is_some())
            .finish()
    }
}

impl<'a, I, R> Iterator for FilterReceiptsIter<'a, I, R>
where
    I: Iterator,
    I::Item: IntoIterator<Item = R>,
    R: alloy_consensus::TxReceipt<Log = alloy_primitives::Log>,
{
    type Item = alloy_primitives::Log;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            // First, try to return a log from current logs iterator
            if let Some(ref mut logs) = self.current_logs {
                if let Some(log) = logs.next() {
                    if self.matcher.matches(&log) {
                        return Some(log);
                    }
                    continue;
                }
            }

            // No more logs, try to get the next receipt
            if let Some(ref mut receipts) = self.current_block {
                if let Some(receipt) = receipts.next() {
                    // Create iterator from logs of this receipt
                    self.current_logs = Some(receipt.into_logs().into_iter());
                    continue;
                }
            }

            // Current block exhausted or none set, try next block
            let block = self.blocks_iter.next()?;
            self.current_block = Some(block.into_iter());
            self.current_logs = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_consensus::Receipt;
    use alloy_primitives::{bloom, map::DefaultHashBuilder, Bytes, LogData};
    use core::hash::BuildHasher;
    #[cfg(feature = "serde")]
    use serde_json::json;
    use similar_asserts::assert_eq;

    #[test]
    fn prepared_matcher_agrees_with_filter() {
        let a = B256::with_last_byte(1);
        let b = B256::with_last_byte(2);
        let other = B256::ZERO;
        let addr = Address::with_last_byte(1);
        let second = Address::with_last_byte(2);
        for filter in [
            Filter::new(),
            Filter::new().address(addr).event_signature(a),
            Filter::new().address(vec![addr, second]).event_signature(vec![a, b]),
            Filter::new().topic2(vec![a, b]),
            Filter::new().topic1(a).topic3(b),
        ] {
            let matcher = filter.matcher();
            for address in [addr, second, Address::ZERO] {
                for len in 0..=5 {
                    for bits in 0..3usize.pow(len) {
                        let topics =
                            (0..len).map(|pos| [a, b, other][bits / 3usize.pow(pos) % 3]).collect();
                        let log = Log::new_unchecked(address, topics, Bytes::new());
                        assert_eq!(matcher.matches(&log), filter.matches(&log));
                    }
                }
            }
        }
    }

    #[cfg(feature = "serde")]
    fn serialize<T: serde::Serialize>(t: &T) -> serde_json::Value {
        serde_json::to_value(t).expect("Failed to serialize value")
    }

    #[test]
    #[cfg(feature = "serde")]
    fn filter_changes_supports_custom_logs() {
        #[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        struct CustomLog {
            value: u64,
        }

        let changes = FilterChanges::<Transaction, CustomLog>::Logs(vec![CustomLog { value: 42 }]);
        assert_eq!(changes.as_logs(), Some([CustomLog { value: 42 }].as_slice()));

        let value = serde_json::to_value(&changes).unwrap();
        assert_eq!(value, json!([{ "value": 42 }]));
        assert_eq!(
            serde_json::from_value::<FilterChanges<Transaction, CustomLog>>(value).unwrap(),
            changes
        );
    }

    #[test]
    fn test_filterset_to_value_or_array_semantics() {
        let empty = FilterSet::<u8>::default();
        assert_eq!(empty.to_value_or_array(), None);

        let mut single = FilterSet::<u8>::default();
        assert!(single.insert(7));
        assert_eq!(single.to_value_or_array(), Some(ValueOrArray::Value(7)));

        let mut multi = FilterSet::<u8>::default();
        assert!(multi.insert(1));
        assert!(multi.insert(2));
        match multi.to_value_or_array() {
            Some(ValueOrArray::Array(values)) => {
                assert_eq!(values.len(), 2);
                assert!(values.contains(&1));
                assert!(values.contains(&2));
            }
            other => panic!("expected Some(ValueOrArray::Array(_)), got {other:?}"),
        }
    }

    // <https://hoodi.etherscan.io/block/400001>
    #[test]
    #[cfg(feature = "serde")]
    fn test_any_addresses() {
        let s = r#"{
            "fromBlock": "0x61A80",
            "toBlock": "0x61B48",
            "address": [
                "0x8CBabC07717038DA6fAf1bC477a39F1627988a3a",
                "0x927F9c03d1Ac6e2630d31E614F226b5Ed028d443"
            ]
        }"#;
        let filter = serde_json::from_str::<Filter>(s).unwrap();

        // <https://hoodi.etherscan.io/block/400001>
        let bloom = bloom!("0x10000000000010000000000000000200000002000000000000400000000000000000000400100000000900000000000000000000000000000000000000000000000000000000000000000008400000000000000080000000000080000000000000000000000000000000000000000000000000000002000000000010000000000000000000800000000000000000000000000000000000000020000000000000000000000000000000000000000000002000000000000000000000000000000000000002000000000000000000000000000000000000000000000000100000000000000000000000000000004000000000000000000000000000000000000000");
        assert!(filter.matches_bloom(bloom));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn test_empty_filter_topics_list() {
        let s = r#"{"fromBlock": "0xfc359e", "toBlock": "0xfc359e", "topics": [["0x8c5be1e5ebec7d5bd14f71427d1e84f3dd0314c0f7b2291e5b200ac8c7c3b925"], [], ["0x0000000000000000000000000c17e776cd218252adfca8d4e761d3fe757e9778"]]}"#;
        let filter = serde_json::from_str::<Filter>(s).unwrap();
        assert_eq!(
            filter.topics,
            [
                "0x8c5be1e5ebec7d5bd14f71427d1e84f3dd0314c0f7b2291e5b200ac8c7c3b925"
                    .parse::<B256>()
                    .unwrap()
                    .into(),
                Default::default(),
                "0x0000000000000000000000000c17e776cd218252adfca8d4e761d3fe757e9778"
                    .parse::<B256>()
                    .unwrap()
                    .into(),
                Default::default(),
            ]
        );
    }

    #[test]
    fn test_with_from_block_correct_range() {
        // Test scenario where from_block is less than to_block
        let original = FilterBlockOption::Range {
            from_block: Some(BlockNumberOrTag::Number(1)),
            to_block: Some(BlockNumberOrTag::Number(10)),
        };
        let updated = original.with_from_block(BlockNumberOrTag::Number(5));
        assert!(updated.ensure_valid_block_range().is_ok());
    }

    #[test]
    fn test_with_from_block_failure() {
        // Test scenario where from_block is greater than to_block
        let original = FilterBlockOption::Range {
            from_block: Some(BlockNumberOrTag::Number(10)),
            to_block: Some(BlockNumberOrTag::Number(5)),
        };

        assert!(matches!(
            original.ensure_valid_block_range(),
            Err(FilterBlockError::FromBlockGreaterThanToBlock { .. })
        ));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn test_block_hash() {
        let s =
            r#"{"blockHash":"0x58dc57ab582b282c143424bd01e8d923cddfdcda9455bad02a29522f6274a948"}"#;
        let filter = serde_json::from_str::<Filter>(s).unwrap();
        assert_eq!(
            filter.block_option,
            FilterBlockOption::AtBlockHash(
                "0x58dc57ab582b282c143424bd01e8d923cddfdcda9455bad02a29522f6274a948"
                    .parse()
                    .unwrap()
            )
        );
    }

    #[test]
    #[cfg(feature = "serde")]
    fn test_filter_topics_middle_wildcard() {
        let s = r#"{"fromBlock": "0xfc359e", "toBlock": "0xfc359e", "topics": [["0x8c5be1e5ebec7d5bd14f71427d1e84f3dd0314c0f7b2291e5b200ac8c7c3b925"], [], [null, "0x0000000000000000000000000c17e776cd218252adfca8d4e761d3fe757e9778"]]}"#;
        let filter = serde_json::from_str::<Filter>(s).unwrap();
        assert_eq!(
            filter.topics,
            [
                "0x8c5be1e5ebec7d5bd14f71427d1e84f3dd0314c0f7b2291e5b200ac8c7c3b925"
                    .parse::<B256>()
                    .unwrap()
                    .into(),
                Default::default(),
                Default::default(),
                Default::default(),
            ]
        );
    }

    #[test]
    #[cfg(feature = "serde")]
    fn can_serde_value_or_array() {
        #[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        struct Item {
            value: ValueOrArray<U256>,
        }

        let item = Item { value: ValueOrArray::Value(U256::from(1u64)) };
        let json = serde_json::to_value(&item).unwrap();
        let deserialized: Item = serde_json::from_value(json).unwrap();
        assert_eq!(item, deserialized);

        let item = Item { value: ValueOrArray::Array(vec![U256::from(1u64), U256::ZERO]) };
        let json = serde_json::to_value(&item).unwrap();
        let deserialized: Item = serde_json::from_value(json).unwrap();
        assert_eq!(item, deserialized);
    }

    #[test]
    #[cfg(feature = "serde")]
    fn filter_rejects_object_valued_addresses_and_topics() {
        for input in [
            r#"{"address":{"unexpected":1}}"#,
            r#"{"address":[{"unexpected":1}]}"#,
            r#"{"topics":[{"unexpected":1}]}"#,
            r#"{"topics":[[{"unexpected":1}]]}"#,
        ] {
            assert!(serde_json::from_str::<Filter>(input).is_err(), "{input}");
        }
        let null = serde_json::from_str::<ValueOrArray<Option<Address>>>("null").unwrap();
        assert_eq!(null, ValueOrArray::Array(vec![]));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn filter_criteria_decode_like_value_or_array() {
        const A: &str = r#""0x00000000000000000000000000000000000000aa""#;
        const B: &str = r#""0x00000000000000000000000000000000000000bb""#;
        const H: &str = r#""0x00000000000000000000000000000000000000000000000000000000000000aa""#;
        const I: &str = r#""0x00000000000000000000000000000000000000000000000000000000000000bb""#;

        fn check<T>(key: &str, criterion: &str, decoded: impl Fn(Filter) -> FilterSet<T>)
        where
            T: serde::de::DeserializeOwned + Eq + Hash + core::fmt::Debug,
        {
            let expected = serde_json::from_str::<ValueOrArray<Option<T>>>(criterion)
                .map(FilterSet::from)
                .ok();
            let filter = match key {
                "address" => format!(r#"{{"address":{criterion}}}"#),
                _ => format!(r#"{{"topics":[null,{criterion}]}}"#),
            };
            let actual = serde_json::from_str::<Filter>(&filter).map(decoded).ok();
            assert_eq!(actual, expected, "{filter}");
        }

        for (a, b) in [(A, B), (H, I)] {
            let criteria = [
                "null".to_string(),
                a.to_string(),
                "[]".to_string(),
                "[null]".to_string(),
                format!("[{a}]"),
                format!("[{a},{b}]"),
                format!("[{a},{b},{a},{a}]"),
                format!("[{a},null,{b}]"),
                format!("[null,{a},null]"),
                // Values after a `null` are still checked.
                format!("[null,{a},\"0x12\"]"),
                format!("[null,{a},1]"),
                format!("[{a},[{b}]]"),
                format!("[[{a}]]"),
                "\"0x12\"".to_string(),
                "\"\"".to_string(),
                "1".to_string(),
                "true".to_string(),
                "{}".to_string(),
                "[1]".to_string(),
                "[true]".to_string(),
                "[{}]".to_string(),
            ];
            for criterion in &criteria {
                check::<Address>("address", criterion, |filter| filter.address);
                check::<B256>("topics", criterion, |filter| {
                    assert!(filter.topics[0].is_empty());
                    filter.topics[1].clone()
                });
            }
        }
    }

    #[test]
    #[cfg(feature = "serde")]
    fn filter_decodes_arrays_of_bytes() {
        // An array of 20 integers is one address, and an array of such arrays a list of addresses.
        let bytes = serde_json::to_string(&[1u8; 20]).unwrap();
        let filter: Filter = serde_json::from_str(&format!(r#"{{"address":{bytes}}}"#)).unwrap();
        assert_eq!(filter.address, FilterSet::from(Address::repeat_byte(1)));

        let filter: Filter =
            serde_json::from_str(&format!(r#"{{"address":[{bytes},{bytes}]}}"#)).unwrap();
        assert_eq!(filter.address, FilterSet::from(Address::repeat_byte(1)));

        // A trailing comma inside such an array is still malformed JSON.
        let bytes = ["0"; 20].join(",");
        assert!(serde_json::from_str::<Filter>(&format!(r#"{{"address":[[{bytes},]]}}"#)).is_err());
        let bytes = ["0"; 32].join(",");
        assert!(serde_json::from_str::<Filter>(&format!(r#"{{"topics":[[[{bytes},]]]}}"#)).is_err());

        // The error does not repeat a malformed byte.
        let long = "a".repeat(4096);
        let err = serde_json::from_str::<Filter>(&format!(r#"{{"address":[["{long}"]]}}"#))
            .unwrap_err()
            .to_string();
        assert!(err.len() < 100, "{err}");
    }

    #[test]
    #[cfg(feature = "serde")]
    fn filter_rejects_fifth_topic_before_reading_the_rest() {
        let four = r#"{"topics":[[],null,[],null]}"#;
        let filter = serde_json::from_str::<Filter>(four).unwrap();
        assert!(!filter.matches_topics(&[B256::ZERO; 3]));
        assert!(filter.matches_topics(&[B256::ZERO; 4]));

        // The input ends in the middle of the fifth criterion. Only a decoder that stops where the
        // fifth one starts reports the number of topics.
        let truncated = r#"{"topics":[[],null,[],null,[[["#;
        let err = serde_json::from_str::<Filter>(truncated).unwrap_err();
        assert!(err.to_string().contains("exceeded maximum topics len"), "{err}");

        let five = r#"{"topics":[null,null,null,null,null]}"#;
        let err =
            serde_json::from_value::<Filter>(serde_json::from_str(five).unwrap()).unwrap_err();
        assert!(err.to_string().contains("exceeded maximum topics len"), "{err}");
    }

    #[test]
    #[cfg(feature = "serde")]
    fn value_or_array_preserves_map_keys() {
        use alloc::collections::BTreeMap;

        let input = r#"{"$serde_json::private::RawValue":"metadata"}"#;
        let expected = serde_json::from_str::<BTreeMap<String, String>>(input).unwrap();
        let parsed = serde_json::from_str::<ValueOrArray<BTreeMap<String, String>>>(input).unwrap();
        assert_eq!(parsed, ValueOrArray::Value(expected));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn filter_serialization_test() {
        let t1 = "0000000000000000000000009729a6fbefefc8f6005933898b13dc45c3a2c8b7"
            .parse::<B256>()
            .unwrap();
        let t2 = B256::from([0; 32]);
        let t3 = U256::from(123);

        let t1_padded = t1;
        let t3_padded = B256::from({
            let mut x = [0; 32];
            x[31] = 123;
            x
        });

        let event = "ValueChanged(address,string,string)";
        let t0 = keccak256(event.as_bytes());
        let addr: Address = "f817796F60D268A36a57b8D2dF1B97B14C0D0E1d".parse().unwrap();
        let filter = Filter::new();

        let ser = serialize(&filter);
        assert_eq!(ser, json!({ "topics": [] }));

        let filter = filter.address(ValueOrArray::Value(addr));

        let ser = serialize(&filter);
        assert_eq!(ser, json!({"address" : addr, "topics": []}));

        let filter = filter.event(event);

        // 0
        let ser = serialize(&filter);
        assert_eq!(ser, json!({ "address" : addr, "topics": [t0]}));

        // 1
        let ser = serialize(&filter.clone().topic1(t1));
        assert_eq!(ser, json!({ "address" : addr, "topics": [t0, t1_padded]}));

        // 2
        let ser = serialize(&filter.clone().topic2(t2));
        assert_eq!(ser, json!({ "address" : addr, "topics": [t0, null, t2]}));

        // 3
        let ser = serialize(&filter.clone().topic3(t3));
        assert_eq!(ser, json!({ "address" : addr, "topics": [t0, null, null, t3_padded]}));

        // 1 & 2
        let ser = serialize(&filter.clone().topic1(t1).topic2(t2));
        assert_eq!(ser, json!({ "address" : addr, "topics": [t0, t1_padded, t2]}));

        // 1 & 3
        let ser = serialize(&filter.clone().topic1(t1).topic3(t3));
        assert_eq!(ser, json!({ "address" : addr, "topics": [t0, t1_padded, null, t3_padded]}));

        // 2 & 3
        let ser = serialize(&filter.clone().topic2(t2).topic3(t3));
        assert_eq!(ser, json!({ "address" : addr, "topics": [t0, null, t2, t3_padded]}));

        // 1 & 2 & 3
        let ser = serialize(&filter.topic1(t1).topic2(t2).topic3(t3));
        assert_eq!(ser, json!({ "address" : addr, "topics": [t0, t1_padded, t2, t3_padded]}));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn trailing_topic_wildcards_require_a_position() {
        let a = B256::with_last_byte(1);
        let b = B256::with_last_byte(2);
        let decode = |topics| serde_json::from_value::<Filter>(json!({"topics": topics})).unwrap();
        let any = decode(json!([]));
        let one = decode(json!([null]));
        assert_ne!(any, one);
        assert!(any.matches_topics(&[]));
        assert!(!one.matches_topics(&[]));
        assert!(one.matches_topics(&[a]));
        assert!(one.matches_bloom(Bloom::ZERO));
        assert_eq!(decode(json!([null, b])), Filter::new().topic1(b));

        for wildcard in [json!(null), json!([]), json!([null, b])] {
            let filter = decode(json!([a, wildcard]));
            assert_ne!(filter, Filter::new().event_signature(a));
            assert_eq!(serde_json::to_value(&filter).unwrap(), json!({"topics": [a, null]}));
            let params = FilteredParams::new(Some(filter.clone()));
            for (topics, expected) in [(vec![a], false), (vec![a, b], true), (vec![b, a], false)] {
                let log = Log::new(Address::ZERO, topics, Default::default()).unwrap();
                assert_eq!(filter.matches(&log), expected);
                assert_eq!(filter.matcher().matches(&log), expected);
                assert_eq!(params.filter_topics(log.topics()), expected);
            }
        }

        let alternatives = decode(json!([[a, b], null]));
        assert!(!alternatives.matches_topics(&[b]));
        assert!(alternatives.matches_topics(&[b, a]));
    }

    fn topic_filter(topic1: B256, topic2: B256, topic3: B256) -> Filter {
        Filter {
            block_option: Default::default(),
            address: Default::default(),
            topics: [
                topic1.into(),
                vec![topic2, topic3].into(),
                Default::default(),
                Default::default(),
            ],
        }
    }

    #[test]
    fn can_detect_different_topics() {
        let topic1 = B256::with_last_byte(1);
        let topic2 = B256::with_last_byte(2);
        let topic3 = B256::with_last_byte(3);

        let filter = topic_filter(topic1, topic2, topic3);

        assert!(filter.matches_topics(&[topic1, topic2, topic3]));
    }

    #[test]
    fn can_match_empty_topics() {
        let filter = Filter {
            block_option: Default::default(),
            address: Default::default(),
            topics: Default::default(),
        };

        assert!(filter.matches_topics(&[
            B256::with_last_byte(1),
            B256::with_last_byte(2),
            B256::with_last_byte(3),
            B256::with_last_byte(4),
        ]));
    }

    #[test]
    fn can_match_address_and_topics() {
        let address = Address::with_last_byte(1);
        let topic1 = B256::with_last_byte(2);
        let topic2 = B256::with_last_byte(3);
        let topic3 = B256::with_last_byte(4);

        let filter = Filter {
            block_option: Default::default(),
            address: address.into(),
            topics: [
                topic1.into(),
                vec![topic2, topic3].into(),
                Default::default(),
                Default::default(),
            ],
        };

        let log =
            Log { address, data: LogData::new_unchecked(vec![topic1, topic2], Default::default()) };

        assert!(filter.matches(&log));
        assert!(filter.matches_address(address));
        assert!(!filter.matches_address(Address::with_last_byte(2)));
    }

    #[test]
    fn can_match_topics_wildcard() {
        let address = Address::with_last_byte(1);
        let topic1 = B256::with_last_byte(2);
        let topic2 = B256::with_last_byte(3);
        let topic3 = B256::with_last_byte(4);

        let filter = Filter {
            block_option: Default::default(),
            address: Default::default(),
            topics: [
                Default::default(),
                vec![topic2, topic3].into(),
                Default::default(),
                Default::default(),
            ],
        };

        let log =
            Log { address, data: LogData::new_unchecked(vec![topic1, topic2], Default::default()) };

        assert!(filter.matches(&log));
    }

    #[test]
    fn can_match_topics_wildcard_mismatch() {
        let address = Address::with_last_byte(1);
        let topic1 = B256::with_last_byte(2);
        let topic2 = B256::with_last_byte(3);
        let bad_topic = B256::with_last_byte(4);

        let filter = Filter {
            block_option: Default::default(),
            address: Default::default(),
            topics: [
                Default::default(),
                vec![topic1, topic2].into(),
                Default::default(),
                Default::default(),
            ],
        };

        let log = Log {
            address,
            data: LogData::new_unchecked(vec![bad_topic, bad_topic], Default::default()),
        };

        assert!(!filter.matches(&log));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn can_convert_to_ethers_filter() {
        let json = json!(
                    {
          "fromBlock": "0x429d3b",
          "toBlock": "0x429d3b",
          "address": "0xb59f67a8bff5d8cd03f6ac17265c550ed8f33907",
          "topics": [
          "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef",
          "0x00000000000000000000000000b46c2526e227482e2ebb8f4c69e4674d262e75",
          "0x00000000000000000000000054a2d42a40f51259dedd1978f6c118a0f0eff078"
          ]
        }
            );

        let filter: Filter = serde_json::from_value(json).unwrap();
        assert_eq!(
            filter,
            Filter {
                block_option: FilterBlockOption::Range {
                    from_block: Some(4365627u64.into()),
                    to_block: Some(4365627u64.into()),
                },
                address: "0xb59f67a8bff5d8cd03f6ac17265c550ed8f33907"
                    .parse::<Address>()
                    .unwrap()
                    .into(),
                topics: [
                    "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
                        .parse::<B256>()
                        .unwrap()
                        .into(),
                    "0x00000000000000000000000000b46c2526e227482e2ebb8f4c69e4674d262e75"
                        .parse::<B256>()
                        .unwrap()
                        .into(),
                    "0x00000000000000000000000054a2d42a40f51259dedd1978f6c118a0f0eff078"
                        .parse::<B256>()
                        .unwrap()
                        .into(),
                    Default::default(),
                ],
            }
        );
    }

    #[test]
    #[cfg(feature = "serde")]
    fn deserialize_filter_with_null_fields() {
        for (json, block_option) in [
            (
                json!({"fromBlock": "0x429d3b", "toBlock": "0x429d3b", "address": null, "topics": null}),
                FilterBlockOption::Range {
                    from_block: Some(4365627u64.into()),
                    to_block: Some(4365627u64.into()),
                },
            ),
            (
                json!({
                    "fromBlock": null,
                    "toBlock": null,
                    "blockHash": "0xe903ebc49101d30b28d7256be411f81418bf6809ddbaefc40201b1b97f2e64ee",
                    "address": null,
                    "topics": null
                }),
                FilterBlockOption::AtBlockHash(
                    "0xe903ebc49101d30b28d7256be411f81418bf6809ddbaefc40201b1b97f2e64ee"
                        .parse()
                        .unwrap(),
                ),
            ),
            (
                json!({"fromBlock": "0x1", "toBlock": "0x2", "blockHash": null, "address": null, "topics": null}),
                FilterBlockOption::Range {
                    from_block: Some(1u64.into()),
                    to_block: Some(2u64.into()),
                },
            ),
            (
                json!({"fromBlock": null, "toBlock": "0x2", "blockHash": null, "address": null, "topics": null}),
                FilterBlockOption::Range { from_block: None, to_block: Some(2u64.into()) },
            ),
            (
                json!({"fromBlock": "0x1", "toBlock": null, "blockHash": null, "address": null, "topics": null}),
                FilterBlockOption::Range { from_block: Some(1u64.into()), to_block: None },
            ),
        ] {
            let filter: Filter = serde_json::from_value(json).unwrap();
            assert_eq!(
                filter,
                Filter { block_option, address: Default::default(), topics: Default::default() }
            );
        }
    }

    #[test]
    fn test_is_pending_block_filter() {
        let filter =
            Filter::new().from_block(BlockNumberOrTag::Pending).to_block(BlockNumberOrTag::Pending);
        assert!(filter.is_pending_block_filter());

        let filter = Filter::new().from_block(4365627u64).to_block(4365627u64);
        assert!(!filter.is_pending_block_filter());
    }

    #[test]
    fn test_filter_set_topic_extend() {
        let mut topic = Topic::default();

        // extending with different types that can be converted into Topic
        topic =
            topic.extend(U256::from(123)).extend(Address::random()).extend(true).extend([0u8; 32]);

        assert_eq!(topic.set.len(), 4);

        topic = topic.extend(U256::from(123));
        assert_eq!(topic.set.len(), 4);

        topic = topic.extend(U256::from(456));
        assert_eq!(topic.set.len(), 5);
    }

    #[test]
    fn test_filter_eq_ignores_bloom_cache() {
        let filter = Filter::new().address(Address::with_last_byte(1));
        let clone = filter.clone();

        // Initializes the address bloom cache of `filter` only
        let _ = filter.matches_bloom(Bloom::from(BloomInput::Raw(Address::ZERO.as_slice())));

        assert_eq!(filter, clone);
    }

    #[test]
    fn header_bloom_matches_full_masks() {
        let address = Address::with_last_byte(42);
        let address_bloom = Bloom::from(BloomInput::Raw(address.as_slice()));
        let topics =
            (0u32..1024).map(|i| B256::left_padding_from(&i.to_be_bytes())).collect::<Vec<_>>();
        for count in [0, 1, 16, 255, 256, topics.len()] {
            let filter = Filter::new().address(address).topic3(topics[..count].to_vec());
            let addresses = filter.address_bloom_filter();
            let masks = filter.topics_bloom_filter();
            let reference =
                |header| addresses.matches(header) && masks.iter().all(|m| m.matches(header));

            for &topic in topics.iter().step_by(31).chain(topics.last()) {
                let topic_bloom = Bloom::from(BloomInput::Raw(topic.as_slice()));
                for header in [topic_bloom, topic_bloom | address_bloom] {
                    assert_eq!(filter.matches_bloom(header), reference(header));
                }
            }
            for header in
                [Bloom::ZERO, address_bloom, Bloom::repeat_byte(0xff), Bloom::repeat_byte(0x55)]
            {
                assert_eq!(filter.matches_bloom(header), reference(header));
            }
        }
        assert!(Filter::new().matches_bloom(Bloom::ZERO));
        assert!(!Filter::new().topic3(topics[0]).matches_bloom(Bloom::ZERO));
        assert!(BloomFilter::from(vec![Bloom::ZERO]).matches(Bloom::ZERO));
    }

    #[test]
    fn cloned_filters_invalidate_their_own_bloom_caches() {
        let first = B256::with_last_byte(1);
        let second = B256::with_last_byte(2);
        let first_bloom = Bloom::from(BloomInput::Raw(first.as_slice()));
        let second_bloom = Bloom::from(BloomInput::Raw(second.as_slice()));
        let original = Filter::new().topic1(first);
        assert!(original.matches_bloom(first_bloom));
        assert!(original.topics[1].bloom_filter().matches(first_bloom));
        let mut changed = original.clone();
        changed.topics[1].insert(second);
        assert!(changed.matches_bloom(second_bloom));
        assert!(changed.topics[1].bloom_filter().matches(second_bloom));
        changed.topics[1].remove(&first);
        assert!(!changed.matches_bloom(first_bloom));
        assert!(!changed.topics[1].bloom_filter().matches(first_bloom));
        let extended = original.clone().topic1(original.topics[1].clone().extend(second));
        assert!(extended.matches_bloom(second_bloom));
        assert!(original.matches_bloom(first_bloom));
        assert!(!original.matches_bloom(second_bloom));
    }

    #[test]
    #[cfg(feature = "std")]
    fn rejected_headers_leave_unused_sets_uncompiled() {
        let filter = Filter::new().event_signature(B256::ZERO).topic1(B256::with_last_byte(1));
        assert!(!filter.matches_bloom(Bloom::ZERO));
        assert!(filter.topics[0].bloom_matcher.get().is_none());
        assert!(!filter.matches_bloom(Bloom::from(BloomInput::Raw(Address::ZERO.as_slice()))));
        assert!(filter.topics[0].bloom_matcher.get().is_some());
        assert!(filter.topics[1].bloom_matcher.get().is_none());
        assert!(filter.topics[0].bloom_filter.get().is_none());
    }

    #[test]
    fn test_filter_hash_ignores_set_order() {
        let addresses = (0..64).map(Address::with_last_byte).collect::<Vec<_>>();
        let mut reversed = HashSet::with_capacity_and_hasher(1024, Default::default());
        reversed.extend(addresses.iter().rev().copied());

        let filter = Filter::new().address(addresses);
        let other = Filter { address: reversed.into(), ..filter.clone() };
        assert_eq!(filter, other);

        let state = DefaultHashBuilder::default();
        assert_eq!(state.hash_one(&filter), state.hash_one(&other));
    }

    #[test]
    fn test_append_matching_block_logs() {
        // Create test addresses and topics
        let addr1 = Address::from([0x11; 20]);
        let addr2 = Address::from([0x22; 20]);
        let topic1 = B256::from([0x01; 32]);
        let topic2 = B256::from([0x02; 32]);

        // Create test receipts with logs
        let receipt1 = Receipt {
            status: alloy_consensus::Eip658Value::Eip658(true),
            cumulative_gas_used: 100000,
            logs: vec![
                alloy_primitives::Log {
                    address: addr1,
                    data: LogData::new(vec![topic1], Bytes::from(vec![0x01, 0x02])).unwrap(),
                },
                alloy_primitives::Log {
                    address: addr2,
                    data: LogData::new(vec![topic2], Bytes::from(vec![0x03, 0x04])).unwrap(),
                },
            ],
        };

        let receipt2 = Receipt {
            status: alloy_consensus::Eip658Value::Eip658(true),
            cumulative_gas_used: 200000,
            logs: vec![alloy_primitives::Log {
                address: addr1,
                data: LogData::new(vec![topic2], Bytes::from(vec![0x05])).unwrap(),
            }],
        };

        let receipts = [receipt1, receipt2];
        let tx_hashes = [B256::from([0xaa; 32]), B256::from([0xbb; 32])];

        let block_num_hash = BlockNumHash::new(1000, B256::from([0xff; 32]));
        let block_timestamp = 1234567890;

        // Test 1: Filter by address
        let filter = Filter::new().address(addr1);
        let mut result = Vec::new();
        let tx_receipt_pairs: Vec<_> = tx_hashes.iter().copied().zip(receipts.iter()).collect();
        filter.append_matching_block_logs(
            &mut result,
            block_num_hash,
            block_timestamp,
            tx_receipt_pairs,
            false,
        );

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].inner.address, addr1);
        assert_eq!(result[0].transaction_hash, Some(tx_hashes[0]));
        assert_eq!(result[0].log_index, Some(0));
        assert_eq!(result[0].transaction_index, Some(0));
        assert_eq!(result[1].inner.address, addr1);
        assert_eq!(result[1].transaction_hash, Some(tx_hashes[1]));
        assert_eq!(result[1].log_index, Some(2));
        assert_eq!(result[1].transaction_index, Some(1));

        // Test 2: Filter by topic
        let filter = Filter::new().event_signature(topic2);
        let mut result = Vec::new();
        let tx_receipt_pairs: Vec<_> = tx_hashes.iter().copied().zip(receipts.iter()).collect();
        filter.append_matching_block_logs(
            &mut result,
            block_num_hash,
            block_timestamp,
            tx_receipt_pairs,
            false,
        );

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].inner.data.topics()[0], topic2);
        assert_eq!(result[0].transaction_hash, Some(tx_hashes[0]));
        assert_eq!(result[0].log_index, Some(1));
        assert_eq!(result[1].inner.data.topics()[0], topic2);
        assert_eq!(result[1].transaction_hash, Some(tx_hashes[1]));
        assert_eq!(result[1].log_index, Some(2));

        // Test 3: No matches
        let filter = Filter::new().address(Address::from([0x99; 20]));
        let mut result = Vec::new();
        let tx_receipt_pairs: Vec<_> = tx_hashes.iter().copied().zip(receipts.iter()).collect();
        filter.append_matching_block_logs(
            &mut result,
            block_num_hash,
            block_timestamp,
            tx_receipt_pairs,
            false,
        );

        assert_eq!(result.len(), 0);

        // Test 4: Check all metadata is properly set
        let filter = Filter::new();
        let mut result = Vec::new();
        let tx_receipt_pairs: Vec<_> = tx_hashes.iter().copied().zip(receipts.iter()).collect();
        filter.append_matching_block_logs(
            &mut result,
            block_num_hash,
            block_timestamp,
            tx_receipt_pairs,
            true, // removed = true
        );

        assert_eq!(result.len(), 3);
        for log in &result {
            assert_eq!(log.block_hash, Some(block_num_hash.hash));
            assert_eq!(log.block_number, Some(block_num_hash.number));
            assert_eq!(log.block_timestamp, Some(block_timestamp));
            assert!(log.removed);
        }

        // Test 5: Test matching_block_logs with block filter
        let filter = Filter::new().from_block(1000u64).to_block(1000u64).address(addr1);
        let tx_receipt_pairs: Vec<_> = tx_hashes.iter().copied().zip(receipts.iter()).collect();
        let result =
            filter.matching_block_logs(block_num_hash, block_timestamp, tx_receipt_pairs, false);

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].inner.address, addr1);
        assert_eq!(result[1].inner.address, addr1);

        // Test 6: Test append_matching_block_logs with non-matching block
        let filter = Filter::new().from_block(2000u64).to_block(2000u64);
        let mut result = Vec::new();
        let tx_receipt_pairs: Vec<_> = tx_hashes.iter().copied().zip(receipts.iter()).collect();
        filter.append_matching_block_logs(
            &mut result,
            block_num_hash,
            block_timestamp,
            tx_receipt_pairs,
            false,
        );

        assert_eq!(result.len(), 0); // Should not append any logs due to block mismatch
    }

    #[test]
    fn test_filter_receipts_iterator() {
        // Create test addresses and topics
        let addr1 = Address::from([0x11; 20]);
        let addr2 = Address::from([0x22; 20]);
        let topic1 = B256::from([0x01; 32]);
        let topic2 = B256::from([0x02; 32]);

        // Create test receipts for block 1
        let block1_receipts = vec![
            Receipt {
                status: alloy_consensus::Eip658Value::Eip658(true),
                cumulative_gas_used: 100000,
                logs: vec![
                    alloy_primitives::Log {
                        address: addr1,
                        data: LogData::new(vec![topic1], Bytes::from(vec![0x01, 0x02])).unwrap(),
                    },
                    alloy_primitives::Log {
                        address: addr2,
                        data: LogData::new(vec![topic2], Bytes::from(vec![0x03, 0x04])).unwrap(),
                    },
                ],
            },
            Receipt {
                status: alloy_consensus::Eip658Value::Eip658(true),
                cumulative_gas_used: 200000,
                logs: vec![alloy_primitives::Log {
                    address: addr1,
                    data: LogData::new(vec![topic2], Bytes::from(vec![0x05])).unwrap(),
                }],
            },
        ];

        // Create test receipts for block 2
        let block2_receipts = vec![Receipt {
            status: alloy_consensus::Eip658Value::Eip658(true),
            cumulative_gas_used: 300000,
            logs: vec![
                alloy_primitives::Log {
                    address: addr1,
                    data: LogData::new(vec![topic1], Bytes::from(vec![0x06])).unwrap(),
                },
                alloy_primitives::Log {
                    address: addr2,
                    data: LogData::new(vec![topic1], Bytes::from(vec![0x07])).unwrap(),
                },
            ],
        }];

        let all_receipts = vec![block1_receipts, block2_receipts];

        // Test 1: Filter by address
        let filter = Filter::new().address(addr1);
        let logs: Vec<_> = filter.filter_receipts(all_receipts.clone()).collect();
        assert_eq!(logs.len(), 3); // Should match 3 logs with addr1
        assert!(logs.iter().all(|log| log.address == addr1));

        // Test 2: Filter by topic
        let filter = Filter::new().event_signature(topic1);
        let logs: Vec<_> = filter.filter_receipts(all_receipts.clone()).collect();

        // Block 1, Receipt 1: topic1 (addr1), topic2 (addr2)
        // Block 1, Receipt 2: topic2 (addr1)
        // Block 2, Receipt 1: topic1 (addr1), topic1 (addr2)
        // Total: 3 logs with topic1
        assert_eq!(logs.len(), 3); // Should match 3 logs with topic1
        assert!(logs.iter().all(|log| log.topics()[0] == topic1));

        // Test 3: Filter by address and topic
        let filter = Filter::new().address(addr1).event_signature(topic2);
        let logs: Vec<_> = filter.filter_receipts(all_receipts.clone()).collect();
        assert_eq!(logs.len(), 1); // Should match 1 log with addr1 and topic2
        assert_eq!(logs[0].address, addr1);
        assert_eq!(logs[0].topics()[0], topic2);

        // Test 4: No matches
        let filter = Filter::new().address(Address::from([0x99; 20]));
        let logs: Vec<_> = filter.filter_receipts(all_receipts.clone()).collect();
        assert_eq!(logs.len(), 0);

        // Test 5: Empty filter matches all
        let filter = Filter::new();
        let logs: Vec<_> = filter.filter_receipts(all_receipts).collect();
        assert_eq!(logs.len(), 5); // Should match all 5 logs
    }

    #[test]
    fn test_extract_block_range() {
        // Test Range with numeric block numbers
        let filter = Filter::new().from_block(10u64).to_block(20u64);
        assert_eq!(filter.extract_block_range(), (Some(10), Some(20)));

        // Test Range with only from_block
        let filter = Filter::new().from_block(10u64);
        assert_eq!(filter.extract_block_range(), (Some(10), None));

        // Test Range with only to_block
        let filter = Filter::new().to_block(20u64);
        assert_eq!(filter.extract_block_range(), (None, Some(20)));

        // Test Range with latest/pending tags (should return None)
        let filter =
            Filter::new().from_block(BlockNumberOrTag::Latest).to_block(BlockNumberOrTag::Pending);
        assert_eq!(filter.extract_block_range(), (None, None));

        // Test AtBlockHash (should return None, None)
        let filter = Filter::new().at_block_hash(B256::ZERO);
        assert_eq!(filter.extract_block_range(), (None, None));

        // Test empty filter (default Range with None values)
        let filter = Filter::new();
        assert_eq!(filter.extract_block_range(), (None, None));
    }

    #[test]
    fn test_matches_block_at_block_hash() {
        let target_hash = B256::with_last_byte(0xab);
        let filter = Filter::new().at_block_hash(target_hash);

        // Matching hash should return true regardless of block number
        assert!(filter.matches_block(&BlockNumHash { number: 0, hash: target_hash }));
        assert!(filter.matches_block(&BlockNumHash { number: 999, hash: target_hash }));

        // Non-matching hash must return false
        let wrong_hash = B256::with_last_byte(0xcd);
        assert!(!filter.matches_block(&BlockNumHash { number: 0, hash: wrong_hash }));
        assert!(!filter.matches_block(&BlockNumHash { number: 999, hash: wrong_hash }));
    }

    #[test]
    fn test_matches_block_range_filter() {
        let filter = Filter::new().from_block(10).to_block(20);

        let hash = B256::ZERO;
        assert!(!filter.matches_block(&BlockNumHash { number: 9, hash }));
        assert!(filter.matches_block(&BlockNumHash { number: 10, hash }));
        assert!(filter.matches_block(&BlockNumHash { number: 15, hash }));
        assert!(filter.matches_block(&BlockNumHash { number: 20, hash }));
        assert!(!filter.matches_block(&BlockNumHash { number: 21, hash }));
    }
}
