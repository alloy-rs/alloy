use crate::Result;
use alloy_primitives::{eip191_hash_message, Address, ChainId, Signature, B256};
use async_trait::async_trait;
use auto_impl::auto_impl;
pub use either::Either;

#[cfg(feature = "eip712")]
use alloy_dyn_abi::eip712::TypedData;
#[cfg(feature = "eip712")]
use alloy_sol_types::{Eip712Domain, SolStruct};

#[cfg(feature = "eip7702")]
use alloy_eip7702::Authorization;

/// Asynchronous Ethereum signer.
///
/// All provided implementations rely on [`sign_hash`](Signer::sign_hash). A signer may not always
/// be able to implement this method, in which case it should return
/// [`UnsupportedOperation`](crate::Error::UnsupportedOperation), and implement all the signing
/// methods directly.
///
/// Synchronous signers should implement both this trait and [`SignerSync`].
///
/// [EIP-155]: https://eips.ethereum.org/EIPS/eip-155
#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
#[auto_impl(&mut, Box)]
pub trait Signer<Sig = Signature> {
    /// Signs the given 32-byte prehash exactly as supplied.
    ///
    /// This method does not hash, prefix, or domain-separate the input. Use
    /// [`sign_message`](Self::sign_message) for EIP-191 messages or `sign_typed_data` for EIP-712
    /// typed data when the `eip712` feature is enabled.
    async fn sign_hash(&self, hash: &B256) -> Result<Sig>;

    /// Signs the hash of the provided message after prefixing it, as specified in [EIP-191].
    /// The signer's configured chain ID is not included.
    ///
    /// [EIP-191]: https://eips.ethereum.org/EIPS/eip-191
    #[inline]
    async fn sign_message(&self, message: &[u8]) -> Result<Sig> {
        self.sign_hash(&eip191_hash_message(message)).await
    }

    /// Encodes and signs the typed data according to [EIP-712].
    ///
    /// Any chain ID is taken from `domain`; the signer's configured chain ID is not applied or
    /// checked.
    ///
    /// [EIP-712]: https://eips.ethereum.org/EIPS/eip-712
    #[cfg(feature = "eip712")]
    #[inline]
    #[auto_impl(keep_default_for(&mut, Box))]
    async fn sign_typed_data<T: SolStruct + Send + Sync>(
        &self,
        payload: &T,
        domain: &Eip712Domain,
    ) -> Result<Sig>
    where
        Self: Sized,
    {
        self.sign_hash(&payload.eip712_signing_hash(domain)).await
    }

    /// Encodes and signs the typed data according to [EIP-712] using dynamically-typed data.
    ///
    /// Unlike [`Signer::sign_typed_data`], this method works with unsized Signers (trait objects
    /// like `Box<dyn Signer>`).
    /// The signer's configured chain ID is not applied or checked.
    ///
    /// [EIP-712]: https://eips.ethereum.org/EIPS/eip-712
    #[cfg(feature = "eip712")]
    #[inline]
    async fn sign_dynamic_typed_data(&self, payload: &TypedData) -> Result<Sig> {
        self.sign_hash(&payload.eip712_signing_hash()?).await
    }

    /// Signs an [EIP-7702] authorization.
    ///
    /// The default implementation signs [`Authorization::signature_hash`] with
    /// [`sign_hash`](Self::sign_hash). Signers that refuse raw hash signing, such as hardware
    /// wallets, should override this method with their dedicated authorization flow.
    ///
    /// The authorization's own chain ID is signed; the signer's configured chain ID is not applied
    /// or checked. Use [`Authorization::into_signed`] to attach the returned signature.
    ///
    /// [EIP-7702]: https://eips.ethereum.org/EIPS/eip-7702
    #[cfg(feature = "eip7702")]
    #[inline]
    async fn sign_authorization(&self, auth: &Authorization) -> Result<Sig> {
        self.sign_hash(&auth.signature_hash()).await
    }

    /// Returns the signer's Ethereum address.
    fn address(&self) -> Address;

    /// Returns the chain ID used to fill or validate transactions before signing.
    ///
    /// This value does not affect hash, message, or typed-data signing.
    fn chain_id(&self) -> Option<ChainId>;

