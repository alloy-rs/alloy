//! Pre-state Geth tracer types.

use alloy_primitives::{Address, Bytes, B256, U256};
use serde::{Deserialize, Serialize};
use std::collections::{btree_map, BTreeMap};

/// A tracer that records [AccountState]s.
/// The prestate tracer has two modes: prestate and diff
///
/// <https://github.com/ethereum/go-ethereum/blob/91cb6f863a965481e51d5d9c0e5ccd54796fd967/eth/tracers/native/prestate.go#L38>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PreStateFrame {
    /// The default mode returns the accounts necessary to execute a given transaction.
    ///
    /// It re-executes the given transaction and tracks every part of state that is touched.
    Default(PreStateMode),
    /// Diff mode returns the differences between the transaction's pre and post-state (i.e. what
    /// changed because the transaction happened).
    Diff(DiffMode),
}

impl PreStateFrame {
    /// Returns true if this trace was requested without diffmode.
    pub const fn is_default(&self) -> bool {
        matches!(self, Self::Default(_))
    }

    /// Returns true if this trace was requested with diffmode.
    pub const fn is_diff(&self) -> bool {
        matches!(self, Self::Diff(_))
    }

    /// Returns the pre-state accounts needed to execute the transaction if this trace was
    /// requested without diff mode.
    pub const fn as_default(&self) -> Option<&PreStateMode> {
        match self {
            Self::Default(mode) => Some(mode),
            _ => None,
        }
    }

    /// Returns the account states before and after the transaction is executed if this trace was
    /// requested with diffmode.
    pub const fn as_diff(&self) -> Option<&DiffMode> {
        match self {
            Self::Diff(mode) => Some(mode),
            _ => None,
        }
    }

    /// Consumes the type and returns the prestate of the frame.
    pub fn into_pre_state(self) -> BTreeMap<Address, AccountState> {
        match self {
            Self::Default(frame) => frame.0,
            Self::Diff(frame) => frame.pre,
        }
    }

    /// Returns the prestate of the frame.
    pub const fn pre_state(&self) -> &BTreeMap<Address, AccountState> {
        match self {
            Self::Default(frame) => &frame.0,
            Self::Diff(frame) => &frame.pre,
        }
    }
}

impl From<PreStateMode> for PreStateFrame {
    fn from(mode: PreStateMode) -> Self {
        Self::Default(mode)
    }
}

impl From<DiffMode> for PreStateFrame {
    fn from(mode: DiffMode) -> Self {
        Self::Diff(mode)
    }
}

/// Includes all the account states necessary to execute a given transaction.
///
/// This corresponds to the default mode of the [PreStateConfig].
///
/// The [AccountState]'s storage will include all touched slots of an account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreStateMode(pub BTreeMap<Address, AccountState>);

/// Represents the account states before and after the transaction is executed.
///
/// This corresponds to the [DiffMode] of the [PreStateConfig].
///
/// This will only contain changed [AccountState]s, created accounts will not be included in the pre
/// state and selfdestructed accounts will not be included in the post state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiffMode {
    /// The account states after the transaction is executed.
    pub post: BTreeMap<Address, AccountState>,
    /// The account states before the transaction is executed.
    pub pre: BTreeMap<Address, AccountState>,
}

// === impl DiffMode ===

impl DiffMode {
    /// The sets of the [DiffMode] should only contain changed [AccountState]s.
    ///
    /// This will remove all unchanged [AccountState]s from the sets.
    ///
    /// In other words it removes entries that are equal (unchanged) in both the pre and post sets.
    /// An empty post-state extension is omitted if the prestate had no extension.
    pub fn retain_changed(&mut self) -> &mut Self {
        self.pre.retain(|address, pre| {
            if let btree_map::Entry::Occupied(mut entry) = self.post.entry(*address) {
                let post = entry.get_mut();
                #[cfg(feature = "account-ext")]
                if post.is_redundant_extension_clear(pre) {
                    post.extension = None;
                }
                if post == pre {
                    // remove unchanged account state from both sets
                    entry.remove();
                    return false;
                }
            }

            true
        });
        self
    }

    /// Removes all zero values from the storage of the [AccountState]s.
    pub fn remove_zero_storage_values(&mut self) {
        for state in self.pre.values_mut().chain(self.post.values_mut()) {
            state.storage.retain(|_, value| *value != B256::ZERO);
        }
    }
}

