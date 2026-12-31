use crate::{Network, NetworkWallet, TxSigner};
use alloy_consensus::{SignableTransaction, Signed};
use alloy_primitives::{map::AddressHashMap, Address, Signature};
use async_trait::async_trait;
use std::{fmt::Debug, sync::Arc};

use super::Ethereum;

/// A signer that can derive credentials for multiple derivation paths from a single root.
///
/// This allows a single extended private key (BIP-32 xpriv) or hardware device (such as Ledger
/// or Trezor) to back many addresses in an [`EthereumWallet`] without creating a separate root
/// signer for each derivation path.
///
/// Paths are interpreted by the implementor: for example, a hardware wallet may accept full
/// derivation paths like `"m/44'/60'/0'/0/0"`, while an extended-private-key backed signer may
/// accept child indices relative to its current prefix.
#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
pub trait DerivableTxSigner: Debug + Send + Sync {
    /// Returns the Ethereum address derived at `path`.
    async fn address_for(&self, path: &str) -> alloy_signer::Result<Address>;

    /// Signs `tx` on behalf of the address derived at `path`.
    async fn sign_transaction_for(
        &self,
        path: &str,
        tx: &mut dyn SignableTransaction<Signature>,
    ) -> alloy_signer::Result<Signature>;
}

#[derive(Debug)]
struct DerivedSigner {
    signer: Arc<dyn DerivableTxSigner>,
    path: String,
    address: Address,
}

#[cfg_attr(target_family = "wasm", async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait)]
impl TxSigner<Signature> for DerivedSigner {
    fn address(&self) -> Address {
        self.address
    }

    async fn sign_transaction(
        &self,
        tx: &mut dyn SignableTransaction<Signature>,
    ) -> alloy_signer::Result<Signature> {
        self.signer.sign_transaction_for(&self.path, tx).await
    }
}

/// A wallet capable of signing any transaction for the Ethereum network.
#[derive(Clone, Default)]
pub struct EthereumWallet {
    default: Address,
    signers: AddressHashMap<Arc<dyn TxSigner<Signature> + Send + Sync>>,
}

impl std::fmt::Debug for EthereumWallet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EthereumWallet")
            .field("default_signer", &self.default)
            .field("credentials", &self.signers.len())
            .finish()
    }
}

impl<S> From<S> for EthereumWallet
where
    S: TxSigner<Signature> + Send + Sync + 'static,
{
    fn from(signer: S) -> Self {
        Self::new(signer)
    }
}

impl EthereumWallet {
    /// Create a new signer with the given signer as the default signer.
    pub fn new<S>(signer: S) -> Self
    where
        S: TxSigner<Signature> + Send + Sync + 'static,
    {
        let mut this = Self::default();
        this.register_default_signer(signer);
        this
    }

    /// Register a new signer on this object.
    ///
    /// This signer is selected when a [`TransactionRequest`] specifies its address in `from`, or
    /// when its address is passed as the `sender` to [`NetworkWallet::sign_transaction_from`].
    /// Unsigned consensus transactions do not contain a `from` field.
    ///
    /// [`TransactionRequest`]: alloy_rpc_types_eth::TransactionRequest
    pub fn register_signer<S>(&mut self, signer: S)
    where
        S: TxSigner<Signature> + Send + Sync + 'static,
    {
        self.signers.insert(signer.address(), Arc::new(signer));
    }

    /// Register multiple signers on this object.
    ///
    /// This is useful for registering accounts derived sequentially from a single mnemonic or
    /// hardware device without inserting each one by hand.
    pub fn register_signers<I, S>(&mut self, signers: I)
    where
        I: IntoIterator<Item = S>,
        S: TxSigner<Signature> + Send + Sync + 'static,
    {
        for signer in signers {
            self.register_signer(signer);
        }
    }

    /// Register multiple fallible signers on this object, stopping at the first error.
    ///
    /// Signers produced before the error remain registered. This accepts iterators such as
    /// `MnemonicSignerIter`, whose items are derivation results.
    pub fn try_register_signers<I, S, E>(&mut self, signers: I) -> Result<(), E>
    where
        I: IntoIterator<Item = Result<S, E>>,
        S: TxSigner<Signature> + Send + Sync + 'static,
    {
        for signer in signers {
            self.register_signer(signer?);
        }
        Ok(())
    }