    /// Sets the chain ID used to fill or validate transactions before signing.
    ///
    /// Passing `None` disables signer-side transaction chain-ID validation. This setting does not
    /// affect hash, message, or typed-data signing.
    fn set_chain_id(&mut self, chain_id: Option<ChainId>);

    /// Sets the transaction chain ID and returns `self`.
    ///
    /// Passing `None` clears the setting. See [`Signer::set_chain_id`] for its scope.
    #[inline]
    #[must_use]
    #[auto_impl(keep_default_for(&mut, Box))]
    fn with_chain_id(mut self, chain_id: Option<ChainId>) -> Self
    where
        Self: Sized,
    {
        self.set_chain_id(chain_id);
        self
    }
}

/// Synchronous Ethereum signer.
///
/// All provided implementations rely on [`sign_hash_sync`](SignerSync::sign_hash_sync). A signer
/// may not always be able to implement this method, in which case it should return
/// [`UnsupportedOperation`](crate::Error::UnsupportedOperation), and implement all the signing
/// methods directly.
///
/// Synchronous signers should also implement [`Signer`], as they are always able to by delegating
/// the asynchronous methods to the synchronous ones.
///
/// [EIP-155]: https://eips.ethereum.org/EIPS/eip-155
#[auto_impl(&, &mut, Box, Rc, Arc)]
pub trait SignerSync<Sig = Signature> {
    /// Signs the given 32-byte prehash exactly as supplied.
    ///
    /// This method does not hash, prefix, or domain-separate the input. Use
    /// [`sign_message_sync`](Self::sign_message_sync) for EIP-191 messages or
    /// `sign_typed_data_sync` for EIP-712 typed data when the `eip712` feature is enabled.
    fn sign_hash_sync(&self, hash: &B256) -> Result<Sig>;

    /// Signs the hash of the provided message after prefixing it, as specified in [EIP-191].
    /// The signer's configured chain ID is not included.
    ///
    /// [EIP-191]: https://eips.ethereum.org/EIPS/eip-191
    #[inline]
    fn sign_message_sync(&self, message: &[u8]) -> Result<Sig> {
        self.sign_hash_sync(&eip191_hash_message(message))
    }

    /// Encodes and signs the typed data according to [EIP-712].
    ///
    /// Any chain ID is taken from `domain`; the signer's configured chain ID is not applied or
    /// checked.
    ///
    /// [EIP-712]: https://eips.ethereum.org/EIPS/eip-712
    #[cfg(feature = "eip712")]
    #[inline]
    #[auto_impl(keep_default_for(&, &mut, Box, Rc, Arc))]
    fn sign_typed_data_sync<T: SolStruct>(&self, payload: &T, domain: &Eip712Domain) -> Result<Sig>
    where
        Self: Sized,
    {
        self.sign_hash_sync(&payload.eip712_signing_hash(domain))
    }

    /// Encodes and signs the typed data according to [EIP-712] using dynamically-typed data.
    ///
    /// Unlike [`SignerSync::sign_typed_data_sync`], this method works with unsized Signers (trait
    /// objects like `Box<dyn SignerSync>`).
    /// The signer's configured chain ID is not applied or checked.
    ///
    /// [EIP-712]: https://eips.ethereum.org/EIPS/eip-712
    #[cfg(feature = "eip712")]
    #[inline]
    fn sign_dynamic_typed_data_sync(&self, payload: &TypedData) -> Result<Sig> {
        let hash = payload.eip712_signing_hash()?;
        self.sign_hash_sync(&hash)
    }

    /// Signs an [EIP-7702] authorization.
    ///
    /// The default implementation signs [`Authorization::signature_hash`] with
    /// [`sign_hash_sync`](Self::sign_hash_sync). See [`Signer::sign_authorization`] for details.
    ///
    /// [EIP-7702]: https://eips.ethereum.org/EIPS/eip-7702
    #[cfg(feature = "eip7702")]
    #[inline]
    fn sign_authorization_sync(&self, auth: &Authorization) -> Result<Sig> {
        self.sign_hash_sync(&auth.signature_hash())
    }

