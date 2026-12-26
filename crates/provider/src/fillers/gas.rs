use std::{
    fmt::{self, Formatter},
    future::IntoFuture,
    sync::Arc,
};

use crate::{
    fillers::{FillerControlFlow, TxFiller},
    provider::SendableTx,
    utils::{Eip1559Estimation, Eip1559Estimator},
    Provider,
};
use alloy_eips::eip4844::BLOB_TX_MIN_BLOB_GASPRICE;
use alloy_json_rpc::RpcError;
use alloy_network::{Network, TransactionBuilder, TransactionBuilder4844};
use alloy_rpc_types_eth::BlockNumberOrTag;
use alloy_transport::TransportResult;
use futures::FutureExt;

/// An enum over the different types of gas fillable.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GasFillable {
    Legacy { gas_limit: u64, gas_price: u128 },
    Eip1559 { gas_limit: u64, estimate: Eip1559Estimation },
}

/// A [`TxFiller`] that populates gas related fields in transaction requests if
/// unset.
///
/// Gas related fields are gas_price, gas_limit, max_fee_per_gas
/// and max_priority_fee_per_gas. For EIP-4844 `max_fee_per_blob_gas`,
/// see [`BlobGasFiller`].
///
/// The layer fetches the estimations for these via the
/// [`Provider::get_gas_price`], [`Provider::estimate_gas`] and
/// [`Provider::estimate_eip1559_fees`] methods.
///
/// ## Note:
///
/// The layer will populate gas fields based on the following logic:
/// - if `gas_price` is set, it will process as a legacy tx (or EIP-2930 if `access_list` is also
///   set) and populate the `gas_limit` field if unset, and `gas_price` if unset for EIP-2930.
/// - if `access_list` is set but `gas_price` is not set, it will process as an EIP-1559 tx (which
///   can also have an access_list) and populate the `gas_limit`, `max_fee_per_gas` and
///   `max_priority_fee_per_gas` fields if unset.
/// - if `blob_sidecar` is set, it will process as an EIP-4844 tx and populate the `gas_limit`,
///   `max_fee_per_gas`, and `max_priority_fee_per_gas` fields if unset. The `max_fee_per_blob_gas`
///   is populated by [`BlobGasFiller`].
/// - Otherwise, it will process as a EIP-1559 tx and populate the `gas_limit`, `max_fee_per_gas`
///   and `max_priority_fee_per_gas` fields if unset.
/// - If the network does not support EIP-1559, it will fallback to the legacy tx and populate the
///   `gas_limit` and `gas_price` fields if unset. This fallback only triggers when the latest block
///   header has no base fee and the request sets neither `max_fee_per_gas` nor
///   `max_priority_fee_per_gas`. If one of them is set, filling fails with
///   [`RpcError::UnsupportedFeature`], because a legacy tx would drop that fee.
/// - If the filler was created with [`GasFiller::legacy`], it skips EIP-1559 estimation entirely
///   and fills missing legacy gas fields. If filling is needed and either EIP-1559 fee is set, it
///   returns a local usage error.
///
/// # Example
///
/// ```
/// # use alloy_network::{Ethereum};
/// # use alloy_rpc_types_eth::TransactionRequest;
/// # use alloy_provider::{ProviderBuilder, RootProvider, Provider};
/// # use alloy_signer_local::PrivateKeySigner;
/// # async fn test(url: url::Url) -> Result<(), Box<dyn std::error::Error>> {
/// let pk: PrivateKeySigner = "0x...".parse()?;
/// let provider = ProviderBuilder::<_, _, Ethereum>::default()
///     .with_gas_estimation()
///     .wallet(pk)
///     .connect_http(url);
///
/// provider.send_transaction(TransactionRequest::default()).await;
/// # Ok(())
/// # }
/// ```
#[non_exhaustive]
#[derive(Clone, Debug, Default)]
pub struct GasFiller {
    /// The eip1559 gas estimator to use.
    pub estimator: Eip1559Estimator,
    /// Whether to populate the legacy `gas_price` field instead of estimating EIP-1559
    /// fees, see [`GasFiller::legacy`].
    pub legacy: bool,
}

