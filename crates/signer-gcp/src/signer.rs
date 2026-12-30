use alloy_consensus::SignableTransaction;
use alloy_primitives::{hex, Address, ChainId, Signature, B256};
use alloy_signer::{sign_transaction_with_chain_id, Result, Signer};
use async_trait::async_trait;
use gcloud_sdk::{
    google::cloud::kms::{
        self,
        v1::{
            key_management_service_client::KeyManagementServiceClient, AsymmetricSignRequest,
            GetPublicKeyRequest, PublicKey,
        },
    },
    tonic::{self, Request},
    GoogleApi, GoogleAuthMiddleware,
};
use k256::ecdsa::{self, RecoveryId, VerifyingKey};
use spki::DecodePublicKey;
use std::fmt;
use thiserror::Error;

type Client = GoogleApi<KeyManagementServiceClient<GoogleAuthMiddleware>>;

/// Reference to a GCP KeyRing.
#[derive(Clone, Debug)]
pub struct GcpKeyRingRef {
    /// The GCP project ID.
    pub google_project_id: String,
    /// The GCP location e.g. `global`.
    pub location: String,
    /// The GCP key ring name.
    pub name: String,
}

impl GcpKeyRingRef {
    /// Create a new GCP KeyRing reference.
    pub fn new(google_project_id: &str, location: &str, name: &str) -> Self {
        Self {
            google_project_id: google_project_id.to_string(),
            location: location.to_string(),
            name: name.to_string(),
        }
    }
}

/// Identifies a fixed key version in the key ring.
///
/// A specifier does not follow primary-key rotation; construct a new signer with the new version
/// when rotating keys.
#[derive(Debug)]
pub struct KeySpecifier(String);

impl KeySpecifier {
    /// Construct a new specifier for a key with a given keyring, id and version.
    pub fn new(keyring: GcpKeyRingRef, key_id: &str, version: u64) -> Self {
        Self(format!(
            "projects/{}/locations/{}/keyRings/{}/cryptoKeys/{}/cryptoKeyVersions/{}",
            keyring.google_project_id, keyring.location, keyring.name, key_id, version,
        ))
    }
}

/// Google Cloud Platform Key Management Service (GCP KMS) Ethereum signer.
///
/// The GCP Signer passes signing requests to the cloud service. GCP KMS keys belong to a key ring,
/// which is identified by a project ID, location, and key ring name. The key ring contains keys,
/// which are identified by a key ID and version. The selected key must use purpose
/// `ASYMMETRIC_SIGN` and algorithm `EC_SIGN_SECP256K1_SHA256`.
///
/// [`Self::new`] retrieves and caches the public key and derived Ethereum address. Signing performs
/// network I/O and must be awaited; this type does not implement [`alloy_signer::SignerSync`].
///
/// # Examples
///
/// ```no_run
/// use alloy_signer::Signer;
/// use alloy_signer_gcp::{
///     gcloud_sdk::{
///         google::cloud::kms::v1::key_management_service_client::KeyManagementServiceClient,
///         GoogleApi,
///     },
///     GcpKeyRingRef, GcpSigner, KeySpecifier,
/// };
///
/// # async fn test() {
///
/// let project_id = std::env::var("GOOGLE_PROJECT_ID").expect("GOOGLE_PROJECT_ID");
/// let location = std::env::var("GOOGLE_LOCATION").expect("GOOGLE_LOCATION");
/// let keyring_name = std::env::var("GOOGLE_KEYRING").expect("GOOGLE_KEYRING");
///
/// let keyring = GcpKeyRingRef::new(&project_id, &location, &keyring_name);
/// let client = GoogleApi::from_function(
///     KeyManagementServiceClient::new,
///     "https://cloudkms.googleapis.com",
///     None,
/// )
/// .await
/// .expect("Failed to create GCP KMS Client");
///
/// let key_name = std::env::var("GOOGLE_KEY_NAME").expect("GOOGLE_KEY_NAME");
/// let key_version = 1;
/// let key_specifier = KeySpecifier::new(keyring, &key_name, key_version);
/// let signer = GcpSigner::new(client, key_specifier, None).await.unwrap();
///
/// let message = b"hello from Alloy";
/// let sig = signer.sign_message(message).await.unwrap();
/// assert_eq!(sig.recover_address_from_msg(message).unwrap(), signer.address());
/// # }
/// ```
#[derive(Clone)]
pub struct GcpSigner {
    client: Client,
    key_name: String,
    chain_id: Option<ChainId>,
    pubkey: VerifyingKey,
    address: Address,
}

