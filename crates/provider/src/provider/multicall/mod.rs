//! A Multicall Builder

use crate::{PendingTransactionBuilder, Provider};
use alloy_network::{Network, TransactionBuilder};
use alloy_primitives::{address, Address, BlockNumber, Bytes, B256, U256};
use alloy_rpc_types_eth::{state::StateOverride, BlockId, TransactionInputKind};
use alloy_sol_types::SolCall;
use alloy_transport::TransportErrorKind;
use bindings::IMulticall3::{
    blockAndAggregateCall, blockAndAggregateReturn, tryBlockAndAggregateCall,
    tryBlockAndAggregateReturn, Call, Call3, Call3Value,
};

/// Multicall bindings
pub mod bindings;
use crate::provider::multicall::bindings::IMulticall3::{
    aggregate3Call, aggregate3ValueCall, aggregateCall, getBasefeeCall, getBlockHashCall,
    getBlockNumberCall, getChainIdCall, getCurrentBlockCoinbaseCall, getCurrentBlockDifficultyCall,
    getCurrentBlockGasLimitCall, getCurrentBlockTimestampCall, getEthBalanceCall,
    getLastBlockHashCall, tryAggregateCall,
};

mod inner_types;
pub use inner_types::{
    CallInfoTrait, CallItem, CallItemBuilder, Dynamic, Failure, MulticallError, MulticallItem,
    Nested, Result,
};

mod tuple;
use tuple::TuplePush;
pub use tuple::{CallDecoder, CallTuple, Empty};

/// Default address for the Multicall3 contract on most chains. See: <https://github.com/mds1/multicall>
pub const MULTICALL3_ADDRESS: Address = address!("0xcA11bde05977b3631167028862bE2a173976CA11");

/// Default address for the ArbSys precompile on arbitrum rollups. See: <https://docs.arbitrum.io/build-decentralized-apps/precompiles/reference#arbsys>
pub const ARB_SYS_ADDRESS: Address = address!("0x0000000000000000000000000000000000000064");

/// A Multicall3 builder
///
/// This builder implements a simple API interface to build and execute multicalls using the
/// [`IMultiCall3`](crate::bindings::IMulticall3) contract which is available on 270+
/// chains.
///
/// # Examples
///
/// ```ignore (missing alloy-contract)
/// use alloy_primitives::address;
/// use alloy_provider::{MulticallBuilder, Provider, ProviderBuilder};
/// use alloy_sol_types::sol;
///
/// sol! {
///     #[sol(rpc)]
///     #[derive(Debug, PartialEq)]
///     interface ERC20 {
///         function totalSupply() external view returns (uint256 totalSupply);
///         function balanceOf(address owner) external view returns (uint256 balance);
///     }
/// }
///
/// #[tokio::main]
/// async fn main() {
///     let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
///     let provider =
///         ProviderBuilder::new().connect_http("https://eth.merkle.io".parse().unwrap());
///     let erc20 = ERC20::new(weth, &provider);
///
///     let ts_call = erc20.totalSupply();
///     let balance_call = erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045"));
///
///     let multicall = provider.multicall().add(ts_call).add(balance_call);
///
///     let (total_supply, balance) = multicall.aggregate().await.unwrap();
///     println!("Total Supply: {total_supply}, Balance: {balance}");
///
///     // Or dynamically:
///     let mut dynamic_multicall = provider.multicall().dynamic();
///     let addresses = vec![
///         address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045"),
///         address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96046"),
///     ];
///     for &address in &addresses {
///         dynamic_multicall = dynamic_multicall.add_dynamic(erc20.balanceOf(address));
///     }
///     let balances: Vec<_> = dynamic_multicall.aggregate().await.unwrap();
///     println!("Balances: {:#?}", balances);
/// }
/// ```
#[derive(Debug)]
pub struct MulticallBuilder<T: CallTuple, P: Provider<N>, N: Network> {
    /// Batched calls
    calls: Vec<Call3Value>,
    /// The provider to use
    provider: P,
    /// The [`BlockId`] to use for the call
    block: Option<BlockId>,
    /// The [`StateOverride`] for the call
    state_override: Option<StateOverride>,
    /// This is the address of the [`IMulticall3`](crate::bindings::IMulticall3)
    /// contract.
    ///
    /// By default it is set to [`MULTICALL3_ADDRESS`].
    address: Address,
    /// The input kind supported by this builder
    input_kind: TransactionInputKind,
    _pd: std::marker::PhantomData<(T, N)>,
}