impl GasFiller {
    /// Creates a [`GasFiller`] that uses the given [`Eip1559Estimator`].
    pub const fn new(estimator: Eip1559Estimator) -> Self {
        Self { estimator, legacy: false }
    }

    /// Creates a [`GasFiller`] that fills legacy gas fields. If filling is needed, setting
    /// `max_fee_per_gas` or `max_priority_fee_per_gas` causes a local usage error.
    ///
    /// The default filler only falls back to legacy fees when the latest block header has no base
    /// fee. Chains that report a `baseFeePerGas` (typically `0`) in their headers but do not
    /// accept EIP-1559 transactions are not detected by that fallback, so legacy fees have to be
    /// opted into explicitly with this constructor.
    pub const fn legacy() -> Self {
        Self { estimator: Eip1559Estimator::Default, legacy: true }
    }

    async fn prepare_legacy<P, N>(
        &self,
        provider: &P,
        tx: &N::TransactionRequest,
    ) -> TransportResult<GasFillable>
    where
        P: Provider<N>,
        N: Network,
    {
        let gas_price_fut = tx.gas_price().map_or_else(
            || provider.get_gas_price().right_future(),
            |gas_price| async move { Ok(gas_price) }.left_future(),
        );

        let gas_limit_fut = tx.gas_limit().map_or_else(
            || provider.estimate_gas(tx.clone()).into_future().right_future(),
            |gas_limit| async move { Ok(gas_limit) }.left_future(),
        );

        let (gas_price, gas_limit) = futures::try_join!(gas_price_fut, gas_limit_fut)?;

        Ok(GasFillable::Legacy { gas_limit, gas_price })
    }

    async fn prepare_1559<P, N>(
        &self,
        provider: &P,
        tx: &N::TransactionRequest,
    ) -> TransportResult<GasFillable>
    where
        P: Provider<N>,
        N: Network,
    {
        let gas_limit_fut = tx.gas_limit().map_or_else(
            || provider.estimate_gas(tx.clone()).into_future().right_future(),
            |gas_limit| async move { Ok(gas_limit) }.left_future(),
        );

        let eip1559_fees_fut = if let (Some(max_fee_per_gas), Some(max_priority_fee_per_gas)) =
            (tx.max_fee_per_gas(), tx.max_priority_fee_per_gas())
        {
            async move { Ok(Eip1559Estimation { max_fee_per_gas, max_priority_fee_per_gas }) }
                .left_future()
        } else {
            provider.estimate_eip1559_fees_with(self.estimator.clone()).right_future()
        };

        let (gas_limit, estimate) = futures::try_join!(gas_limit_fut, eip1559_fees_fut)?;

        Ok(GasFillable::Eip1559 { gas_limit, estimate })
    }
}

impl<N: Network> TxFiller<N> for GasFiller {
    type Fillable = GasFillable;

    fn status(&self, tx: &<N as Network>::TransactionRequest) -> FillerControlFlow {
        // legacy and eip2930 tx
        if tx.gas_price().is_some() && tx.gas_limit().is_some() {
            return FillerControlFlow::Finished;
        }

        // eip1559
        if tx.max_fee_per_gas().is_some()
            && tx.max_priority_fee_per_gas().is_some()
            && tx.gas_limit().is_some()
        {
            return FillerControlFlow::Finished;
        }

        FillerControlFlow::Ready
    }

    fn fill_sync(&self, _tx: &mut SendableTx<N>) {}

    async fn prepare<P>(
        &self,
        provider: &P,
        tx: &<N as Network>::TransactionRequest,
    ) -> TransportResult<Self::Fillable>
    where
        P: Provider<N>,
    {
        let has_eip1559_fee =
            tx.max_fee_per_gas().is_some() || tx.max_priority_fee_per_gas().is_some();
        if self.legacy && has_eip1559_fee {
            return Err(RpcError::local_usage_str(
                "legacy gas filling is incompatible with max_fee_per_gas or max_priority_fee_per_gas",
            ));
        }

        if self.legacy || tx.gas_price().is_some() {
            self.prepare_legacy(provider, tx).await
        } else {
            match self.prepare_1559(provider, tx).await {
                // fallback to legacy
                Ok(estimate) => Ok(estimate),
                // A legacy transaction would drop a caller-set EIP-1559 fee.
                Err(RpcError::UnsupportedFeature(_)) if !has_eip1559_fee => {
                    self.prepare_legacy(provider, tx).await
                }
                Err(e) => Err(e),
            }
        }
    }

