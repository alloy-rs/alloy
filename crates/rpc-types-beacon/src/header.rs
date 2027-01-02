//! Beacon block header types.
//!
//! See also <https://ethereum.github.io/beacon-APIs/#/Beacon/getBlockHeaders>

use alloy_primitives::{Bytes, B256};
use serde::{Deserialize, Serialize};
use serde_with::{serde_as, DisplayFromStr};

/// Response from the [`/eth/v1/beacon/headers`](https://ethereum.github.io/beacon-APIs/#/Beacon/getBlockHeaders) endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HeadersResponse {
    /// True if the response references an unverified execution payload. Optimistic information may
    /// be invalidated at a later time. If the field is not present, assume the False value.
    #[serde(default)]
    pub execution_optimistic: bool,
    /// True if the response references the finalized history of the chain, as determined by fork
    /// choice. If the field is not present, additional calls are necessary to compare the epoch of
    /// the requested information with the finalized checkpoint.
    #[serde(default)]
    pub finalized: bool,
    /// Container for the header data.
    pub data: Vec<HeaderData>,
}

/// Response from the [`/eth/v1/beacon/headers/{block_id}`](https://ethereum.github.io/beacon-APIs/#/Beacon/getBlockHeader) endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HeaderResponse {
    /// True if the response references an unverified execution payload. Optimistic information may
    /// be invalidated at a later time. If the field is not present, assume the False value.
    #[serde(default)]
    pub execution_optimistic: bool,
    /// True if the response references the finalized history of the chain, as determined by fork
    /// choice. If the field is not present, additional calls are necessary to compare the epoch of
    /// the requested information with the finalized checkpoint.
    #[serde(default)]
    pub finalized: bool,
    /// Container for the header data.
    pub data: HeaderData,
}

/// Container type for a beacon block header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HeaderData {
    /// root hash of the block
    pub root: B256,
    /// Whether the block is part of the canonical chain
    pub canonical: bool,
    /// The `SignedBeaconBlockHeader` object envelope from the CL spec.
    pub header: Header,
}

/// [BeaconBlockHeader] with a signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Header {
    /// The [`BeaconBlockHeader`] object from the CL spec.
    pub message: BeaconBlockHeader,
    /// The signature associated with the [`BeaconBlockHeader`].
    pub signature: Bytes,
}

/// The header of a beacon block.
///
/// See [`BeaconBlockHeader`](https://github.com/ethereum/consensus-specs/blob/v1.5.0/specs/phase0/beacon-chain.md#beaconblockheader) in the CL spec.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ssz", derive(ssz_derive::Encode, ssz_derive::Decode))]
pub struct BeaconBlockHeader {
    /// The slot to which this block corresponds.
    #[serde_as(as = "DisplayFromStr")]
    pub slot: u64,
    /// Index of validator in validator registry.
    #[serde_as(as = "DisplayFromStr")]
    pub proposer_index: u64,
    /// The signing Merkle root of the parent BeaconBlock.
    pub parent_root: B256,
    /// The tree hash Merkle root of the BeaconState for the BeaconBlock.
    pub state_root: B256,
    /// The tree hash Merkle root of the BeaconBlockBody for the BeaconBlock
    pub body_root: B256,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serde_headers_response() {
        let s = r#"{
            "execution_optimistic": false,
            "finalized": false,
            "data": [
                {
                    "root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                    "canonical": true,
                    "header": {
                        "message": {
                            "slot": "1",
                            "proposer_index": "1",
                            "parent_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                            "state_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                            "body_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2"
                        },
                        "signature": "0x1b66ac1fb663c9bc59509846d6ec05345bd908eda73e670af888da41af171505cc411d61252fb6cb3fa0017b679f8bb2305b26a285fa2737f175668d0dff91cc1b66ac1fb663c9bc59509846d6ec05345bd908eda73e670af888da41af171505"
                    }
                }
            ]
        }"#;
        let _header_response: HeadersResponse = serde_json::from_str(s).unwrap();
    }

    #[test]
    fn serde_header_response() {
        let s = r#"{
            "execution_optimistic": false,
            "finalized": false,
            "data": {
                "root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                "canonical": true,
                "header": {
                    "message": {
                        "slot": "1",
                        "proposer_index": "1",
                        "parent_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                        "state_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                        "body_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2"
                    },
                    "signature": "0x1b66ac1fb663c9bc59509846d6ec05345bd908eda73e670af888da41af171505cc411d61252fb6cb3fa0017b679f8bb2305b26a285fa2737f175668d0dff91cc1b66ac1fb663c9bc59509846d6ec05345bd908eda73e670af888da41af171505"
                }
            }
        }"#;
        let _header_response: HeaderResponse = serde_json::from_str(s).unwrap();
    }

    #[test]
    fn serde_header_responses_defaults() {
        let headers_json = r#"{
            "data": [
                {
                    "root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                    "canonical": true,
                    "header": {
                        "message": {
                            "slot": "1",
                            "proposer_index": "1",
                            "parent_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                            "state_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                            "body_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2"
                        },
                        "signature": "0x1b66ac1fb663c9bc59509846d6ec05345bd908eda73e670af888da41af171505cc411d61252fb6cb3fa0017b679f8bb2305b26a285fa2737f175668d0dff91cc1b66ac1fb663c9bc59509846d6ec05345bd908eda73e670af888da41af171505"
                    }
                }
            ]
        }"#;
        let headers: HeadersResponse = serde_json::from_str(headers_json).unwrap();
        assert!(!headers.execution_optimistic);
        assert!(!headers.finalized);
        assert_eq!(headers.data.len(), 1);

        let header_json = r#"{
            "data": {
                "root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                "canonical": true,
                "header": {
                    "message": {
                        "slot": "1",
                        "proposer_index": "1",
                        "parent_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                        "state_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2",
                        "body_root": "0xcf8e0d4e9587369b2301d0790347320302cc0943d5a1884560367e8208d920f2"
                    },
                    "signature": "0x1b66ac1fb663c9bc59509846d6ec05345bd908eda73e670af888da41af171505cc411d61252fb6cb3fa0017b679f8bb2305b26a285fa2737f175668d0dff91cc1b66ac1fb663c9bc59509846d6ec05345bd908eda73e670af888da41af171505"
                }
            }
        }"#;
        let header: HeaderResponse = serde_json::from_str(header_json).unwrap();
        assert!(!header.execution_optimistic);
        assert!(!header.finalized);
    }
}
