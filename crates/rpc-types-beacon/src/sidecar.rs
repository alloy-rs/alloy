use crate::header::Header;
use alloy_eips::eip4844::{
    deserialize_blob, deserialize_blobs, Blob, BlobTransactionSidecar, Bytes48,
};
use alloy_primitives::B256;
use serde::{Deserialize, Serialize};
use serde_with::{serde_as, DisplayFromStr};
use std::vec::IntoIter;

/// Bundle of blobs for a given block.
///
/// See [`/eth/v1/beacon/blob_sidecars/{block_id}`](https://ethereum.github.io/beacon-APIs/#/Beacon/getBlobSidecars).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::IntoIterator)]
pub struct BeaconBlobBundle {
    /// Vec of individual blob data
    pub data: Vec<BlobData>,
}

impl BeaconBlobBundle {
    /// Creates a new [`BeaconBlobBundle`] from a given vector of [`BlobData`].
    pub const fn new(data: Vec<BlobData>) -> Self {
        Self { data }
    }

    /// Returns the number of blobs in the bundle.
    pub const fn len(&self) -> usize {
        self.data.len()
    }

    /// Returns if the bundle is empty.
    pub const fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Returns the blob with the given index.
    pub fn get_blob(&self, index: u64) -> Option<&BlobData> {
        self.data.iter().find(|blob| blob.index == index)
    }
}

/// Response from `eth/v1/beacon/blobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::IntoIterator)]
pub struct GetBlobsResponse {
    /// True if the response references an unverified execution payload. Optimistic information may
    /// be invalidated at a later time. If the field is not present, assume the False value.
    #[serde(default)]
    pub execution_optimistic: bool,
    /// True if the response references the finalized history of the chain, as determined by fork
    /// choice. If the field is not present, additional calls are necessary to compare the epoch of
    /// the requested information with the finalized checkpoint.
    #[serde(default)]
    pub finalized: bool,
    /// Vec of individual blobs
    #[serde(deserialize_with = "deserialize_blobs")]
    #[into_iterator]
    pub data: Vec<Blob>,
}

/// Intermediate type for BlobTransactionSidecar matching
#[derive(Debug, Clone)]
pub struct SidecarIterator {
    /// The internal iterator over [`BlobData`].
    pub iter: IntoIter<BlobData>,
}

impl Iterator for SidecarIterator {
    type Item = BlobData;

    fn next(&mut self) -> Option<Self::Item> {
        self.iter.next()
    }
}

impl SidecarIterator {
    /// Creates a new [`SidecarIterator`] from a given [`BeaconBlobBundle`].
    pub fn new(bundle: BeaconBlobBundle) -> Self {
        Self { iter: bundle.into_iter() }
    }

    /// Returns a [`BlobTransactionSidecar`] of len `num_hashes`.
    ///
    /// Returns `None` without consuming remaining items if fewer than `num_hashes` blobs remain.
    pub fn next_sidecar(&mut self, num_hashes: usize) -> Option<BlobTransactionSidecar> {
        if self.iter.len() < num_hashes {
            return None;
        }

        let mut blobs = Vec::with_capacity(num_hashes);
        let mut commitments = Vec::with_capacity(num_hashes);
        let mut proofs = Vec::with_capacity(num_hashes);
        for next in self.iter.by_ref().take(num_hashes) {
            blobs.push(*next.blob);
            commitments.push(next.kzg_commitment);
            proofs.push(next.kzg_proof);
        }
        Some(BlobTransactionSidecar { blobs, commitments, proofs })
    }
}

/// Individual Blob data that belongs to a 4844 transaction.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobData {
    /// Blob index
    #[serde_as(as = "DisplayFromStr")]
    pub index: u64,
    #[serde(deserialize_with = "deserialize_blob")]
    /// Blob data
    pub blob: Box<Blob>,
    /// The blob's commitment
    pub kzg_commitment: Bytes48,
    /// The blob's proof
    pub kzg_proof: Bytes48,
    /// The block header containing the blob
    pub signed_block_header: Header,
    /// The blob's inclusion proofs
    pub kzg_commitment_inclusion_proof: Vec<B256>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use similar_asserts::assert_eq;

    /// Should deserialize json containing 6 blobs
    #[test]
    fn serde_sidecar_bundle() {
        let s = include_str!("examples/sidecar.json");
        let resp: BeaconBlobBundle = serde_json::from_str(s).unwrap();
        let json: serde_json::Value = serde_json::from_str(s).unwrap();
        assert_eq!(json, serde_json::to_value(resp.clone()).unwrap());
        assert_eq!(6, resp.data.len());
    }

    #[test]
    fn next_sidecar_insufficient_blobs_does_not_drain_or_overflow() {
        let mut empty = SidecarIterator::new(BeaconBlobBundle::new(Vec::new()));
        assert!(empty.next_sidecar(usize::MAX).is_none());
        assert_eq!(empty.iter.len(), 0);
        let zero = empty.next_sidecar(0).unwrap();
        assert!(zero.blobs.is_empty());
        assert!(zero.commitments.is_empty());
        assert!(zero.proofs.is_empty());

        let s = include_str!("examples/sidecar.json");
        let bundle: BeaconBlobBundle = serde_json::from_str(s).unwrap();
        let expected: Vec<BlobData> = bundle.data.clone();
        assert_eq!(expected.len(), 6);

        let mut iter = SidecarIterator::new(bundle);
        assert!(iter.next_sidecar(7).is_none());
        assert_eq!(iter.iter.len(), 6);

        assert!(iter.next_sidecar(usize::MAX).is_none());
        assert_eq!(iter.iter.len(), 6);

        let first = iter.next_sidecar(4).unwrap();
        assert_eq!(first.blobs, expected[..4].iter().map(|b| *b.blob).collect::<Vec<_>>());
        assert_eq!(
            first.commitments,
            expected[..4].iter().map(|b| b.kzg_commitment).collect::<Vec<_>>()
        );
        assert_eq!(first.proofs, expected[..4].iter().map(|b| b.kzg_proof).collect::<Vec<_>>());
        assert_eq!(iter.iter.len(), 2);

        assert!(iter.next_sidecar(3).is_none());
        assert_eq!(iter.iter.len(), 2);

        let second = iter.next_sidecar(2).unwrap();
        assert_eq!(second.blobs, expected[4..].iter().map(|b| *b.blob).collect::<Vec<_>>());
        assert_eq!(
            second.commitments,
            expected[4..].iter().map(|b| b.kzg_commitment).collect::<Vec<_>>()
        );
        assert_eq!(second.proofs, expected[4..].iter().map(|b| b.kzg_proof).collect::<Vec<_>>());
        assert_eq!(iter.iter.len(), 0);
    }
}
