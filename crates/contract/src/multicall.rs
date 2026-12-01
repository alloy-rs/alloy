//! Multicall module to organize and implement required functionality for enabling multicall in
//! alloy_provider plus related tests. This avoids cyclic deps between alloy_provider and
//! alloy_contract.
//!
//! This module is not public API.
use super::SolCallBuilder;
use alloy_network::{Network, TransactionBuilder};
use alloy_primitives::{Address, Bytes, U256};
use alloy_provider::{MulticallItem, Provider};
use alloy_sol_types::SolCall;

impl<P: Provider<N>, C: SolCall, N: Network> MulticallItem for SolCallBuilder<P, C, N> {
    type Decoder = C;

    fn value(&self) -> U256 {
        self.request.value().unwrap_or_default()
    }

    fn target(&self) -> Address {
        self.request.to().expect("`to` not set for `SolCallBuilder`")
    }

    fn input(&self) -> Bytes {
        self.calldata().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{address, b256, U256};
    use alloy_provider::{CallItem, Failure, MulticallBuilder, Provider, ProviderBuilder};
    use alloy_sol_types::sol;
    use DummyThatFails::DummyThatFailsInstance;

    sol! {
        #[derive(Debug, PartialEq)]
        #[sol(rpc)]
        interface ERC20 {
            function totalSupply() external view returns (uint256 totalSupply);
            function balanceOf(address owner) external view returns (uint256 balance);
            function transfer(address to, uint256 value) external returns (bool);
        }
    }

    sol! {
        // solc 0.8.25; solc DummyThatFails.sol --optimize --bin
        #[sol(rpc, bytecode = "6080604052348015600e575f80fd5b5060a780601a5f395ff3fe6080604052348015600e575f80fd5b50600436106030575f3560e01c80630b93381b146034578063a9cc4718146036575b5f80fd5b005b603460405162461bcd60e51b815260040160689060208082526004908201526319985a5b60e21b604082015260600190565b60405180910390fdfea2646970667358221220c90ee107375422bb3516f4f13cdd754387c374edb5d9815fb6aa5ca111a77cb264736f6c63430008190033")]
        #[derive(Debug)]
        contract DummyThatFails {
            function fail() external {
                revert("fail");
            }

            function success() external {}
        }
    }

    async fn deploy_dummy(
        provider: impl alloy_provider::Provider,
    ) -> DummyThatFailsInstance<impl alloy_provider::Provider> {
        DummyThatFails::deploy(provider).await.unwrap()
    }

    const FORK_URL: &str = "https://ethereum.reth.rs/rpc";

    #[tokio::test]
    async fn test_single() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let provider = ProviderBuilder::new().connect_anvil_with_config(|a| a.fork(FORK_URL));

        let erc20 = ERC20::new(weth, &provider);
        let multicall = provider.multicall().add(erc20.totalSupply());

        let (_total_supply,) = multicall.aggregate().await.unwrap();
    }

    #[tokio::test]
    async fn test_aggregate() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let provider = ProviderBuilder::new().connect_anvil_with_config(|a| a.fork(FORK_URL));

        let erc20 = ERC20::new(weth, &provider);

        let multicall = provider
            .multicall()
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")))
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")));

        let (t1, b1, t2, b2) = multicall.aggregate().await.unwrap();