impl fmt::Debug for GcpSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GcpSigner")
            .field("key_name", &self.key_name)
            .field("chain_id", &self.chain_id)
            .field("pubkey", &hex::encode(self.pubkey.to_sec1_point(true).as_bytes()))
            .field("address", &self.address)
            .finish()
    }
}

/// Errors thrown by [`GcpSigner`].
#[derive(Debug, Error)]
pub enum GcpSignerError {
    /// Thrown when the GCP KMS API returns a signing error.
    #[error(transparent)]
    GoogleKmsError(#[from] gcloud_sdk::error::Error),

    /// Thrown on a request error.
    #[error(transparent)]
    RequestError(#[from] tonic::Status),

    /// [`spki`] error.
    #[error(transparent)]
    Spki(#[from] spki::Error),

    /// [`ecdsa`] error.
    #[error(transparent)]
    K256(#[from] ecdsa::Error),

    /// Failed to recover signature parity for the given digest and public key.
    #[error("failed to recover signature parity from KMS signature")]
    SignatureRecoveryFailed,
}

#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
impl alloy_network::TxSigner<Signature> for GcpSigner {
    fn address(&self) -> Address {
        self.address
    }

    #[inline]
    #[doc(alias = "sign_tx")]
    async fn sign_transaction(
        &self,
        tx: &mut dyn SignableTransaction<Signature>,
    ) -> Result<Signature> {
        sign_transaction_with_chain_id!(self, tx, self.sign_hash(&tx.signature_hash()).await)
    }
}

#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
impl Signer for GcpSigner {
    #[instrument(err)]
    async fn sign_hash(&self, hash: &B256) -> Result<Signature> {
        self.sign_digest_inner(hash).await.map_err(alloy_signer::Error::other)
    }

    #[inline]
    fn address(&self) -> Address {
        self.address
    }

    #[inline]
    fn chain_id(&self) -> Option<ChainId> {
        self.chain_id
    }

    #[inline]
    fn set_chain_id(&mut self, chain_id: Option<ChainId>) {
        self.chain_id = chain_id;
    }
}

alloy_network::impl_into_wallet!(GcpSigner);

impl GcpSigner {
    /// Instantiate a new signer from a configured GCP KMS client and fixed key-version specifier.
    ///
    /// This makes a `GetPublicKey` request, then caches the verifying key and derived Ethereum
    /// address. The client identity therefore needs
    /// `cloudkms.cryptoKeyVersions.viewPublicKey`; signing additionally needs
    /// `cloudkms.cryptoKeyVersions.useToSign`.
    ///
    /// `chain_id` affects transaction signing only. `Some(id)` fills an unset transaction chain ID
    /// and rejects a conflicting one before signing. It does not affect hash, message, or
    /// typed-data signing; `None` disables this signer-side check.
    #[instrument(skip(client), err)]
    pub async fn new(
        client: Client,
        key_specifier: KeySpecifier,
        chain_id: Option<ChainId>,
    ) -> Result<Self, GcpSignerError> {
        let key_name = key_specifier.0;
        let resp = request_get_pubkey(&client, &key_name).await?;
        let pubkey = decode_pubkey(resp)?;
        let address = alloy_signer::utils::public_key_to_address(&pubkey);
        debug!(?pubkey, %address, "instantiated GCP signer");
        Ok(Self { client, key_name, chain_id, pubkey, address })
    }

    /// Return the public key cached by [`Self::new`].
    ///
    /// This method does not make a GCP KMS request.
    pub async fn get_pubkey(&self) -> Result<VerifyingKey, GcpSignerError> {
        Ok(self.pubkey)
    }

    /// Sign a precomputed 32-byte digest with this signer's key.
    ///
    /// The digest is passed to KMS unchanged and is not hashed or prefixed again. GCP permits an
    /// equal-length non-SHA digest, such as Keccak-256, in the SHA-256 digest field. The returned
    /// `(r, s)` signature is low-s normalized and has no recovery parity. Use [`Signer::sign_hash`]
    /// when an Alloy [`Signature`] with y-parity is required.
    pub async fn sign_digest(&self, digest: &B256) -> Result<ecdsa::Signature, GcpSignerError> {
        request_sign_digest(&self.client, &self.key_name, digest).await.and_then(decode_signature)
    }

    /// Sign a digest with this signer's key and recover a `Signature` with the
    /// correct y-parity for the given public key.
    ///
    /// This does not apply EIP-155 itself. Transaction signing supplies a signature hash that
    /// already reflects the transaction's chain ID.
    #[instrument(err, skip(digest), fields(digest = %hex::encode(digest)))]
    async fn sign_digest_inner(&self, digest: &B256) -> Result<Signature, GcpSignerError> {
        let sig = self.sign_digest(digest).await?;
        let recovered = sig_from_digest_bytes_trial_recovery(sig, digest, &self.pubkey)?;
        Ok(recovered)
    }
}

#[instrument(skip(client), err)]
async fn request_get_pubkey(
    client: &Client,
    kms_key_name: &str,
) -> Result<PublicKey, GcpSignerError> {
    let mut request = tonic::Request::new(GetPublicKeyRequest {
        name: kms_key_name.to_string(),
        // When not specified, the default will be used.
        public_key_format: Default::default(),
    });
    request.metadata_mut().insert("x-goog-request-params", request_params(kms_key_name)?);
    client.get().get_public_key(request).await.map(|r| r.into_inner()).map_err(Into::into)
}

#[instrument(skip(client, digest), fields(digest = %hex::encode(digest)), err)]
async fn request_sign_digest(
    client: &Client,
    kms_key_name: &str,
    digest: &B256,
) -> Result<Vec<u8>, GcpSignerError> {
    let mut request = Request::new(AsymmetricSignRequest {
        name: kms_key_name.to_string(),
        digest: Some(kms::v1::Digest {
            digest: Some(kms::v1::digest::Digest::Sha256(digest.to_vec())),
        }),
        ..Default::default()
    });

    // Add metadata for request routing: https://cloud.google.com/kms/docs/grpc
    request.metadata_mut().insert("x-goog-request-params", request_params(kms_key_name)?);

    let response = client.get().asymmetric_sign(request).await?;
    let signature = response.into_inner().signature;
    Ok(signature)
}

/// Build the routing metadata without panicking on invalid key identifiers.
fn request_params(
    kms_key_name: &str,
) -> Result<tonic::metadata::MetadataValue<tonic::metadata::Ascii>, GcpSignerError> {
    format!("name={kms_key_name}").parse().map_err(|err| {
        tonic::Status::invalid_argument(format!("invalid KMS key routing metadata: {err}")).into()
    })
}

/// Parse the PEM-encoded public key returned by GCP KMS.
fn decode_pubkey(key: PublicKey) -> Result<VerifyingKey, GcpSignerError> {
    VerifyingKey::from_public_key_pem(&key.pem).map_err(Into::into)
}

/// Decode a raw GCP KMS Signature response.
fn decode_signature(raw: Vec<u8>) -> Result<ecdsa::Signature, GcpSignerError> {
    let sig = ecdsa::Signature::from_der(raw.as_ref())?;
    Ok(sig.normalize_s())
}

/// Recover an RSig from a signature under a known key by trial/error.
fn sig_from_digest_bytes_trial_recovery(
    sig: ecdsa::Signature,
    hash: &B256,
    pubkey: &VerifyingKey,
) -> Result<Signature, GcpSignerError> {
    // Ethereum signatures cannot encode x-reduced recovery IDs.
    let recid = RecoveryId::trial_recovery_from_prehash(pubkey, hash.as_slice(), &sig)
        .ok()
        .filter(|recid| !recid.is_x_reduced())
        .ok_or(GcpSignerError::SignatureRecoveryFailed)?;
    Ok(alloy_signer::utils::signature_from_k256(sig, recid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_recovery_matches_both_parities() {
        let key = ecdsa::SigningKey::from_bytes((&[1u8; 32]).into()).unwrap();
        let mut parities = [false; 2];
        for byte in 0..32 {
            let hash = B256::repeat_byte(byte);
            let (signature, recid) = key.sign_prehash_recoverable(hash.as_slice());
            let recovered =
                sig_from_digest_bytes_trial_recovery(signature, &hash, key.verifying_key())
                    .unwrap();
            assert_eq!(
                recovered.recover_from_prehash(&hash).unwrap().to_sec1_bytes().as_ref(),
                key.verifying_key().to_sec1_point(true).as_bytes(),
            );
            assert_eq!(recovered.v(), recid.is_y_odd());
            parities[usize::from(recid.is_y_odd())] = true;
        }
        assert_eq!(parities, [true, true]);
    }

    #[test]
    fn trial_recovery_rejects_wrong_key() {
        let key = ecdsa::SigningKey::from_bytes((&[1u8; 32]).into()).unwrap();
        let other = ecdsa::SigningKey::from_bytes((&[2u8; 32]).into()).unwrap();
        let hash = B256::repeat_byte(3);
        let (signature, _) = key.sign_prehash_recoverable(hash.as_slice());
        assert!(matches!(
            sig_from_digest_bytes_trial_recovery(signature, &hash, other.verifying_key()),
            Err(GcpSignerError::SignatureRecoveryFailed)
        ));
    }

    #[test]
    fn invalid_key_identifiers_return_request_errors() {
        for invalid in ["project\n", "location\r", "ring\0", "key\u{7f}"] {
            let name = KeySpecifier::new(GcpKeyRingRef::new(invalid, "global", "ring"), "key", 1).0;
            let error = request_params(&name).unwrap_err();
            assert!(matches!(error, GcpSignerError::RequestError(status)
                if status.code() == tonic::Code::InvalidArgument));
        }
    }

    #[test]
    fn valid_key_identifiers_produce_routing_metadata() {
        let name = KeySpecifier::new(GcpKeyRingRef::new("project", "global", "ring"), "key", 1).0;
        assert_eq!(request_params(&name).unwrap().to_str().unwrap(), format!("name={name}"));
    }

    #[tokio::test]
    #[ignore = "requires GOOGLE_APPLICATION_CREDENTIALS and the GOOGLE_* key settings"]
    async fn sign_message() {
        let project_id = std::env::var("GOOGLE_PROJECT_ID").expect("GOOGLE_PROJECT_ID");
        let location = std::env::var("GOOGLE_LOCATION").expect("GOOGLE_LOCATION");
        let keyring = std::env::var("GOOGLE_KEYRING").expect("GOOGLE_KEYRING");
        let key_name = std::env::var("GOOGLE_KEY_NAME").expect("GOOGLE_KEY_NAME");

        let keyring = GcpKeyRingRef::new(&project_id, &location, &keyring);
        let client = GoogleApi::from_function(
            KeyManagementServiceClient::new,
            "https://cloudkms.googleapis.com",
            None,
        )
        .await
        .expect("Failed to create GCP KMS Client");
        let key_version = 1;

        let specifier = KeySpecifier::new(keyring, &key_name, key_version);
        let signer = GcpSigner::new(client, specifier, None).await.expect("get key");

        let message = vec![0, 1, 2, 3];
        let sig = signer.sign_message(&message).await.unwrap();
        assert_eq!(sig.recover_address_from_msg(message).unwrap(), signer.address());
    }
}
