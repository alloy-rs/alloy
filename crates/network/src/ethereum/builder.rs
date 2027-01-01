use crate::{
    BuildResult, Ethereum, Network, NetworkTransactionBuilder, NetworkWallet, TransactionBuilder,
    TransactionBuilderError,
};
use alloy_consensus::{TxType, TypedTransaction};
use alloy_primitives::{Address, Bytes, ChainId, TxKind, U256};
use alloy_rpc_types_eth::{request::TransactionRequest, AccessList, TransactionInputKind};

impl TransactionBuilder for TransactionRequest {
    fn chain_id(&self) -> Option<ChainId> {
        self.chain_id
    }

    fn set_chain_id(&mut self, chain_id: ChainId) {
        self.chain_id = Some(chain_id);
    }

    fn nonce(&self) -> Option<u64> {
        self.nonce
    }

    fn set_nonce(&mut self, nonce: u64) {
        self.nonce = Some(nonce);
    }

    fn take_nonce(&mut self) -> Option<u64> {
        self.nonce.take()
    }

    fn input(&self) -> Option<&Bytes> {
        self.input.input()
    }

    fn set_input<T: Into<Bytes>>(&mut self, input: T) {
        self.set_input_kind(input, TransactionInputKind::Input);
    }

    fn set_input_kind<T: Into<Bytes>>(&mut self, input: T, kind: TransactionInputKind) {
        match kind {
            TransactionInputKind::Input => {
                self.input.input = Some(input.into());
                self.input.data = None;
            }
            TransactionInputKind::Data => {
                self.input.data = Some(input.into());
                self.input.input = None;
            }
            TransactionInputKind::Both => {
                let bytes = input.into();
                self.input.input = Some(bytes.clone());
                self.input.data = Some(bytes);
            }
        }
    }

    fn from(&self) -> Option<Address> {
        self.from
    }

    fn set_from(&mut self, from: Address) {
        self.from = Some(from);
    }

    fn kind(&self) -> Option<TxKind> {
        self.to
    }

    fn clear_kind(&mut self) {
        self.to = None;
    }

    fn set_kind(&mut self, kind: TxKind) {
        self.to = Some(kind);
    }

    fn value(&self) -> Option<U256> {
        self.value
    }

    fn set_value(&mut self, value: U256) {
        self.value = Some(value)
    }

    fn gas_price(&self) -> Option<u128> {
        self.gas_price
    }

    fn set_gas_price(&mut self, gas_price: u128) {
        self.gas_price = Some(gas_price);
    }

    fn max_fee_per_gas(&self) -> Option<u128> {
        self.max_fee_per_gas
    }

    fn set_max_fee_per_gas(&mut self, max_fee_per_gas: u128) {
        self.max_fee_per_gas = Some(max_fee_per_gas);
    }

    fn max_priority_fee_per_gas(&self) -> Option<u128> {
        self.max_priority_fee_per_gas
    }

    fn set_max_priority_fee_per_gas(&mut self, max_priority_fee_per_gas: u128) {
        self.max_priority_fee_per_gas = Some(max_priority_fee_per_gas);
    }

    fn gas_limit(&self) -> Option<u64> {
        self.gas
    }

    fn set_gas_limit(&mut self, gas_limit: u64) {
        self.gas = Some(gas_limit);
    }

    fn access_list(&self) -> Option<&AccessList> {
        self.access_list.as_ref()
    }

    fn set_access_list(&mut self, access_list: AccessList) {
        self.access_list = Some(access_list);
    }
}

impl NetworkTransactionBuilder<Ethereum> for TransactionRequest {
    fn can_submit(&self) -> bool {
        // value and data may be None. If they are, they will be set to default.
        // gas fields and nonce may be None, if they are, they will be populated
        // with default values by the RPC server
        self.from.is_some()
    }

    fn can_build(&self) -> bool {
        // value and data may be none. If they are, they will be set to default
        // values.

        // chain_id and from may be none.
        let common = self.gas.is_some() && self.nonce.is_some();

        let legacy = self.gas_price.is_some();

        let eip1559 = self.max_fee_per_gas.is_some() && self.max_priority_fee_per_gas.is_some();

        common && (legacy || eip1559)
    }