    async fn fill(
        &self,
        fillable: Self::Fillable,
        mut tx: SendableTx<N>,
    ) -> TransportResult<SendableTx<N>> {
        if let Some(builder) = tx.as_mut_builder() {
            match fillable {
                GasFillable::Legacy { gas_limit, gas_price } => {
                    builder.set_gas_limit(gas_limit);
                    builder.set_gas_price(gas_price);
                }
                GasFillable::Eip1559 { gas_limit, estimate } => {
                    builder.set_gas_limit(gas_limit);
                    // Keep caller-set fees and fill only the missing ones, ensuring the priority
                    // fee does not exceed the max fee. A caller-set priority fee replaces the
                    // estimated one in the max fee, keeping the estimated base fee headroom.
                    let tx_priority_fee = builder.max_priority_fee_per_gas();
                    let max_fee =
                        builder.max_fee_per_gas().unwrap_or_else(|| match tx_priority_fee {
                            Some(priority_fee) => estimate
                                .max_fee_per_gas
                                .saturating_sub(estimate.max_priority_fee_per_gas)
                                .saturating_add(priority_fee),
                            None => estimate.max_fee_per_gas,
                        });
                    let priority_fee = tx_priority_fee
                        .unwrap_or_else(|| estimate.max_priority_fee_per_gas.min(max_fee));
                    builder.set_max_fee_per_gas(max_fee);
                    builder.set_max_priority_fee_per_gas(priority_fee);
                }
            }
        };
        Ok(tx)
    }
}

/// An estimator function for blob gas fees.
pub type BlobGasEstimatorFunction = fn(u128, &[f64]) -> u128;

/// A trait responsible for estimating blob gas values
pub trait BlobGasEstimatorFn: Send + Sync + Unpin {
    /// Estimates the blob gas fee given the base fee per blob gas
    /// and the blob gas usage ratio.
    fn estimate(&self, base_fee_per_blob_gas: u128, blob_gas_used_ratio: &[f64]) -> u128;
}

/// Blob Gas estimator variants
#[derive(Default, Clone)]
pub enum BlobGasEstimator {
    /// Uses the builtin estimator
    #[default]
    Default,
    /// Uses a custom estimator
    Custom(Arc<dyn BlobGasEstimatorFn>),
}

impl BlobGasEstimator {
    /// Creates a new estimator from a closure
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(u128, &[f64]) -> u128 + Send + Sync + Unpin + 'static,
    {
        Self::new_estimator(f)
    }

    /// Creates a new estimate fn
    pub fn new_estimator<F: BlobGasEstimatorFn + 'static>(f: F) -> Self {
        Self::Custom(Arc::new(f))
    }

    /// Create a custom estimator
    pub fn custom<F>(f: F) -> Self
    where
        F: Fn(u128, &[f64]) -> u128 + Send + Sync + Unpin + 'static,
    {
        Self::Custom(Arc::new(f))
    }

    /// Create a scaled estimator
    pub fn scaled(scale: u128) -> Self {
        Self::custom(move |base_fee, _| base_fee.saturating_mul(scale))
    }

    /// Estimates the blob gas fee given the base fee per blob gas
    /// and the blob gas usage ratio.
    pub fn estimate(&self, base_fee_per_blob_gas: u128, blob_gas_used_ratio: &[f64]) -> u128 {
        match self {
            Self::Default => base_fee_per_blob_gas,
            Self::Custom(val) => val.estimate(base_fee_per_blob_gas, blob_gas_used_ratio),
        }
    }
}

impl<F> BlobGasEstimatorFn for F
where
    F: Fn(u128, &[f64]) -> u128 + Send + Sync + Unpin,
{
    fn estimate(&self, base_fee_per_blob_gas: u128, blob_gas_used_ratio: &[f64]) -> u128 {
        (self)(base_fee_per_blob_gas, blob_gas_used_ratio)
    }
}

impl fmt::Debug for BlobGasEstimator {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlobGasEstimator")
            .field(
                "estimator",
                &match self {
                    Self::Default => "default",
                    Self::Custom(_) => "custom",
                },
            )
            .finish()
    }
}