    /// Enroll derivation paths from `signer` on this wallet.
    ///
    /// The address of each path is resolved up front via
    /// [`DerivableTxSigner::address_for`], and the underlying signer is asked to sign for the
    /// matching path when a transaction for that address is requested. Enrolled addresses behave
    /// like any other registered signer: they can be queried with
    /// [`NetworkWallet::has_signer_for`] and selected with
    /// [`EthereumWallet::set_default_signer`].
    ///
    /// If resolving any path fails, no signers are registered.
    pub async fn register_derivable_signer<D, I, P>(
        &mut self,
        signer: D,
        paths: I,
    ) -> alloy_signer::Result<()>
    where
        D: DerivableTxSigner + 'static,
        I: IntoIterator<Item = P>,
        P: AsRef<str>,
    {
        let signer: Arc<dyn DerivableTxSigner> = Arc::new(signer);
        let mut derived = Vec::new();
        for path in paths {
            let path = path.as_ref();
            let address = signer.address_for(path).await?;
            derived.push((
                address,
                Arc::new(DerivedSigner { signer: signer.clone(), path: path.to_owned(), address })
                    as Arc<dyn TxSigner<Signature> + Send + Sync>,
            ));
        }
        for (address, signer) in derived {
            self.signers.insert(address, signer);
        }
        Ok(())
    }

    /// Register a new signer on this object, and set it as the default signer.
    /// This signer is used for [`TransactionRequest`] objects without a `from` address and for
    /// unsigned consensus transactions signed with [`NetworkWallet::sign_transaction`].
    ///
    /// [`TransactionRequest`]: alloy_rpc_types_eth::TransactionRequest
    pub fn register_default_signer<S>(&mut self, signer: S)
    where
        S: TxSigner<Signature> + Send + Sync + 'static,
    {
        self.default = signer.address();
        self.register_signer(signer);
    }

    /// Sets the default signer to the given address.
    ///
    /// The default signer is used for [`TransactionRequest`] objects without a `from` address and
    /// for unsigned consensus transactions signed with [`NetworkWallet::sign_transaction`].
    ///
    /// The provided address must be a registered signer otherwise an error is returned.
    ///
    /// If you're looking to add a new signer and set it as default, use
    /// [`EthereumWallet::register_default_signer`].
    ///
    /// [`TransactionRequest`]: alloy_rpc_types_eth::TransactionRequest
    pub fn set_default_signer(&mut self, address: Address) -> alloy_signer::Result<()> {
        if self.signers.contains_key(&address) {
            self.default = address;
            Ok(())
        } else {
            Err(alloy_signer::Error::message(format!(
                "{address} is not a registered signer. Use `register_default_signer`"
            )))
        }
    }

    /// Get the default signer.
    pub fn default_signer(&self) -> Arc<dyn TxSigner<Signature> + Send + Sync + 'static> {
        self.signers.get(&self.default).cloned().expect("invalid signer")
    }

    /// Get the signer for the given address.
    pub fn signer_by_address(
        &self,
        address: Address,
    ) -> Option<Arc<dyn TxSigner<Signature> + Send + Sync + 'static>> {
        self.signers.get(&address).cloned()
    }

    #[doc(alias = "sign_tx_inner")]
    async fn sign_transaction_inner(
        &self,
        sender: Address,
        tx: &mut dyn SignableTransaction<Signature>,
    ) -> alloy_signer::Result<Signature> {
        self.signer_by_address(sender)
            .ok_or_else(|| {
                alloy_signer::Error::other(format!("Missing signing credential for {sender}"))
            })?
            .sign_transaction(tx)
            .await
    }
}

impl<N: Network> NetworkWallet<N> for EthereumWallet
where
    N::TxEnvelope: From<Signed<N::UnsignedTx>>,
    N::UnsignedTx: SignableTransaction<Signature>,
{
    fn default_signer_address(&self) -> Address {
        self.default
    }

    fn has_signer_for(&self, address: &Address) -> bool {
        self.signers.contains_key(address)
    }

    fn signer_addresses(&self) -> impl Iterator<Item = Address> {
        self.signers.keys().copied()
    }

    async fn sign_transaction_from(
        &self,
        sender: Address,
        mut tx: N::UnsignedTx,
    ) -> alloy_signer::Result<N::TxEnvelope> {
        let sig = self.sign_transaction_inner(sender, &mut tx).await?;
        Ok(tx.into_signed(sig).into())
    }
}

/// A trait for converting a signer into a [`NetworkWallet`].
pub trait IntoWallet<N: Network = Ethereum>: Send + Sync + Debug {
    /// The wallet type for the network.
    type NetworkWallet: NetworkWallet<N>;
    /// Convert the signer into a wallet.
    fn into_wallet(self) -> Self::NetworkWallet;
}

impl<W: NetworkWallet<N>, N: Network> IntoWallet<N> for W {
    type NetworkWallet = W;

