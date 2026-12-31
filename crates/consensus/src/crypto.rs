//! Cryptographic algorithms

use alloc::boxed::Box;
use alloy_primitives::U256;

#[cfg(any(feature = "secp256k1", feature = "k256"))]
use alloy_primitives::{Address, Signature};

#[cfg(feature = "crypto-backend")]
pub use backend::{install_default_provider, CryptoProvider, CryptoProviderAlreadySetError};

/// Error for signature S.
#[derive(Debug, thiserror::Error)]
#[error("signature S value is greater than `secp256k1n / 2`")]
pub struct InvalidSignatureS;

/// Opaque error type for sender recovery.
#[derive(Debug, Default, thiserror::Error)]
#[error("Failed to recover the signer")]
pub struct RecoveryError {
    #[source]
    source: Option<Box<dyn core::error::Error + Send + Sync + 'static>>,
}

impl RecoveryError {
    /// Create a new error with no associated source
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a new error with an associated source.
    ///
    /// The source may describe backend-independent validation failures, such as
    /// [`InvalidSignatureS`], or application errors. It must not propagate backend-specific
    /// cryptographic parsing or verification errors; discard those with [`Self::new`] instead.
    pub fn from_source<E: core::error::Error + Send + Sync + 'static>(err: E) -> Self {
        Self { source: Some(Box::new(err)) }
    }
}

impl From<alloy_primitives::SignatureError> for RecoveryError {
    fn from(_: alloy_primitives::SignatureError) -> Self {
        Self::new()
    }
}

/// The order of the secp256k1 curve, divided by two. Signatures that should be checked according
/// to EIP-2 should have an S value less than or equal to this.
///
/// `57896044618658097711785492504343953926418782139537452191302581570759080747168`
pub const SECP256K1N_HALF: U256 = U256::from_be_bytes([
    0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    0x5D, 0x57, 0x6E, 0x73, 0x57, 0xA4, 0x50, 0x1D, 0xDF, 0xE9, 0x2F, 0x46, 0x68, 0x1B, 0x20, 0xA0,
]);

/// Serialized uncompressed public key
pub type UncompressedPublicKey = [u8; 65];

/// The address of the secp256k1 point at infinity: `keccak256(0x00 * 64)[12..]`.
///
/// The all-zero private key (`d = 0`) has the point at infinity as its public key, whose
/// uncompressed encoding is `0x04 || 64 zero bytes`. A signature made with that key satisfies
/// `s * R == e * G`, so ECDSA recovery yields the identity element, which has no affine
/// coordinates. Recovery of such a signature does not fail; it returns this address.
#[cfg(any(feature = "secp256k1", feature = "k256"))]
pub const POINT_AT_INFINITY_ADDRESS: Address =
    alloy_primitives::address!("3f17f1962B36e491b30A40b2405849e597Ba5FB5");

/// Crypto backend module for pluggable cryptographic implementations.
#[cfg(feature = "crypto-backend")]
pub mod backend {
    use super::*;
    use alloc::sync::Arc;
    use alloy_primitives::Address;

    #[cfg(feature = "std")]
    use std::sync::OnceLock;

    #[cfg(not(feature = "std"))]
    use once_cell::race::OnceBox;

    /// Trait for cryptographic providers that can perform signature recovery.
    ///
    /// This trait allows pluggable cryptographic backends for Ethereum signature recovery.
    /// By default, alloy uses compile-time selected implementations (secp256k1 or k256),
    /// but applications can install a custom provider to override this behavior.
    ///
    /// # Why is this needed?
    ///
    /// The primary reason is performance - when targeting special execution environments
    /// that require custom cryptographic logic. For example, zkVMs (zero-knowledge virtual
    /// machines) may have special accelerators that would allow them to perform signature
    /// recovery faster.
    ///
    /// # Usage
    ///
    /// 1. Enable the `crypto-backend` feature in your `Cargo.toml`
    /// 2. Implement the `CryptoProvider` trait for your custom backend
    /// 3. Install it globally using [`install_default_provider`]
    /// 4. All subsequent signature recovery operations will use your provider
    ///
    /// Note: This trait currently only provides signature recovery functionality,
    /// not signature creation. For signature creation, use the compile-time selected
    /// implementations in the [`secp256k1`] module.
    ///
    /// ```rust,ignore
    /// use alloy_consensus::crypto::backend::{CryptoProvider, install_default_provider};
    /// use alloy_primitives::Address;
    /// use alloc::sync::Arc;
    ///
    /// struct MyCustomProvider;
    ///
    /// impl CryptoProvider for MyCustomProvider {
    ///     fn recover_signer_unchecked(
    ///         &self,
    ///         sig: &[u8; 65],
    ///         msg: &[u8; 32],
    ///     ) -> Result<Address, RecoveryError> {
    ///         // Your custom implementation here
    ///         todo!()
    ///     }
    /// }
    ///
    /// // Install your provider globally
    /// install_default_provider(Arc::new(MyCustomProvider)).unwrap();
    /// ```
    pub trait CryptoProvider: Send + Sync + 'static {
        /// Recover signer from signature and message hash, without ensuring low S values.
        fn recover_signer_unchecked(
            &self,
            sig: &[u8; 65],
            msg: &[u8; 32],
        ) -> Result<Address, RecoveryError>;

