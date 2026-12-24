//! Helpers for interacting with the Ethereum Trezor App.
//!
//! [Official Docs](https://docs.trezor.io/trezor-firmware/index.html)

use alloy_primitives::hex;
use std::fmt;
use thiserror::Error;

/// A Trezor derivation-path preset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DerivationType {
    /// Standard path `m/44'/60'/0'/0/<index>`.
    TrezorLive(usize),
    /// Testnet path `m/44'/1'/0'/0/<index>`.
    ///
    /// Formerly used by Trezor Suite for testnets (e.g. Sepolia, Goerli, Holesky).
    TrezorLegacyTestnet(usize),
    /// Any other path.
    ///
    /// **Warning**: Trezor by default forbids custom derivation paths;
    /// run `trezorctl set safety-checks prompt` to enable them.
    Other(String),
}

impl fmt::Display for DerivationType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        match self {
            Self::TrezorLive(index) => write!(f, "m/44'/60'/0'/0/{index}"),
            Self::TrezorLegacyTestnet(index) => write!(f, "m/44'/1'/0'/0/{index}"),
            Self::Other(inner) => f.write_str(inner),
        }
    }
}

#[derive(Debug, Error)]
/// Error when using the Trezor transport
#[non_exhaustive]
pub enum TrezorError {
    /// Underlying Trezor transport error.
    #[error(transparent)]
    Client(#[from] trezor_client::error::Error),
    /// Thrown when converting from a hex string.
    #[error(transparent)]
    Hex(#[from] hex::FromHexError),
    /// Thrown when converting a semver requirement.
    #[error(transparent)]
    Semver(#[from] semver::Error),
    /// Signature Error
    #[error(transparent)]
    SignatureError(#[from] alloy_primitives::SignatureError),
    /// Device firmware is older than the minimum accepted during signer construction.
    #[error("Trezor Ethereum app requires at least version {0:?}")]
    UnsupportedFirmwareVersion(String),
    /// Need to provide a chain ID for EIP-155 signing.
    #[error("missing Trezor signer chain ID")]
    MissingChainId,
    /// Unsupported transaction type for Trezor signing.
    #[error(
        "Trezor transaction signing only supports legacy and EIP-1559 transactions; got transaction type 0x{0:02x}"
    )]
    UnsupportedTransactionType(u8),
    /// The connected device derives a different address than the signer was created with.
    #[error("connected Trezor derives {actual} instead of the signer address {expected}")]
    AddressMismatch {
        /// The signer address.
        expected: alloy_primitives::Address,
        /// The address the connected device derives for the signer's path.
        actual: alloy_primitives::Address,
    },
    /// Could not retrieve device features.
    #[error("could not retrieve device features")]
    Features,
    /// EIP-712 type resolution or message coercion failed.
    #[cfg(feature = "eip712")]
    #[error(transparent)]
    DynAbi(#[from] alloy_dyn_abi::Error),
    /// EIP-712 typed data that cannot be encoded for the Trezor typed-data flow.
    #[cfg(feature = "eip712")]
    #[error("unsupported EIP-712 typed data: {0}")]
    UnsupportedTypedData(String),
}

impl From<TrezorError> for alloy_signer::Error {
    fn from(error: TrezorError) -> Self {
        Self::other(error)
    }
}