impl<P, N> MulticallBuilder<Empty, P, N>
where
    P: Provider<N>,
    N: Network,
{
    /// Instantiate a new [`MulticallBuilder`]
    pub fn new(provider: P) -> Self {
        Self {
            calls: Vec::new(),
            provider,
            _pd: Default::default(),
            block: None,
            state_override: None,
            address: MULTICALL3_ADDRESS,
            input_kind: TransactionInputKind::default(),
        }
    }

    /// Converts an empty [`MulticallBuilder`] into a dynamic one
    pub fn dynamic<D: SolCall + 'static>(self) -> MulticallBuilder<Dynamic<D>, P, N> {
        MulticallBuilder {
            calls: self.calls,
            provider: self.provider,
            block: self.block,
            state_override: self.state_override,
            address: self.address,
            input_kind: self.input_kind,
            _pd: Default::default(),
        }
    }

    /// Converts an empty [`MulticallBuilder`] into a dynamic nested one.
    ///
    /// This is the "tuple nested inside a dynamic multicall" shape: each entry added via
    /// [`add_nested_dynamic`](MulticallBuilder::add_nested_dynamic) is an inner builder sharing the
    /// same [`CallTuple`] `Inner`, and [`aggregate`](MulticallBuilder::aggregate) returns a
    /// `Vec<Inner::SuccessReturns>` (e.g. `Vec<(A, B)>`).
    ///
    /// ```ignore
    /// let results: Vec<(totalSupplyReturn, balanceOfReturn)> = provider
    ///     .multicall()
    ///     .dynamic_nested()
    ///     .extend_nested_dynamic(
    ///         tokens.iter().map(|t| provider.multicall().add(t.totalSupply()).add(t.balanceOf(owner))),
    ///         false,
    ///     )
    ///     .aggregate()
    ///     .await?;
    /// ```
    ///
    /// For the inverse shape (`(Vec<A>, Vec<B>)`), use
    /// [`add_nested`](MulticallBuilder::add_nested).
    pub fn dynamic_nested<Inner: CallTuple + 'static>(
        self,
    ) -> MulticallBuilder<Dynamic<Nested<Inner>>, P, N> {
        MulticallBuilder {
            calls: self.calls,
            provider: self.provider,
            block: self.block,
            state_override: self.state_override,
            address: self.address,
            input_kind: self.input_kind,
            _pd: Default::default(),
        }
    }
}

impl<D: SolCall + 'static, P, N> MulticallBuilder<Dynamic<D>, P, N>
where
    P: Provider<N>,
    N: Network,
{
    /// Instantiate a new [`MulticallBuilder`] that restricts the calls to a specific call type.
    ///
    /// Multicalls made using this builder return a vector of the decoded return values.
    ///
    /// An example would be trying to fetch multiple ERC20 balances of an address.
    ///
    /// This is equivalent to `provider.multicall().dynamic()`.
    ///
    /// # Examples
    ///
    /// ```ignore (missing alloy-contract)
    /// use alloy_primitives::address;
    /// use alloy_provider::{MulticallBuilder, Provider, ProviderBuilder};
    /// use alloy_sol_types::sol;
    ///
    /// sol! {
    ///     #[sol(rpc)]
    ///     #[derive(Debug, PartialEq)]
    ///     interface ERC20 {
    ///         function balanceOf(address owner) external view returns (uint256 balance);
    ///     }
    /// }
    ///
    /// #[tokio::main]
    /// async fn main() {
    ///    let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
    ///    let usdc = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
    ///     
    ///    let provider = ProviderBuilder::new().connect_http("https://eth.merkle.io".parse().unwrap());
    ///    let weth = ERC20::new(weth, &provider);
    ///    let usdc = ERC20::new(usdc, &provider);
    ///
    ///    let owner = address!("0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045");
    ///
    ///    let mut erc20_balances = MulticallBuilder::new_dynamic(provider);
    ///    // Or:
    ///    let mut erc20_balances = provider.multicall().dynamic();
    ///
    ///    for token in &[weth, usdc] {
    ///        erc20_balances = erc20_balances.add_dynamic(token.balanceOf(owner));
    ///    }
    ///
    ///    let balances: Vec<ERC20::balanceOfReturn> = erc20_balances.aggregate().await.unwrap();
    ///
    ///    let weth_bal = &balances[0];
    ///    let usdc_bal = &balances[1];
    ///    println!("WETH Balance: {:?}, USDC Balance: {:?}", weth_bal, usdc_bal);
    /// }
    pub fn new_dynamic(provider: P) -> Self {
        MulticallBuilder::new(provider).dynamic()
    }

    /// Add a dynamic call to the builder
    ///
    /// The call will have `allowFailure` set to `false`. To allow failure, use
    /// [`Self::add_call_dynamic`], potentially converting a [`MulticallItem`] to a fallible
    /// [`CallItem`] with [`MulticallItem::into_call`].
    pub fn add_dynamic(mut self, item: impl MulticallItem<Decoder = D>) -> Self {
        let call: CallItem<D> = item.into();

        self.calls.push(call.to_call3_value());
        self
    }

    /// Add a dynamic [`CallItem`] to the builder
    pub fn add_call_dynamic(mut self, call: CallItem<D>) -> Self {
        self.calls.push(call.to_call3_value());
        self
    }

    /// Extend the builder with a sequence of calls
    pub fn extend(
        mut self,
        items: impl IntoIterator<Item = impl MulticallItem<Decoder = D>>,
    ) -> Self {
        for item in items {
            self = self.add_dynamic(item);
        }
        self
    }

    /// Extend the builder with a sequence of [`CallItem`]s
    pub fn extend_calls(mut self, calls: impl IntoIterator<Item = CallItem<D>>) -> Self {
        for call in calls {
            self = self.add_call_dynamic(call);
        }
        self
    }
}