        /// Verify a signature against a public key and message hash, without ensuring low S values.
        fn verify_and_compute_signer_unchecked(
            &self,
            pubkey: &[u8; 65],
            sig: &[u8; 64],
            msg: &[u8; 32],
        ) -> Result<Address, RecoveryError>;
    }

    /// Global default crypto provider.
    #[cfg(feature = "std")]
    static DEFAULT_PROVIDER: OnceLock<Arc<dyn CryptoProvider>> = OnceLock::new();

    #[cfg(not(feature = "std"))]
    static DEFAULT_PROVIDER: OnceBox<Arc<dyn CryptoProvider>> = OnceBox::new();

    /// Error returned when attempting to install a provider when one is already installed.
    /// Contains the provider that was attempted to be installed.
    pub struct CryptoProviderAlreadySetError {
        /// The provider that was attempted to be installed.
        pub provider: Arc<dyn CryptoProvider>,
    }

    impl core::fmt::Debug for CryptoProviderAlreadySetError {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.debug_struct("CryptoProviderAlreadySetError")
                .field("provider", &"<crypto provider>")
                .finish()
        }
    }

    impl core::fmt::Display for CryptoProviderAlreadySetError {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "crypto provider already installed")
        }
    }

    impl core::error::Error for CryptoProviderAlreadySetError {}

    /// Install the default crypto provider.
    ///
    /// This sets the global default provider used by the high-level crypto functions.
    /// Returns an error containing the provider that was attempted to be installed if one is
    /// already set.
    pub fn install_default_provider(
        provider: Arc<dyn CryptoProvider>,
    ) -> Result<(), CryptoProviderAlreadySetError> {
        #[cfg(feature = "std")]
        {
            DEFAULT_PROVIDER.set(provider).map_err(|provider| {
                // Return the provider we tried to install in the error
                CryptoProviderAlreadySetError { provider }
            })
        }
        #[cfg(not(feature = "std"))]
        {
            DEFAULT_PROVIDER.set(Box::new(provider)).map_err(|provider| {
                // Return the provider we tried to install in the error
                CryptoProviderAlreadySetError { provider: *provider }
            })
        }
    }

    /// Get the currently installed default provider, panicking if none is installed.
    pub fn get_default_provider() -> &'static dyn CryptoProvider {
        try_get_provider().unwrap_or_else(|| {
            panic!("No crypto backend installed. Call install_default_provider() first.")
        })
    }

    /// Try to get the currently installed default provider, returning None if none is installed.
    pub(super) fn try_get_provider() -> Option<&'static dyn CryptoProvider> {
        DEFAULT_PROVIDER.get().map(|arc| arc.as_ref())
    }
}

/// Secp256k1 cryptographic functions.
#[cfg(any(feature = "secp256k1", feature = "k256"))]
pub mod secp256k1 {
    pub use imp::{public_key_to_address, sign_message};

    use super::*;
    use alloy_primitives::{Address, B256};

    #[cfg(not(feature = "secp256k1"))]
    use super::impl_k256 as imp;
    #[cfg(feature = "secp256k1")]
    use super::impl_secp256k1 as imp;

    /// Recover signer from message hash, _without ensuring that the signature has a low `s`
    /// value_.
    ///
    /// Using this for signature validation will succeed, even if the signature is malleable or not
    /// compliant with EIP-2. This is provided for compatibility with old signatures which have
    /// large `s` values.
    ///
    /// A signature made with the all-zero private key recovers the point at infinity instead of a
    /// public key; its address ([`crate::crypto::POINT_AT_INFINITY_ADDRESS`]) is returned.
    pub fn recover_signer_unchecked(
        signature: &Signature,
        hash: B256,
    ) -> Result<Address, RecoveryError> {
        let mut sig: [u8; 65] = [0; 65];

        sig[0..32].copy_from_slice(&signature.r().to_be_bytes::<32>());
        sig[32..64].copy_from_slice(&signature.s().to_be_bytes::<32>());
        sig[64] = signature.v() as u8;

        // Try dynamic backend first when crypto-backend feature is enabled
        #[cfg(feature = "crypto-backend")]
        if let Some(provider) = super::backend::try_get_provider() {
            return provider.recover_signer_unchecked(&sig, &hash.0);
        }

        // Fallback to compile-time selected implementation
        // NOTE: we are removing error from underlying crypto library as it will restrain primitive
        // errors and we care only if recovery is passing or not.
        imp::recover_signer_unchecked(&sig, &hash.0).map_err(|_| RecoveryError::new())
    }