/// Helper type for [DiffMode] to represent a specific set
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffStateKind {
    /// Corresponds to the pre state of the [DiffMode]
    Pre,
    /// Corresponds to the post state of the [DiffMode]
    Post,
}

impl DiffStateKind {
    /// Returns true if this is the pre state of the [DiffMode]
    pub const fn is_pre(&self) -> bool {
        matches!(self, Self::Pre)
    }

    /// Returns true if this is the post state of the [DiffMode]
    pub const fn is_post(&self) -> bool {
        matches!(self, Self::Post)
    }
}

/// Represents the state of an account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(not(feature = "account-ext"), derive(Hash))]
pub struct AccountState {
    /// The optional balance of the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<U256>,
    /// The optional code of the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Bytes>,
    /// The optional code hash of the account.
    ///
    /// Geth omits empty and zero code hashes in prestate, but post-state diffs can include
    /// them to signal that code was cleared.
    ///
    /// Unlike `code`, it is reported even when code output is disabled, so clients can cache
    /// bytecode by hash.
    #[serde(default, rename = "codeHash", skip_serializing_if = "Option::is_none")]
    pub code_hash: Option<B256>,
    /// The optional nonce of the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<u64>,
    /// The storage of the account.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub storage: BTreeMap<B256, B256>,
    /// The optional chain-specific payload of the account.
    ///
    /// Post-state diffs can include an empty extension to signal that it was cleared.
    #[cfg(feature = "account-ext")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<alloy_trie::AccountExtension>,
}

impl AccountState {
    /// Creates a new `AccountState` with the given account info.
    ///
    /// If nonce is zero, it will be omitted.
    /// If code is empty, it will be omitted.
    pub fn from_account_info(nonce: u64, balance: U256, code: Option<Bytes>) -> Self {
        Self {
            balance: Some(balance),
            code: code.filter(|code| !code.is_empty()),
            code_hash: None,
            nonce: (nonce != 0).then_some(nonce),
            storage: Default::default(),
            #[cfg(feature = "account-ext")]
            extension: None,
        }
    }

    /// Sets the code hash, preserving empty and zero hashes so post-state diffs can signal
    /// that code was cleared.
    ///
    /// Callers building prestate should omit empty and zero code hashes.
    pub const fn with_code_hash(mut self, code_hash: B256) -> Self {
        self.code_hash = Some(code_hash);
        self
    }

    /// Sets the chain-specific extension, preserving an empty one so post-state diffs can signal
    /// that it was cleared.
    ///
    /// Callers building prestate should omit an empty extension.
    #[cfg(feature = "account-ext")]
    pub fn with_extension(mut self, extension: impl Into<alloy_trie::AccountExtension>) -> Self {
        self.extension = Some(extension.into());
        self
    }

    /// Returns whether the post state marks an already absent extension as cleared.
    #[cfg(feature = "account-ext")]
    fn is_redundant_extension_clear(&self, pre: &Self) -> bool {
        pre.extension.is_none() && self.extension.as_deref() == Some(&[])
    }

    /// Removes balance, nonce, code, code hash or extension if they match the given account info.
    ///
    /// This is useful for comparing pre vs post state and only keep changed values in post state.
    pub fn remove_matching_account_info(&mut self, other: &Self) {
        if self.balance == other.balance {
            self.balance = None;
        }
        if self.nonce == other.nonce {
            self.nonce = None;
        }
        if self.code == other.code {
            self.code = None;
        }
        if self.code_hash == other.code_hash {
            self.code_hash = None;
        }
        #[cfg(feature = "account-ext")]
        if self.extension == other.extension || self.is_redundant_extension_clear(other) {
            self.extension = None;
        }
    }
}

// `AccountExtension` has no `Hash`, so this hashes its bytes.
#[cfg(feature = "account-ext")]
impl core::hash::Hash for AccountState {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        let Self { balance, code, code_hash, nonce, storage, extension } = self;
        balance.hash(state);
        code.hash(state);
        code_hash.hash(state);
        nonce.hash(state);
        storage.hash(state);
        extension.as_deref().hash(state);
    }
}

/// Helper type to track the kind of change of an [AccountState].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AccountChangeKind {
    /// The account was modified.
    #[default]
    Modify,
    /// The account was created.
    Create,
    /// The account was selfdestructed.
    SelfDestruct,
}

impl AccountChangeKind {
    /// Returns true if the account was created
    pub const fn is_created(&self) -> bool {
        matches!(self, Self::Create)
    }