    fn complete_type(&self, ty: TxType) -> Result<(), Vec<&'static str>> {
        match ty {
            TxType::Legacy => self.complete_legacy(),
            TxType::Eip2930 => self.complete_2930(),
            TxType::Eip1559 => self.complete_1559(),
            TxType::Eip4844 => self.complete_4844(),
            TxType::Eip7702 => self.complete_7702(),
        }
    }

    #[doc(alias = "output_transaction_type")]
    fn output_tx_type(&self) -> TxType {
        self.preferred_type()
    }

    #[doc(alias = "output_transaction_type_checked")]
    fn output_tx_type_checked(&self) -> Option<TxType> {
        self.buildable_type()
    }

    fn prep_for_submission(&mut self) {
        self.transaction_type = Some(self.preferred_type() as u8);
        self.trim_conflicting_keys();
        self.populate_blob_hashes();
    }

    fn build_unsigned(self) -> BuildResult<TypedTransaction, Ethereum> {
        if let Err((tx_type, missing)) = self.missing_keys() {
            return Err(TransactionBuilderError::InvalidTransactionRequest(tx_type, missing)
                .into_unbuilt(self));
        }
        Ok(self.build_typed_tx().expect("checked by missing_keys"))
    }

    async fn build<W: NetworkWallet<Ethereum>>(
        self,
        wallet: &W,
    ) -> Result<<Ethereum as Network>::TxEnvelope, TransactionBuilderError<Ethereum>> {
        Ok(wallet.sign_request(self).await?)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        NetworkTransactionBuilder, TransactionBuilder, TransactionBuilder4844,
        TransactionBuilder7702, TransactionBuilderError,
    };
    use alloy_consensus::{
        transaction::Recovered, BlobTransactionSidecar, SignableTransaction, Transaction,
        TxEip1559, TxEnvelope, TxType, TypedTransaction,
    };
    use alloy_eips::eip7702::Authorization;
    use alloy_primitives::{Address, Bytes, Signature, TxKind, B256, U160, U256};
    use alloy_rpc_types_eth::{AccessList, TransactionInputKind, TransactionRequest};
    use std::str::FromStr;

    #[test]
    fn from_eip1559_to_tx_req() {
        let tx = TxEip1559 {
            chain_id: 1,
            nonce: 0,
            gas_limit: 21_000,
            to: Address::ZERO.into(),
            max_priority_fee_per_gas: 20e9 as u128,
            max_fee_per_gas: 20e9 as u128,
            ..Default::default()
        };
        let tx_req: TransactionRequest = tx.into();
        tx_req.build_unsigned().unwrap();
    }

    #[test]
    fn test_4844_when_sidecar() {
        let request = TransactionRequest::default()
            .with_nonce(1)
            .with_gas_limit(0)
            .with_max_fee_per_gas(0)
            .with_max_priority_fee_per_gas(0)
            .with_to(Address::ZERO)
            .with_blob_sidecar_4844(BlobTransactionSidecar::default())
            .with_max_fee_per_blob_gas(0);

        let tx = request.clone().build_unsigned().unwrap();

        assert!(matches!(tx, TypedTransaction::Eip4844(_)));

        let tx = request.with_gas_price(0).build_unsigned().unwrap();

        assert!(matches!(tx, TypedTransaction::Eip4844(_)));
    }

    #[test]
    fn test_2930_when_access_list() {
        let request = TransactionRequest::default()
            .with_nonce(1)
            .with_gas_limit(0)
            .with_max_fee_per_gas(0)
            .with_max_priority_fee_per_gas(0)
            .with_to(Address::ZERO)
            .with_gas_price(0)
            .with_access_list(AccessList::default());

        let tx = request.build_unsigned().unwrap();

        assert!(matches!(tx, TypedTransaction::Eip2930(_)));
    }

    #[test]
    fn test_7702_when_authorization_list() {
        let request = TransactionRequest::default()
            .with_nonce(1)
            .with_gas_limit(0)
            .with_max_fee_per_gas(0)
            .with_max_priority_fee_per_gas(0)
            .with_to(Address::ZERO)
            .with_access_list(AccessList::default())
            .with_authorization_list(vec![(Authorization {
                chain_id: U256::from(1),
                address: Address::left_padding_from(&[1]),
                nonce: 1u64,
            })
            .into_signed(Signature::from_str("48b55bfa915ac795c431978d8a6a992b628d557da5ff759b307d495a36649353efffd310ac743f371de3b9f7f9cb56c0b28ad43601b4ab949f53faa07bd2c8041b").unwrap())],);

        let tx = request.build_unsigned().unwrap();

        assert!(matches!(tx, TypedTransaction::Eip7702(_)));
    }

    #[test]
    fn test_default_to_1559() {
        let request = TransactionRequest::default()
            .with_nonce(1)
            .with_gas_limit(0)
            .with_max_fee_per_gas(0)
            .with_max_priority_fee_per_gas(0)
            .with_to(Address::ZERO);

        let tx = request.clone().build_unsigned().unwrap();

        assert!(matches!(tx, TypedTransaction::Eip1559(_)));

        let request = request.with_gas_price(0);
        let tx = request.build_unsigned().unwrap();
        assert!(matches!(tx, TypedTransaction::Legacy(_)));
    }

    #[test]
    fn test_invalid_fields() {
        let common = ["to", "nonce", "gas_limit"];
        let eip1559 = ["max_priority_fee_per_gas", "max_fee_per_gas"];
        for (request, expected_type, extra) in [
            (TransactionRequest::default().with_gas_price(0), TxType::Legacy, vec![]),
            (TransactionRequest::default(), TxType::Eip1559, eip1559.to_vec()),
            (
                TransactionRequest::default()
                    .with_access_list(AccessList::default())
                    .with_gas_price(Default::default()),
                TxType::Eip2930,
                vec![],
            ),
            (
                TransactionRequest::default()
                    .with_blob_sidecar_4844(BlobTransactionSidecar::default()),
                TxType::Eip4844,
                [eip1559.as_slice(), &["max_fee_per_blob_gas"]].concat(),
            ),
            (
                TransactionRequest::default().with_authorization_list(vec![]),
                TxType::Eip7702,
                eip1559.to_vec(),
            ),
        ] {
            let error = request.build_unsigned().unwrap_err();
            let TransactionBuilderError::InvalidTransactionRequest(tx_type, errors) = error.error
            else {
                panic!("wrong variant")
            };

            assert_eq!(tx_type, expected_type);
            assert_eq!(errors.len(), common.len() + extra.len(), "{tx_type:?}: {errors:?}");
            for key in common.iter().chain(&extra) {
                assert!(errors.contains(key), "{tx_type:?}: missing {key}");
            }
        }
    }

    #[test]
    fn test_tx_response_into_req() {
        let from = Address::from(U160::from(1));
        let to = Address::from(U160::from(1));
        let access_list_item = alloy_rpc_types_eth::AccessListItem {
            address: Address::from(U160::from(3)),
            storage_keys: vec![B256::from(U256::from(4)), B256::from(U256::from(5))],
        };
        let tx = TxEip1559 {
            chain_id: 1337,
            nonce: 12,
            max_priority_fee_per_gas: 123,
            max_fee_per_gas: 1234,
            gas_limit: 21000,
            to: TxKind::Call(to),
            value: U256::from(111),
            access_list: AccessList::from(vec![access_list_item.clone()]),
            input: Bytes::new(),
        };
        let envelope =
            TxEnvelope::Eip1559(tx.into_signed(Signature::new(U256::ZERO, U256::ZERO, false)));
        let tx_response = alloy_rpc_types_eth::Transaction {
            inner: Recovered::new_unchecked(envelope, from),
            effective_gas_price: Some(1000),
            block_hash: None,
            block_number: None,
            block_timestamp: None,
            transaction_index: None,
        };

        // Convert the transaction response into a transaction request via
        // From<TransactionResponse>, and check that the fields are correctly populated.
        let req: TransactionRequest = tx_response.into();

        assert_eq!(TransactionBuilder::from(&req).unwrap(), from);
        assert_eq!(TransactionBuilder::chain_id(&req).unwrap(), 1337);
        assert_eq!(TransactionBuilder::nonce(&req).unwrap(), 12);
        assert_eq!(TransactionBuilder::max_priority_fee_per_gas(&req).unwrap(), 123);
        assert_eq!(TransactionBuilder::max_fee_per_gas(&req).unwrap(), 1234);
        assert_eq!(TransactionBuilder::gas_limit(&req).unwrap(), 21000);
        assert_eq!(TransactionBuilder::to(&req).unwrap(), to);
        assert_eq!(TransactionBuilder::value(&req).unwrap(), 111);
        assert_eq!(
            *TransactionBuilder::access_list(&req).unwrap(),
            AccessList::from(vec![access_list_item])
        );
        assert_eq!(*TransactionBuilder::input(&req).unwrap(), Bytes::new());
    }

    #[test]
    fn set_input_clears_conflicting_data() {
        let mut req: TransactionRequest = serde_json::from_str(r#"{"data":"0x1111"}"#).unwrap();
        let replacement = Bytes::from_static(&[0x22, 0x22]);

        req.set_input(replacement.clone());

        assert_eq!(req.input.input.as_ref(), Some(&replacement));
        assert_eq!(req.input.data, None);
        assert_eq!(req.input.unique_input().unwrap(), Some(&replacement));
        assert_eq!(TransactionBuilder::input(&req), Some(&replacement));
        let serialized = serde_json::to_value(&req).unwrap();
        assert!(serialized.get("data").is_none());
        assert_eq!(serialized.get("input"), Some(&serde_json::json!("0x2222")));
    }

    #[test]
    fn set_input_kind_data_clears_conflicting_input() {
        let mut req = TransactionRequest::default()
            .with_nonce(1)
            .with_gas_limit(21_000)
            .with_max_fee_per_gas(10)
            .with_max_priority_fee_per_gas(1)
            .with_to(Address::ZERO)
            .with_input(Bytes::from_static(&[0x11, 0x11]));
        let replacement = Bytes::from_static(&[0x33, 0x33]);

        req.set_input_kind(replacement.clone(), TransactionInputKind::Data);

        assert_eq!(req.input.input, None);
        assert_eq!(req.input.data.as_ref(), Some(&replacement));
        assert_eq!(req.input.unique_input().unwrap(), Some(&replacement));
        assert_eq!(TransactionBuilder::input(&req), Some(&replacement));

        let serialized = serde_json::to_value(&req).unwrap();
        assert!(serialized.get("input").is_none());
        assert_eq!(serialized.get("data"), Some(&serde_json::json!("0x3333")));

        let typed = req.build_unsigned().unwrap();
        assert_eq!(typed.input(), &replacement);
    }

    #[test]
    fn set_input_kind_transitions_cleanly() {
        let first = Bytes::from_static(&[0x01]);
        let second = Bytes::from_static(&[0x02]);
        let third = Bytes::from_static(&[0x03]);
        let fourth = Bytes::from_static(&[0x04]);

        let req = TransactionRequest::default()
            .with_input_kind(first.clone(), TransactionInputKind::Data);
        assert_eq!(req.input.input, None);
        assert_eq!(req.input.data.as_ref(), Some(&first));

        let req = req.with_input_kind(second.clone(), TransactionInputKind::Input);
        assert_eq!(req.input.input.as_ref(), Some(&second));
        assert_eq!(req.input.data, None);
        assert_eq!(req.input.unique_input().unwrap(), Some(&second));

        let req = req.with_input_kind(third.clone(), TransactionInputKind::Both);
        assert_eq!(req.input.input.as_ref(), Some(&third));
        assert_eq!(req.input.data.as_ref(), Some(&third));
        assert_eq!(req.input.unique_input().unwrap(), Some(&third));

        let req = req.with_input_kind(fourth.clone(), TransactionInputKind::Data);
        assert_eq!(req.input.input, None);
        assert_eq!(req.input.data.as_ref(), Some(&fourth));
        assert_eq!(req.input.unique_input().unwrap(), Some(&fourth));
    }
}