    /// Recover signer address from message hash. This ensures that the signature S value is
    /// lower than `secp256k1n / 2`, as specified in
    /// [EIP-2](https://eips.ethereum.org/EIPS/eip-2).
    ///
    /// If the S value is too large, then this will return a `RecoveryError`
    pub fn recover_signer(signature: &Signature, hash: B256) -> Result<Address, RecoveryError> {
        if signature.s() > SECP256K1N_HALF {
            return Err(RecoveryError::from_source(InvalidSignatureS));
        }
        recover_signer_unchecked(signature, hash)
    }

    /// Verify a signature against a public key and message hash, _without ensuring that the
    /// signature has a low `s` value_.
    pub fn verify_and_compute_signer_unchecked(
        pubkey: &UncompressedPublicKey,
        signature: &Signature,
        hash: B256,
    ) -> Result<Address, RecoveryError> {
        let mut sig: [u8; 64] = [0; 64];

        sig[0..32].copy_from_slice(&signature.r().to_be_bytes::<32>());
        sig[32..64].copy_from_slice(&signature.s().to_be_bytes::<32>());

        // Try dynamic backend first when crypto-backend feature is enabled
        #[cfg(feature = "crypto-backend")]
        if let Some(provider) = super::backend::try_get_provider() {
            return provider.verify_and_compute_signer_unchecked(pubkey, &sig, &hash.0);
        }

        // Fallback to compile-time selected implementation
        imp::verify_and_compute_signer_unchecked(pubkey, &sig, &hash.0)
            .map_err(|_| RecoveryError::new())
    }

    /// Verify a signature against a public key and message hash. This ensures that the signature S
    /// value is lower than `secp256k1n / 2`, as specified in
    /// [EIP-2](https://eips.ethereum.org/EIPS/eip-2).
    ///
    /// If the S value is too large, then this will return a `RecoveryError`
    pub fn verify_and_compute_signer(
        pubkey: &UncompressedPublicKey,
        signature: &Signature,
        hash: B256,
    ) -> Result<Address, RecoveryError> {
        if signature.s() > SECP256K1N_HALF {
            return Err(RecoveryError::from_source(InvalidSignatureS));
        }
        verify_and_compute_signer_unchecked(pubkey, signature, hash)
    }
}

#[cfg(feature = "secp256k1")]
mod impl_secp256k1 {
    pub(crate) use ::secp256k1::Error;
    use ::secp256k1::{
        ecdsa::{RecoverableSignature, RecoveryId, Signature as SecpSignature},
        Message, PublicKey, Scalar, SecretKey, SECP256K1,
    };
    use alloy_primitives::{keccak256, Address, Signature, B256, U256};

    /// The order of the secp256k1 group, n.
    const N: U256 = U256::from_be_bytes([
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFE, 0xBA, 0xAE, 0xDC, 0xE6, 0xAF, 0x48, 0xA0, 0x3B, 0xBF, 0xD2, 0x5E, 0x8C, 0xD0, 0x36,
        0x41, 0x41,
    ]);

    /// Recovers the address of the sender using secp256k1 pubkey recovery.
    ///
    /// Converts the public key into an ethereum address by hashing the public key with keccak256.
    ///
    /// This does not ensure that the `s` value in the signature is low, and _just_ wraps the
    /// underlying secp256k1 library, except that a signature made with the all-zero private key
    /// recovers the point at infinity (which libsecp256k1 reports as an error) and returns
    /// [`super::POINT_AT_INFINITY_ADDRESS`].
    pub(crate) fn recover_signer_unchecked(
        sig: &[u8; 65],
        msg: &[u8; 32],
    ) -> Result<Address, Error> {
        let rsig =
            RecoverableSignature::from_compact(&sig[0..64], RecoveryId::try_from(sig[64] as i32)?)?;

        match SECP256K1.recover_ecdsa(&Message::from_digest(*msg), &rsig) {
            Ok(public) => Ok(public_key_to_address(public)),
            Err(_) if is_infinity_signature(sig, msg) => Ok(super::POINT_AT_INFINITY_ADDRESS),
            Err(err) => Err(err),
        }
    }

