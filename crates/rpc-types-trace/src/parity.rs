//! Types for trace module.
//!
//! See <https://openethereum.github.io/JSONRPC-trace-module>

use alloy_primitives::{Address, BlockHash, Bytes, TxHash, B256, U256, U64};
use alloy_rpc_types_eth::BlockNumHash;
use serde::{de, ser::SerializeStruct, Deserialize, Deserializer, Serialize, Serializer};
use std::{
    collections::BTreeMap,
    ops::{Deref, DerefMut},
};

/// Different Trace diagnostic targets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TraceType {
    /// Default trace
    #[default]
    Trace,
    /// Provides a full trace of the VM’s state throughout the execution of the transaction,
    /// including for any subcalls.
    VmTrace,
    /// Provides information detailing all altered portions of the Ethereum state made due to the
    /// execution of the transaction.
    StateDiff,
}

/// The Outcome of a traced transaction with optional settings
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceResults {
    /// Output of the trace
    #[serde(deserialize_with = "alloy_serde::null_as_default")]
    pub output: Bytes,
    /// Enabled if [TraceType::StateDiff] is provided
    pub state_diff: Option<StateDiff>,
    /// Enabled if [TraceType::Trace] is provided, otherwise an empty vec
    #[serde(default)]
    pub trace: Vec<TransactionTrace>,
    /// Enabled if [TraceType::VmTrace] is provided
    pub vm_trace: Option<VmTrace>,
}

// === impl TraceResults ===

impl TraceResults {
    /// Sets the gas used of the root trace.
    ///
    /// The root trace's gasUsed should mirror the actual gas used by the transaction.
    ///
    /// This allows setting it manually by consuming the execution result's gas for example.
    pub fn set_root_trace_gas_used(&mut self, gas_used: u64) {
        if let Some(r) = self.trace.first_mut().and_then(|t| t.result.as_mut()) {
            r.set_gas_used(gas_used)
        }
    }
}

/// A `FullTrace` with an additional transaction hash
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceResultsWithTransactionHash {
    /// The recorded trace.
    #[serde(flatten)]
    pub full_trace: TraceResults,
    /// Hash of the traced transaction.
    #[doc(alias = "tx_hash")]
    pub transaction_hash: B256,
}

/// A changed value
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedType<T> {
    /// Original value
    pub from: T,
    /// New value
    pub to: T,
}

/// Represents how a value changed.
///
/// This is used for statediff.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Delta<T> {
    /// Existing value didn't change.
    #[default]
    #[serde(rename = "=")]
    Unchanged,
    /// New storage value added.
    #[serde(rename = "+")]
    Added(T),
    /// Existing storage value removed.
    #[serde(rename = "-")]
    Removed(T),
    /// Existing storage value changed.
    #[serde(rename = "*")]
    Changed(ChangedType<T>),
}

// === impl Delta ===

impl<T> Delta<T> {
    /// Creates a new [Delta::Changed] variant
    pub const fn changed(from: T, to: T) -> Self {
        Self::Changed(ChangedType { from, to })
    }

    /// Returns true if the value is unchanged
    pub const fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    /// Returns true if the value is added
    pub const fn is_added(&self) -> bool {
        matches!(self, Self::Added(_))
    }

    /// Returns true if the value is removed
    pub const fn is_removed(&self) -> bool {
        matches!(self, Self::Removed(_))
    }

    /// Returns true if the value is changed
    pub const fn is_changed(&self) -> bool {
        matches!(self, Self::Changed(_))
    }

    /// Returns the value if the delta is [`Delta::Added`]
    pub const fn as_added(&self) -> Option<&T> {
        match self {
            Self::Added(value) => Some(value),
            _ => None,
        }
    }

    /// Returns the value if the delta is [`Delta::Removed`]
    pub const fn as_removed(&self) -> Option<&T> {
        match self {
            Self::Removed(value) => Some(value),
            _ => None,
        }
    }

    /// Returns the [`ChangedType`] if the delta is [`Delta::Changed`]
    pub const fn as_changed(&self) -> Option<&ChangedType<T>> {
        match self {
            Self::Changed(changed) => Some(changed),
            _ => None,
        }
    }
}

/// The diff of an account after a transaction
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountDiff {
    /// How the balance changed, if at all
    pub balance: Delta<U256>,
    /// How the code changed, if at all
    pub code: Delta<Bytes>,
    /// How the nonce changed, if at all
    // TODO: Change type to `u64` and write custom serde for `Delta`
    pub nonce: Delta<U64>,
    /// All touched/changed storage values
    pub storage: BTreeMap<B256, Delta<B256>>,
}

/// New-type for list of account diffs
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StateDiff(pub BTreeMap<Address, AccountDiff>);

impl Deref for StateDiff {
    type Target = BTreeMap<Address, AccountDiff>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for StateDiff {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Represents the various types of actions recorded during tracing
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type", content = "action")]
pub enum Action {
    /// Regular call
    Call(CallAction),
    /// A CREATE call
    Create(CreateAction),
    /// Parity style traces never renamed suicide to selfdestruct: <https://eips.ethereum.org/EIPS/eip-6>
    ///
    /// For compatibility reasons, this is serialized as `suicide`: <https://github.com/paradigmxyz/reth/issues/3721>
    #[serde(rename = "suicide", alias = "selfdestruct")]
    Selfdestruct(SelfdestructAction),
    /// Rewards if any (pre POS)
    Reward(RewardAction),
}

impl Default for Action {
    fn default() -> Self {
        Self::Call(CallAction::default())
    }
}

impl Action {
    /// Returns true if this is a call action
    pub const fn is_call(&self) -> bool {
        matches!(self, Self::Call(_))
    }

    /// Returns true if this is a create action
    pub const fn is_create(&self) -> bool {
        matches!(self, Self::Create(_))
    }

    /// Returns true if this is a selfdestruct action
    pub const fn is_selfdestruct(&self) -> bool {
        matches!(self, Self::Selfdestruct(_))
    }
    /// Returns true if this is a reward action
    pub const fn is_reward(&self) -> bool {
        matches!(self, Self::Reward(_))
    }

    /// Returns the [`CallAction`] if it is [`Action::Call`]
    pub const fn as_call(&self) -> Option<&CallAction> {
        match self {
            Self::Call(action) => Some(action),
            _ => None,
        }
    }

    /// Returns the [`CreateAction`] if it is [`Action::Create`]
    pub const fn as_create(&self) -> Option<&CreateAction> {
        match self {
            Self::Create(action) => Some(action),
            _ => None,
        }
    }

    /// Returns the [`SelfdestructAction`] if it is [`Action::Selfdestruct`]
    pub const fn as_selfdestruct(&self) -> Option<&SelfdestructAction> {
        match self {
            Self::Selfdestruct(action) => Some(action),
            _ => None,
        }
    }

    /// Returns the [`RewardAction`] if it is [`Action::Reward`]
    pub const fn as_reward(&self) -> Option<&RewardAction> {
        match self {
            Self::Reward(action) => Some(action),
            _ => None,
        }
    }

    /// Returns what kind of action this is
    pub const fn kind(&self) -> ActionType {
        match self {
            Self::Call(_) => ActionType::Call,
            Self::Create(_) => ActionType::Create,
            Self::Selfdestruct(_) => ActionType::Selfdestruct,
            Self::Reward(_) => ActionType::Reward,
        }
    }

    /// Returns true if this action contains the given address.
    pub fn contains_address(&self, address: Address) -> bool {
        match self {
            Self::Call(CallAction { from, to, .. }) => *from == address || *to == address,
            Self::Create(CreateAction { from, .. }) => *from == address,
            Self::Reward(RewardAction { author, .. }) => *author == address,
            Self::Selfdestruct(SelfdestructAction { address: destroyed, .. }) => {
                *destroyed == address
            }
        }
    }
}

/// An external action type.
///
/// Used as enum identifier for [Action]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionType {
    /// Contract call.
    Call,
    /// Contract creation.
    Create,
    /// Contract suicide/selfdestruct.
    #[serde(rename = "suicide", alias = "selfdestruct")]
    Selfdestruct,
    /// A block reward.
    Reward,
}

/// Call type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallType {
    /// None
    #[default]
    None,
    /// Call
    Call,
    /// Call code
    CallCode,
    /// Delegate call
    DelegateCall,
    /// Static call
    StaticCall,
    /// Authorized call
    AuthCall,
}