impl<Inner, P, N> MulticallBuilder<Dynamic<Nested<Inner>>, P, N>
where
    Inner: CallTuple + 'static,
    P: Provider<N>,
    N: Network,
{
    /// Add a nested multicall to the dynamic builder.
    ///
    /// The `inner` builder's calls are encoded as one `aggregate3` call targeting its `address`
    /// (which must be a Multicall3-compatible contract). All entries must share the same `Inner`
    /// tuple. The `inner` builder's `block` and `state_override` are ignored.
    ///
    /// ## Failures
    ///
    /// - An inner call that does not allow failure makes the inner `aggregate3` revert, so the
    ///   whole nested call fails. On the outer [`aggregate3`](MulticallBuilder::aggregate3) and
    ///   [`aggregate3_value`](MulticallBuilder::aggregate3_value) paths, `allow_failure` decides
    ///   whether that reverts the whole outer multicall (`false`) or is reported as `Err(Failure {
    ///   idx })` with this entry's outer index (`true`). The outer `aggregate` path always reverts,
    ///   and `tryAggregate` uses its `require_success` instead.
    /// - Inner calls that allow failure (e.g. `inner.add_call(call.into_call(true))`) do not revert
    ///   the inner batch. On the outer `aggregate3` path they show up as [`Failure`]s with their
    ///   inner index. On the outer [`aggregate`](MulticallBuilder::aggregate) path, any such
    ///   failure makes the whole result [`MulticallError::CallFailed`].
    ///
    /// # Panics
    ///
    /// Panics if any of the `inner` builder's calls carry a non-zero `value` (nested payable calls
    /// are not supported).
    pub fn add_nested_dynamic<IP: Provider<N>>(
        mut self,
        inner: MulticallBuilder<Inner, IP, N>,
        allow_failure: bool,
    ) -> Self {
        assert!(
            inner.calls.iter().all(|c| c.value.is_zero()),
            "nested multicall builders do not support payable/value calls"
        );
        self.calls.push(Call3Value {
            target: inner.address,
            allowFailure: allow_failure,
            value: U256::ZERO,
            callData: inner.to_aggregate3_call().abi_encode().into(),
        });
        self
    }

    /// Extend the dynamic builder with a sequence of nested multicalls, each added with the given
    /// `allow_failure`. See [`add_nested_dynamic`](MulticallBuilder::add_nested_dynamic).
    pub fn extend_nested_dynamic<IP: Provider<N>>(
        mut self,
        inners: impl IntoIterator<Item = MulticallBuilder<Inner, IP, N>>,
        allow_failure: bool,
    ) -> Self {
        for inner in inners {
            self = self.add_nested_dynamic(inner, allow_failure);
        }
        self
    }
}

impl<T, P, N> MulticallBuilder<T, &P, N>
where
    T: CallTuple,
    P: Provider<N> + Clone,
    N: Network,
{
    /// Clones the underlying provider and returns a new [`MulticallBuilder`].
    pub fn with_cloned_provider(&self) -> MulticallBuilder<Empty, P, N> {
        MulticallBuilder {
            calls: Vec::new(),
            provider: self.provider.clone(),
            block: None,
            state_override: None,
            address: MULTICALL3_ADDRESS,
            input_kind: TransactionInputKind::default(),
            _pd: Default::default(),
        }
    }
}