    /// Returns the chain ID used to fill or validate transactions before signing.
    ///
    /// This value does not affect hash, message, or typed-data signing.
    fn chain_id_sync(&self) -> Option<ChainId>;
}

#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
impl<A, B, Sig> Signer<Sig> for Either<A, B>
where
    A: Signer<Sig> + Send + Sync,
    B: Signer<Sig> + Send + Sync,
    Sig: Send,
{
    async fn sign_hash(&self, hash: &B256) -> Result<Sig> {
        match self {
            Self::Left(signer) => signer.sign_hash(hash).await,
            Self::Right(signer) => signer.sign_hash(hash).await,
        }
    }

    async fn sign_message(&self, message: &[u8]) -> Result<Sig> {
        match self {
            Self::Left(signer) => signer.sign_message(message).await,
            Self::Right(signer) => signer.sign_message(message).await,
        }
    }

    #[cfg(feature = "eip712")]
    async fn sign_typed_data<T: SolStruct + Send + Sync>(
        &self,
        payload: &T,
        domain: &Eip712Domain,
    ) -> Result<Sig>
    where
        Self: Sized,
    {
        match self {
            Self::Left(signer) => signer.sign_typed_data(payload, domain).await,
            Self::Right(signer) => signer.sign_typed_data(payload, domain).await,
        }
    }

    #[cfg(feature = "eip712")]
    async fn sign_dynamic_typed_data(&self, payload: &TypedData) -> Result<Sig> {
        match self {
            Self::Left(signer) => signer.sign_dynamic_typed_data(payload).await,
            Self::Right(signer) => signer.sign_dynamic_typed_data(payload).await,
        }
    }

    #[cfg(feature = "eip7702")]
    async fn sign_authorization(&self, auth: &Authorization) -> Result<Sig> {
        match self {
            Self::Left(signer) => signer.sign_authorization(auth).await,
            Self::Right(signer) => signer.sign_authorization(auth).await,
        }
    }

    fn address(&self) -> Address {
        match self {
            Self::Left(signer) => signer.address(),
            Self::Right(signer) => signer.address(),
        }
    }

    fn chain_id(&self) -> Option<ChainId> {
        match self {
            Self::Left(signer) => signer.chain_id(),
            Self::Right(signer) => signer.chain_id(),
        }
    }

    fn set_chain_id(&mut self, chain_id: Option<ChainId>) {
        match self {
            Self::Left(signer) => signer.set_chain_id(chain_id),
            Self::Right(signer) => signer.set_chain_id(chain_id),
        }
    }
}

