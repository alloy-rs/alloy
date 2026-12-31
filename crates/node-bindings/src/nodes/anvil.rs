//! Utilities for launching an Anvil instance.

use crate::{
    utils::{DeadlineReader, GracefulShutdown, LineReader, StartupGuard},
    NodeError, NODE_STARTUP_TIMEOUT,
};
use alloy_hardforks::EthereumHardfork;
use alloy_network::EthereumWallet;
use alloy_primitives::{hex, Address, ChainId};
use alloy_signer::Signer;
use alloy_signer_local::LocalSigner;
use k256::{ecdsa::SigningKey, SecretKey as K256SecretKey};
use std::{
    ffi::OsString,
    io,
    net::SocketAddr,
    path::PathBuf,
    process::{Child, Command},
    str::FromStr,
    time::{Duration, Instant},
};
use url::Url;

/// anvil's default ipc path
pub const DEFAULT_IPC_ENDPOINT: &str =
    if cfg!(unix) { "/tmp/anvil.ipc" } else { r"\\.\pipe\anvil.ipc" };

/// An anvil CLI instance. Will close the instance when dropped.
///
/// Construct this using [`Anvil`].
#[derive(Debug)]
pub struct AnvilInstance {
    child: Child,
    private_keys: Vec<K256SecretKey>,
    addresses: Vec<Address>,
    wallet: Option<EthereumWallet>,
    ipc_path: Option<String>,
    host: String,
    port: u16,
    chain_id: Option<ChainId>,
}

impl AnvilInstance {
    /// Returns a reference to the child process.
    pub const fn child(&self) -> &Child {
        &self.child
    }

    /// Returns a mutable reference to the child process.
    pub const fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Returns the private keys used to instantiate this instance
    pub fn keys(&self) -> &[K256SecretKey] {
        &self.private_keys
    }

    /// Convenience function that returns the first key.
    ///
    /// # Panics
    ///
    /// If this instance does not contain any keys
    #[track_caller]
    pub fn first_key(&self) -> &K256SecretKey {
        self.private_keys.first().unwrap()
    }

    /// Returns the private key for the given index.
    pub fn nth_key(&self, idx: usize) -> Option<&K256SecretKey> {
        self.private_keys.get(idx)
    }

    /// Returns the addresses used to instantiate this instance
    pub fn addresses(&self) -> &[Address] {
        &self.addresses
    }

    /// Returns the host of this instance
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Returns the port of this instance
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Returns the chain of the anvil instance
    pub fn chain_id(&self) -> ChainId {
        const ANVIL_HARDHAT_CHAIN_ID: ChainId = 31_337;
        self.chain_id.unwrap_or(ANVIL_HARDHAT_CHAIN_ID)
    }

    /// Returns the HTTP endpoint of this instance
    #[doc(alias = "http_endpoint")]
    pub fn endpoint(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    /// Returns the Websocket endpoint of this instance
    pub fn ws_endpoint(&self) -> String {
        format!("ws://{}:{}", self.host, self.port)
    }

    /// Returns the IPC path
    pub fn ipc_path(&self) -> &str {
        self.ipc_path.as_deref().unwrap_or(DEFAULT_IPC_ENDPOINT)
    }

    /// Returns the HTTP endpoint url of this instance
    #[doc(alias = "http_endpoint_url")]
    pub fn endpoint_url(&self) -> Url {
        Url::parse(&self.endpoint()).unwrap()
    }

    /// Returns the Websocket endpoint url of this instance
    pub fn ws_endpoint_url(&self) -> Url {
        Url::parse(&self.ws_endpoint()).unwrap()
    }

    /// Returns the [`EthereumWallet`] of this instance generated from anvil dev accounts.
    pub fn wallet(&self) -> Option<EthereumWallet> {
        self.wallet.clone()
    }
}

impl Drop for AnvilInstance {
    fn drop(&mut self) {
        GracefulShutdown::shutdown(&mut self.child, 10, "anvil");
    }
}

/// Builder for launching `anvil`.
///
/// [`Anvil::spawn`] panics on any startup failure; use [`Anvil::try_spawn`] to handle errors.
///
/// # Example
///
/// ```no_run
/// use alloy_node_bindings::Anvil;
///
/// # fn main() -> Result<(), alloy_node_bindings::NodeError> {
/// let anvil = Anvil::new()
///     .mnemonic("abstract vacuum mammal awkward pudding scene penalty purchase dinner depart evoke puzzle")
///     .try_spawn()?;
/// println!("Anvil is listening at {}", anvil.endpoint());
///
/// drop(anvil); // this will kill the instance
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default)]
#[must_use = "This Builder struct does nothing unless it is `spawn`ed"]
pub struct Anvil {
    program: Option<PathBuf>,
    host: Option<String>,
    port: Option<u16>,
    // If the block_time is an integer, f64::to_string() will output without a decimal point
    // which allows this to be backwards compatible.
    block_time: Option<f64>,
    chain_id: Option<ChainId>,
    mnemonic: Option<String>,
    ipc_path: Option<String>,
    fork: Option<String>,
    fork_block_number: Option<u64>,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    timeout: Option<u64>,
    keep_stdout: bool,
}