impl core::fmt::Display for CallType {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::None => write!(f, "NONE"),
            Self::Call => write!(f, "CALL"),
            Self::CallCode => write!(f, "CALLCODE"),
            Self::DelegateCall => write!(f, "DELEGATECALL"),
            Self::StaticCall => write!(f, "STATICCALL"),
            Self::AuthCall => write!(f, "AUTHCALL"),
        }
    }
}

/// Represents a certain [CallType] of a _call_ or message transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CallAction {
    /// Address of the sending account.
    pub from: Address,
    /// The type of the call.
    pub call_type: CallType,
    /// The gas available for executing the call.
    #[serde(with = "alloy_serde::quantity")]
    pub gas: u64,
    /// EIP-8037 state gas reservoir available when this frame is entered.
    ///
    /// Reported on every Amsterdam frame, including zero; omitted before activation. `None`
    /// means not reported. See [EIP-8037](https://eips.ethereum.org/EIPS/eip-8037) and the
    /// [trace schema proposal](https://github.com/ethereum/execution-apis/pull/895).
    #[serde(default, with = "alloy_serde::quantity::opt", skip_serializing_if = "Option::is_none")]
    pub state_gas_reservoir: Option<u64>,
    /// The input data provided to the call.
    pub input: Bytes,
    /// Address of the destination/target account.
    pub to: Address,
    /// Value transferred to the destination account.
    pub value: U256,
}

/// Creation method.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CreationMethod {
    /// None
    #[default]
    None,
    /// Create
    Create,
    /// Create2
    Create2,
    /// EofCreate
    EofCreate,
}

/// Represents a _create_ action, either a `CREATE` operation or a CREATE transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CreateAction {
    /// The address of the creator.
    pub from: Address,
    /// The gas available for the creation init code.
    #[serde(with = "alloy_serde::quantity")]
    pub gas: u64,
    /// EIP-8037 state gas reservoir available when this frame is entered.
    ///
    /// Reported on every Amsterdam frame, including zero; omitted before activation. `None`
    /// means not reported. See [EIP-8037](https://eips.ethereum.org/EIPS/eip-8037) and the
    /// [trace schema proposal](https://github.com/ethereum/execution-apis/pull/895).
    #[serde(default, with = "alloy_serde::quantity::opt", skip_serializing_if = "Option::is_none")]
    pub state_gas_reservoir: Option<u64>,
    /// The init code.
    pub init: Bytes,
    /// The value with which the new account is endowed.
    pub value: U256,
    /// The contract creation method.
    // Note: this deserializes default because it's not yet supported by all clients
    #[serde(default)]
    pub creation_method: CreationMethod,
}

/// What kind of reward.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RewardType {
    /// Block rewards
    Block,
    /// Reward for uncle block
    Uncle,
}

/// Recorded reward of a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RewardAction {
    /// Author's address.
    pub author: Address,
    /// Reward type.
    pub reward_type: RewardType,
    /// Reward amount.
    pub value: U256,
}

impl RewardAction {
    /// Helper to construct a [`LocalizedTransactionTrace`] that describes a reward to the block
    /// beneficiary.
    pub const fn into_localized_trace(self, block: BlockNumHash) -> LocalizedTransactionTrace {
        LocalizedTransactionTrace {
            block_hash: Some(block.hash),
            block_number: Some(block.number),
            transaction_hash: None,
            transaction_position: None,
            trace: TransactionTrace {
                trace_address: vec![],
                subtraces: 0,
                action: Action::Reward(self),
                error: None,
                result: None,
            },
        }
    }
}

/// Represents a _selfdestruct_ action fka `suicide`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfdestructAction {
    /// destroyed/suicided address.
    pub address: Address,
    /// Balance of the contract just before it was destroyed.
    pub balance: U256,
    /// destroyed contract heir.
    pub refund_address: Address,
}

/// Outcome of a CALL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallOutput {
    /// Gas used by the call.
    #[serde(with = "alloy_serde::quantity")]
    pub gas_used: u64,
    /// Net EIP-8037 state gas used by this frame and its descendants.
    ///
    /// Signed: negative when state refills exceed charges, serialized with a leading minus sign
    /// (for example `-0x5`). Zero for a reverted frame. Includes state charges funded by
    /// execution gas, and is not part of `gas_used`. Omitted before Amsterdam; `None` means not
    /// reported. See [EIP-8037](https://eips.ethereum.org/EIPS/eip-8037) and the
    /// [trace schema proposal](https://github.com/ethereum/execution-apis/pull/895).
    #[serde(default, with = "signed_quantity_opt", skip_serializing_if = "Option::is_none")]
    pub state_gas_used: Option<i64>,
    /// The output data of the call.
    #[serde(default, deserialize_with = "alloy_serde::null_as_default")]
    pub output: Bytes,
}

/// Outcome of a CREATE.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateOutput {
    /// Address of the created contract.
    pub address: Address,
    /// Contract code.
    pub code: Bytes,
    /// Gas used by the call.
    #[serde(with = "alloy_serde::quantity")]
    pub gas_used: u64,
    /// Net EIP-8037 state gas used by this frame and its descendants.
    ///
    /// Signed: negative when state refills exceed charges, serialized with a leading minus sign
    /// (for example `-0x5`). Zero for a reverted frame. Includes state charges funded by
    /// execution gas, and is not part of `gas_used`. Omitted before Amsterdam; `None` means not
    /// reported. See [EIP-8037](https://eips.ethereum.org/EIPS/eip-8037) and the
    /// [trace schema proposal](https://github.com/ethereum/execution-apis/pull/895).
    #[serde(default, with = "signed_quantity_opt", skip_serializing_if = "Option::is_none")]
    pub state_gas_used: Option<i64>,
}