impl<A, B, Sig> SignerSync<Sig> for Either<A, B>
where
    A: SignerSync<Sig>,
    B: SignerSync<Sig>,
{
    fn sign_hash_sync(&self, hash: &B256) -> Result<Sig> {
        match self {
            Self::Left(signer) => signer.sign_hash_sync(hash),
            Self::Right(signer) => signer.sign_hash_sync(hash),
        }
    }

    fn sign_message_sync(&self, message: &[u8]) -> Result<Sig> {
        match self {
            Self::Left(signer) => signer.sign_message_sync(message),
            Self::Right(signer) => signer.sign_message_sync(message),
        }
    }

    #[cfg(feature = "eip712")]
    fn sign_typed_data_sync<T: SolStruct>(&self, payload: &T, domain: &Eip712Domain) -> Result<Sig>
    where
        Self: Sized,
    {
        match self {
            Self::Left(signer) => signer.sign_typed_data_sync(payload, domain),
            Self::Right(signer) => signer.sign_typed_data_sync(payload, domain),
        }
    }

    #[cfg(feature = "eip712")]
    fn sign_dynamic_typed_data_sync(&self, payload: &TypedData) -> Result<Sig> {
        match self {
            Self::Left(signer) => signer.sign_dynamic_typed_data_sync(payload),
            Self::Right(signer) => signer.sign_dynamic_typed_data_sync(payload),
        }
    }

    #[cfg(feature = "eip7702")]
    fn sign_authorization_sync(&self, auth: &Authorization) -> Result<Sig> {
        match self {
            Self::Left(signer) => signer.sign_authorization_sync(auth),
            Self::Right(signer) => signer.sign_authorization_sync(auth),
        }
    }

    fn chain_id_sync(&self) -> Option<ChainId> {
        match self {
            Self::Left(signer) => signer.chain_id_sync(),
            Self::Right(signer) => signer.chain_id_sync(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Error, UnsupportedSignerOperation};
    use assert_matches::assert_matches;
    use std::sync::Arc;

    struct _ObjectSafe(Box<dyn Signer>, Box<dyn SignerSync>);

    #[cfg(feature = "eip7702")]
    fn test_authorization() -> Authorization {
        Authorization {
            chain_id: alloy_primitives::U256::from(1),
            address: Address::repeat_byte(0x11),
            nonce: 0,
        }
    }

    #[tokio::test]
    async fn unimplemented() {
        #[cfg(feature = "eip712")]
        alloy_sol_types::sol! {
            #[derive(Default, serde::Serialize)]
            struct Eip712Data {
                uint64 a;
            }
        }

        async fn test_unimplemented_signer<S: Signer + SignerSync + Send + Sync>(s: &S) {
            test_unsized_unimplemented_signer(s).await;
            test_unsized_unimplemented_signer_sync(s);

            #[cfg(feature = "eip712")]
            assert!(s
                .sign_typed_data_sync(&Eip712Data::default(), &Eip712Domain::default())
                .is_err());
            #[cfg(feature = "eip712")]
            assert!(s
                .sign_typed_data(&Eip712Data::default(), &Eip712Domain::default())
                .await
                .is_err());
        }

        async fn test_unsized_unimplemented_signer<S: Signer + ?Sized + Send + Sync>(s: &S) {
            assert_matches!(
                s.sign_hash(&B256::ZERO).await,
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            );

            assert_matches!(
                s.sign_message(&[]).await,
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            );

            #[cfg(feature = "eip712")]
            assert_matches!(
                s.sign_dynamic_typed_data(&TypedData::from_struct(&Eip712Data::default(), None))
                    .await,
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            );

            #[cfg(feature = "eip7702")]
            assert_matches!(
                s.sign_authorization(&test_authorization()).await,
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            );

            assert_eq!(s.chain_id(), None);
        }

        fn test_unsized_unimplemented_signer_sync<S: SignerSync + ?Sized>(s: &S) {
            assert_matches!(
                s.sign_hash_sync(&B256::ZERO),
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            );

            assert_matches!(
                s.sign_message_sync(&[]),
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            );

            #[cfg(feature = "eip712")]
            assert_matches!(
                s.sign_dynamic_typed_data_sync(&TypedData::from_struct(
                    &Eip712Data::default(),
                    None
                )),
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            );

            #[cfg(feature = "eip7702")]
            assert_matches!(
                s.sign_authorization_sync(&test_authorization()),
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            );

            assert_eq!(s.chain_id_sync(), None);
        }

        struct UnimplementedSigner;

        #[cfg_attr(target_family = "wasm", async_trait(?Send))]
        #[cfg_attr(not(target_family = "wasm"), async_trait)]
        impl Signer for UnimplementedSigner {
            async fn sign_hash(&self, _hash: &B256) -> Result<Signature> {
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            }

            fn address(&self) -> Address {
                Address::ZERO
            }

            fn chain_id(&self) -> Option<ChainId> {
                None
            }

            fn set_chain_id(&mut self, _chain_id: Option<ChainId>) {}
        }

        impl SignerSync for UnimplementedSigner {
            fn sign_hash_sync(&self, _hash: &B256) -> Result<Signature> {
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            }

            fn chain_id_sync(&self) -> Option<ChainId> {
                None
            }
        }

        test_unimplemented_signer(&UnimplementedSigner).await;
        test_unsized_unimplemented_signer(&UnimplementedSigner as &(dyn Signer + Send + Sync))
            .await;
        test_unsized_unimplemented_signer_sync(
            &UnimplementedSigner as &(dyn SignerSync + Send + Sync),
        );

        test_unsized_unimplemented_signer(
            &(Box::new(UnimplementedSigner) as Box<dyn Signer + Send + Sync>),
        )
        .await;
        test_unsized_unimplemented_signer_sync(
            &(Box::new(UnimplementedSigner) as Box<dyn SignerSync + Send + Sync>),
        );

        test_unsized_unimplemented_signer_sync(
            &(Arc::new(UnimplementedSigner) as Arc<dyn SignerSync + Send + Sync>),
        );
    }

    /// `Either` must forward every signing method, not fall back to `sign_hash`, because hardware
    /// signers such as Ledger and Trezor reject raw hash signing.
    #[tokio::test]
    async fn either_forwards_signing_methods() {
        #[cfg(feature = "eip712")]
        alloy_sol_types::sol! {
            #[derive(Default, serde::Serialize)]
            struct Eip712Data {
                uint64 a;
            }
        }

        struct NoHashSigner;

        #[cfg_attr(target_family = "wasm", async_trait(?Send))]
        #[cfg_attr(not(target_family = "wasm"), async_trait)]
        impl Signer<u8> for NoHashSigner {
            async fn sign_hash(&self, _hash: &B256) -> Result<u8> {
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            }

            async fn sign_message(&self, _message: &[u8]) -> Result<u8> {
                Ok(1)
            }

            #[cfg(feature = "eip712")]
            async fn sign_typed_data<T: SolStruct + Send + Sync>(
                &self,
                _payload: &T,
                _domain: &Eip712Domain,
            ) -> Result<u8> {
                Ok(2)
            }

            #[cfg(feature = "eip712")]
            async fn sign_dynamic_typed_data(&self, _payload: &TypedData) -> Result<u8> {
                Ok(3)
            }

            #[cfg(feature = "eip7702")]
            async fn sign_authorization(&self, _auth: &Authorization) -> Result<u8> {
                Ok(4)
            }

            fn address(&self) -> Address {
                Address::ZERO
            }

            fn chain_id(&self) -> Option<ChainId> {
                None
            }

            fn set_chain_id(&mut self, _chain_id: Option<ChainId>) {}
        }

        impl SignerSync<u8> for NoHashSigner {
            fn sign_hash_sync(&self, _hash: &B256) -> Result<u8> {
                Err(Error::UnsupportedOperation(UnsupportedSignerOperation::SignHash))
            }

            fn sign_message_sync(&self, _message: &[u8]) -> Result<u8> {
                Ok(1)
            }

            #[cfg(feature = "eip712")]
            fn sign_typed_data_sync<T: SolStruct>(
                &self,
                _payload: &T,
                _domain: &Eip712Domain,
            ) -> Result<u8> {
                Ok(2)
            }

            #[cfg(feature = "eip712")]
            fn sign_dynamic_typed_data_sync(&self, _payload: &TypedData) -> Result<u8> {
                Ok(3)
            }

            #[cfg(feature = "eip7702")]
            fn sign_authorization_sync(&self, _auth: &Authorization) -> Result<u8> {
                Ok(4)
            }

            fn chain_id_sync(&self) -> Option<ChainId> {
                None
            }
        }

        for signer in [Either::Left(NoHashSigner), Either::Right(NoHashSigner)] {
            assert_eq!(signer.sign_message(b"hello").await.unwrap(), 1);
            assert_eq!(signer.sign_message_sync(b"hello").unwrap(), 1);
            #[cfg(feature = "eip712")]
            {
                let data = Eip712Data::default();
                let domain = Eip712Domain::default();
                assert_eq!(signer.sign_typed_data(&data, &domain).await.unwrap(), 2);
                assert_eq!(signer.sign_typed_data_sync(&data, &domain).unwrap(), 2);
                let dynamic = TypedData::from_struct(&data, None);
                assert_eq!(signer.sign_dynamic_typed_data(&dynamic).await.unwrap(), 3);
                assert_eq!(signer.sign_dynamic_typed_data_sync(&dynamic).unwrap(), 3);
            }
            #[cfg(feature = "eip7702")]
            {
                let auth = test_authorization();
                assert_eq!(signer.sign_authorization(&auth).await.unwrap(), 4);
                assert_eq!(signer.sign_authorization_sync(&auth).unwrap(), 4);
            }
        }
    }
}