    /// Returns `true` when `sig` is a signature made with the all-zero private key, i.e. it
    /// verifies against the point at infinity: `s * R == e * G` (mod n).
    ///
    /// Recovery of such a signature has no public key to return: the recovered point is the
    /// identity element, which has no affine coordinates.
    fn is_infinity_signature(sig: &[u8; 65], msg: &[u8; 32]) -> bool {
        if sig[64] > 1 {
            return false;
        }
        let mut r_compressed = [0u8; 33];
        r_compressed[0] = 0x02 + sig[64];
        r_compressed[1..].copy_from_slice(&sig[..32]);
        let Ok(r) = PublicKey::from_slice(&r_compressed) else { return false };
        let Ok(s) = Scalar::from_be_bytes(sig[32..64].try_into().unwrap()) else { return false };

        // e = msg mod n; e == 0 is not a valid signing case.
        let e = U256::from_be_bytes(*msg) % N;
        let Ok(e) = SecretKey::from_slice(&e.to_be_bytes::<32>()) else { return false };
        let Ok(s_r) = r.mul_tweak(SECP256K1, &s) else { return false };
        s_r == PublicKey::from_secret_key(SECP256K1, &e)
    }

    /// Verifies a signature against a public key and returns the address.
    pub(crate) fn verify_and_compute_signer_unchecked(
        pubkey: &[u8; 65],
        sig: &[u8; 64],
        msg: &[u8; 32],
    ) -> Result<Address, Error> {
        let public_key = PublicKey::from_slice(pubkey)?;
        let signature = SecpSignature::from_compact(&sig[0..64])?;
        let message = Message::from_digest(*msg);

        SECP256K1.verify_ecdsa(&message, &signature, &public_key)?;

        Ok(public_key_to_address(public_key))
    }

    /// Signs message with the given secret key.
    /// Returns the corresponding signature.
    pub fn sign_message(secret: B256, message: B256) -> Result<Signature, Error> {
        let sec = SecretKey::from_slice(secret.as_ref())?;
        let s = SECP256K1.sign_ecdsa_recoverable(&Message::from_digest(message.0), &sec);
        let (rec_id, data) = s.serialize_compact();

        let signature = Signature::new(
            U256::try_from_be_slice(&data[..32]).expect("The slice has at most 32 bytes"),
            U256::try_from_be_slice(&data[32..64]).expect("The slice has at most 32 bytes"),
            i32::from(rec_id) != 0,
        );
        Ok(signature)
    }

    /// Converts a public key into an ethereum address by hashing the encoded public key with
    /// keccak256.
    pub fn public_key_to_address(public: PublicKey) -> Address {
        // strip out the first byte because that should be the SECP256K1_TAG_PUBKEY_UNCOMPRESSED
        // tag returned by libsecp's uncompressed pubkey serialization
        let hash = keccak256(&public.serialize_uncompressed()[1..]);
        Address::from_slice(&hash[12..])
    }
}

#[cfg(feature = "k256")]
#[cfg_attr(feature = "secp256k1", allow(unused, unreachable_pub))]
mod impl_k256 {
    pub(crate) use k256::ecdsa::Error;

    use super::*;
    use alloy_primitives::{keccak256, Address, B256};
    use k256::ecdsa::{signature::hazmat::PrehashVerifier, RecoveryId, SigningKey, VerifyingKey};

    /// Recovers the address of the sender using secp256k1 pubkey recovery.
    ///
    /// Converts the public key into an ethereum address by hashing the public key with keccak256.
    ///
    /// This does not ensure that the `s` value in the signature is low, and _just_ wraps the
    /// underlying secp256k1 library, except that a signature made with the all-zero private key
    /// recovers the point at infinity (which k256 reports as an error) and returns
    /// [`super::POINT_AT_INFINITY_ADDRESS`].
    pub(crate) fn recover_signer_unchecked(
        sig: &[u8; 65],
        msg: &[u8; 32],
    ) -> Result<Address, Error> {
        let mut signature = k256::ecdsa::Signature::from_slice(&sig[0..64])?;
        let mut recid = sig[64];

        // normalize signature and flip recovery id if needed.
        if let Some(sig_normalized) = signature.normalize_s() {
            signature = sig_normalized;
            recid ^= 1;
        }
        let recid = RecoveryId::from_byte(recid).expect("recovery ID is valid");

        // recover key
        match VerifyingKey::recover_from_prehash(&msg[..], &signature, recid) {
            Ok(recovered_key) => Ok(public_key_to_address(recovered_key)),
            // The condition is invariant under the s normalization above, so it is checked on the
            // raw signature bytes.
            Err(_) if is_infinity_signature(sig, msg) => Ok(super::POINT_AT_INFINITY_ADDRESS),
            Err(err) => Err(err),
        }
    }