/// Represents the output of a trace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum TraceOutput {
    /// Output of a CREATE transaction.
    Create(CreateOutput),
    /// Output of a regular call transaction.
    Call(CallOutput),
}

impl<'de> Deserialize<'de> for TraceOutput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OutputFields {
            address: Option<Address>,
            code: Option<Bytes>,
            #[serde(with = "alloy_serde::quantity")]
            gas_used: u64,
            #[serde(default, with = "signed_quantity_opt")]
            state_gas_used: Option<i64>,
            output: Option<Bytes>,
        }

        let OutputFields { address, code, gas_used, state_gas_used, output } =
            OutputFields::deserialize(deserializer)?;

        match (address, code) {
            (Some(address), Some(code)) => {
                Ok(Self::Create(CreateOutput { address, code, gas_used, state_gas_used }))
            }
            (None, None) => Ok(Self::Call(CallOutput {
                gas_used,
                state_gas_used,
                output: output.unwrap_or_default(),
            })),
            (Some(_), None) => Err(de::Error::missing_field("code")),
            (None, Some(_)) => Err(de::Error::missing_field("address")),
        }
    }
}

impl TraceOutput {
    /// Returns the output of this trace.
    pub const fn output(&self) -> &Bytes {
        match self {
            Self::Call(call) => &call.output,
            Self::Create(create) => &create.code,
        }
    }

    /// Returns the [`CallOutput`] if it is [`TraceOutput::Call`]
    pub const fn as_call(&self) -> Option<&CallOutput> {
        match self {
            Self::Call(output) => Some(output),
            _ => None,
        }
    }

    /// Returns the [`CreateOutput`] if it is [`TraceOutput::Create`]
    pub const fn as_create(&self) -> Option<&CreateOutput> {
        match self {
            Self::Create(output) => Some(output),
            _ => None,
        }
    }

    /// Returns the address of the created contract if this is a CREATE trace.
    pub fn created_contract(&self) -> Option<Address> {
        self.as_create().map(|create| create.address)
    }

    /// Consumes the output of this trace.
    pub fn into_output(self) -> Bytes {
        match self {
            Self::Call(call) => call.output,
            Self::Create(create) => create.code,
        }
    }

    /// Returns the gas used by this trace.
    pub const fn gas_used(&self) -> u64 {
        match self {
            Self::Call(call) => call.gas_used,
            Self::Create(create) => create.gas_used,
        }
    }

    /// Sets the gas used by this trace.
    pub const fn set_gas_used(&mut self, gas_used: u64) {
        match self {
            Self::Call(call) => call.gas_used = gas_used,
            Self::Create(create) => create.gas_used = gas_used,
        }
    }
}

/// A parity style trace of a transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
#[doc(alias = "TxTrace")]
pub struct TransactionTrace {
    /// Represents what kind of trace this is
    #[serde(flatten)]
    pub action: Action,
    /// The error message if the transaction failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Output of the trace, can be CALL or CREATE
    #[serde(default)]
    pub result: Option<TraceOutput>,
    /// How many subtraces this trace has.
    pub subtraces: usize,
    /// The identifier of this transaction trace in the set.
    ///
    /// This gives the exact location in the call trace
    /// [index in root CALL, index in first CALL, index in second CALL, …].
    pub trace_address: Vec<usize>,
}

impl TransactionTrace {
    /// Returns true if this trace contains the given address in its action or result.
    pub fn contains_address(&self, address: Address) -> bool {
        if self.action.contains_address(address) {
            return true;
        }

        let Some(out) = &self.result else { return false };

        out.created_contract() == Some(address)
    }
}

/// A wrapper for [TransactionTrace] that includes additional information about the transaction.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[doc(alias = "LocalizedTxTrace")]
pub struct LocalizedTransactionTrace {
    /// Trace of the transaction and its result.
    #[serde(flatten)]
    pub trace: TransactionTrace,
    /// Hash of the block, if not pending.
    ///
    /// Note: this deviates from <https://openethereum.github.io/JSONRPC-trace-module#trace_transaction> which always returns a block number
    pub block_hash: Option<BlockHash>,
    /// Block number the transaction is included in, None if pending.
    ///
    /// Note: this deviates from <https://openethereum.github.io/JSONRPC-trace-module#trace_transaction> which always returns a block number
    pub block_number: Option<u64>,
    /// Hash of the transaction, or `None` for non-transaction traces such as rewards.
    #[doc(alias = "tx_hash")]
    pub transaction_hash: Option<TxHash>,
    /// Transaction index within the block, or `None` if pending or not associated with a
    /// transaction.
    #[doc(alias = "tx_position", alias = "transaction_index", alias = "tx_index")]
    pub transaction_position: Option<u64>,
}

impl LocalizedTransactionTrace {
    /// Sets the gas used of this trace.
    ///
    /// This is intended to manually set the root trace's gas used to the actual gas used by the
    /// transaction, e.g. for geth's [`FlatCallFrame`](crate::geth::call::FlatCallFrame)
    pub const fn set_gas_used(&mut self, gas_used: u64) {
        if let Some(res) = self.trace.result.as_mut() {
            res.set_gas_used(gas_used);
        }
    }

    /// Returns true if this trace contains the given address in its action or result.
    pub fn contains_address(&self, address: Address) -> bool {
        self.trace.contains_address(address)
    }
}

// Implement Serialize manually to ensure consistent ordering of fields to match other client's
// format
impl Serialize for LocalizedTransactionTrace {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut s = serializer.serialize_struct("LocalizedTransactionTrace", 9)?;

        let TransactionTrace { action, error, result, subtraces, trace_address } = &self.trace;

        match action {
            Action::Call(call_action) => {
                s.serialize_field("action", call_action)?;
            }
            Action::Create(create_action) => {
                s.serialize_field("action", create_action)?;
            }
            Action::Selfdestruct(selfdestruct_action) => {
                s.serialize_field("action", selfdestruct_action)?;
            }
            Action::Reward(reward_action) => {
                s.serialize_field("action", reward_action)?;
            }
        }
        if let Some(block_hash) = self.block_hash {
            s.serialize_field("blockHash", &block_hash)?;
        }
        if let Some(block_number) = self.block_number {
            s.serialize_field("blockNumber", &block_number)?;
        }

        if let Some(error) = error {
            s.serialize_field("error", error)?;
        }
        match result {
            Some(TraceOutput::Call(call)) => s.serialize_field("result", call)?,
            Some(TraceOutput::Create(create)) => s.serialize_field("result", create)?,
            None => s.serialize_field("result", &None::<()>)?,
        }

        s.serialize_field("subtraces", &subtraces)?;
        s.serialize_field("traceAddress", &trace_address)?;

        s.serialize_field("transactionHash", &self.transaction_hash)?;
        s.serialize_field("transactionPosition", &self.transaction_position)?;

        s.serialize_field("type", &action.kind())?;

        s.end()
    }
}

/// A record of a full VM trace for a CALL/CREATE.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmTrace {
    /// The code to be executed.
    pub code: Bytes,
    /// All executed instructions.
    pub ops: Vec<VmInstruction>,
}