impl<T, P, N> MulticallBuilder<T, P, N>
where
    T: CallTuple,
    P: Provider<N>,
    N: Network,
{
    /// Set the address of the multicall3 contract
    ///
    /// Default is [`MULTICALL3_ADDRESS`].
    pub const fn address(mut self, address: Address) -> Self {
        self.address = address;
        self
    }

    /// Sets the block to be used for the call.
    pub const fn block(mut self, block: BlockId) -> Self {
        self.block = Some(block);
        self
    }

    /// Set the state overrides for the call.
    pub fn overrides(mut self, state_override: impl Into<StateOverride>) -> Self {
        self.state_override = Some(state_override.into());
        self
    }

    /// Appends a [`SolCall`] to the stack.
    ///
    /// The call will have `allowFailure` set to `false`. To allow failure, use [`Self::add_call`],
    /// potentially converting a [`MulticallItem`] to a fallible [`CallItem`] with
    /// [`MulticallItem::into_call`].
    #[expect(clippy::should_implement_trait)]
    pub fn add<Item: MulticallItem>(self, item: Item) -> MulticallBuilder<T::Pushed, P, N>
    where
        Item::Decoder: 'static,
        T: TuplePush<Item::Decoder>,
        <T as TuplePush<Item::Decoder>>::Pushed: CallTuple,
    {
        let call: CallItem<Item::Decoder> = item.into();
        self.add_call(call)
    }

    /// Appends a [`CallItem`] to the stack.
    pub fn add_call<D>(mut self, call: CallItem<D>) -> MulticallBuilder<T::Pushed, P, N>
    where
        D: SolCall + 'static,
        T: TuplePush<D>,
        <T as TuplePush<D>>::Pushed: CallTuple,
    {
        self.calls.push(call.to_call3_value());
        MulticallBuilder {
            calls: self.calls,
            provider: self.provider,
            block: self.block,
            state_override: self.state_override,
            address: self.address,
            input_kind: self.input_kind,
            _pd: Default::default(),
        }
    }

    /// Appends a nested multicall to the stack.
    ///
    /// The `inner` builder's calls are encoded as one `aggregate3` call, so the nested result
    /// becomes one entry of the outer tuple (e.g. nesting two dynamic multicalls yields
    /// `(Vec<A>, Vec<B>)`).
    ///
    /// The `inner` builder's `block` and `state_override` are ignored; its `address` is used as the
    /// nested call target and must be a Multicall3-compatible contract.
    ///
    /// ## Failures
    ///
    /// - An inner call that does not allow failure makes the inner `aggregate3` revert, so the
    ///   whole nested call fails. On the outer [`aggregate3`](MulticallBuilder::aggregate3) and
    ///   [`aggregate3_value`](MulticallBuilder::aggregate3_value) paths, `allow_failure` decides
    ///   whether that reverts the whole outer multicall (`false`) or is reported as `Err(Failure {
    ///   idx })` with this entry's outer index (`true`). The outer `aggregate` path always reverts,
    ///   and `tryAggregate` uses its `require_success` instead.
    /// - Inner calls that allow failure (e.g. `inner.add_call(call.into_call(true))`) do not revert
    ///   the inner batch. On the outer `aggregate3` path they show up as [`Failure`]s with their
    ///   inner index. On the outer [`aggregate`](MulticallBuilder::aggregate) path, any such
    ///   failure makes the whole result [`MulticallError::CallFailed`].
    ///
    /// # Panics
    ///
    /// Panics if any of the `inner` builder's calls carry a non-zero `value` (nested payable calls
    /// are not supported).
    pub fn add_nested<InnerT, IP>(
        mut self,
        inner: MulticallBuilder<InnerT, IP, N>,
        allow_failure: bool,
    ) -> MulticallBuilder<T::Pushed, P, N>
    where
        InnerT: CallTuple + 'static,
        IP: Provider<N>,
        T: TuplePush<Nested<InnerT>>,
        <T as TuplePush<Nested<InnerT>>>::Pushed: CallTuple,
    {
        assert!(
            inner.calls.iter().all(|c| c.value.is_zero()),
            "nested multicall builders do not support payable/value calls"
        );
        self.calls.push(Call3Value {
            target: inner.address,
            allowFailure: allow_failure,
            value: U256::ZERO,
            callData: inner.to_aggregate3_call().abi_encode().into(),
        });
        MulticallBuilder {
            calls: self.calls,
            provider: self.provider,
            block: self.block,
            state_override: self.state_override,
            address: self.address,
            input_kind: self.input_kind,
            _pd: Default::default(),
        }
    }
    /// Creates the [`aggregate3ValueCall`]
    fn to_aggregate3_value_call(&self) -> aggregate3ValueCall {
        aggregate3ValueCall { calls: self.calls.to_vec() }
    }

    fn total_value(&self) -> Result<U256> {
        self.calls.iter().try_fold(U256::ZERO, |acc, call| {
            acc.checked_add(call.value).ok_or_else(|| {
                MulticallError::TransportError(TransportErrorKind::custom_str(
                    "total value of aggregate3Value calls overflows U256",
                ))
            })
        })
    }

    /// Creates the [`blockAndAggregateCall`]
    fn to_block_and_aggregate_call(&self) -> blockAndAggregateCall {
        let calls = self
            .calls
            .iter()
            .map(|c| Call { target: c.target, callData: c.callData.clone() })
            .collect::<Vec<_>>();
        blockAndAggregateCall { calls }
    }

    /// Creates the [`tryBlockAndAggregateCall`]
    fn to_try_block_and_aggregate_call(&self, require_success: bool) -> tryBlockAndAggregateCall {
        let calls = self
            .calls
            .iter()
            .map(|c| Call { target: c.target, callData: c.callData.clone() })
            .collect::<Vec<_>>();
        tryBlockAndAggregateCall { requireSuccess: require_success, calls }
    }

    /// Calls the `aggregate` function
    ///
    /// Requires that all calls succeed, else reverts.
    ///
    /// ## Solidity Function Signature
    ///
    /// ```ignore
    /// sol! {
    ///     function aggregate(Call[] memory calls) external returns (uint256 blockNumber, bytes[] memory returnData);
    /// }
    /// ```
    ///
    /// ## Returns
    ///
    /// - `returnData`: A tuple of the decoded return values for the calls
    ///
    /// One can obtain the block context such as block number and block hash by using the
    /// [MulticallBuilder::block_and_aggregate] function.
    ///
    /// # Examples
    ///
    /// ```ignore (missing alloy-contract)
    /// use alloy_primitives::address;
    /// use alloy_provider::{MulticallBuilder, Provider, ProviderBuilder};
    /// use alloy_sol_types::sol;
    ///
    /// sol! {
    ///     #[sol(rpc)]
    ///     #[derive(Debug, PartialEq)]
    ///     interface ERC20 {
    ///         function totalSupply() external view returns (uint256 totalSupply);
    ///         function balanceOf(address owner) external view returns (uint256 balance);
    ///     }
    /// }
    ///
    /// #[tokio::main]
    /// async fn main() {
    ///     let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
    ///     let provider = ProviderBuilder::new().connect_http("https://eth.merkle.io".parse().unwrap());
    ///     let erc20 = ERC20::new(weth, &provider);
    ///
    ///     let ts_call = erc20.totalSupply();
    ///     let balance_call = erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045"));
    ///
    ///     let multicall = provider.multicall().add(ts_call).add(balance_call);
    ///
    ///     let (total_supply, balance) = multicall.aggregate().await.unwrap();
    ///
    ///     println!("Total Supply: {:?}, Balance: {:?}", total_supply, balance);
    /// }
    /// ```
    pub async fn aggregate(&self) -> Result<T::SuccessReturns> {
        let output = self.build_and_call(self.to_aggregate_call(), None).await?;
        T::decode_returns(&output.returnData)
    }

    /// Sends the `aggregate` function as a transaction.
    pub async fn send_aggregate(&self) -> Result<PendingTransactionBuilder<N>> {
        self.build_and_send(self.to_aggregate_call(), None).await
    }

    /// Encodes the calls for the `aggregate` function and returns the populated transaction
    /// request.
    pub fn to_aggregate_request(&self) -> N::TransactionRequest {
        self.build_request(self.to_aggregate_call(), None)
    }

    /// Creates the [`aggregate3Call`].
    fn to_aggregate_call(&self) -> aggregateCall {
        let calls = self
            .calls
            .iter()
            .map(|c| Call { target: c.target, callData: c.callData.clone() })
            .collect::<Vec<_>>();
        aggregateCall { calls }
    }

    /// Call the `tryAggregate` function
    ///
    /// Allows for calls to fail by setting `require_success` to false.
    ///
    /// ## Solidity Function Signature
    ///
    /// ```ignore
    /// sol! {
    ///     function tryAggregate(bool requireSuccess, Call[] calldata calls) external payable returns (Result[] memory returnData);
    /// }
    /// ```
    ///
    /// ## Returns
    ///
    /// - A tuple of the decoded return values for the calls.
    /// - Each return value is wrapped in a [`Result`] struct.
    /// - The [`Result::Ok`] variant contains the decoded return value.
    /// - The [`Result::Err`] variant contains the [`Failure`] struct which holds the
    ///   index(-position) of the call and the returned data as [`Bytes`].
    ///
    /// # Examples
    ///
    /// ```ignore
    /// use alloy_primitives::address;
    /// use alloy_provider::{MulticallBuilder, Provider, ProviderBuilder};
    /// use alloy_sol_types::sol;
    ///
    /// sol! {
    ///    #[sol(rpc)]
    ///    #[derive(Debug, PartialEq)]
    ///    interface ERC20 {
    ///        function totalSupply() external view returns (uint256 totalSupply);
    ///        function balanceOf(address owner) external view returns (uint256 balance);
    ///    }
    /// }
    ///
    /// #[tokio::main]
    /// async fn main() {
    ///     let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
    ///     let provider = ProviderBuilder::new().connect_http("https://eth.merkle.io".parse().unwrap());
    ///     let erc20 = ERC20::new(weth, &provider);
    ///
    ///     let ts_call = erc20.totalSupply();
    ///     let balance_call = erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045"));
    ///
    ///     let multicall = provider.multicall().add(ts_call).add(balance_call);
    ///
    ///     let (total_supply, balance) = multicall.try_aggregate(true).await.unwrap();
    ///
    ///     assert!(total_supply.is_ok());
    ///     assert!(balance.is_ok());
    /// }
    /// ```
    pub async fn try_aggregate(&self, require_success: bool) -> Result<T::Returns> {
        let output = self.build_and_call(self.to_try_aggregate_call(require_success), None).await?;
        T::decode_return_results(&output)
    }
    /// Sends the `tryAggregate` function as a transaction
    pub async fn send_try_aggregate(
        &self,
        require_success: bool,
    ) -> Result<PendingTransactionBuilder<N>> {
        self.build_and_send(self.to_try_aggregate_call(require_success), None).await
    }

    /// Encodes the calls for the `tryAggregateCall` function and returns the populated transaction
    /// request.
    pub fn to_try_aggregate_request(&self, require_success: bool) -> N::TransactionRequest {
        self.build_request(self.to_try_aggregate_call(require_success), None)
    }

    /// Creates the [`tryAggregateCall`].
    fn to_try_aggregate_call(&self, require_success: bool) -> tryAggregateCall {
        let calls = self
            .calls
            .iter()
            .map(|c| Call { target: c.target, callData: c.callData.clone() })
            .collect::<Vec<_>>();
        tryAggregateCall { requireSuccess: require_success, calls }
    }

    /// Call the `aggregate3` function
    ///
    /// Doesn't require that all calls succeed, reverts only if a call with `allowFailure` set to
    /// false, fails.
    ///
    /// By default, adding a call via [`MulticallBuilder::add`] sets `allow_failure` to false.
    ///
    /// You can add a call that allows failure by using [`MulticallBuilder::add_call`], and setting
    /// `allow_failure` to true in [`CallItem`].
    ///
    /// ## Solidity Function Signature
    ///
    /// ```ignore
    /// sol! {
    ///     function aggregate3(Call3[] calldata calls) external payable returns (Result[] memory returnData);
    /// }
    /// ```
    ///
    /// ## Returns
    ///
    /// - A tuple of the decoded return values for the calls.
    /// - Each return value is wrapped in a [`Result`] struct.
    /// - The [`Result::Ok`] variant contains the decoded return value.
    /// - The [`Result::Err`] variant contains the [`Failure`] struct which holds the
    ///   index(-position) of the call and the returned data as [`Bytes`].
    pub async fn aggregate3(&self) -> Result<T::Returns> {
        let call = self.to_aggregate3_call();
        let output = self.build_and_call(call, None).await?;
        T::decode_return_results(&output)
    }

    /// Sends the `aggregate3` function as a transaction
    pub async fn send_aggregate3(&self) -> Result<PendingTransactionBuilder<N>> {
        self.build_and_send(self.to_aggregate3_call(), None).await
    }

    /// Encodes the calls for the `aggregate3` function and returns the populated transaction
    /// request.
    pub fn to_aggregate3_request(&self) -> N::TransactionRequest {
        self.build_request(self.to_aggregate3_call(), None)
    }

    /// Sends the `aggregate3Value` function as a transaction.
    ///
    /// Returns [`MulticallError::TransportError`] if the sum of call values overflows [`U256`].
    pub async fn send_aggregate3_value(&self) -> Result<PendingTransactionBuilder<N>> {
        let total_value = self.total_value()?;
        let call = self.to_aggregate3_value_call();
        self.build_and_send(call, Some(total_value)).await
    }

    /// Creates the [`aggregate3Call`]
    fn to_aggregate3_call(&self) -> aggregate3Call {
        let calls = self
            .calls
            .iter()
            .map(|c| Call3 {
                target: c.target,
                callData: c.callData.clone(),
                allowFailure: c.allowFailure,
            })
            .collect::<Vec<_>>();
        aggregate3Call { calls }
    }

    /// Call the `aggregate3Value` function
    ///
    /// Similar to `aggregate3` allows for calls to fail. Moreover, it allows for calling into
    /// `payable` functions with the `value` parameter.
    ///
    /// One can set the `value` field in the [`CallItem`] struct and use
    /// [`MulticallBuilder::add_call`] to add it to the stack.
    ///
    /// It is important to note the `aggregate3Value` only succeeds when `msg.value` is _strictly_
    /// equal to the sum of the values of all calls. Summing up the values of all calls and setting
    /// it in the transaction request is handled internally by the builder.
    ///
    /// Returns [`MulticallError::TransportError`] if the sum of call values overflows [`U256`].
    ///
    /// ## Solidity Function Signature
    ///
    /// ```ignore
    /// sol! {
    ///     function aggregate3Value(Call3Value[] calldata calls) external payable returns (Result[] memory returnData);
    /// }
    /// ```
    ///
    /// ## Returns
    ///
    /// - A tuple of the decoded return values for the calls.
    /// - Each return value is wrapped in a [`Result`] struct.
    /// - The [`Result::Ok`] variant contains the decoded return value.
    /// - The [`Result::Err`] variant contains the [`Failure`] struct which holds the
    ///   index(-position) of the call and the returned data as [`Bytes`].
    pub async fn aggregate3_value(&self) -> Result<T::Returns> {
        let total_value = self.total_value()?;
        let call = self.to_aggregate3_value_call();
        let output = self.build_and_call(call, Some(total_value)).await?;
        T::decode_return_results(&output)
    }

    /// Call the `blockAndAggregate` function.
    ///
    /// Returns [`MulticallError::DecodeError`] if the block number does not fit in a `u64`.
    pub async fn block_and_aggregate(&self) -> Result<(u64, B256, T::SuccessReturns)> {
        let call = self.to_block_and_aggregate_call();
        let output = self.build_and_call(call, None).await?;
        let blockAndAggregateReturn { blockNumber, blockHash, returnData } = output;
        let result = T::decode_return_results(&returnData)?;
        Ok((decode_block_number(blockNumber)?, blockHash, T::try_into_success(result)?))
    }
    /// Sends the `blockAndAggregate` function as a transaction
    pub async fn send_block_and_aggregate(&self) -> Result<PendingTransactionBuilder<N>> {
        let call = self.to_block_and_aggregate_call();
        self.build_and_send(call, None).await
    }

    /// Call the `tryBlockAndAggregate` function.
    ///
    /// Returns [`MulticallError::DecodeError`] if the block number does not fit in a `u64`.
    pub async fn try_block_and_aggregate(
        &self,
        require_success: bool,
    ) -> Result<(u64, B256, T::Returns)> {
        let call = self.to_try_block_and_aggregate_call(require_success);
        let output = self.build_and_call(call, None).await?;
        let tryBlockAndAggregateReturn { blockNumber, blockHash, returnData } = output;
        Ok((decode_block_number(blockNumber)?, blockHash, T::decode_return_results(&returnData)?))
    }

    /// Sends the `tryBlockAndAggregate` function as a transaction  
    pub async fn send_try_block_and_aggregate(
        &self,
        require_success: bool,
    ) -> Result<PendingTransactionBuilder<N>> {
        let call = self.to_try_block_and_aggregate_call(require_success);
        self.build_and_send(call, None).await
    }

    /// Helper for building the transaction request for the given call type input.
    fn build_request<M: SolCall>(
        &self,
        call_type: M,
        value: Option<U256>,
    ) -> N::TransactionRequest {
        let call = call_type.abi_encode();
        let mut tx = N::TransactionRequest::default()
            .with_to(self.address)
            .with_input_kind(Bytes::from_iter(call), self.input_kind);

        if let Some(value) = value {
            tx.set_value(value);
        }
        tx
    }

    /// Helper fn to build a tx and call the multicall contract
    ///
    /// ## Params
    ///
    /// - `call_type`: The [`SolCall`] being made.
    /// - `value`: Total value to send with the call in case of `aggregate3Value` request.
    async fn build_and_call<M: SolCall>(
        &self,
        call_type: M,
        value: Option<U256>,
    ) -> Result<M::Return> {
        let tx = self.build_request(call_type, value);

        let mut eth_call = self.provider.call(tx);

        if let Some(block) = self.block {
            eth_call = eth_call.block(block);
        }

        if let Some(overrides) = self.state_override.clone() {
            eth_call = eth_call.overrides(overrides);
        }

        let res = eth_call.await.map_err(MulticallError::TransportError)?;

        // `eth_call` to an address without code succeeds with empty output. A Multicall3 call
        // always returns ABI-encoded data, so empty output means no contract at `self.address`.
        if res.is_empty() {
            return Err(MulticallError::TransportError(TransportErrorKind::custom_str(&format!(
                "Multicall3 not deployed at {}",
                self.address
            ))));
        }

        M::abi_decode_returns(&res).map_err(MulticallError::DecodeError)
    }

    async fn build_and_send<M: SolCall>(
        &self,
        call_type: M,
        value: Option<U256>,
    ) -> Result<PendingTransactionBuilder<N>> {
        let tx = self.build_request(call_type, value);

        let pending_tx =
            self.provider.send_transaction(tx).await.map_err(MulticallError::TransportError)?;

        Ok(pending_tx)
    }

    /// Add a call to get the block hash from a block number
    pub fn get_block_hash(self, number: BlockNumber) -> MulticallBuilder<T::Pushed, P, N>
    where
        T: TuplePush<getBlockHashCall>,
        T::Pushed: CallTuple,
    {
        let call = CallItem::<getBlockHashCall>::new(
            self.address,
            getBlockHashCall { blockNumber: U256::from(number) }.abi_encode().into(),
        );
        self.add_call(call)
    }

    /// Add a call to get the coinbase of the current block
    pub fn get_current_block_coinbase(self) -> MulticallBuilder<T::Pushed, P, N>
    where
        T: TuplePush<getCurrentBlockCoinbaseCall>,
        T::Pushed: CallTuple,
    {
        let call = CallItem::<getCurrentBlockCoinbaseCall>::new(
            self.address,
            getCurrentBlockCoinbaseCall {}.abi_encode().into(),
        );
        self.add_call(call)
    }

    /// Add a call to get the current block number
    pub fn get_block_number(self) -> MulticallBuilder<T::Pushed, P, N>
    where
        T: TuplePush<getBlockNumberCall>,
        T::Pushed: CallTuple,
    {
        let call = CallItem::<getBlockNumberCall>::new(
            self.address,
            getBlockNumberCall {}.abi_encode().into(),
        );
        self.add_call(call)
    }

    /// Add a call to get the current block difficulty
    pub fn get_current_block_difficulty(self) -> MulticallBuilder<T::Pushed, P, N>
    where
        T: TuplePush<getCurrentBlockDifficultyCall>,
        T::Pushed: CallTuple,
    {
        let call = CallItem::<getCurrentBlockDifficultyCall>::new(
            self.address,
            getCurrentBlockDifficultyCall {}.abi_encode().into(),
        );
        self.add_call(call)
    }

    /// Add a call to get the current block gas limit
    pub fn get_current_block_gas_limit(self) -> MulticallBuilder<T::Pushed, P, N>
    where
        T: TuplePush<getCurrentBlockGasLimitCall>,
        T::Pushed: CallTuple,
    {
        let call = CallItem::<getCurrentBlockGasLimitCall>::new(
            self.address,
            getCurrentBlockGasLimitCall {}.abi_encode().into(),
        );
        self.add_call(call)
    }

    /// Add a call to get the current block timestamp
    pub fn get_current_block_timestamp(self) -> MulticallBuilder<T::Pushed, P, N>
    where
        T: TuplePush<getCurrentBlockTimestampCall>,
        T::Pushed: CallTuple,
    {
        let call = CallItem::<getCurrentBlockTimestampCall>::new(
            self.address,
            getCurrentBlockTimestampCall {}.abi_encode().into(),
        );
        self.add_call(call)
    }

    /// Add a call to get the chain id
    pub fn get_chain_id(self) -> MulticallBuilder<T::Pushed, P, N>
    where
        T: TuplePush<getChainIdCall>,
        T::Pushed: CallTuple,
    {
        let call =
            CallItem::<getChainIdCall>::new(self.address, getChainIdCall {}.abi_encode().into());
        self.add_call(call)
    }

    /// Add a call to get the base fee
    pub fn get_base_fee(self) -> MulticallBuilder<T::Pushed, P, N>
    where
        T: TuplePush<getBasefeeCall>,
        T::Pushed: CallTuple,
    {
        let call =
            CallItem::<getBasefeeCall>::new(self.address, getBasefeeCall {}.abi_encode().into());
        self.add_call(call)
    }

    /// Add a call to get the eth balance of an address
    pub fn get_eth_balance(self, address: Address) -> MulticallBuilder<T::Pushed, P, N>
    where
        T: TuplePush<getEthBalanceCall>,
        T::Pushed: CallTuple,
    {
        let call = CallItem::<getEthBalanceCall>::new(
            self.address,
            getEthBalanceCall { addr: address }.abi_encode().into(),
        );
        self.add_call(call)
    }

    /// Add a call to get the last block hash
    pub fn get_last_block_hash(self) -> MulticallBuilder<T::Pushed, P, N>
    where
        T: TuplePush<getLastBlockHashCall>,
        T::Pushed: CallTuple,
    {
        let call = CallItem::<getLastBlockHashCall>::new(
            self.address,
            getLastBlockHashCall {}.abi_encode().into(),
        );
        self.add_call(call)
    }

    /// Returns an [`Empty`] builder
    ///
    /// Retains previously set provider, address, block and state_override settings.
    pub fn clear(self) -> MulticallBuilder<Empty, P, N> {
        MulticallBuilder {
            calls: Vec::new(),
            provider: self.provider,
            block: self.block,
            state_override: self.state_override,
            address: self.address,
            input_kind: self.input_kind,
            _pd: Default::default(),
        }
    }

    /// Get the number of calls in the builder
    pub const fn len(&self) -> usize {
        self.calls.len()
    }

    /// Check if the builder is empty
    pub const fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    /// Set the input kind for this builder
    pub const fn with_input_kind(mut self, input_kind: TransactionInputKind) -> Self {
        self.input_kind = input_kind;
        self
    }

    /// Get the input kind for this builder
    pub const fn input_kind(&self) -> TransactionInputKind {
        self.input_kind
    }
}