    /// Returns `true` when `sig` is a signature made with the all-zero private key, i.e. it
    /// verifies against the point at infinity: `s * R == e * G` (mod n).
    fn is_infinity_signature(sig: &[u8; 65], msg: &[u8; 32]) -> bool {
        use k256::elliptic_curve::{ops::Reduce, PrimeField};

        if sig[64] > 1 {
            return false;
        }
        let mut r_compressed = [0u8; 33];
        r_compressed[0] = 0x02 + sig[64];
        r_compressed[1..].copy_from_slice(&sig[..32]);
        let Ok(r) = k256::PublicKey::from_sec1_bytes(&r_compressed) else { return false };

        let mut s_bytes = k256::FieldBytes::default();
        s_bytes.copy_from_slice(&sig[32..64]);
        let s = Option::<k256::Scalar>::from(k256::Scalar::from_repr(s_bytes));
        let Some(s) = s.filter(|s| !bool::from(s.is_zero())) else { return false };

        // e = msg mod n; e == 0 is not a valid signing case.
        let e: k256::Scalar =
            <k256::Scalar as Reduce<k256::U256>>::reduce_bytes(k256::FieldBytes::from_slice(msg));
        if bool::from(e.is_zero()) {
            return false;
        }
        let s_r = *r.as_affine() * s;
        let e_g = k256::ProjectivePoint::GENERATOR * e;
        s_r == e_g
    }

    /// Verifies a signature against a public key and returns the address.
    pub(crate) fn verify_and_compute_signer_unchecked(
        pubkey: &[u8; 65],
        sig: &[u8; 64],
        msg: &[u8; 32],
    ) -> Result<Address, Error> {
        let vk = VerifyingKey::from_sec1_bytes(pubkey)?;

        let mut signature = k256::ecdsa::Signature::from_slice(&sig[0..64])?;

        // normalize signature if needed
        if let Some(sig_normalized) = signature.normalize_s() {
            signature = sig_normalized;
        }

        vk.verify_prehash(&msg[..], &signature)?;

        Ok(public_key_to_address(vk))
    }

    /// Signs message with the given secret key.
    /// Returns the corresponding signature.
    pub fn sign_message(secret: B256, message: B256) -> Result<Signature, Error> {
        let sec = SigningKey::from_slice(secret.as_ref())?;
        sec.sign_prehash_recoverable(&message.0).map(Into::into)
    }

    /// Converts a public key into an ethereum address by hashing the encoded public key with
    /// keccak256.
    pub fn public_key_to_address(public: VerifyingKey) -> Address {
        let hash = keccak256(&public.to_encoded_point(/* compress = */ false).as_bytes()[1..]);
        Address::from_slice(&hash[12..])
    }
}

#[cfg(test)]
mod tests {

    #[cfg(any(feature = "secp256k1", feature = "k256"))]
    mod point_at_infinity {
        use crate::crypto::{
            secp256k1::{recover_signer, recover_signer_unchecked},
            RecoveryError, POINT_AT_INFINITY_ADDRESS, SECP256K1N_HALF,
        };
        use alloy_primitives::{keccak256, Address, Signature, B256, U256};

        /// x-coordinate of the secp256k1 generator G.
        const GX: [u8; 32] = [
            0x79, 0xBE, 0x66, 0x7E, 0xF9, 0xDC, 0xBB, 0xAC, 0x55, 0xA0, 0x62, 0x95, 0xCE, 0x87,
            0x0B, 0x07, 0x02, 0x9B, 0xFC, 0xDB, 0x2D, 0xCE, 0x28, 0xD9, 0x59, 0xF2, 0x81, 0x5B,
            0x16, 0xF8, 0x17, 0x98,
        ];

        /// Order of the secp256k1 group, n.
        const N: [u8; 32] = [
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
            0xFF, 0xFE, 0xBA, 0xAE, 0xDC, 0xE6, 0xAF, 0x48, 0xA0, 0x3B, 0xBF, 0xD2, 0x5E, 0x8C,
            0xD0, 0x36, 0x41, 0x41,
        ];

        /// `r = x(G)`, `s = e mod n`, `v = 0`: the signature made with the all-zero private key.
        ///
        /// The message is picked so that `s <= secp256k1n / 2`, a valid EIP-2 signature.
        fn infinity_signature(msg: &[u8]) -> (Signature, [u8; 65], B256) {
            let hash = keccak256(msg);
            let e = U256::from_be_bytes(hash.0) % U256::from_be_bytes(N);
            assert!(e <= SECP256K1N_HALF, "test message must give a low-s signature");
            let r = U256::from_be_bytes(GX);
            let mut raw = [0u8; 65];
            raw[..32].copy_from_slice(&GX);
            raw[32..64].copy_from_slice(&e.to_be_bytes::<32>());
            (Signature::new(r, e, false), raw, hash)
        }