        assert_eq!(t1, t2);
        assert_eq!(b1, b2);
    }

    #[tokio::test]
    async fn test_try_aggregate_pass() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let provider = ProviderBuilder::new().connect_anvil_with_config(|a| a.fork(FORK_URL));
        let erc20 = ERC20::new(weth, &provider);

        let multicall = provider
            .multicall()
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")))
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")));

        let (_t1, _b1, _t2, _b2) = multicall.try_aggregate(true).await.unwrap();
    }

    #[tokio::test]
    async fn aggregate3() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");

        let provider = ProviderBuilder::new()
            .connect_anvil_with_wallet_and_config(|a| a.fork(FORK_URL))
            .unwrap();

        let dummy = deploy_dummy(provider.clone()).await;
        let erc20 = ERC20::new(weth, &provider);
        let multicall = provider
            .multicall()
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")))
            .add(dummy.fail()); // Failing call that will revert the multicall.

        let err = multicall.aggregate3().await.unwrap_err();

        assert!(err.to_string().contains("Multicall3: call failed"), "{err}");

        let failing_call = dummy.fail().into_call(true);
        let multicall = provider
            .multicall()
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")))
            .add_call(failing_call);
        let (t1, b1, failure) = multicall.aggregate3().await.unwrap();

        assert!(t1.is_ok());
        assert!(b1.is_ok());
        let err = failure.unwrap_err();
        assert!(matches!(err, Failure { idx: 2, return_data: _ }));
    }

    #[tokio::test]
    async fn test_try_aggregate_fail() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let provider = ProviderBuilder::new()
            .connect_anvil_with_wallet_and_config(|a| a.fork(FORK_URL))
            .unwrap();

        let dummy_addr = deploy_dummy(provider.clone()).await;
        let erc20 = ERC20::new(weth, &provider);
        let multicall = provider
            .multicall()
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")))
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")))
            .add(dummy_addr.fail());

        let err = multicall.try_aggregate(true).await.unwrap_err();

        assert!(err.to_string().contains("execution reverted: Multicall3: call failed"));

        let (t1, b1, t2, b2, failure) = multicall.try_aggregate(false).await.unwrap();

        assert!(t1.is_ok());
        assert!(b1.is_ok());
        assert!(t2.is_ok());
        assert!(b2.is_ok());
        let err = failure.unwrap_err();
        assert!(matches!(err, Failure { idx: 4, return_data: _ }));
    }

    #[tokio::test]
    async fn test_add_call_fallible() {
        let provider = ProviderBuilder::new()
            .connect_anvil_with_wallet_and_config(|a| a.fork(FORK_URL))
            .unwrap();

        let dummy_addr = deploy_dummy(provider.clone()).await;

        // allow failure
        let multicall = provider.multicall().add_call(dummy_addr.fail().into_call(true));
        let (failure,) = multicall.aggregate3().await.unwrap();

        assert!(matches!(failure.unwrap_err(), Failure { idx: 0, return_data: _ }));
    }

    #[tokio::test]
    async fn test_util() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let provider = ProviderBuilder::new()
            .connect_anvil_with_config(|a| a.fork(FORK_URL).fork_block_number(21787144));
        let erc20 = ERC20::new(weth, &provider);
        let multicall = provider
            .multicall()
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")))
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")))
            .get_block_hash(21787144);

        let (t1, b1, t2, b2, block_hash) = multicall.aggregate().await.unwrap();

        assert_eq!(t1, t2);
        assert_eq!(b1, b2);
        assert_eq!(
            block_hash,
            b256!("31be03d4fb9a280d1699f1004f340573cd6d717dae79095d382e876415cb26ba")
        );
    }

    sol! {
        // solc 0.8.25; solc PayableCounter.sol --optimize --bin
        #[sol(rpc, bytecode = "6080604052348015600e575f80fd5b5061012c8061001c5f395ff3fe6080604052600436106025575f3560e01c806361bc221a146029578063d09de08a14604d575b5f80fd5b3480156033575f80fd5b50603b5f5481565b60405190815260200160405180910390f35b60536055565b005b5f341160bc5760405162461bcd60e51b815260206004820152602c60248201527f50617961626c65436f756e7465723a2076616c7565206d75737420626520677260448201526b06561746572207468616e20360a41b606482015260840160405180910390fd5b60015f8082825460cb919060d2565b9091555050565b8082018082111560f057634e487b7160e01b5f52601160045260245ffd5b9291505056fea264697066735822122064d656316647d3dc48d7ef0466bd10bc87694802a673183058725926a5190a5564736f6c63430008190033")]
        #[derive(Debug)]
        contract PayableCounter {
            uint256 public counter;

            function increment() public payable {
                require(msg.value > 0, "PayableCounter: value must be greater than 0");
                counter += 1;
            }
        }
    }

    #[tokio::test]
    async fn aggregate3_value() {
        let provider = ProviderBuilder::new()
            .connect_anvil_with_wallet_and_config(|a| a.fork(FORK_URL))
            .unwrap();

        let payable_counter = PayableCounter::deploy(provider.clone()).await.unwrap();

        let increment_call = CallItem::<PayableCounter::incrementCall>::new(
            payable_counter.increment().target(),
            payable_counter.increment().input(),
        )
        .value(U256::from(100));

        let multicall = provider
            .multicall()
            .add(payable_counter.counter())
            .add_call(increment_call)
            .add(payable_counter.counter());

        let (c1, inc, c2) = multicall.aggregate3_value().await.unwrap();

        assert_eq!(c1.unwrap(), U256::ZERO);
        assert!(inc.is_ok());
        assert_eq!(c2.unwrap(), U256::from(1));

        // Allow failure - due to no value being sent
        let increment_call = CallItem::<PayableCounter::incrementCall>::new(
            payable_counter.increment().target(),
            payable_counter.increment().input(),
        )
        .allow_failure(true);

        let multicall = provider
            .multicall()
            .add(payable_counter.counter())
            .add_call(increment_call)
            .add(payable_counter.counter());

        let (c1, inc, c2) = multicall.aggregate3_value().await.unwrap();

        assert_eq!(c1.unwrap(), U256::ZERO);
        assert!(inc.is_err_and(|failure| matches!(failure, Failure { idx: 1, return_data: _ })));
        assert_eq!(c2.unwrap(), U256::ZERO);
    }

    #[tokio::test]
    async fn test_clear() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let provider = ProviderBuilder::new().connect_anvil();

        let erc20 = ERC20::new(weth, &provider);
        let multicall = provider
            .multicall()
            .add(erc20.totalSupply())
            .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")));
        assert_eq!(multicall.len(), 2);
        let multicall = multicall.clear();
        assert_eq!(multicall.len(), 0);
    }

    #[tokio::test]
    async fn add_dynamic() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let provider = ProviderBuilder::new().connect_anvil_with_config(|a| a.fork(FORK_URL));

        let erc20 = ERC20::new(weth, &provider);

        let multicall = MulticallBuilder::new_dynamic(provider.clone())
            .add_dynamic(erc20.totalSupply())
            // .add(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045"))) - WON'T
            // COMPILE
            // .add_dynamic(erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045"))) -
            // WON'T COMPILE
            .add_dynamic(erc20.totalSupply())
            .extend(vec![erc20.totalSupply(), erc20.totalSupply()]);

        let res = multicall.aggregate().await.unwrap();

        assert_eq!(res.len(), 4);
        assert_eq!(res[0], res[1]);
    }

    #[tokio::test]
    async fn test_add_call_dynamic_fallible() {
        let provider = ProviderBuilder::new()
            .connect_anvil_with_wallet_and_config(|a| a.fork(FORK_URL))
            .unwrap();

        let dummy = deploy_dummy(provider.clone()).await;

        // allow failure
        let multicall = MulticallBuilder::new_dynamic(provider.clone())
            .add_call_dynamic(dummy.fail().into_call(true));
        let res = multicall.aggregate3().await.unwrap();

        assert_eq!(res.len(), 1);
        assert!(matches!(res[0].clone().unwrap_err(), Failure { idx: 0, return_data: _ }));
    }

    #[tokio::test]
    async fn test_nested_dynamic_in_tuple() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let usdc = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
        let provider = ProviderBuilder::new().connect_anvil_with_config(|a| a.fork(FORK_URL));

        let weth_erc20 = ERC20::new(weth, &provider);
        let usdc_erc20 = ERC20::new(usdc, &provider);

        // Two dynamic multicalls nested inside a single tuple multicall, executed in one request.
        let supplies_inner = provider
            .multicall()
            .dynamic()
            .extend(vec![weth_erc20.totalSupply(), usdc_erc20.totalSupply()]);
        let balances_inner = provider.multicall().dynamic().extend(vec![
            weth_erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")),
            usdc_erc20.balanceOf(address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045")),
        ]);

        let (supplies, balances) = provider
            .multicall()
            .add_nested(supplies_inner, false)
            .add_nested(balances_inner, false)
            .aggregate()
            .await
            .unwrap();

        assert_eq!(supplies.len(), 2);
        assert_eq!(balances.len(), 2);

        // Cross-check against the equivalent separate dynamic multicalls.
        let supplies_ref = provider
            .multicall()
            .dynamic()
            .extend(vec![weth_erc20.totalSupply(), usdc_erc20.totalSupply()])
            .aggregate()
            .await
            .unwrap();
        assert_eq!(supplies, supplies_ref);
    }

    #[tokio::test]
    async fn test_nested_tuple_in_dynamic() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let usdc = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
        let provider = ProviderBuilder::new().connect_anvil_with_config(|a| a.fork(FORK_URL));

        let weth_erc20 = ERC20::new(weth, &provider);
        let usdc_erc20 = ERC20::new(usdc, &provider);

        // A tuple multicall nested inside a dynamic multicall: one (totalSupply, balanceOf) tuple
        // per token, all fetched in a single request.
        let owner = address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045");
        let weth_tuple =
            provider.multicall().add(weth_erc20.totalSupply()).add(weth_erc20.balanceOf(owner));
        let usdc_tuple =
            provider.multicall().add(usdc_erc20.totalSupply()).add(usdc_erc20.balanceOf(owner));

        let results = provider
            .multicall()
            .dynamic_nested()
            .extend_nested_dynamic(vec![weth_tuple, usdc_tuple], false)
            .aggregate()
            .await
            .unwrap();

        assert_eq!(results.len(), 2);
        // Each entry is the inner tuple's success returns: (totalSupplyReturn, balanceReturn).
        let (weth_supply, weth_balance) = &results[0];
        let (usdc_supply, usdc_balance) = &results[1];

        // Cross-check the first tuple against a standalone tuple multicall.
        let (weth_supply_ref, weth_balance_ref) = provider
            .multicall()
            .add(weth_erc20.totalSupply())
            .add(weth_erc20.balanceOf(owner))
            .aggregate()
            .await
            .unwrap();
        assert_eq!(weth_supply, &weth_supply_ref);
        assert_eq!(weth_balance, &weth_balance_ref);
        let _ = (usdc_supply, usdc_balance);
    }

    #[tokio::test]
    async fn test_nested_allow_failure_inner_index() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let provider = ProviderBuilder::new()
            .connect_anvil_with_wallet_and_config(|a| a.fork(FORK_URL))
            .unwrap();

        let dummy = deploy_dummy(provider.clone()).await;
        let erc20 = ERC20::new(weth, &provider);

        // Inner tuple multicall with a failing-but-allowed call at inner index 1.
        let inner =
            provider.multicall().add(erc20.totalSupply()).add_call(dummy.fail().into_call(true));

        // Outer tuple multicall, nested, fallible aggregation.
        let (nested_res,) =
            provider.multicall().add_nested(inner, false).aggregate3().await.unwrap();

        // The nested call itself succeeded (inner aggregate3 did not revert), so we get the inner
        // results, with the failure indexed relative to the inner builder.
        let (ts, fail) = nested_res.unwrap();
        assert!(ts.is_ok());
        assert!(matches!(fail.unwrap_err(), Failure { idx: 1, return_data: _ }));
    }

    #[tokio::test]
    async fn test_nested_allow_failure_outer_index() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let provider = ProviderBuilder::new()
            .connect_anvil_with_wallet_and_config(|a| a.fork(FORK_URL))
            .unwrap();

        let dummy = deploy_dummy(provider.clone()).await;
        let erc20 = ERC20::new(weth, &provider);

        // The inner call does not allow failure, so the inner aggregate3 reverts.
        let ok_inner = provider.multicall().add(erc20.totalSupply());
        let failing_inner = provider.multicall().add(dummy.fail());

        // The nested entry allows failure, so the outer batch still succeeds and reports the
        // failure at the outer index.
        let (ok, failed) = provider
            .multicall()
            .add_nested(ok_inner, false)
            .add_nested(failing_inner, true)
            .aggregate3()
            .await
            .unwrap();

        assert!(ok.unwrap().0.is_ok());
        assert!(matches!(failed.unwrap_err(), Failure { idx: 1, return_data: _ }));
    }

    #[tokio::test]
    #[should_panic(expected = "nested multicall builders do not support payable/value calls")]
    async fn test_nested_rejects_value() {
        let provider = ProviderBuilder::new().connect_anvil();

        let inner_with_value = provider.multicall().add_call(
            CallItem::<ERC20::transferCall>::new(
                address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045"),
                ERC20::transferCall {
                    to: address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045"),
                    value: U256::ZERO,
                }
                .abi_encode()
                .into(),
            )
            .value(U256::from(1)),
        );

        // Should panic: nested builders cannot carry value.
        let _ = provider.multicall().add_nested(inner_with_value, false);
    }

    #[tokio::test]
    async fn test_extend_dynamic() {
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let provider = ProviderBuilder::new().connect_anvil_with_config(|a| a.fork(FORK_URL));
        let erc20 = ERC20::new(weth, &provider);
        let ts_calls = vec![erc20.totalSupply(); 18];
        let multicall = MulticallBuilder::new_dynamic(provider.clone()).extend(ts_calls);

        assert_eq!(multicall.len(), 18);
        let res = multicall.aggregate().await.unwrap();
        assert_eq!(res.len(), 18);
    }
}