    /// Returns true the account was modified
    pub const fn is_modified(&self) -> bool {
        matches!(self, Self::Modify)
    }

    /// Returns true if the account was selfdestructed
    pub const fn is_selfdestruct(&self) -> bool {
        matches!(self, Self::SelfDestruct)
    }
}

/// The config for the prestate tracer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreStateConfig {
    /// If `diffMode` is set to true, the response frame includes all the account and storage diffs
    /// for the transaction. If it's missing or set to false it only returns the accounts and
    /// storage necessary to execute the transaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_mode: Option<bool>,
    /// If `disableCode` is set to true, the response frame will not include code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_code: Option<bool>,
    /// If `disableStorage` is set to true, the response frame will not include storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_storage: Option<bool>,
    /// If `includeEmpty` is set to true, the response frame also includes accounts that were
    /// empty before the transaction. Geth rejects this option together with `diffMode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_empty: Option<bool>,
}

impl PreStateConfig {
    /// Returns true if this trace was requested with diffmode.
    #[inline]
    pub fn is_diff_mode(&self) -> bool {
        self.diff_mode.unwrap_or_default()
    }

    /// Is default mode if diff_mode is not set
    #[inline]
    pub fn is_default_mode(&self) -> bool {
        !self.is_diff_mode()
    }

    /// Returns true if code is enabled.
    #[inline]
    pub fn code_enabled(&self) -> bool {
        !self.disable_code.unwrap_or_default()
    }

    /// Returns true if storage is enabled.
    #[inline]
    pub fn storage_enabled(&self) -> bool {
        !self.disable_storage.unwrap_or_default()
    }

    /// Returns true if accounts that were empty before the transaction are included.
    #[inline]
    pub fn include_empty(&self) -> bool {
        self.include_empty.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geth::*;
    use alloy_primitives::{address, b256, KECCAK256_EMPTY};
    use similar_asserts::assert_eq;

    // See <https://github.com/ethereum/go-ethereum/tree/master/eth/tracers/internal/tracetest/testdata>
    const DEFAULT: &str = include_str!("../../test_data/pre_state_tracer/default.json");
    const LEGACY: &str = include_str!("../../test_data/pre_state_tracer/legacy.json");
    const DIFF_MODE: &str = include_str!("../../test_data/pre_state_tracer/diff_mode.json");

    #[test]
    fn test_serialize_pre_state_trace() {
        let mut opts = GethDebugTracingCallOptions::default();
        opts.tracing_options.config.disable_storage = Some(false);
        opts.tracing_options.tracer =
            Some(GethDebugTracerType::BuiltInTracer(GethDebugBuiltInTracerType::PreStateTracer));
        opts.tracing_options.tracer_config =
            serde_json::to_value(PreStateConfig { diff_mode: Some(true), ..Default::default() })
                .unwrap()
                .into();

        assert_eq!(
            serde_json::to_string(&opts).unwrap(),
            r#"{"disableStorage":false,"tracer":"prestateTracer","tracerConfig":{"diffMode":true}}"#
        );
    }

    #[test]
    fn test_pre_state_config_include_empty() {
        let config: PreStateConfig = serde_json::from_str(r#"{"includeEmpty":true}"#).unwrap();
        assert_eq!(config.include_empty, Some(true));
        assert!(config.include_empty());
        assert_eq!(serde_json::to_string(&config).unwrap(), r#"{"includeEmpty":true}"#);

        let config: PreStateConfig = serde_json::from_str("{}").unwrap();
        assert!(!config.include_empty());
        assert_eq!(serde_json::to_string(&config).unwrap(), "{}");
    }

    #[test]
    fn test_deserialize_pre_state_trace() {
        let trace: PreStateFrame = serde_json::from_str(DEFAULT).unwrap();
        match trace {
            PreStateFrame::Default(PreStateMode(_)) => {}
            _ => unreachable!(),
        }
        let _trace: PreStateFrame = serde_json::from_str(LEGACY).unwrap();
        let trace: PreStateFrame = serde_json::from_str(DIFF_MODE).unwrap();
        match trace {
            PreStateFrame::Diff(DiffMode { pre: _pre, post: _post }) => {}
            _ => unreachable!(),
        }
    }

    #[test]
    fn parse_prestate_default_resp() {
        let s = r#"{
  "0x0000000000000000000000000000000000000002": {
    "balance": "0x0"
  },
  "0x008b3b2f992c0e14edaa6e2c662bec549caa8df1": {
    "balance": "0x2638035a26d133809"
  },
  "0x35a9f94af726f07b5162df7e828cc9dc8439e7d0": {
    "balance": "0x7a48734599f7284",
    "nonce": 1133
  },
  "0xc8ba32cab1757528daf49033e3673fae77dcf05d": {
    "balance": "0x0",
    "code": "0x",
    "nonce": 1,
    "storage": {
      "0x0000000000000000000000000000000000000000000000000000000000000000": "0x000000000000000000000000000000000000000000000000000000000024aea6",
      "0x59fb7853eb21f604d010b94c123acbeae621f09ce15ee5d7616485b1e78a72e9": "0x00000000000000c42b56a52aedf18667c8ae258a0280a8912641c80c48cd9548",
      "0x8d8ebb65ec00cb973d4fe086a607728fd1b9de14aa48208381eed9592f0dee9a": "0x00000000000000784ae4881e40b1f5ebb4437905fbb8a5914454123b0293b35f",
      "0xff896b09014882056009dedb136458f017fcef9a4729467d0d00b4fd413fb1f1": "0x000000000000000e78ac39cb1c20e9edc753623b153705d0ccc487e31f9d6749"
    }
  }
}
"#;
        let pre_state: PreStateFrame = serde_json::from_str(s).unwrap();
        assert!(pre_state.is_default());
    }
    #[test]
    fn parse_prestate_diff_resp() {
        let s = r#"{
  "post": {
    "0x35a9f94af726f07b5162df7e828cc9dc8439e7d0": {
      "nonce": 1135
    }
  },
  "pre": {
    "0x35a9f94af726f07b5162df7e828cc9dc8439e7d0": {
      "balance": "0x7a48429e177130a",
      "nonce": 1134
    }
  }
}
"#;
        let pre_state: PreStateFrame = serde_json::from_str(s).unwrap();
        assert!(pre_state.is_diff());
    }

    #[test]
    fn test_retain_changed_accounts() {
        let s = r#"{
  "post": {
    "0x35a9f94af726f07b5162df7e828cc9dc8439e7d0": {
      "nonce": 1135
    }
  },
  "pre": {
    "0x35a9f94af726f07b5162df7e828cc9dc8439e7d0": {
      "balance": "0x7a48429e177130a",
      "nonce": 1134
    }
  }
}
"#;
        let diff: DiffMode = serde_json::from_str(s).unwrap();
        let mut diff_changed = diff.clone();
        diff_changed.retain_changed();
        // different entries
        assert_eq!(diff_changed, diff);

        diff_changed.pre = diff_changed.post.clone();
        diff_changed.retain_changed();
        assert!(diff_changed.post.is_empty());
        assert!(diff_changed.pre.is_empty());
    }