impl Anvil {
    /// Creates an Anvil builder.
    ///
    /// Unless configured, port zero is passed so the OS chooses an available port, while account
    /// and mnemonic defaults are left to Anvil.
    ///
    /// # Example
    ///
    /// ```
    /// # use alloy_node_bindings::Anvil;
    /// fn a() {
    ///  let anvil = Anvil::default().spawn();
    ///
    ///  println!("Anvil running at `{}`", anvil.endpoint());
    /// # }
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an Anvil builder which will execute `anvil` at the given path.
    ///
    /// # Example
    ///
    /// Paths are passed directly to [`Command`], so shell expansions such as `~` are not performed.
    ///
    /// ```no_run
    /// # use alloy_node_bindings::Anvil;
    /// # fn main() -> Result<(), alloy_node_bindings::NodeError> {
    /// let anvil = Anvil::at("/path/to/anvil").try_spawn()?;
    ///
    /// println!("Anvil running at `{}`", anvil.endpoint());
    /// # Ok(())
    /// # }
    /// ```
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self::new().path(path)
    }

    /// Sets the `path` to the `anvil` cli
    ///
    /// By default, it's expected that `anvil` is in `$PATH`, see also
    /// [`std::process::Command::new()`]
    pub fn path<T: Into<PathBuf>>(mut self, path: T) -> Self {
        self.program = Some(path.into());
        self
    }

    /// Sets the host which will be used when the `anvil` instance is launched.
    pub fn host<T: Into<String>>(mut self, host: T) -> Self {
        self.host = Some(host.into());
        self
    }

    /// Sets the port which will be used when the `anvil` instance is launched.
    ///
    /// Port zero asks the OS to choose an available port. Read [`AnvilInstance::port`] or
    /// [`AnvilInstance::endpoint`] after spawning to obtain the selected value.
    pub fn port<T: Into<u16>>(mut self, port: T) -> Self {
        self.port = Some(port.into());
        self
    }

    /// Sets the path for the ipc server
    pub fn ipc_path(mut self, path: impl Into<String>) -> Self {
        self.ipc_path = Some(path.into());
        self
    }

    /// Sets the chain_id the `anvil` instance will use.
    ///
    /// If not set, the instance defaults to chain id `31337`.
    pub const fn chain_id(mut self, chain_id: u64) -> Self {
        self.chain_id = Some(chain_id);
        self
    }

    /// Sets the mnemonic which will be used when the `anvil` instance is launched.
    pub fn mnemonic<T: Into<String>>(mut self, mnemonic: T) -> Self {
        self.mnemonic = Some(mnemonic.into());
        self
    }

    /// Sets the block-time in seconds which will be used when the `anvil` instance is launched.
    pub const fn block_time(mut self, block_time: u64) -> Self {
        self.block_time = Some(block_time as f64);
        self
    }

    /// Sets the block-time in sub-seconds which will be used when the `anvil` instance is launched.
    /// Older versions of `anvil` do not support sub-second block times.
    pub const fn block_time_f64(mut self, block_time: f64) -> Self {
        self.block_time = Some(block_time);
        self
    }

    /// Sets the `fork-block-number` which will be used in addition to [`Self::fork`].
    ///
    /// **Note:** if set, then this requires `fork` to be set as well
    pub const fn fork_block_number(mut self, fork_block_number: u64) -> Self {
        self.fork_block_number = Some(fork_block_number);
        self
    }

    /// Sets the `fork` argument to fork from another currently running Ethereum client
    /// at a given block. Input should be the HTTP location and port of the other client,
    /// e.g. `http://localhost:8545`. You can optionally specify the block to fork from
    /// using an @ sign: `http://localhost:8545@1599200`
    pub fn fork<T: Into<String>>(mut self, fork: T) -> Self {
        self.fork = Some(fork.into());
        self
    }

    /// Select the [`EthereumHardfork`] to start anvil with.
    pub fn hardfork(self, hardfork: EthereumHardfork) -> Self {
        self.args(["--hardfork", hardfork.to_string().as_str()])
    }

    /// Set the [`EthereumHardfork`] to [`EthereumHardfork::Paris`].
    pub fn paris(self) -> Self {
        self.hardfork(EthereumHardfork::Paris)
    }

    /// Set the [`EthereumHardfork`] to [`EthereumHardfork::Cancun`].
    pub fn cancun(self) -> Self {
        self.hardfork(EthereumHardfork::Cancun)
    }

    /// Set the [`EthereumHardfork`] to [`EthereumHardfork::Shanghai`].
    pub fn shanghai(self) -> Self {
        self.hardfork(EthereumHardfork::Shanghai)
    }

    /// Set the [`EthereumHardfork`] to [`EthereumHardfork::Prague`].
    pub fn prague(self) -> Self {
        self.hardfork(EthereumHardfork::Prague)
    }

    /// Instantiate `anvil` with the `--odyssey` flag.
    pub fn odyssey(self) -> Self {
        self.arg("--odyssey")
    }

    /// Instantiate `anvil` with the `--auto-impersonate` flag.
    pub fn auto_impersonate(self) -> Self {
        self.arg("--auto-impersonate")
    }

    /// Adds an argument to pass to the `anvil`.
    pub fn push_arg<T: Into<OsString>>(&mut self, arg: T) {
        self.args.push(arg.into());
    }

    /// Adds multiple arguments to pass to the `anvil`.
    pub fn extend_args<I, S>(&mut self, args: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        for arg in args {
            self.push_arg(arg);
        }
    }

    /// Adds an argument to pass to the `anvil`.
    pub fn arg<T: Into<OsString>>(mut self, arg: T) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Adds multiple arguments to pass to the `anvil`.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        for arg in args {
            self = self.arg(arg);
        }
        self
    }

    /// Adds an environment variable to pass to the `anvil`.
    pub fn env<K, V>(mut self, key: K, value: V) -> Self
    where
        K: Into<OsString>,
        V: Into<OsString>,
    {
        self.envs.push((key.into(), value.into()));
        self
    }

    /// Adds multiple environment variables to pass to the `anvil`.
    pub fn envs<I, K, V>(mut self, envs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        for (key, value) in envs {
            self = self.env(key, value);
        }
        self
    }

    /// Sets the timeout which will be used when the `anvil` instance is launched.
    /// Units: milliseconds.
    pub const fn timeout(mut self, timeout: u64) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Keep the handle to anvil's stdout in order to read from it.
    ///
    /// Caution: if the stdout handle isn't used, this can end up blocking.
    pub const fn keep_stdout(mut self) -> Self {
        self.keep_stdout = true;
        self
    }

    /// Consumes the builder and spawns `anvil`.
    ///
    /// # Panics
    ///
    /// If spawning the instance fails at any point.
    #[track_caller]
    pub fn spawn(self) -> AnvilInstance {
        self.try_spawn().unwrap()
    }

    /// Consumes the builder, spawns `anvil`, and waits for it to report its listening address.
    ///
    /// Returns an error if the process cannot be started or does not become ready before the
    /// configured [`Self::timeout`] is observed. On Unix, the deadline also ends a wait for output.
    /// On other platforms the deadline is checked between complete stdout lines; a live process
    /// that emits no newline can block this call past the deadline.
    pub fn try_spawn(self) -> Result<AnvilInstance, NodeError> {
        let mut cmd = self.program.as_ref().map_or_else(|| Command::new("anvil"), Command::new);
        cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::inherit());

        // disable nightly warning
        cmd.env("FOUNDRY_DISABLE_NIGHTLY_WARNING", "")
            // disable color in logs
            .env("NO_COLOR", "1");

        // set additional environment variables
        cmd.envs(self.envs);

        if let Some(ref host) = self.host {
            cmd.arg("--host").arg(host);
        }

        let mut port = self.port.unwrap_or_default();
        cmd.arg("-p").arg(port.to_string());

        if let Some(mnemonic) = self.mnemonic {
            cmd.arg("-m").arg(mnemonic);
        }

        if let Some(chain_id) = self.chain_id {
            cmd.arg("--chain-id").arg(chain_id.to_string());
        }

        if let Some(block_time) = self.block_time {
            cmd.arg("-b").arg(block_time.to_string());
        }

        if let Some(fork) = self.fork {
            cmd.arg("-f").arg(fork);
        }

        if let Some(fork_block_number) = self.fork_block_number {
            cmd.arg("--fork-block-number").arg(fork_block_number.to_string());
        }

        if let Some(ipc_path) = &self.ipc_path {
            cmd.arg("--ipc").arg(ipc_path);
        }

        cmd.args(self.args);

        let mut child = StartupGuard::new(cmd.spawn().map_err(NodeError::SpawnError)?);

        let stdout = child.stdout.take().ok_or(NodeError::NoStdout)?;

        let start = Instant::now();
        let timeout = self.timeout.map(Duration::from_millis).unwrap_or(NODE_STARTUP_TIMEOUT);
        let stdout = DeadlineReader { inner: stdout, start, timeout };
        let mut reader = LineReader::new(stdout, self.keep_stdout);

        let mut private_keys = Vec::new();
        let mut addresses = Vec::new();
        let mut is_private_key = false;
        let mut chain_id = None;
        loop {
            if start + timeout <= Instant::now() {
                let _ = child.kill();
                return Err(NodeError::Timeout);
            }

            let mut line = String::new();
            let read = reader.read_line(&mut line).map_err(|err| match err.kind() {
                io::ErrorKind::TimedOut => NodeError::Timeout,
                _ => NodeError::ReadLineError(err),
            })?;
            if read == 0 {
                let _ = child.kill();
                let status = child.wait().map_err(NodeError::WaitError)?;
                return Err(NodeError::Fatal(format!(
                    "anvil exited before it was ready ({status})"
                )));
            }
            trace!(target: "alloy::node::anvil", line);
            if let Some(addr) = line.strip_prefix("Listening on") {
                // <Listening on 127.0.0.1:8545>
                // parse the actual port
                if let Ok(addr) = SocketAddr::from_str(addr.trim()) {
                    port = addr.port();
                }
                break;
            }

            if line.starts_with("Private Keys") {
                is_private_key = true;
            }

            if is_private_key && line.starts_with('(') {
                let key_str =
                    line.split("0x").last().ok_or(NodeError::ParsePrivateKeyError)?.trim();
                let key_hex = hex::decode(key_str).map_err(NodeError::FromHexError)?;
                let key = K256SecretKey::from_slice(&key_hex)
                    .map_err(|_| NodeError::DeserializePrivateKeyError)?;
                addresses.push(Address::from_public_key(SigningKey::from(&key).verifying_key()));
                private_keys.push(key);
            }

            if let Some(start_chain_id) = line.find("Chain ID:") {
                let rest = &line[start_chain_id + "Chain ID:".len()..];
                if let Ok(chain) = rest.split_whitespace().next().unwrap_or("").parse::<u64>() {
                    chain_id = Some(chain);
                };
            }
        }

        let mut signers = private_keys.iter().map(|key| {
            let mut signer = LocalSigner::from(key.clone());
            signer.set_chain_id(chain_id);
            signer
        });
        let wallet = signers.next().map(|signer| {
            let mut wallet = EthereumWallet::new(signer);
            for signer in signers {
                wallet.register_signer(signer);
            }
            wallet
        });

        if self.keep_stdout {
            // re-attach the stdout handle if requested
            child.stdout = Some(reader.into_inner().inner);
        }

        Ok(AnvilInstance {
            child: child.into_child(),
            private_keys,
            addresses,
            wallet,
            ipc_path: self.ipc_path,
            host: self.host.unwrap_or_else(|| "localhost".to_string()),
            port,
            chain_id: self.chain_id.or(chain_id),
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn assert_block_time_is_natural_number() {
        //This test is to ensure that older versions of anvil are supported
        //even though the block time is a f64, it should be passed as a whole number
        let anvil = Anvil::new().block_time(12);
        assert_eq!(anvil.block_time.unwrap().to_string(), "12");
    }

    #[test]
    fn can_set_host() {
        let anvil = Anvil::new().host("0.0.0.0").block_time(12).try_spawn();
        if let Ok(anvil) = anvil {
            assert_eq!(anvil.host(), "0.0.0.0");
            assert!(anvil.endpoint().starts_with("http://0.0.0.0:"));
            assert!(anvil.ws_endpoint().starts_with("ws://0.0.0.0:"));
        }
    }

    #[test]
    fn default_host_is_localhost() {
        let anvil = Anvil::new().block_time(12).try_spawn();
        if let Ok(anvil) = anvil {
            assert_eq!(anvil.host(), "localhost");
            assert!(anvil.endpoint().starts_with("http://localhost:"));
            assert!(anvil.ws_endpoint().starts_with("ws://localhost:"));
        }
    }
}

#[cfg(all(test, unix))]
mod early_exit_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn early_exit_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("anvil");
        std::fs::write(&program, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = Anvil::at(&program).try_spawn().unwrap_err();
        assert!(matches!(err, NodeError::Fatal(_)), "{err:?}");
    }

    #[test]
    fn startup_timeout_ends_wait_for_output() {
        // Neither a silent process nor an unfinished line may block startup past the deadline.
        for (output, keep_stdout) in [("", false), ("Listening on", true)] {
            let dir = tempfile::tempdir().unwrap();
            let program = dir.path().join("anvil");
            std::fs::write(&program, format!("#!/bin/sh\nprintf '{output}'\nexec sleep 5\n"))
                .unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

            let mut anvil = Anvil::at(&program).timeout(300);
            anvil.keep_stdout = keep_stdout;
            let start = Instant::now();
            let err = anvil.try_spawn().unwrap_err();
            let elapsed = start.elapsed();
            assert!(matches!(err, NodeError::Timeout), "{err:?}");
            assert!(elapsed < Duration::from_secs(2), "blocked past the deadline: {elapsed:?}");
        }
    }

    #[test]
    fn invalid_private_key_lengths_are_reported() {
        for key in ["01".to_string(), "01".repeat(33)] {
            let dir = tempfile::tempdir().unwrap();
            let program = dir.path().join("anvil");
            std::fs::write(
                &program,
                format!("#!/bin/sh\nprintf 'Private Keys\\n(0) 0x{key}\\n'\n"),
            )
            .unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

            let err = Anvil::at(&program).try_spawn().unwrap_err();
            assert!(matches!(err, NodeError::DeserializePrivateKeyError), "{err:?}");
        }
    }

    #[test]
    fn startup_wallet_registers_all_keys() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("anvil");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf 'Private Keys\\n(0) 0x{}\\n(1) 0x{}\\nChain ID: 12345\\nListening on 127.0.0.1:8545\\n'\n",
                "01".repeat(32),
                "02".repeat(32),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let anvil = Anvil::at(&program).try_spawn().unwrap();
        let wallet = anvil.wallet().unwrap();
        assert_eq!(anvil.keys().len(), 2);
        assert_eq!(anvil.chain_id(), 12345);
        assert_eq!(wallet.default_signer().address(), anvil.addresses()[0]);
        for address in anvil.addresses() {
            assert_eq!(wallet.signer_by_address(*address).unwrap().address(), *address);
        }
    }

    #[test]
    fn startup_without_keys_has_no_wallet() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("anvil");
        std::fs::write(&program, "#!/bin/sh\necho 'Listening on 127.0.0.1:8545'\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let anvil = Anvil::at(&program).try_spawn().unwrap();
        assert!(anvil.keys().is_empty());
        assert!(anvil.wallet().is_none());
    }
}