        fn recover_raw(raw: &[u8; 65], hash: &B256) -> Result<Address, RecoveryError> {
            #[cfg(feature = "secp256k1")]
            return super::super::impl_secp256k1::recover_signer_unchecked(raw, &hash.0)
                .map_err(|_| RecoveryError::new());
            #[cfg(all(feature = "k256", not(feature = "secp256k1")))]
            return super::super::impl_k256::recover_signer_unchecked(raw, &hash.0)
                .map_err(|_| RecoveryError::new());
        }

        #[test]
        fn address_is_keccak_of_64_zero_bytes() {
            let address = Address::from_slice(&keccak256([0u8; 64])[12..]);
            assert_eq!(address, POINT_AT_INFINITY_ADDRESS);
            assert_eq!(format!("{address:#x}"), "0x3f17f1962b36e491b30a40b2405849e597ba5fb5");
        }

        #[test]
        fn recovers_signature_of_all_zero_key() {
            let (signature, raw, hash) = infinity_signature(b"infinito");
            assert_eq!(recover_signer(&signature, hash).ok(), Some(POINT_AT_INFINITY_ADDRESS));
            assert_eq!(
                recover_signer_unchecked(&signature, hash).ok(),
                Some(POINT_AT_INFINITY_ADDRESS)
            );
            assert_eq!(recover_raw(&raw, &hash).ok(), Some(POINT_AT_INFINITY_ADDRESS));
        }

        #[test]
        fn does_not_map_other_signatures_to_infinity() {
            let (signature, raw, hash) = infinity_signature(b"infinito");

            // Odd y parity: s * R == -e * G, not the point at infinity.
            let mut wrong_v = raw;
            wrong_v[64] = 1;
            assert_ne!(recover_raw(&wrong_v, &hash).ok(), Some(POINT_AT_INFINITY_ADDRESS));
            assert_ne!(
                recover_signer_unchecked(&Signature::new(signature.r(), signature.s(), true), hash)
                    .ok(),
                Some(POINT_AT_INFINITY_ADDRESS)
            );

            // Modified s or message: the equation s * R == e * G no longer holds.
            let mut wrong_s = raw;
            wrong_s[63] ^= 1;
            assert_ne!(recover_raw(&wrong_s, &hash).ok(), Some(POINT_AT_INFINITY_ADDRESS));
            assert_ne!(
                recover_raw(&raw, &keccak256(b"otro")).ok(),
                Some(POINT_AT_INFINITY_ADDRESS)
            );

            // r = 0 is not a valid scalar and must still fail.
            let mut zero_r = raw;
            zero_r[..32].fill(0);
            assert_ne!(recover_raw(&zero_r, &hash).ok(), Some(POINT_AT_INFINITY_ADDRESS));
        }
    }

    #[cfg(feature = "secp256k1")]
    #[test]
    fn sanity_ecrecover_call_secp256k1() {
        use super::impl_secp256k1::*;
        use alloy_primitives::B256;

        let (secret, public) = secp256k1::generate_keypair(&mut rand::thread_rng());
        let signer = public_key_to_address(public);

        let message = b"hello world";
        let hash = alloy_primitives::keccak256(message);
        let signature =
            sign_message(B256::from_slice(&secret.secret_bytes()[..]), hash).expect("sign message");

        let mut sig: [u8; 65] = [0; 65];
        sig[0..32].copy_from_slice(&signature.r().to_be_bytes::<32>());
        sig[32..64].copy_from_slice(&signature.s().to_be_bytes::<32>());
        sig[64] = signature.v() as u8;

        assert_eq!(recover_signer_unchecked(&sig, &hash), Ok(signer));
    }

    #[cfg(feature = "k256")]
    #[test]
    fn sanity_ecrecover_call_k256() {
        use super::impl_k256::*;
        use alloy_primitives::B256;

        let secret = k256::ecdsa::SigningKey::random(&mut rand::thread_rng());
        let public = *secret.verifying_key();
        let signer = public_key_to_address(public);

        let message = b"hello world";
        let hash = alloy_primitives::keccak256(message);
        let signature =
            sign_message(B256::from_slice(&secret.to_bytes()[..]), hash).expect("sign message");

        let mut sig: [u8; 65] = [0; 65];
        sig[0..32].copy_from_slice(&signature.r().to_be_bytes::<32>());
        sig[32..64].copy_from_slice(&signature.s().to_be_bytes::<32>());
        sig[64] = signature.v() as u8;

        assert_eq!(recover_signer_unchecked(&sig, &hash).ok(), Some(signer));
    }