impl VmTrace {
    /// Iterates over storage writes recorded by this trace's instructions.
    ///
    /// Each item is `(program_counter, storage_key, written_value)`. Instructions without an
    /// execution record or a storage write are skipped.
    ///
    /// This only visits [`Self::ops`]. To include writes in a [`VmInstruction::sub`] trace, call
    /// this method on that trace separately.
    pub fn storage_writes(&self) -> impl Iterator<Item = (usize, U256, U256)> + '_ {
        self.ops.iter().filter_map(|op| {
            let store = op.ex.as_ref()?.store.as_ref()?;
            Some((op.pc, store.key, store.val))
        })
    }
}

/// A record of a single VM instruction, opcode level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmInstruction {
    /// The gas cost for this instruction.
    pub cost: u64,
    /// Net EIP-8037 state gas charged by this instruction before any child frame executes.
    ///
    /// Positive for a charge, negative for a state refill. Omitted when zero and before
    /// Amsterdam. See [EIP-8037](https://eips.ethereum.org/EIPS/eip-8037) and the
    /// [trace schema proposal](https://github.com/ethereum/execution-apis/pull/895).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_gas_cost: Option<i64>,
    /// Information concerning the execution of the operation.
    pub ex: Option<VmExecutedOperation>,
    /// The program counter.
    pub pc: usize,
    /// Subordinate trace of the CALL/CREATE if applicable.
    pub sub: Option<VmTrace>,
    /// Stringified opcode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    /// Index of the instruction in the set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idx: Option<String>,
}

/// A record of an executed VM operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmExecutedOperation {
    /// The total gas used.
    pub used: u64,
    /// The EIP-8037 state gas reservoir remaining after this operation.
    ///
    /// Omitted when zero and before Amsterdam. See
    /// [EIP-8037](https://eips.ethereum.org/EIPS/eip-8037) and the
    /// [trace schema proposal](https://github.com/ethereum/execution-apis/pull/895).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_used: Option<u64>,
    /// The stack item placed, if any.
    pub push: Vec<U256>,
    /// If altered, the memory delta.
    pub mem: Option<MemoryDelta>,
    /// The altered storage value, if any.
    pub store: Option<StorageDelta>,
}

/// A diff of some chunk of memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDelta {
    /// Offset into memory the change begins.
    pub off: usize,
    /// The changed data.
    pub data: Bytes,
}

/// A diff of some storage value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageDelta {
    /// Storage key.
    pub key: U256,
    /// Storage value belonging to the key.
    pub val: U256,
}