/// Filler for the `max_fee_per_blob_gas` field in blob transactions.
///
/// Estimated fees are clamped to at least [`BLOB_TX_MIN_BLOB_GASPRICE`].
#[derive(Clone, Debug, Default)]
pub struct BlobGasFiller {
    /// The blob gas estimator to use.
    pub estimator: BlobGasEstimator,
}

impl<N: Network> TxFiller<N> for BlobGasFiller
where
    N::TransactionRequest: TransactionBuilder4844,
{
    type Fillable = u128;

    fn status(&self, tx: &<N as Network>::TransactionRequest) -> FillerControlFlow {
        // Nothing to fill if no blob sidecar is present or `max_fee_per_blob_gas` is already set
        // to a valid value.
        if !tx.has_blob_sidecar()
            || tx.max_fee_per_blob_gas().is_some_and(|gas| gas >= BLOB_TX_MIN_BLOB_GASPRICE)
        {
            return FillerControlFlow::Finished;
        }

        FillerControlFlow::Ready
    }

    fn fill_sync(&self, _tx: &mut SendableTx<N>) {}

    async fn prepare<P>(
        &self,
        provider: &P,
        tx: &<N as Network>::TransactionRequest,
    ) -> TransportResult<Self::Fillable>
    where
        P: Provider<N>,
    {
        if let Some(max_fee_per_blob_gas) = tx.max_fee_per_blob_gas() {
            if max_fee_per_blob_gas >= BLOB_TX_MIN_BLOB_GASPRICE {
                return Ok(max_fee_per_blob_gas);
            }
        }

        // Fetch the latest fee_history
        let fee_history = provider.get_fee_history(2, BlockNumberOrTag::Latest, &[]).await?;

        let base_fee_per_blob_gas =
            fee_history.base_fee_per_blob_gas.last().ok_or(RpcError::NullResp).copied()?;

        let blob_gas_used_ratio = fee_history.blob_gas_used_ratio;

        // The final estimate, including custom estimator output, must satisfy `status`'s floor.
        Ok(self
            .estimator
            .estimate(base_fee_per_blob_gas, &blob_gas_used_ratio)
            .max(BLOB_TX_MIN_BLOB_GASPRICE))
    }

    async fn fill(
        &self,
        fillable: Self::Fillable,
        mut tx: SendableTx<N>,
    ) -> TransportResult<SendableTx<N>> {
        if let Some(builder) = tx.as_mut_builder() {
            builder.set_max_fee_per_blob_gas(fillable);
        }
        Ok(tx)
    }
}