fn decode_block_number(number: U256) -> Result<u64> {
    u64::try_from(number).map_err(|_| {
        MulticallError::DecodeError(alloy_sol_types::Error::custom("block number exceeds u64::MAX"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderBuilder;
    use alloy_transport::mock::Asserter;

    #[tokio::test]
    async fn aggregate_methods_check_block_number() {
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new().connect_mocked_client(asserter.clone());
        let multicall = provider.multicall();
        let hash = B256::repeat_byte(0x11);
        // Both Multicall3 methods return the same ABI tuple.
        let encode = |number| {
            Bytes::from(blockAndAggregateCall::abi_encode_returns(&blockAndAggregateReturn {
                blockNumber: number,
                blockHash: hash,
                returnData: vec![],
            }))
        };

        let max = encode(U256::from(u64::MAX));
        asserter.push_success(&max);
        assert_eq!(multicall.block_and_aggregate().await.unwrap(), (u64::MAX, hash, ()));
        asserter.push_success(&max);
        assert_eq!(multicall.try_block_and_aggregate(true).await.unwrap(), (u64::MAX, hash, ()));

        let overflow = encode(U256::from(u64::MAX) + U256::ONE);
        asserter.push_success(&overflow);
        let err = multicall.block_and_aggregate().await.unwrap_err();
        assert!(matches!(err, MulticallError::DecodeError(_)), "{err:?}");
        asserter.push_success(&overflow);
        let err = multicall.try_block_and_aggregate(true).await.unwrap_err();
        assert!(matches!(err, MulticallError::DecodeError(_)), "{err:?}");
    }

    #[tokio::test]
    async fn empty_call_output_is_not_deployed() {
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());

        // `eth_call` to an address without code returns `0x`.
        asserter.push_success(&Bytes::new());
        let err = provider.multicall().get_chain_id().aggregate().await.unwrap_err();
        assert!(matches!(err, MulticallError::TransportError(_)), "{err:?}");
        assert!(err.to_string().contains("Multicall3 not deployed at"), "{err}");

        asserter.push_success(&Bytes::new());
        let err = provider.multicall().get_chain_id().aggregate3().await.unwrap_err();
        assert!(err.to_string().contains("Multicall3 not deployed at"), "{err}");
    }

    #[tokio::test]
    async fn aggregate3_value_rejects_total_value_overflow() {
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());

        let multicall = provider
            .multicall()
            .add_call(
                CallItem::<getChainIdCall>::new(MULTICALL3_ADDRESS, Bytes::new()).value(U256::MAX),
            )
            .add_call(
                CallItem::<getChainIdCall>::new(MULTICALL3_ADDRESS, Bytes::new())
                    .value(U256::from(1)),
            );

        let err = multicall.aggregate3_value().await.unwrap_err();
        assert!(matches!(err, MulticallError::TransportError(_)), "{err:?}");
        assert!(err.to_string().contains("overflows U256"), "{err}");

        let err = multicall.send_aggregate3_value().await.unwrap_err();
        assert!(matches!(err, MulticallError::TransportError(_)), "{err:?}");
        assert!(err.to_string().contains("overflows U256"), "{err}");

        assert!(asserter.requests().is_empty());
    }

    #[tokio::test]
    async fn aggregate3_value_accepts_exact_u256_max() {
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());

        let multicall = provider
            .multicall()
            .add_call(
                CallItem::<getChainIdCall>::new(MULTICALL3_ADDRESS, Bytes::new())
                    .value(U256::MAX - U256::from(1)),
            )
            .add_call(
                CallItem::<getChainIdCall>::new(MULTICALL3_ADDRESS, Bytes::new())
                    .value(U256::from(1)),
            );

        let expected_value = format!("{:#x}", U256::MAX);
        let encoded = Bytes::from(aggregate3ValueCall::abi_encode_returns(&vec![
            bindings::IMulticall3::Result {
                success: true,
                returnData: getChainIdCall::abi_encode_returns(&U256::from(1)).into(),
            },
            bindings::IMulticall3::Result {
                success: true,
                returnData: getChainIdCall::abi_encode_returns(&U256::from(1)).into(),
            },
        ]));

        asserter.push_success(&encoded);
        let res = multicall.aggregate3_value().await.unwrap();
        assert_eq!(res, (Ok(U256::from(1)), Ok(U256::from(1))));

        let tx_hash = B256::repeat_byte(0x22);
        asserter.push_success(&tx_hash);
        let pending = multicall.send_aggregate3_value().await.unwrap();
        assert_eq!(*pending.tx_hash(), tx_hash);

        let requests = asserter.take_requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method(), "eth_call");
        let call_params: serde_json::Value =
            serde_json::from_str(requests[0].params().unwrap().get()).unwrap();
        assert_eq!(call_params[0]["value"], expected_value);

        assert_eq!(requests[1].method(), "eth_sendTransaction");
        let send_params: serde_json::Value =
            serde_json::from_str(requests[1].params().unwrap().get()).unwrap();
        assert_eq!(send_params[0]["value"], expected_value);
    }
}