    #[test]
    fn code_hash_round_trips_as_code_hash() {
        let s = r#"{
  "0x35a9f94af726f07b5162df7e828cc9dc8439e7d0": {
    "balance": "0x0",
    "code": "0x6001",
    "codeHash": "0x0ecf8ee1ad68dbe1b5ba4bd9ac6a8fc95f17e0dd4b2dd8e0e1b4a1d7b2e3c4f5",
    "nonce": 1
  }
}"#;
        let pre_state: PreStateMode = serde_json::from_str(s).unwrap();
        let account = &pre_state.0[&address!("35a9f94af726f07b5162df7e828cc9dc8439e7d0")];
        assert_eq!(
            account.code_hash,
            Some(b256!("0ecf8ee1ad68dbe1b5ba4bd9ac6a8fc95f17e0dd4b2dd8e0e1b4a1d7b2e3c4f5"))
        );
        let value = serde_json::to_value(&pre_state).unwrap();
        assert_eq!(value, serde_json::from_str::<serde_json::Value>(s).unwrap());

        // Accounts without a code hash keep serializing without the field.
        let eoa = AccountState::from_account_info(1, U256::ZERO, None);
        assert_eq!(serde_json::to_string(&eoa).unwrap(), r#"{"balance":"0x0","nonce":1}"#);
    }

    #[test]
    fn with_code_hash_preserves_hashes() {
        for hash in [KECCAK256_EMPTY, B256::ZERO, B256::repeat_byte(0x11)] {
            let account = AccountState::default().with_code_hash(hash);
            assert_eq!(account.code_hash, Some(hash));
        }
    }