#[cfg(feature = "reqwest")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderBuilder;
    use alloy_consensus::Transaction;
    use alloy_eips::{
        eip4844::{Blob, BlobTransactionSidecar, Bytes48, DATA_GAS_PER_BLOB},
        eip7594::BlobTransactionSidecarEip7594,
    };
    use alloy_network::Ethereum;
    use alloy_primitives::{address, U256};
    use alloy_rpc_types_eth::{Block, FeeHistory, TransactionRequest};
    use std::time::Duration;

    #[tokio::test]
    async fn no_gas_price_or_limit() {
        let provider = ProviderBuilder::new().connect_anvil_with_wallet();

        // GasEstimationLayer requires chain_id to be set to handle EIP-1559 tx
        let tx = TransactionRequest {
            value: Some(U256::from(100)),
            to: Some(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045").into()),
            chain_id: Some(31337),
            ..Default::default()
        };

        let tx = provider.send_transaction(tx).await.unwrap();

        let receipt = tx.get_receipt().await.unwrap();

        assert_eq!(receipt.effective_gas_price, 1_000_000_001);
        assert_eq!(receipt.gas_used, 21000);
    }

    #[tokio::test]
    async fn no_gas_limit() {
        let provider = ProviderBuilder::new().connect_anvil_with_wallet();

        let gas_price = provider.get_gas_price().await.unwrap();
        let tx = TransactionRequest {
            value: Some(U256::from(100)),
            to: Some(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045").into()),
            gas_price: Some(gas_price),
            ..Default::default()
        };

        let tx = provider.send_transaction(tx).await.unwrap();

        let receipt = tx.get_receipt().await.unwrap();

        assert_eq!(receipt.gas_used, 21000);
    }

    async fn assert_blob_gas_filled(max_fee_per_blob_gas: Option<u128>) {
        // Anvil does not validate blobs when it impersonates, so neither side loads the trusted
        // setup, which takes seconds.
        let provider = ProviderBuilder::new()
            .connect_anvil_with_wallet_and_config(|anvil| anvil.auto_impersonate())
            .unwrap();
        let sidecar =
            BlobTransactionSidecar::new(vec![Blob::ZERO], vec![Bytes48::ZERO], vec![Bytes48::ZERO]);

        let tx = TransactionRequest {
            to: Some(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045").into()),
            max_fee_per_blob_gas,
            sidecar: Some(sidecar.into()),
            ..Default::default()
        };

        let tx = provider.send_transaction(tx).await.unwrap();

        // Without blob validation, anvil accepts versioned hashes with a wrong version byte, but
        // never mines the transaction.
        let receipt = tx.with_timeout(Some(Duration::from_secs(10))).get_receipt().await.unwrap();

        let tx = provider.get_transaction_by_hash(receipt.transaction_hash).await.unwrap().unwrap();

        assert!(tx.max_fee_per_blob_gas().unwrap() >= BLOB_TX_MIN_BLOB_GASPRICE);
        assert_eq!(receipt.gas_used, 21000);
        assert_eq!(
            receipt.blob_gas_used.expect("Expected to be EIP-4844 transaction"),
            DATA_GAS_PER_BLOB
        );
    }

    #[tokio::test]
    async fn no_max_fee_per_blob_gas() {
        assert_blob_gas_filled(None).await;
    }

    #[tokio::test]
    async fn zero_max_fee_per_blob_gas() {
        assert_blob_gas_filled(Some(0)).await;
    }

    #[tokio::test]
    async fn legacy_filler_skips_eip1559() {
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .filler(GasFiller::legacy())
            .with_simple_nonce_management()
            .fetch_chain_id()
            .connect_anvil_with_wallet();

        let tx = TransactionRequest {
            value: Some(U256::from(100)),
            to: Some(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045").into()),
            ..Default::default()
        };

        let SendableTx::Envelope(envelope) = provider.fill(tx).await.unwrap() else {
            panic!("expected a signed envelope");
        };
        assert!(envelope.is_legacy());
    }

    #[tokio::test]
    async fn legacy_filler_rejects_eip1559_fees() {
        let asserter = alloy_transport::mock::Asserter::new();
        asserter.push_success(&U256::from(200));
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .with_legacy_gas_estimation()
            .connect_mocked_client(asserter.clone());

        for (max_fee_per_gas, max_priority_fee_per_gas) in [(Some(100), None), (None, Some(100))] {
            let tx = TransactionRequest {
                gas: Some(21_000),
                max_fee_per_gas,
                max_priority_fee_per_gas,
                ..Default::default()
            };
            let err = provider.fill(tx).await.unwrap_err();
            assert!(err.is_local_usage_error(), "{err}");
        }
        assert!(asserter.requests().is_empty());
    }

    #[tokio::test]
    async fn legacy_filler_requires_gas_limit_with_eip1559_fees() {
        let asserter = alloy_transport::mock::Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .with_legacy_gas_estimation()
            .connect_mocked_client(asserter.clone());
        let tx = TransactionRequest {
            max_fee_per_gas: Some(100),
            max_priority_fee_per_gas: Some(2),
            ..Default::default()
        };

        let err = provider.fill(tx.clone()).await.unwrap_err();
        assert!(err.is_local_usage_error(), "{err}");

        let tx = tx.gas_limit(21_000);
        let filled = provider.fill(tx.clone()).await.unwrap();
        assert_eq!(filled.as_builder(), Some(&tx));
        assert!(asserter.requests().is_empty());
    }

    async fn fill_eip1559_fees(
        max_fee_per_gas: Option<u128>,
        max_priority_fee_per_gas: Option<u128>,
    ) -> (u128, Option<u128>) {
        let estimator = Eip1559Estimator::new(|_, _| Eip1559Estimation {
            max_fee_per_gas: 3_000_000_000,
            max_priority_fee_per_gas: 1_000_000_000,
        });
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .filler(GasFiller::new(estimator))
            .with_simple_nonce_management()
            .fetch_chain_id()
            .connect_anvil_with_wallet();

        let tx = TransactionRequest {
            value: Some(U256::from(100)),
            to: Some(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045").into()),
            gas: Some(21000),
            max_fee_per_gas,
            max_priority_fee_per_gas,
            ..Default::default()
        };

        let SendableTx::Envelope(envelope) = provider.fill(tx).await.unwrap() else {
            panic!("expected a signed envelope");
        };
        (envelope.max_fee_per_gas(), envelope.max_priority_fee_per_gas())
    }

    #[tokio::test]
    async fn keeps_max_fee_per_gas() {
        assert_eq!(
            fill_eip1559_fees(Some(5_000_000_000), None).await,
            (5_000_000_000, Some(1_000_000_000))
        );
        // The estimated priority fee is clamped to the caller's max fee.
        assert_eq!(
            fill_eip1559_fees(Some(500_000_000), None).await,
            (500_000_000, Some(500_000_000))
        );
    }

    #[tokio::test]
    async fn keeps_max_priority_fee_per_gas() {
        // The caller's priority fee replaces the estimated one in the max fee.
        assert_eq!(
            fill_eip1559_fees(None, Some(2_000_000_000)).await,
            (4_000_000_000, Some(2_000_000_000))
        );
        assert_eq!(
            fill_eip1559_fees(None, Some(4_000_000_000)).await,
            (6_000_000_000, Some(4_000_000_000))
        );
    }

    #[tokio::test]
    async fn no_legacy_fallback_with_eip1559_fee() {
        let asserter = alloy_transport::mock::Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());
        let fee_history = FeeHistory {
            oldest_block: 1,
            base_fee_per_gas: vec![0, 0],
            gas_used_ratio: vec![0.5],
            reward: Some(vec![vec![0]]),
            ..Default::default()
        };

        for (max_fee_per_gas, max_priority_fee_per_gas) in [(Some(1), None), (None, Some(1))] {
            // The latest block has no base fee, so EIP-1559 estimation is unsupported.
            asserter.push_success(&fee_history);
            asserter.push_success(&<Block>::default());
            let tx = TransactionRequest {
                gas: Some(21000),
                max_fee_per_gas,
                max_priority_fee_per_gas,
                ..Default::default()
            };

            let err =
                <GasFiller as TxFiller<Ethereum>>::prepare(&GasFiller::default(), &provider, &tx)
                    .await
                    .unwrap_err();
            assert!(matches!(err, RpcError::UnsupportedFeature(_)), "{err:?}");
        }
    }

    #[test]
    fn eip7594_sidecar_marks_blob_gas_filler_ready() {
        let tx = TransactionRequest {
            sidecar: Some(BlobTransactionSidecarEip7594::default().into()),
            ..Default::default()
        };

        assert_eq!(
            <BlobGasFiller as TxFiller<Ethereum>>::status(&BlobGasFiller::default(), &tx),
            FillerControlFlow::Ready
        );
    }

    #[tokio::test]
    async fn blob_gas_estimate_is_floored() {
        let tx = TransactionRequest {
            sidecar: Some(BlobTransactionSidecar::default().into()),
            ..Default::default()
        };
        let fee_history = FeeHistory { base_fee_per_blob_gas: vec![0, 0], ..Default::default() };

        for (estimator, expected) in [
            (BlobGasEstimator::default(), BLOB_TX_MIN_BLOB_GASPRICE),
            (BlobGasEstimator::new(|_, _| 0), BLOB_TX_MIN_BLOB_GASPRICE),
            (BlobGasEstimator::new(|_, _| 42), 42),
        ] {
            let asserter = alloy_transport::mock::Asserter::new();
            let provider = ProviderBuilder::new()
                .disable_recommended_fillers()
                .with_blob_gas_estimator(estimator)
                .connect_mocked_client(asserter.clone());
            // A second `eth_feeHistory` request fails, so `status` must accept the filled fee.
            asserter.push_success(&fee_history);

            let filled = provider.fill(tx.clone()).await.unwrap();
            assert_eq!(filled.as_builder().unwrap().max_fee_per_blob_gas(), Some(expected));
        }
    }
}