/// (De)serializes an optional `i64` as a hex quantity with a leading minus sign for negative
/// values, e.g. `0x17e80` or `-0x5`, as used by the signed state gas fields of the
/// [trace schema proposal](https://github.com/ethereum/execution-apis/pull/895).
///
/// Deserialization also accepts a JSON integer.
mod signed_quantity_opt {
    use serde::{de, Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        value: &Option<i64>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(v) if *v < 0 => serializer.collect_str(&format_args!("-{:#x}", v.unsigned_abs())),
            Some(v) => serializer.collect_str(&format_args!("{v:#x}")),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<i64>, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr<'a> {
            Int(i64),
            #[serde(borrow)]
            Str(std::borrow::Cow<'a, str>),
        }

        match Option::<Repr<'_>>::deserialize(deserializer)? {
            None => Ok(None),
            Some(Repr::Int(v)) => Ok(Some(v)),
            Some(Repr::Str(s)) => parse(&s).map(Some).map_err(de::Error::custom),
        }
    }

    fn parse(s: &str) -> Result<i64, String> {
        let (negative, unsigned) = match s.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, s),
        };
        let digits = unsigned
            .strip_prefix("0x")
            .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| format!("invalid signed quantity {s:?}: expected (-)0x-prefixed hex"))?;
        let magnitude = u64::from_str_radix(digits, 16)
            .map_err(|err| format!("invalid signed quantity {s:?}: {err}"))?;
        let value = if negative {
            0i64.checked_sub_unsigned(magnitude)
        } else {
            i64::try_from(magnitude).ok()
        };
        value.ok_or_else(|| format!("signed quantity {s:?} does not fit in an i64"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use similar_asserts::assert_eq;
    use std::str::FromStr;

    // From the `trace-call-amsterdam-state-gas` fixture of
    // <https://github.com/ethereum/execution-apis/pull/895>, with the vmTrace ops trimmed.
    #[test]
    fn amsterdam_state_gas_trace_results_roundtrip() {
        let expected = json!({
            "output": "0x",
            "trace": [{
                "action": {
                    "callType": "call",
                    "from": "0x0000000000000000000000000000000000000000",
                    "to": "0x7dcd17433742f4c0ca53122ab541d0ba67fc27df",
                    "gas": "0x1c988d8",
                    "stateGasReservoir": "0x0",
                    "input": "0x01",
                    "value": "0x0"
                },
                "result": { "gasUsed": "0x64b0", "stateGasUsed": "0x17e80", "output": "0x" },
                "subtraces": 0,
                "traceAddress": [],
                "type": "call"
            }],
            "stateDiff": null,
            "vmTrace": {
                "code": "0x3680600080376000206000548082558060010160005560005263656d697460206000a2",
                "ops": [
                    {
                        "pc": 14, "cost": 12100, "stateGasCost": 97920,
                        "ex": {
                            "used": 29872796, "push": [], "mem": null,
                            "store": {
                                "key": "0x5fe7f977e71dba2ea1a68e21057beebb9be2ac30c6410aa38d4f3fbe41dcffd2",
                                "val": "0x33"
                            }
                        },
                        "sub": null, "op": "SSTORE"
                    },
                    {
                        "pc": 21, "cost": 10100,
                        "ex": {
                            "used": 29862684, "push": [], "mem": null,
                            "store": { "key": "0x0", "val": "0x34" }
                        },
                        "sub": null, "op": "SSTORE"
                    }
                ]
            }
        });

        let results: TraceResults = serde_json::from_value(expected.clone()).unwrap();
        let trace = &results.trace[0];
        let Action::Call(action) = &trace.action else { panic!("expected a call action") };
        assert_eq!(action.state_gas_reservoir, Some(0));
        let Some(TraceOutput::Call(output)) = &trace.result else {
            panic!("expected a call output")
        };
        assert_eq!(output.gas_used, 0x64b0);
        assert_eq!(output.state_gas_used, Some(0x17e80));

        let ops = &results.vm_trace.as_ref().unwrap().ops;
        assert_eq!(ops[0].state_gas_cost, Some(97920));
        assert_eq!(ops[0].ex.as_ref().unwrap().state_used, None);
        assert_eq!(ops[1].state_gas_cost, None);

        assert_eq!(serde_json::to_value(&results).unwrap(), expected);
    }

    #[test]
    fn state_gas_fields_are_omitted_when_not_reported() {
        let action = serde_json::to_value(CallAction::default()).unwrap();
        assert!(action.get("stateGasReservoir").is_none());
        let action = serde_json::to_value(CreateAction::default()).unwrap();
        assert!(action.get("stateGasReservoir").is_none());

        let output: TraceOutput =
            serde_json::from_value(json!({ "gasUsed": "0x1", "output": "0x" })).unwrap();
        assert_eq!(output.as_call().unwrap().state_gas_used, None);
        assert!(serde_json::to_value(&output).unwrap().get("stateGasUsed").is_none());

        let instruction: VmInstruction = serde_json::from_value(json!({
            "pc": 0, "cost": 3,
            "ex": { "used": 7, "push": [], "mem": null, "store": null },
            "sub": null
        }))
        .unwrap();
        assert_eq!(instruction.state_gas_cost, None);
        assert_eq!(instruction.ex.as_ref().unwrap().state_used, None);
        let json = serde_json::to_value(&instruction).unwrap();
        assert!(json.get("stateGasCost").is_none());
        assert!(json["ex"].get("stateUsed").is_none());
    }

    #[test]
    fn create_trace_state_gas_roundtrip() {
        let expected = json!({
            "action": {
                "from": "0x0000000000000000000000000000000000000001",
                "gas": "0x10000",
                "stateGasReservoir": "0x2a",
                "init": "0x00",
                "value": "0x0",
                "creationMethod": "create"
            },
            "result": {
                "address": "0x0000000000000000000000000000000000000002",
                "code": "0x00",
                "gasUsed": "0x100",
                "stateGasUsed": "-0x5"
            },
            "subtraces": 0,
            "traceAddress": [0],
            "type": "create"
        });
        let trace: TransactionTrace = serde_json::from_value(expected.clone()).unwrap();
        let Action::Create(action) = &trace.action else { panic!("expected a create action") };
        assert_eq!(action.state_gas_reservoir, Some(42));
        let Some(TraceOutput::Create(output)) = &trace.result else {
            panic!("expected a create output")
        };
        assert_eq!(output.state_gas_used, Some(-5));
        assert_eq!(serde_json::to_value(&trace).unwrap(), expected);
    }

    #[test]
    fn vm_trace_state_used_roundtrip() {
        let expected = json!({
            "pc": 3, "cost": 5000, "stateGasCost": -97920,
            "ex": { "used": 100, "stateUsed": 97920, "push": [], "mem": null, "store": null },
            "sub": null
        });
        let instruction: VmInstruction = serde_json::from_value(expected.clone()).unwrap();
        assert_eq!(instruction.state_gas_cost, Some(-97920));
        assert_eq!(instruction.ex.as_ref().unwrap().state_used, Some(97920));
        assert_eq!(serde_json::to_value(&instruction).unwrap(), expected);
    }

    #[test]
    fn signed_quantity_serde() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        struct Wrapper(#[serde(with = "signed_quantity_opt")] Option<i64>);

        for (value, encoded) in [
            (0, "0x0"),
            (1, "0x1"),
            (0x17e80, "0x17e80"),
            (-5, "-0x5"),
            (i64::MAX, "0x7fffffffffffffff"),
            (i64::MIN, "-0x8000000000000000"),
        ] {
            assert_eq!(serde_json::to_value(Wrapper(Some(value))).unwrap(), json!(encoded));
            assert_eq!(serde_json::from_value::<Wrapper>(json!(encoded)).unwrap().0, Some(value));
        }

        assert_eq!(serde_json::from_value::<Wrapper>(json!(-7)).unwrap().0, Some(-7));
        assert_eq!(serde_json::from_value::<Wrapper>(json!(null)).unwrap().0, None);

        for invalid in [
            "",
            "0x",
            "-0x",
            "5",
            "-5",
            "0xg",
            "0x+5",
            "-0x-5",
            "0x8000000000000000",
            "-0x8000000000000001",
        ] {
            assert!(serde_json::from_value::<Wrapper>(json!(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn vm_trace_storage_writes() {
        let write = |pc, key, val| VmInstruction {
            cost: 0,
            state_gas_cost: None,
            ex: Some(VmExecutedOperation {
                used: 0,
                state_used: None,
                push: Vec::new(),
                mem: None,
                store: Some(StorageDelta { key: U256::from(key), val: U256::from(val) }),
            }),
            pc,
            sub: None,
            op: None,
            idx: None,
        };
        let mut no_store = write(2, 0, 0);
        no_store.ex.as_mut().unwrap().store = None;
        let mut parent = write(5, 9, 44);
        parent.sub = Some(VmTrace { code: Bytes::new(), ops: vec![write(4, 8, 43)] });
        let trace = VmTrace {
            code: Bytes::new(),
            ops: vec![
                VmInstruction { ex: None, ..write(1, 0, 0) },
                no_store,
                write(3, 7, 42),
                parent,
            ],
        };

        assert_eq!(
            trace.storage_writes().collect::<Vec<_>>(),
            vec![(3, U256::from(7), U256::from(42)), (5, U256::from(9), U256::from(44))]
        );
    }

    #[test]
    fn test_transaction_trace() {
        let s = r#"{
            "action": {
                "from": "0x66e29f0b6b1b07071f2fde4345d512386cb66f5f",
                "callType": "call",
                "gas": "0x10bfc",
                "input": "0xf6cd1e8d0000000000000000000000000000000000000000000000000000000000000040000000000000000000000000000000000000000000000000011c37937e080000000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000000000000000000000000000000000000000000000ec6952892271c8ee13f12e118484e03149281c9600000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000080000000000000000000000000000000000000000000000000000000000000010480862479000000000000000000000000000000000000000000000000000000000000004000000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000002000000000000000000000000160f5f00288e9e1cc8655b327e081566e580a71d00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000002000000000000000000000000000000000000000000000000011c37937e080000fffffffffffffffffffffffffffffffffffffffffffffffffee3c86c81f8000000000000000000000000000000000000000000000000000000000000",
                "to": "0x160f5f00288e9e1cc8655b327e081566e580a71d",
                "value": "0x244b"
            },
            "error": "Reverted",
            "result": {
                "gasUsed": "0x9daf",
                "output": "0x000000000000000000000000000000000000000000000000011c37937e080000"
            },
            "subtraces": 3,
            "traceAddress": [],
            "type": "call"
        }"#;
        let val = serde_json::from_str::<TransactionTrace>(s).unwrap();
        serde_json::to_value(val).unwrap();
    }

    #[test]
    fn test_selfdestruct_suicide() {
        let input = r#"{
            "action": {
                "address": "0x66e29f0b6b1b07071f2fde4345d512386cb66f5f",
                "refundAddress": "0x66e29f0b6b1b07071f2fde4345d512386cb66f5f",
                "balance": "0x244b"
            },
            "error": "Reverted",
            "result": {
                "gasUsed": "0x9daf",
                "output": "0x000000000000000000000000000000000000000000000000011c37937e080000"
            },
            "subtraces": 3,
            "traceAddress": [],
            "type": "suicide"
        }"#;
        let val = serde_json::from_str::<TransactionTrace>(input).unwrap();
        assert!(val.action.is_selfdestruct());

        let json = serde_json::to_value(val.clone()).unwrap();
        let expect = serde_json::from_str::<serde_json::Value>(input).unwrap();
        assert_eq!(json, expect);
        let s = serde_json::to_string(&val).unwrap();
        let json = serde_json::from_str::<serde_json::Value>(&s).unwrap();
        assert_eq!(json, expect);

        let input = input.replace("suicide", "selfdestruct");
        let val = serde_json::from_str::<TransactionTrace>(&input).unwrap();
        assert!(val.action.is_selfdestruct());
    }

    #[test]
    fn reward_trace_serializes_null_transaction_fields() {
        for reward_type in [RewardType::Block, RewardType::Uncle] {
            let trace = RewardAction {
                author: Address::with_last_byte(1),
                reward_type,
                value: U256::from(2),
            }
            .into_localized_trace(BlockNumHash::new(35, B256::with_last_byte(2)));
            let value = serde_json::to_value(&trace).unwrap();
            assert_eq!(value.get("transactionHash"), Some(&Value::Null));
            assert_eq!(value.get("transactionPosition"), Some(&Value::Null));
            assert_eq!(value["type"], "reward");
            assert_eq!(value["blockNumber"], 35);
            assert_eq!(serde_json::from_value::<LocalizedTransactionTrace>(value).unwrap(), trace);
        }
    }

    #[derive(Debug)]
    struct TraceTestCase {
        trace: LocalizedTransactionTrace,
        expected_json: Value,
    }

    #[test]
    fn test_serialization_order() {
        let test_cases = [
            TraceTestCase {
                trace: LocalizedTransactionTrace {
                    trace: TransactionTrace {
                        action: Action::Call(CallAction {
                            from: "0x4f4495243837681061c4743b74b3eedf548d56a5".parse::<Address>().unwrap(),
                            call_type: CallType::DelegateCall,
                            gas: 3148955,
                            state_gas_reservoir: None,
                            input: Bytes::from_str("0x585a9fd40000000000000000000000000000000000000000000000000000000000000040a47c5ad9a4af285720eae6cc174a9c75c5bbaf973b00f1a0c191327445b6581000000000000000000000000000000000000000000000000000000000000001e000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000000140000000000000000000000000ce16f69375520ab01377ce7b88f5ba8c48f8d666f61490331372e432315cd97447e3bc452d6c73a6e0536260a88ddab46f85c88d00000000000000000000000000000000000000000000000000000000000001a0000000000000000000000000000000000000000000000000000000000aab8cf0fbfb038751339cb61161fa11789b41a78f1b7b0e12cf8e467d403590b7a5f26f0000000000000000000000000000000000000000000000000000000000000008000000000000000000000000000000000000000000000000000000000000000646616e746f6d0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000002a3078636531364636393337353532306162303133373763653742383866354241384334384638443636360000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000045553444300000000000000000000000000000000000000000000000000000000").unwrap(),
                            to:  "0x99b5fa03a5ea4315725c43346e55a6a6fbd94098".parse::<Address>().unwrap(),
                            value: U256::from(0),
                        }),
                        error: None,
                        result: Some(TraceOutput::Call(CallOutput { gas_used: 32364, state_gas_used: None, output: Bytes::new() })),
                        subtraces: 0,
                        trace_address: vec![0, 10, 0],
                    },
                    block_hash: Some(B256::ZERO),
                    block_number: Some(18557272),
                    transaction_hash: Some(B256::from_str("0x54160ddcdbfaf98a43a43c328ebd44aa99faa765e0daa93e61145b06815a4071").unwrap()),
                    transaction_position: Some(102),
                },
                expected_json: json!({
                    "action": {
                        "from": "0x4f4495243837681061c4743b74b3eedf548d56a5",
                        "callType": "delegatecall",
                        "gas": "0x300c9b",
                        "input": "0x585a9fd40000000000000000000000000000000000000000000000000000000000000040a47c5ad9a4af285720eae6cc174a9c75c5bbaf973b00f1a0c191327445b6581000000000000000000000000000000000000000000000000000000000000001e000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000000140000000000000000000000000ce16f69375520ab01377ce7b88f5ba8c48f8d666f61490331372e432315cd97447e3bc452d6c73a6e0536260a88ddab46f85c88d00000000000000000000000000000000000000000000000000000000000001a0000000000000000000000000000000000000000000000000000000000aab8cf0fbfb038751339cb61161fa11789b41a78f1b7b0e12cf8e467d403590b7a5f26f0000000000000000000000000000000000000000000000000000000000000008000000000000000000000000000000000000000000000000000000000000000646616e746f6d0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000002a3078636531364636393337353532306162303133373763653742383866354241384334384638443636360000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000045553444300000000000000000000000000000000000000000000000000000000",
                        "to": "0x99b5fa03a5ea4315725c43346e55a6a6fbd94098",
                        "value": "0x0"
                    },
                    "blockHash": "0x0000000000000000000000000000000000000000000000000000000000000000",
                    "blockNumber": 18557272,
                    "result": {
                        "gasUsed": "0x7e6c",
                        "output": "0x"
                    },
                    "subtraces": 0,
                    "traceAddress": [
                        0,
                        10,
                        0
                    ],
                    "transactionHash": "0x54160ddcdbfaf98a43a43c328ebd44aa99faa765e0daa93e61145b06815a4071",
                    "transactionPosition": 102,
                    "type": "call"
                }),
            },
            TraceTestCase {
                trace: LocalizedTransactionTrace {
                    trace: TransactionTrace {
                        action: Action::Create(CreateAction{
                            from: "0x4f4495243837681061c4743b74b3eedf548d56a5".parse::<Address>().unwrap(),
                            creation_method: CreationMethod::Create,
                            gas: 3438907,
                            state_gas_reservoir: None,
                            init: Bytes::from_str("0x6080604052600160005534801561001557600080fd5b50610324806100256000396000f3fe608060405234801561001057600080fd5b50600436106100355760003560e01c8062f55d9d1461003a5780631cff79cd1461004f575b600080fd5b61004d6100483660046101da565b610079565b005b61006261005d3660046101fc565b6100bb565b60405161007092919061027f565b60405180910390f35b6002600054141561009d5760405163caa30f5560e01b815260040160405180910390fd5b600260005573ffffffffffffffffffffffffffffffffffffffff8116ff5b60006060600260005414156100e35760405163caa30f5560e01b815260040160405180910390fd5b600260005573ffffffffffffffffffffffffffffffffffffffff85163b610136576040517f6f7c43f100000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b8473ffffffffffffffffffffffffffffffffffffffff16848460405161015d9291906102de565b6000604051808303816000865af19150503d806000811461019a576040519150601f19603f3d011682016040523d82523d6000602084013e61019f565b606091505b50600160005590969095509350505050565b803573ffffffffffffffffffffffffffffffffffffffff811681146101d557600080fd5b919050565b6000602082840312156101ec57600080fd5b6101f5826101b1565b9392505050565b60008060006040848603121561021157600080fd5b61021a846101b1565b9250602084013567ffffffffffffffff8082111561023757600080fd5b818601915086601f83011261024b57600080fd5b81358181111561025a57600080fd5b87602082850101111561026c57600080fd5b6020830194508093505050509250925092565b821515815260006020604081840152835180604085015260005b818110156102b557858101830151858201606001528201610299565b818111156102c7576000606083870101525b50601f01601f191692909201606001949350505050565b818382376000910190815291905056fea264697066735822122032cb5e746816b7fac95205c068b30da37bd40119a57265be331c162cae74712464736f6c63430008090033").unwrap(),
                            value: U256::from(0),
                        }),
                        error: None,
                        result: Some(TraceOutput::Create(CreateOutput { gas_used: 183114, state_gas_used: None, address: "0x7eb6c6c1db08c0b9459a68cfdcedab64f319c138".parse::<Address>().unwrap(), code: Bytes::from_str("0x608060405234801561001057600080fd5b50600436106100355760003560e01c8062f55d9d1461003a5780631cff79cd1461004f575b600080fd5b61004d6100483660046101da565b610079565b005b61006261005d3660046101fc565b6100bb565b60405161007092919061027f565b60405180910390f35b6002600054141561009d5760405163caa30f5560e01b815260040160405180910390fd5b600260005573ffffffffffffffffffffffffffffffffffffffff8116ff5b60006060600260005414156100e35760405163caa30f5560e01b815260040160405180910390fd5b600260005573ffffffffffffffffffffffffffffffffffffffff85163b610136576040517f6f7c43f100000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b8473ffffffffffffffffffffffffffffffffffffffff16848460405161015d9291906102de565b6000604051808303816000865af19150503d806000811461019a576040519150601f19603f3d011682016040523d82523d6000602084013e61019f565b606091505b50600160005590969095509350505050565b803573ffffffffffffffffffffffffffffffffffffffff811681146101d557600080fd5b919050565b6000602082840312156101ec57600080fd5b6101f5826101b1565b9392505050565b60008060006040848603121561021157600080fd5b61021a846101b1565b9250602084013567ffffffffffffffff8082111561023757600080fd5b818601915086601f83011261024b57600080fd5b81358181111561025a57600080fd5b87602082850101111561026c57600080fd5b6020830194508093505050509250925092565b821515815260006020604081840152835180604085015260005b818110156102b557858101830151858201606001528201610299565b818111156102c7576000606083870101525b50601f01601f191692909201606001949350505050565b818382376000910190815291905056fea264697066735822122032cb5e746816b7fac95205c068b30da37bd40119a57265be331c162cae74712464736f6c63430008090033").unwrap() })),
                        subtraces: 0,
                        trace_address: vec![0, 7, 0, 0],
                    },
                    block_hash: Some(B256::from_str("0xd5ac5043011d4f16dba7841fa760c4659644b78f663b901af4673b679605ed0d").unwrap()),
                    block_number: Some(18557272),
                    transaction_hash: Some(B256::from_str("0x54160ddcdbfaf98a43a43c328ebd44aa99faa765e0daa93e61145b06815a4071").unwrap()),
                    transaction_position: Some(102),
                },
                expected_json: json!({
                    "action": {
                        "from": "0x4f4495243837681061c4743b74b3eedf548d56a5",
                        "creationMethod": "create",
                        "gas": "0x34793b",
                        "init": "0x6080604052600160005534801561001557600080fd5b50610324806100256000396000f3fe608060405234801561001057600080fd5b50600436106100355760003560e01c8062f55d9d1461003a5780631cff79cd1461004f575b600080fd5b61004d6100483660046101da565b610079565b005b61006261005d3660046101fc565b6100bb565b60405161007092919061027f565b60405180910390f35b6002600054141561009d5760405163caa30f5560e01b815260040160405180910390fd5b600260005573ffffffffffffffffffffffffffffffffffffffff8116ff5b60006060600260005414156100e35760405163caa30f5560e01b815260040160405180910390fd5b600260005573ffffffffffffffffffffffffffffffffffffffff85163b610136576040517f6f7c43f100000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b8473ffffffffffffffffffffffffffffffffffffffff16848460405161015d9291906102de565b6000604051808303816000865af19150503d806000811461019a576040519150601f19603f3d011682016040523d82523d6000602084013e61019f565b606091505b50600160005590969095509350505050565b803573ffffffffffffffffffffffffffffffffffffffff811681146101d557600080fd5b919050565b6000602082840312156101ec57600080fd5b6101f5826101b1565b9392505050565b60008060006040848603121561021157600080fd5b61021a846101b1565b9250602084013567ffffffffffffffff8082111561023757600080fd5b818601915086601f83011261024b57600080fd5b81358181111561025a57600080fd5b87602082850101111561026c57600080fd5b6020830194508093505050509250925092565b821515815260006020604081840152835180604085015260005b818110156102b557858101830151858201606001528201610299565b818111156102c7576000606083870101525b50601f01601f191692909201606001949350505050565b818382376000910190815291905056fea264697066735822122032cb5e746816b7fac95205c068b30da37bd40119a57265be331c162cae74712464736f6c63430008090033",
                        "value": "0x0"
                    },
                    "blockHash": "0xd5ac5043011d4f16dba7841fa760c4659644b78f663b901af4673b679605ed0d",
                    "blockNumber": 18557272,
                    "result": {
                        "address": "0x7eb6c6c1db08c0b9459a68cfdcedab64f319c138",
                        "code": "0x608060405234801561001057600080fd5b50600436106100355760003560e01c8062f55d9d1461003a5780631cff79cd1461004f575b600080fd5b61004d6100483660046101da565b610079565b005b61006261005d3660046101fc565b6100bb565b60405161007092919061027f565b60405180910390f35b6002600054141561009d5760405163caa30f5560e01b815260040160405180910390fd5b600260005573ffffffffffffffffffffffffffffffffffffffff8116ff5b60006060600260005414156100e35760405163caa30f5560e01b815260040160405180910390fd5b600260005573ffffffffffffffffffffffffffffffffffffffff85163b610136576040517f6f7c43f100000000000000000000000000000000000000000000000000000000815260040160405180910390fd5b8473ffffffffffffffffffffffffffffffffffffffff16848460405161015d9291906102de565b6000604051808303816000865af19150503d806000811461019a576040519150601f19603f3d011682016040523d82523d6000602084013e61019f565b606091505b50600160005590969095509350505050565b803573ffffffffffffffffffffffffffffffffffffffff811681146101d557600080fd5b919050565b6000602082840312156101ec57600080fd5b6101f5826101b1565b9392505050565b60008060006040848603121561021157600080fd5b61021a846101b1565b9250602084013567ffffffffffffffff8082111561023757600080fd5b818601915086601f83011261024b57600080fd5b81358181111561025a57600080fd5b87602082850101111561026c57600080fd5b6020830194508093505050509250925092565b821515815260006020604081840152835180604085015260005b818110156102b557858101830151858201606001528201610299565b818111156102c7576000606083870101525b50601f01601f191692909201606001949350505050565b818382376000910190815291905056fea264697066735822122032cb5e746816b7fac95205c068b30da37bd40119a57265be331c162cae74712464736f6c63430008090033",
                        "gasUsed": "0x2cb4a"
                    },
                    "subtraces": 0,
                    "traceAddress": [
                        0,
                        7,
                        0,
                        0
                    ],
                    "transactionHash": "0x54160ddcdbfaf98a43a43c328ebd44aa99faa765e0daa93e61145b06815a4071",
                    "transactionPosition": 102,
                    "type": "create"
                }),
            }
        ];

        for (i, test_case) in test_cases.iter().enumerate() {
            let serialized = serde_json::to_string(&test_case.trace).unwrap();
            let actual_json: Value = serde_json::from_str(&serialized).unwrap();

            assert_eq!(
                actual_json, test_case.expected_json,
                "Test case {} failed; Trace: {:?}",
                i, test_case.trace
            );
        }
    }

    #[test]
    fn test_deserialize_serialize() {
        let reference_data = r#"{
  "action": {
    "from": "0xc77820eef59629fc8d88154977bc8de8a1b2f4ae",
    "callType": "call",
    "gas": "0x4a0d00",
    "input": "0x12",
    "to": "0x4f4495243837681061c4743b74b3eedf548d56a5",
    "value": "0x0"
  },
  "blockHash": "0xd5ac5043011d4f16dba7841fa760c4659644b78f663b901af4673b679605ed0d",
  "blockNumber": 18557272,
  "result": {
    "gasUsed": "0x17d337",
    "output": "0x"
  },
  "subtraces": 1,
  "traceAddress": [],
  "transactionHash": "0x54160ddcdbfaf98a43a43c328ebd44aa99faa765e0daa93e61145b06815a4071",
  "transactionPosition": 102,
  "type": "call"
}"#;

        let trace: LocalizedTransactionTrace = serde_json::from_str(reference_data).unwrap();
        assert!(trace.trace.action.is_call());
        let serialized = serde_json::to_string_pretty(&trace).unwrap();
        assert_eq!(serialized, reference_data);
    }

    #[test]
    fn test_deserialize_serialize_selfdestruct() {
        let reference_data = r#"{
  "action": {
    "address": "0xc77820eef59629fc8d88154977bc8de8a1b2f4ae",
    "balance": "0x0",
    "refundAddress": "0x4f4495243837681061c4743b74b3eedf548d56a5"
  },
  "blockHash": "0xd5ac5043011d4f16dba7841fa760c4659644b78f663b901af4673b679605ed0d",
  "blockNumber": 18557272,
  "result": {
    "gasUsed": "0x17d337",
    "output": "0x"
  },
  "subtraces": 1,
  "traceAddress": [],
  "transactionHash": "0x54160ddcdbfaf98a43a43c328ebd44aa99faa765e0daa93e61145b06815a4071",
  "transactionPosition": 102,
  "type": "suicide"
}"#;

        let trace: LocalizedTransactionTrace = serde_json::from_str(reference_data).unwrap();
        assert!(trace.trace.action.is_selfdestruct());
        let serialized = serde_json::to_string_pretty(&trace).unwrap();
        assert_eq!(serialized, reference_data);
    }

    #[test]
    fn test_transaction_trace_null_result() {
        let trace = TransactionTrace {
            action: Action::Call(CallAction {
                from: Address::from_str("0x1234567890123456789012345678901234567890").unwrap(),
                call_type: CallType::Call,
                gas: 100000,
                state_gas_reservoir: None,
                input: Bytes::from_str("0x1234").unwrap(),
                to: Address::from_str("0x0987654321098765432109876543210987654321").unwrap(),
                value: U256::from(0),
            }),
            ..Default::default()
        };

        let serialized = serde_json::to_string(&trace).unwrap();
        let deserialized: serde_json::Value = serde_json::from_str(&serialized).unwrap();

        assert_eq!(deserialized["result"], serde_json::Value::Null);
        assert!(deserialized.as_object().unwrap().contains_key("result"));
        assert!(!deserialized.as_object().unwrap().contains_key("error"));

        let deserialized_trace: TransactionTrace = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized_trace.result, None);
    }

    #[test]
    fn test_transaction_trace_error_result() {
        let trace = TransactionTrace { error: Some("Reverted".to_string()), ..Default::default() };

        let serialized = serde_json::to_string(&trace).unwrap();
        let deserialized: serde_json::Value = serde_json::from_str(&serialized).unwrap();

        assert_eq!(deserialized["result"], serde_json::Value::Null);
        assert!(deserialized.as_object().unwrap().contains_key("result"));
        assert!(deserialized.as_object().unwrap().contains_key("error"));

        let deserialized_trace: TransactionTrace = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized_trace.result, None);
    }

    #[test]
    fn test_nethermind_trace_result_null_output_value() {
        let reference_data = r#"{
  "output": null,
  "stateDiff": {
    "0x5e1d1eb61e1164d5a50b28c575da73a29595dff7": {
      "balance": "=",
      "code": "=",
      "nonce": "=",
      "storage": {
        "0x0000000000000000000000000000000000000000000000000000000000000005": {
          "*": {
            "from": "0x0000000000000000000000000000000000000000000000000000000000042f66",
            "to": "0x0000000000000000000000000000000000000000000000000000000000042f67"
          }
        }
      }
    }
  },
  "trace": [],
  "vmTrace": null,
  "transactionHash": "0xe56a5e7455c45b1842b35dbcab9d024b21870ee59820525091e183b573b4f9eb"
}"#;
        let trace =
            serde_json::from_str::<TraceResultsWithTransactionHash>(reference_data).unwrap();
        assert_eq!(trace.full_trace.output, Bytes::default());
    }

    #[test]
    fn test_call_output_missing_output_field() {
        let json = r#"{ "gasUsed": "0x0" }"#;
        let parsed: CallOutput = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.output, Bytes::default());
    }

    #[test]
    fn test_trace_output_call_missing_or_null_output_field() {
        for json in [r#"{ "gasUsed": "0x0" }"#, r#"{ "gasUsed": "0x0", "output": null }"#] {
            let parsed: TraceOutput = serde_json::from_str(json).unwrap();
            let call = parsed.as_call().unwrap();
            assert_eq!(call.gas_used, 0);
            assert_eq!(call.output, Bytes::default());
        }
    }

    #[test]
    fn test_create_output_does_not_match_call_variant() {
        let json = r#"{
            "address": "0x0000000000000000000000000000000000000001",
            "code": "0x6080",
            "gasUsed": "0x10"
        }"#;
        let parsed: TraceOutput = serde_json::from_str(json).unwrap();
        match parsed {
            TraceOutput::Create(_) => {}
            TraceOutput::Call(_) => panic!("CreateOutput JSON deserialized as Call variant"),
        }
    }

    #[test]
    fn test_trace_output_rejects_partial_create_output() {
        let missing_code = r#"{
            "address": "0x0000000000000000000000000000000000000001",
            "gasUsed": "0x10"
        }"#;
        let err = serde_json::from_str::<TraceOutput>(missing_code).unwrap_err().to_string();
        assert!(err.contains("code"), "{err}");

        let missing_address = r#"{
            "code": "0x6080",
            "gasUsed": "0x10"
        }"#;
        let err = serde_json::from_str::<TraceOutput>(missing_address).unwrap_err().to_string();
        assert!(err.contains("address"), "{err}");
    }
}