    #[test]
    fn remove_matching_account_info_preserves_code_removal_hash() {
        let pre = AccountState::default().with_code_hash(B256::repeat_byte(0x11));
        for hash in [KECCAK256_EMPTY, B256::ZERO] {
            let mut post = AccountState::default().with_code_hash(hash);
            post.remove_matching_account_info(&pre);
            assert_eq!(post.code_hash, Some(hash));

            let value = serde_json::to_value(&post).unwrap();
            assert_eq!(value, serde_json::json!({ "codeHash": hash }));
            assert_eq!(serde_json::from_value::<AccountState>(value).unwrap(), post);
        }
    }

    #[test]
    fn remove_matching_account_info_clears_unchanged_code_hash() {
        let hash = B256::repeat_byte(0x11);
        let pre = AccountState::default().with_code_hash(hash);

        let mut unchanged = pre.clone();
        unchanged.remove_matching_account_info(&pre);
        assert_eq!(unchanged.code_hash, None);

        let other = B256::repeat_byte(0x22);
        let mut changed = AccountState::default().with_code_hash(other);
        changed.remove_matching_account_info(&pre);
        assert_eq!(changed.code_hash, Some(other));
    }

    #[cfg(feature = "account-ext")]
    #[test]
    fn extension_round_trips_as_extension() {
        let s = r#"{"balance":"0x0","code":"0xef","nonce":1,"extension":"0x00aa"}"#;
        let account: AccountState = serde_json::from_str(s).unwrap();
        let extension = alloy_trie::AccountExtension::copy_from_slice(&[0x00, 0xaa]);
        assert_eq!(account.extension, Some(extension.clone()));
        assert_eq!(serde_json::to_string(&account).unwrap(), s);
        assert_eq!(AccountState::default().with_extension(extension).extension, account.extension);

        // Accounts without an extension keep serializing without the field.
        let eoa = AccountState::from_account_info(1, U256::ZERO, None);
        assert_eq!(eoa.extension, None);
        assert_eq!(serde_json::to_string(&eoa).unwrap(), r#"{"balance":"0x0","nonce":1}"#);
    }

    #[cfg(feature = "account-ext")]
    #[test]
    fn remove_matching_account_info_keeps_a_changed_extension() {
        let pre = AccountState::default().with_extension(vec![0x11]);

        let mut unchanged = pre.clone();
        unchanged.remove_matching_account_info(&pre);
        assert_eq!(unchanged.extension, None);

        let mut changed = AccountState::default().with_extension(vec![0x22]);
        changed.remove_matching_account_info(&pre);
        assert_eq!(changed.extension, Some(vec![0x22].into()));

        // An empty extension in the post state signals that the extension was cleared.
        let mut cleared =
            AccountState::default().with_extension(alloy_trie::AccountExtension::new());
        cleared.remove_matching_account_info(&pre);
        let value = serde_json::to_value(&cleared).unwrap();
        assert_eq!(value, serde_json::json!({ "extension": "0x" }));
        assert_eq!(serde_json::from_value::<AccountState>(value).unwrap(), cleared);
    }

    #[cfg(feature = "account-ext")]
    #[test]
    fn retain_changed_omits_only_redundant_extension_clears() {
        let unchanged = Address::ZERO;
        let cleared = Address::with_last_byte(1);
        let plain = AccountState::from_account_info(1, U256::ZERO, None);
        let extended = plain.clone().with_extension(vec![0x11]);
        let empty = plain.clone().with_extension(alloy_trie::AccountExtension::new());
        let mut diff = DiffMode {
            pre: BTreeMap::from([(unchanged, plain), (cleared, extended.clone())]),
            post: BTreeMap::from([(unchanged, empty.clone()), (cleared, empty.clone())]),
        };

        diff.retain_changed();
        assert_eq!(diff.pre, BTreeMap::from([(cleared, extended)]));
        assert_eq!(diff.post, BTreeMap::from([(cleared, empty)]));
    }

    #[cfg(feature = "account-ext")]
    #[test]
    fn remove_matching_account_info_omits_redundant_extension_clear() {
        let pre = AccountState::from_account_info(1, U256::ZERO, None);
        let mut post = AccountState::from_account_info(2, U256::ZERO, None)
            .with_extension(alloy_trie::AccountExtension::new());

        post.remove_matching_account_info(&pre);
        assert_eq!(serde_json::to_value(post).unwrap(), serde_json::json!({ "nonce": 2 }));
    }
}