    #[test]
    #[cfg(all(feature = "secp256k1", feature = "k256"))]
    fn sanity_secp256k1_k256_compat() {
        use super::{impl_k256, impl_secp256k1};
        use alloy_primitives::B256;

        let (secp256k1_secret, secp256k1_public) =
            secp256k1::generate_keypair(&mut rand::thread_rng());
        let k256_secret = k256::ecdsa::SigningKey::from_slice(&secp256k1_secret.secret_bytes())
            .expect("k256 secret");
        let k256_public = *k256_secret.verifying_key();

        let secp256k1_signer = impl_secp256k1::public_key_to_address(secp256k1_public);
        let k256_signer = impl_k256::public_key_to_address(k256_public);
        assert_eq!(secp256k1_signer, k256_signer);

        let message = b"hello world";
        let hash = alloy_primitives::keccak256(message);

        let secp256k1_signature = impl_secp256k1::sign_message(
            B256::from_slice(&secp256k1_secret.secret_bytes()[..]),
            hash,
        )
        .expect("secp256k1 sign");
        let k256_signature =
            impl_k256::sign_message(B256::from_slice(&k256_secret.to_bytes()[..]), hash)
                .expect("k256 sign");
        assert_eq!(secp256k1_signature, k256_signature);

        let mut sig: [u8; 65] = [0; 65];

        sig[0..32].copy_from_slice(&secp256k1_signature.r().to_be_bytes::<32>());
        sig[32..64].copy_from_slice(&secp256k1_signature.s().to_be_bytes::<32>());
        sig[64] = secp256k1_signature.v() as u8;
        let secp256k1_recovered =
            impl_secp256k1::recover_signer_unchecked(&sig, &hash).expect("secp256k1 recover");
        assert_eq!(secp256k1_recovered, secp256k1_signer);

        sig[0..32].copy_from_slice(&k256_signature.r().to_be_bytes::<32>());
        sig[32..64].copy_from_slice(&k256_signature.s().to_be_bytes::<32>());
        sig[64] = k256_signature.v() as u8;
        let k256_recovered =
            impl_k256::recover_signer_unchecked(&sig, &hash).expect("k256 recover");
        assert_eq!(k256_recovered, k256_signer);

        assert_eq!(secp256k1_recovered, k256_recovered);
    }

    #[cfg(feature = "crypto-backend")]
    mod backend_tests {
        use crate::crypto::{backend::CryptoProvider, RecoveryError};
        use alloc::sync::Arc;
        use alloy_primitives::{Address, Signature, B256};

        /// Synthetic (r=123, s=456) vector used by `test_crypto_backend_basic_functionality`.
        ///
        /// Deviation: the original mock returned `return_address` for every call. That dummy
        /// (`0x1111…`) is process-global via `OnceLock` and broke other signer-recovery tests
        /// under `cargo test --all-features`. Dummy addresses are now used only for this
        /// vector; every other signature falls through to secp256k1/k256.
        fn is_backend_test_signature(sig: &[u8]) -> bool {
            let mut expected = [0u8; 64];
            expected[31] = 123;
            expected[62] = 0x01;
            expected[63] = 0xc8; // 456
            sig.len() >= 64 && sig[..64] == expected
        }

        fn builtin_recover(sig: &[u8; 65], msg: &[u8; 32]) -> Result<Address, RecoveryError> {
            #[cfg(feature = "secp256k1")]
            let result = super::super::impl_secp256k1::recover_signer_unchecked(sig, msg);
            #[cfg(all(feature = "k256", not(feature = "secp256k1")))]
            let result = super::super::impl_k256::recover_signer_unchecked(sig, msg);
            #[cfg(not(any(feature = "secp256k1", feature = "k256")))]
            let result = {
                let _ = (sig, msg);
                Err::<Address, RecoveryError>(RecoveryError::new())
            };
            result.map_err(|_| RecoveryError::new())
        }

        fn builtin_verify(
            pubkey: &[u8; 65],
            sig: &[u8; 64],
            msg: &[u8; 32],
        ) -> Result<Address, RecoveryError> {
            #[cfg(feature = "secp256k1")]
            let result =
                super::super::impl_secp256k1::verify_and_compute_signer_unchecked(pubkey, sig, msg);
            #[cfg(all(feature = "k256", not(feature = "secp256k1")))]
            let result =
                super::super::impl_k256::verify_and_compute_signer_unchecked(pubkey, sig, msg);
            #[cfg(not(any(feature = "secp256k1", feature = "k256")))]
            let result = {
                let _ = (pubkey, sig, msg);
                Err::<Address, RecoveryError>(RecoveryError::new())
            };
            result.map_err(|_| RecoveryError::new())
        }