    fn into_wallet(self) -> Self::NetworkWallet {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_consensus::TxLegacy;
    use alloy_primitives::{address, U256};
    use std::sync::Mutex;

    fn test_signature() -> Signature {
        Signature::new(U256::from(1), U256::from(2), false)
    }

    #[derive(Debug)]
    struct MockTxSigner {
        address: Address,
        sig: Signature,
    }

    #[cfg_attr(target_family = "wasm", async_trait(?Send))]
    #[cfg_attr(not(target_family = "wasm"), async_trait)]
    impl TxSigner<Signature> for MockTxSigner {
        fn address(&self) -> Address {
            self.address
        }

        async fn sign_transaction(
            &self,
            _tx: &mut dyn SignableTransaction<Signature>,
        ) -> alloy_signer::Result<Signature> {
            Ok(self.sig)
        }
    }

    #[derive(Debug)]
    struct MockDerivableSigner {
        paths: Vec<(String, Address)>,
        calls: Arc<Mutex<Vec<String>>>,
        sig: Signature,
    }

    #[cfg_attr(target_family = "wasm", async_trait(?Send))]
    #[cfg_attr(not(target_family = "wasm"), async_trait)]
    impl DerivableTxSigner for MockDerivableSigner {
        async fn address_for(&self, path: &str) -> alloy_signer::Result<Address> {
            self.paths
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, address)| *address)
                .ok_or_else(|| alloy_signer::Error::other("unknown derivation path"))
        }

        async fn sign_transaction_for(
            &self,
            path: &str,
            _tx: &mut dyn SignableTransaction<Signature>,
        ) -> alloy_signer::Result<Signature> {
            self.calls.lock().unwrap().push(path.to_owned());
            Ok(self.sig)
        }
    }

    #[tokio::test]
    async fn derivable_signer_enrolls_paths() {
        let a0 = address!("0000000000000000000000000000000000000001");
        let a1 = address!("0000000000000000000000000000000000000002");
        let sig = test_signature();
        let calls = Arc::new(Mutex::new(vec![]));
        let signer = MockDerivableSigner {
            paths: vec![("0".into(), a0), ("1".into(), a1)],
            calls: calls.clone(),
            sig,
        };
        let mut wallet = EthereumWallet::default();
        wallet.register_derivable_signer(signer, ["0", "1"]).await.unwrap();

        assert!(NetworkWallet::<Ethereum>::has_signer_for(&wallet, &a0));
        assert!(NetworkWallet::<Ethereum>::has_signer_for(&wallet, &a1));
        assert_eq!(NetworkWallet::<Ethereum>::signer_addresses(&wallet).count(), 2);
        assert_eq!(wallet.signer_by_address(a0).unwrap().address(), a0);

        let tx: TxLegacy = Default::default();
        let signed =
            NetworkWallet::<Ethereum>::sign_transaction_from(&wallet, a1, tx.clone().into())
                .await
                .unwrap();
        assert_eq!(*signed.signature(), sig);

        wallet.set_default_signer(a0).unwrap();
        let signed = NetworkWallet::<Ethereum>::sign_transaction(&wallet, tx.into()).await.unwrap();
        assert_eq!(*signed.signature(), sig);
        assert_eq!(*calls.lock().unwrap(), vec!["1", "0"]);
    }

    #[tokio::test]
    async fn derivable_signer_registration_is_atomic() {
        let a0 = address!("0000000000000000000000000000000000000001");
        let signer = MockDerivableSigner {
            paths: vec![("0".into(), a0)],
            calls: Arc::new(Mutex::new(vec![])),
            sig: test_signature(),
        };
        let mut wallet = EthereumWallet::default();
        assert!(wallet.register_derivable_signer(signer, ["0", "1"]).await.is_err());
        assert_eq!(NetworkWallet::<Ethereum>::signer_addresses(&wallet).count(), 0);
        assert!(!NetworkWallet::<Ethereum>::has_signer_for(&wallet, &a0));
    }

    #[tokio::test]
    async fn bulk_register_signers() {
        let a0 = address!("0000000000000000000000000000000000000001");
        let a1 = address!("0000000000000000000000000000000000000002");
        let a2 = address!("0000000000000000000000000000000000000003");
        let sig = test_signature();
        let mut wallet = EthereumWallet::default();
        wallet.register_signers([
            MockTxSigner { address: a0, sig },
            MockTxSigner { address: a1, sig },
        ]);
        assert!(NetworkWallet::<Ethereum>::has_signer_for(&wallet, &a0));
        assert!(NetworkWallet::<Ethereum>::has_signer_for(&wallet, &a1));

        let results: [Result<MockTxSigner, &str>; 3] = [
            Ok(MockTxSigner { address: a2, sig }),
            Err("failed derivation"),
            Ok(MockTxSigner { address: Address::ZERO, sig }),
        ];
        assert_eq!(wallet.try_register_signers(results), Err("failed derivation"));
        assert!(NetworkWallet::<Ethereum>::has_signer_for(&wallet, &a2));
        assert!(!NetworkWallet::<Ethereum>::has_signer_for(&wallet, &Address::ZERO));
        assert_eq!(NetworkWallet::<Ethereum>::signer_addresses(&wallet).count(), 3);
    }
}
