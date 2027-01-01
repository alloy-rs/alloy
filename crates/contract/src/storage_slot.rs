use alloy_network::{Network, TransactionBuilder};
use alloy_primitives::{Address, Bytes, B256, U256};
use alloy_provider::Provider;
use alloy_rpc_types_eth::state::{AccountOverride, StateOverridesBuilder};
use alloy_sol_types::{sol, SolCall, SolValue};
use alloy_transport::TransportError;

/// A utility for finding storage slots in smart contracts, particularly useful for ERC20 tokens.
///
/// This struct helps identify which storage slot contains a specific value by:
/// 1. Creating an access list to find all storage slots accessed by a function call
/// 2. Systematically overriding each slot with an expected value
/// 3. Checking if the function returns the expected value to identify the correct slot
///
/// # Example
///
/// ```no_run
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use alloy_contract::StorageSlotFinder;
/// use alloy_primitives::{address, U256};
/// use alloy_provider::ProviderBuilder;
///
/// // Fork Ethereum mainnet so the DAI contract and its storage are available locally.
/// // Requires Anvil and an Ethereum mainnet RPC endpoint in MAINNET_RPC_URL.
/// let rpc_url = std::env::var("MAINNET_RPC_URL")?;
/// let provider = ProviderBuilder::new().connect_anvil_with_config(|anvil| anvil.fork(rpc_url));
/// let token = address!("0x6B175474E89094C44Da98b954EedeAC495271d0F");
/// let user = address!("0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045");
///
/// // Find the storage slot for a user's balance
/// let finder =
///     StorageSlotFinder::balance_of(provider, token, user).with_expected_value(U256::from(1000));
///
/// if let Some(slot) = finder.find_slot().await? {
///     println!("Balance stored at slot: {:?}", slot);
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct StorageSlotFinder<P, N>
where
    N: Network,
{
    provider: P,
    contract: Address,
    calldata: Bytes,
    expected_value: U256,
    base_request: N::TransactionRequest,
}