        /// Mock crypto provider for testing
        struct MockCryptoProvider {
            should_fail: bool,
            return_address: Address,
        }

        impl CryptoProvider for MockCryptoProvider {
            fn recover_signer_unchecked(
                &self,
                _sig: &[u8; 65],
                _msg: &[u8; 32],
            ) -> Result<Address, RecoveryError> {
                if self.should_fail {
                    Err(RecoveryError::new())
                } else if is_backend_test_signature(_sig) {
                    Ok(self.return_address)
                } else {
                    builtin_recover(_sig, _msg)
                }
            }

            fn verify_and_compute_signer_unchecked(
                &self,
                _pubkey: &[u8; 65],
                _sig: &[u8; 64],
                _msg: &[u8; 32],
            ) -> Result<Address, RecoveryError> {
                if self.should_fail {
                    Err(RecoveryError::new())
                } else if is_backend_test_signature(_sig) {
                    Ok(self.return_address)
                } else {
                    builtin_verify(_pubkey, _sig, _msg)
                }
            }
        }

        #[test]
        fn test_crypto_backend_basic_functionality() {
            // Test that when a provider is installed, it's actually used
            let custom_address = Address::from([0x99; 20]); // Unique test address
            let provider =
                Arc::new(MockCryptoProvider { should_fail: false, return_address: custom_address });

            // Try to install the provider (may fail if already set from other tests)
            let install_result = crate::crypto::backend::install_default_provider(provider);

            // Create test signature and hash
            let signature = Signature::new(
                alloy_primitives::U256::from(123u64),
                alloy_primitives::U256::from(456u64),
                false,
            );
            let hash = B256::from([0xAB; 32]);

            // Call the high-level function
            let result = crate::crypto::secp256k1::recover_signer_unchecked(&signature, hash);

            // If our provider was successfully installed, we should get our custom address
            if install_result.is_ok() {
                assert!(result.is_ok());
                assert_eq!(result.unwrap(), custom_address);
            }
            // If provider was already set, we still should get a valid result
            else {
                assert!(result.is_ok()); // Should work with any provider
            }
        }

        #[test]
        fn test_provider_already_set_error() {
            // First installation might work or fail if already set from another test
            // Since tests are ran in parallel.
            let provider1 = Arc::new(MockCryptoProvider {
                should_fail: false,
                return_address: Address::from([0x11; 20]),
            });
            let _result1 = crate::crypto::backend::install_default_provider(provider1);

            // Second installation should always fail since OnceLock can only be set once
            let provider2 = Arc::new(MockCryptoProvider {
                should_fail: true,
                return_address: Address::from([0x22; 20]),
            });
            let result2 = crate::crypto::backend::install_default_provider(provider2);

            // The second attempt should fail with CryptoProviderAlreadySetError
            assert!(result2.is_err());

            // The error should contain the provider we tried to install (provider2)
            if let Err(err) = result2 {
                // We can't easily compare Arc pointers due to type erasure,
                // but we can verify the error contains a valid provider
                // (just by accessing it without panicking)
                let _provider_ref = err.provider.as_ref();
            }
        }
    }
}

#[cfg(test)]
mod recovery_error_tests {
    use super::*;
    use core::error::Error;

    #[test]
    fn signature_errors_do_not_expose_sources() {
        let err = RecoveryError::from(alloy_primitives::SignatureError::InvalidParity(2));
        assert!(err.source().is_none());
    }

    #[test]
    #[cfg(feature = "k256")]
    fn backend_signature_errors_do_not_expose_sources() {
        let err =
            RecoveryError::from(alloy_primitives::SignatureError::K256(k256::ecdsa::Error::new()));
        assert!(err.source().is_none());
    }

    #[test]
    #[cfg(any(feature = "secp256k1", feature = "k256"))]
    fn high_s_errors_preserve_validation_source() {
        let signature = Signature::new(U256::from(1), SECP256K1N_HALF + U256::from(1), false);
        let err = secp256k1::recover_signer(&signature, alloy_primitives::B256::ZERO).unwrap_err();
        assert!(err.source().unwrap().is::<InvalidSignatureS>());
        let err = secp256k1::verify_and_compute_signer(
            &[0; 65],
            &signature,
            alloy_primitives::B256::ZERO,
        )
        .unwrap_err();
        assert!(err.source().unwrap().is::<InvalidSignatureS>());
    }
}