impl<P, N> StorageSlotFinder<P, N>
where
    P: Provider<N>,
    N: Network,
{
    /// Creates a new storage slot finder for a generic function call.
    ///
    /// # Arguments
    ///
    /// * `provider` - The provider to use for making calls
    /// * `contract` - The address of the contract to analyze
    /// * `calldata` - The encoded function call to execute
    /// * `expected_value` - The value we expect the function to return
    ///
    /// For common ERC20 use cases, consider using [`Self::balance_of`] instead.
    pub fn new(provider: P, contract: Address, calldata: Bytes, expected_value: U256) -> Self {
        Self {
            provider,
            contract,
            calldata,
            expected_value,
            base_request: N::TransactionRequest::default(),
        }
    }

    /// Convenience constructor for finding the storage slot of an ERC20 `balanceOf(address)`
    /// mapping.
    ///
    /// Uses a default expected value of 1337. Call [`Self::with_expected_value`] to set a different
    /// value.
    ///
    /// # Arguments
    ///
    /// * `provider` - The provider to use for making calls
    /// * `token_address` - The address of the ERC20 token contract
    /// * `user` - The address of the user whose balance slot we're finding
    pub fn balance_of(provider: P, token_address: Address, user: Address) -> Self {
        sol! {
            contract IERC20 {
                function balanceOf(address target) external view returns (uint256);
            }
        }
        let calldata = IERC20::balanceOfCall { target: user }.abi_encode().into();
        Self::new(provider, token_address, calldata, U256::from(1337))
    }

    /// Configures a specific value that should be used in the state override to identify the slot.
    pub const fn with_expected_value(mut self, value: U256) -> Self {
        self.expected_value = value;
        self
    }

    /// Overrides the base request object that will be used for slot detection.
    ///
    /// For slot detection the target address of that request is set to the configured contract and
    /// the input to the configured input.
    pub fn with_request(mut self, base_request: N::TransactionRequest) -> Self {
        self.base_request = base_request;
        self
    }

    /// Finds the storage slot containing the expected value.
    ///
    /// This method:
    /// 1. Creates an access list for the function call to identify all storage slots accessed
    /// 2. Runs a baseline call without state overrides to observe the current return value
    /// 3. Iterates through each accessed slot on the target contract, overriding it with the
    ///    expected value (or a distinct probe value if the baseline call already returns the
    ///    expected value)
    /// 4. Checks if the function returns the overridden value for that slot
    /// 5. Returns the first slot that matches
    ///
    /// # Returns
    ///
    /// * `Ok(Some(slot))` - The storage slot that contains the value
    /// * `Ok(None)` - No storage slot was found containing the value
    /// * `Err(TransportError)` - An error occurred during RPC calls
    ///
    /// # Note
    ///
    /// This method assumes that the value is stored directly in a storage slot without
    /// any encoding or hashing. For mappings, the actual storage location might be
    /// computed using keccak256 hashing.
    pub async fn find_slot(self) -> Result<Option<B256>, TransportError> {
        let Self { provider, contract, calldata, expected_value, base_request } = self;

        let tx = base_request.with_to(contract).with_input(calldata);

        // first collect all the slots that are used by the function call
        let access_list_result = provider.create_access_list(&tx).await?;
        let target_slots: Vec<B256> = access_list_result
            .access_list
            .0
            .into_iter()
            .filter(|item| item.address == contract)
            .flat_map(|item| item.storage_keys)
            .collect();

        if target_slots.is_empty() {
            return Ok(None);
        }

        // Check the baseline return value before applying state overrides. If the call already
        // returns `expected_value`, overriding unrelated accessed slots with `expected_value`
        // would also match. Probe with a distinct value instead so only a slot that actually
        // controls the returned `U256` matches.
        let baseline_value =
            provider.call(tx.clone()).await.ok().and_then(|res| U256::abi_decode(&res).ok());
        let override_value = match baseline_value {
            Some(baseline) if baseline == expected_value => {
                baseline.checked_add(U256::from(1)).unwrap_or(U256::from(1))
            }
            _ => expected_value,
        };

        // Track whether any call succeeded and capture the first error for diagnostics.
        // If all overridden calls fail, we propagate the first error instead of returning Ok(None).
        let mut any_call_succeeded = false;
        let mut first_call_err: Option<TransportError> = None;

        // iterate over all the accessed slots and try to find the one that contains the
        // target value by overriding the slot and checking the function call result
        for slot in target_slots {
            let account_override = AccountOverride::default()
                .with_state_diff(std::iter::once((slot, B256::from(override_value.to_be_bytes()))));

            let state_override =
                StateOverridesBuilder::default().append(contract, account_override).build();

            let result = match provider.call(tx.clone()).overrides(state_override).await {
                Ok(res) => {
                    any_call_succeeded = true;
                    res
                }
                Err(err) => {
                    first_call_err.get_or_insert(err);
                    continue;
                }
            };

            let Ok(result_value) = U256::abi_decode(&result) else {
                // response returned something other than a U256
                continue;
            };

            if result_value == override_value {
                return Ok(Some(slot));
            }
        }

        // If no call succeeded and we have an error, propagate it rather than silently returning
        // None
        if !any_call_succeeded {
            if let Some(err) = first_call_err {
                return Err(err);
            }
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use crate::StorageSlotFinder;
    use alloy_network::TransactionBuilder;
    use alloy_primitives::{address, Address, Bytes, B256, U256};
    use alloy_provider::{ext::AnvilApi, Provider, ProviderBuilder};
    use alloy_rpc_types_eth::TransactionRequest;
    use alloy_sol_types::sol;
    const FORK_URL: &str = "https://ethereum.reth.rs/rpc";
    use alloy_sol_types::SolCall;

    async fn test_erc20_token_set_balance(token: Address) {
        let provider = ProviderBuilder::new().connect_anvil_with_config(|a| a.fork(FORK_URL));
        let user = address!("0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045");
        let amount = U256::from(500u64);
        let finder = StorageSlotFinder::balance_of(provider.clone(), token, user);
        let storage_slot = U256::from_be_bytes(finder.find_slot().await.unwrap().unwrap().0);

        provider
            .anvil_set_storage_at(token, storage_slot, B256::from(amount.to_be_bytes()))
            .await
            .unwrap();

        sol! {
            function balanceOf(address owner) view returns (uint256);
        }

        let balance_of_call = balanceOfCall::new((user,));
        let input = balanceOfCall::abi_encode(&balance_of_call);

        let result = provider
            .call(TransactionRequest::default().with_to(token).with_input(input))
            .await
            .unwrap();
        let balance = balanceOfCall::abi_decode_returns(&result).unwrap();

        assert_eq!(balance, amount);
    }

    #[tokio::test]
    async fn test_erc20_dai_set_balance() {
        let dai = address!("0x6B175474E89094C44Da98b954EedeAC495271d0F");
        test_erc20_token_set_balance(dai).await
    }

    #[tokio::test]
    async fn test_erc20_usdc_set_balance() {
        let usdc = address!("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
        test_erc20_token_set_balance(usdc).await
    }

    #[tokio::test]
    async fn test_erc20_tether_set_balance() {
        let tether = address!("0xdAC17F958D2ee523a2206206994597C13D831ec7");
        test_erc20_token_set_balance(tether).await
    }

    fn access_list_for(contract: Address, slots: &[B256]) -> alloy_rpc_types_eth::AccessListResult {
        alloy_rpc_types_eth::AccessListResult {
            access_list: alloy_rpc_types_eth::AccessList(vec![
                alloy_rpc_types_eth::AccessListItem {
                    address: contract,
                    storage_keys: slots.to_vec(),
                },
            ]),
            gas_used: U256::from(21_000),
            error: None,
        }
    }

    fn encoded_u256(value: U256) -> Bytes {
        Bytes::from(value.to_be_bytes::<32>())
    }

    fn call_override_value(req: &alloy_transport::mock::Asserter, index: usize) -> Option<String> {
        let requests = req.requests();
        let params: serde_json::Value =
            serde_json::from_str(requests[index].params().unwrap().get()).unwrap();
        let contract_hex = params[0]["to"].as_str()?.to_owned();
        let state_override = params.get(2)?.get(&contract_hex)?;
        let diff = state_override.get("stateDiff")?.as_object()?;
        diff.values().next().and_then(|v| v.as_str()).map(str::to_owned)
    }

    #[tokio::test]
    async fn find_slot_probes_distinct_value_when_baseline_is_zero() {
        use alloy_transport::mock::Asserter;

        let contract = address!("0x1111111111111111111111111111111111111111");
        let unrelated_slot = B256::with_last_byte(1);
        let target_slot = B256::with_last_byte(2);

        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());

        asserter.push_success(&access_list_for(contract, &[unrelated_slot, target_slot]));
        asserter.push_success(&encoded_u256(U256::ZERO)); // baseline
        asserter.push_success(&encoded_u256(U256::ZERO)); // overriding unrelated_slot -> still 0
        asserter.push_success(&encoded_u256(U256::from(1))); // overriding target_slot -> 1

        let found = StorageSlotFinder::balance_of(provider, contract, Address::ZERO)
            .with_expected_value(U256::ZERO)
            .find_slot()
            .await
            .unwrap();

        assert_eq!(found, Some(target_slot));
        let requests = asserter.requests();
        assert_eq!(requests.len(), 4);
        assert_eq!(call_override_value(&asserter, 1), None);
        let expected_probe = format!("{:#x}", B256::from(U256::from(1).to_be_bytes()));
        assert_eq!(call_override_value(&asserter, 2).as_deref(), Some(expected_probe.as_str()));
        assert_eq!(call_override_value(&asserter, 3).as_deref(), Some(expected_probe.as_str()));
    }

    #[tokio::test]
    async fn find_slot_probes_distinct_value_when_baseline_is_u256_max() {
        use alloy_transport::mock::Asserter;

        let contract = address!("0x2222222222222222222222222222222222222222");
        let unrelated_slot = B256::with_last_byte(1);
        let target_slot = B256::with_last_byte(2);

        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());

        asserter.push_success(&access_list_for(contract, &[unrelated_slot, target_slot]));
        asserter.push_success(&encoded_u256(U256::MAX)); // baseline
        asserter.push_success(&encoded_u256(U256::MAX)); // unrelated slot unchanged
        asserter.push_success(&encoded_u256(U256::from(1))); // target slot matches probe 1

        let found = StorageSlotFinder::balance_of(provider, contract, Address::ZERO)
            .with_expected_value(U256::MAX)
            .find_slot()
            .await
            .unwrap();

        assert_eq!(found, Some(target_slot));
        let expected_probe = format!("{:#x}", B256::from(U256::from(1).to_be_bytes()));
        assert_eq!(call_override_value(&asserter, 2).as_deref(), Some(expected_probe.as_str()));
    }

    #[tokio::test]
    async fn find_slot_probes_next_value_when_baseline_matches_nonzero() {
        use alloy_transport::mock::Asserter;

        let contract = address!("0x2233333333333333333333333333333333333333");
        let unrelated_slot = B256::with_last_byte(1);
        let target_slot = B256::with_last_byte(2);

        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());

        asserter.push_success(&access_list_for(contract, &[unrelated_slot, target_slot]));
        asserter.push_success(&encoded_u256(U256::from(1337))); // baseline
        asserter.push_success(&encoded_u256(U256::from(1337))); // unrelated slot unchanged
        asserter.push_success(&encoded_u256(U256::from(1338))); // target slot matches probe 1338

        let found = StorageSlotFinder::balance_of(provider, contract, Address::ZERO)
            .with_expected_value(U256::from(1337))
            .find_slot()
            .await
            .unwrap();

        assert_eq!(found, Some(target_slot));
        let expected_probe = format!("{:#x}", B256::from(U256::from(1338).to_be_bytes()));
        assert_eq!(call_override_value(&asserter, 2).as_deref(), Some(expected_probe.as_str()));
        assert_eq!(call_override_value(&asserter, 3).as_deref(), Some(expected_probe.as_str()));
    }

    #[tokio::test]
    async fn find_slot_returns_none_when_baseline_matches_and_no_slot_controls_return() {
        use alloy_transport::mock::Asserter;

        let contract = address!("0x3333333333333333333333333333333333333333");
        let unrelated_slot = B256::with_last_byte(1);

        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());

        asserter.push_success(&access_list_for(contract, &[unrelated_slot]));
        asserter.push_success(&encoded_u256(U256::ZERO)); // baseline
        asserter.push_success(&encoded_u256(U256::ZERO)); // unrelated slot still returns 0

        let found = StorageSlotFinder::balance_of(provider, contract, Address::ZERO)
            .with_expected_value(U256::ZERO)
            .find_slot()
            .await
            .unwrap();

        assert_eq!(found, None);
    }

    #[tokio::test]
    async fn find_slot_uses_expected_value_when_baseline_reverts_or_differs() {
        use alloy_transport::mock::Asserter;

        let contract = address!("0x4444444444444444444444444444444444444444");
        let unrelated_slot = B256::with_last_byte(1);
        let target_slot = B256::with_last_byte(2);
        let expected_value = U256::from(1337);
        let expected_override = format!("{:#x}", B256::from(expected_value.to_be_bytes()));

        // Case 1: baseline call reverts (e.g. zero balance not allowed), overrides succeed.
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());

        asserter.push_success(&access_list_for(contract, &[unrelated_slot, target_slot]));
        asserter.push_failure_msg("zero balance");
        asserter.push_failure_msg("zero balance");
        asserter.push_success(&encoded_u256(expected_value));

        let found = StorageSlotFinder::balance_of(provider, contract, Address::ZERO)
            .with_expected_value(expected_value)
            .find_slot()
            .await
            .unwrap();

        assert_eq!(found, Some(target_slot));
        assert_eq!(call_override_value(&asserter, 2).as_deref(), Some(expected_override.as_str()));

        // Case 2: baseline returns a different value.
        let asserter = Asserter::new();
        let provider = ProviderBuilder::new()
            .disable_recommended_fillers()
            .connect_mocked_client(asserter.clone());

        asserter.push_success(&access_list_for(contract, &[unrelated_slot, target_slot]));
        asserter.push_success(&encoded_u256(U256::from(500))); // baseline
        asserter.push_success(&encoded_u256(U256::from(500))); // unrelated slot unchanged
        asserter.push_success(&encoded_u256(expected_value)); // target slot matches

        let found = StorageSlotFinder::balance_of(provider, contract, Address::ZERO)
            .with_expected_value(expected_value)
            .find_slot()
            .await
            .unwrap();

        assert_eq!(found, Some(target_slot));
        assert_eq!(call_override_value(&asserter, 2).as_deref(), Some(expected_override.as_str()));
    }
}
