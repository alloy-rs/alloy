//! Utilities for launching a Geth dev-mode instance.

use crate::{
    utils::{
        extract_endpoint, extract_value, read_line_unbuffered, unused_port, GracefulShutdown,
        LineReader, StartupGuard,
    },
    NodeError, NODE_DIAL_LOOP_TIMEOUT, NODE_STARTUP_TIMEOUT,
};
use alloy_genesis::{CliqueConfig, Genesis};
use alloy_primitives::Address;
use k256::ecdsa::SigningKey;
use std::{
    ffi::OsString,
    fs::{create_dir_all, File},
    path::PathBuf,
    process::{Child, ChildStderr, Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::tempdir;
use url::Url;

/// The exposed APIs
const API: &str = "eth,net,web3,txpool,admin,personal,miner,debug";

/// The geth command
const GETH: &str = "geth";

/// Whether or not node is in `dev` mode and configuration options that depend on the mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeMode {
    /// Options that can be set in dev mode
    Dev(DevOptions),
    /// Options that cannot be set in dev mode
    NonDev(PrivateNetOptions),
}

impl Default for NodeMode {
    fn default() -> Self {
        Self::Dev(Default::default())
    }
}

/// Configuration options that can be set in dev mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DevOptions {
    /// The interval at which the dev chain will mine new blocks.
    pub block_time: Option<u64>,
}

/// Configuration options that cannot be set in dev mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrivateNetOptions {
    /// The p2p port to use.
    pub p2p_port: Option<u16>,

    /// Whether or not peer discovery is enabled.
    pub discovery: bool,
}

impl Default for PrivateNetOptions {
    fn default() -> Self {
        Self { p2p_port: None, discovery: true }
    }
}

/// A geth instance. Will close the instance when dropped.
///
/// Construct this using [`Geth`].
#[derive(Debug)]
pub struct GethInstance {
    pid: Child,
    host: String,
    port: u16,
    p2p_port: Option<u16>,
    auth_port: Option<u16>,
    ipc: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    genesis: Option<Genesis>,
    clique_private_key: Option<SigningKey>,
}

impl GethInstance {
    /// Returns the host of this instance
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Returns the port of this instance
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Returns the p2p port of this instance
    pub const fn p2p_port(&self) -> Option<u16> {
        self.p2p_port
    }

    /// Returns the auth port of this instance
    pub const fn auth_port(&self) -> Option<u16> {
        self.auth_port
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

    /// Returns the IPC endpoint of this instance
    pub fn ipc_endpoint(&self) -> String {
        self.ipc.clone().map_or_else(|| "geth.ipc".to_string(), |ipc| ipc.display().to_string())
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

    /// Returns the path to this instances' data directory
    pub const fn data_dir(&self) -> Option<&PathBuf> {
        self.data_dir.as_ref()
    }

    /// Returns the genesis configuration used to configure this instance
    pub const fn genesis(&self) -> Option<&Genesis> {
        self.genesis.as_ref()
    }

    /// Returns the private key used to configure clique on this instance
    #[deprecated = "clique support was removed in geth >=1.14"]
    pub const fn clique_private_key(&self) -> Option<&SigningKey> {
        self.clique_private_key.as_ref()
    }

    /// Takes the stderr contained in the child process.
    ///
    /// Stderr is available only when [`Geth::keep_stderr`] was set. This leaves `None` in its
    /// place, so later calls that require stderr return [`NodeError::NoStderr`].
    pub fn stderr(&mut self) -> Result<ChildStderr, NodeError> {
        self.pid.stderr.take().ok_or(NodeError::NoStderr)
    }

    /// Blocks until geth adds the specified peer, using a 20-second deadline checked between
    /// complete stderr lines. A live process that emits no newline can block past the deadline.
    ///
    /// Requires [`Geth::keep_stderr`] to have been set and [`Self::stderr`] not to have taken the
    /// handle.
    ///
    /// Returns [`NodeError::Fatal`] if geth closes stderr, i.e. exits, before the peer is added.
    pub fn wait_to_add_peer(&mut self, id: &str) -> Result<(), NodeError> {
        // Read without a buffer: one would swallow the lines after the peer's, which a later call
        // or the caller of `Self::stderr` must still see.
        let stderr = self.pid.stderr.as_mut().ok_or(NodeError::NoStderr)?;
        let mut line = String::new();
        let start = Instant::now();

        loop {
            if start.elapsed() >= NODE_DIAL_LOOP_TIMEOUT {
                return Err(NodeError::Timeout);
            }

            line.clear();
            if read_line_unbuffered(stderr, &mut line).map_err(NodeError::ReadLineError)? == 0 {
                break;
            }

            // geth ids are truncated
            let truncated_id = if id.len() > 16 { &id[..16] } else { id };
            if line.contains("Adding p2p peer") && line.contains(truncated_id) {
                return Ok(());
            }
        }

        // stderr hit EOF, so geth is gone and the peer can never be added. Report it right away
        // instead of spinning on `read_line` until the deadline.
        let detail = match self.pid.try_wait().map_err(NodeError::WaitError)? {
            Some(status) => format!("geth exited with {status}"),
            None => "geth closed its stderr".to_string(),
        };
        Err(NodeError::Fatal(format!("{detail} before adding the peer")))
    }
}

impl Drop for GethInstance {
    fn drop(&mut self) {
        GracefulShutdown::shutdown(&mut self.pid, 10, "geth");
    }
}

/// Builder for launching `geth`.
///
/// The default mode is an isolated development chain. [`Geth::p2p_port`] and
/// [`Geth::disable_discovery`] switch to non-dev mode; [`Geth::dev`] and [`Geth::block_time`]
/// switch back to dev mode. [`Geth::spawn`] panics on any startup failure; use
/// [`Geth::try_spawn`] to handle errors.
///
/// # Example
///
/// ```no_run
/// use alloy_node_bindings::Geth;
///
/// # fn main() -> Result<(), alloy_node_bindings::NodeError> {
/// let geth = Geth::new().block_time(1).try_spawn()?;
/// println!("Geth is listening at {}", geth.endpoint());
///
/// drop(geth); // this will kill the instance
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default)]
#[must_use = "This Builder struct does nothing unless it is `spawn`ed"]
pub struct Geth {
    program: Option<PathBuf>,
    host: Option<String>,
    port: Option<u16>,
    authrpc_port: Option<u16>,
    ipc_path: Option<PathBuf>,
    ipc_enabled: bool,
    data_dir: Option<PathBuf>,
    chain_id: Option<u64>,
    insecure_unlock: bool,
    keep_err: bool,
    timeout: Option<u64>,
    genesis: Option<Genesis>,
    mode: NodeMode,
    clique_private_key: Option<SigningKey>,
    args: Vec<OsString>,
}

impl Geth {
    /// Creates a Geth builder in dev mode.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a Geth builder which will execute `geth` at the given path.
    ///
    /// # Example
    ///
    /// ```
    /// use alloy_node_bindings::Geth;
    /// # fn a() {
    /// let geth = Geth::at("../go-ethereum/build/bin/geth").spawn();
    ///
    /// println!("Geth running at `{}`", geth.endpoint());
    /// # }
    /// ```
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self::new().path(path)
    }

    /// Sets the `path` to the `geth` executable
    ///
    /// By default, it's expected that `geth` is in `$PATH`, see also
    /// [`std::process::Command::new()`]
    pub fn path<T: Into<PathBuf>>(mut self, path: T) -> Self {
        self.program = Some(path.into());
        self
    }

    /// Puts the `geth` instance in `dev` mode.
    pub fn dev(mut self) -> Self {
        self.mode = NodeMode::Dev(Default::default());
        self
    }

    /// Returns whether the node is launched in Clique consensus mode.
    pub const fn is_clique(&self) -> bool {
        self.clique_private_key.is_some()
    }

    /// Calculates the address of the Clique consensus address.
    pub fn clique_address(&self) -> Option<Address> {
        self.clique_private_key
            .as_ref()
            .map(|pk| alloy_signer::utils::public_key_to_address(pk.verifying_key()))
    }

    /// Sets the Clique Private Key to the `geth` executable, which will be later
    /// loaded on the node.
    ///
    /// The address derived from this private key will be used to set the `miner.etherbase` field
    /// on the node.
    #[deprecated = "clique support was removed in geth >=1.14"]
    pub fn set_clique_private_key<T: Into<SigningKey>>(mut self, private_key: T) -> Self {
        self.clique_private_key = Some(private_key.into());
        self
    }

    /// Sets the port which will be used when the `geth-cli` instance is launched.
    ///
    /// If port is 0 then the OS will choose a random port.
    /// [GethInstance::port] will return the port that was chosen.
    pub fn port<T: Into<u16>>(mut self, port: T) -> Self {
        self.port = Some(port.into());
        self
    }

    /// Sets the host which will be used when the `geth` instance is launched.
    ///
    /// Defaults to `localhost`.
    pub fn host<T: Into<String>>(mut self, host: T) -> Self {
        self.host = Some(host.into());
        self
    }

    /// Sets the port which will be used for incoming p2p connections.
    ///
    /// This will put the geth instance into non-dev mode, discarding any previously set dev-mode
    /// options.
    pub fn p2p_port(mut self, port: u16) -> Self {
        match &mut self.mode {
            NodeMode::Dev(_) => {
                self.mode = NodeMode::NonDev(PrivateNetOptions {
                    p2p_port: Some(port),
                    ..Default::default()
                })
            }
            NodeMode::NonDev(opts) => opts.p2p_port = Some(port),
        }
        self
    }

    /// Sets the dev-chain block interval in seconds.
    ///
    /// This will put the geth instance in `dev` mode, discarding any previously set options that
    /// cannot be used in dev mode.
    pub const fn block_time(mut self, block_time: u64) -> Self {
        self.mode = NodeMode::Dev(DevOptions { block_time: Some(block_time) });
        self
    }

    /// Sets the chain id for the geth instance.
    pub const fn chain_id(mut self, chain_id: u64) -> Self {
        self.chain_id = Some(chain_id);
        self
    }

    /// Allow geth to unlock accounts when rpc apis are open.
    pub const fn insecure_unlock(mut self) -> Self {
        self.insecure_unlock = true;
        self
    }

    /// Enable IPC for the geth instance.
    pub const fn enable_ipc(mut self) -> Self {
        self.ipc_enabled = true;
        self
    }

    /// Disable discovery for the geth instance.
    ///
    /// This will put the geth instance into non-dev mode, discarding any previously set dev-mode
    /// options.
    pub fn disable_discovery(mut self) -> Self {
        self.inner_disable_discovery();
        self
    }

    fn inner_disable_discovery(&mut self) {
        match &mut self.mode {
            NodeMode::Dev(_) => {
                self.mode =
                    NodeMode::NonDev(PrivateNetOptions { discovery: false, ..Default::default() })
            }
            NodeMode::NonDev(opts) => opts.discovery = false,
        }
    }

    /// Sets the IPC path for the socket.
    ///
    /// This also enables IPC, as setting a path implies the intent to use IPC.
    pub fn ipc_path<T: Into<PathBuf>>(mut self, path: T) -> Self {
        self.ipc_path = Some(path.into());
        self.ipc_enabled = true;
        self
    }

    /// Sets the data directory for geth.
    pub fn data_dir<T: Into<PathBuf>>(mut self, path: T) -> Self {
        self.data_dir = Some(path.into());
        self
    }

    /// Sets the `genesis.json` for the geth instance.
    ///
    /// If this is set, geth will be initialized with `geth init` and the `--datadir` option will be
    /// set to the same value as `data_dir`.
    ///
    /// This is destructive and will overwrite any existing data in the data directory.
    pub fn genesis(mut self, genesis: Genesis) -> Self {
        self.genesis = Some(genesis);
        self
    }

    /// Sets the port for authenticated RPC connections.
    pub const fn authrpc_port(mut self, port: u16) -> Self {
        self.authrpc_port = Some(port);
        self
    }

    /// Sets the startup timeout in milliseconds.
    ///
    /// Defaults to [`NODE_STARTUP_TIMEOUT`]. The deadline is checked between complete stderr
    /// lines, so a live process that emits no newline can block past the deadline.
    pub const fn timeout(mut self, timeout: u64) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Keep the handle to geth's stderr in order to read from it.
    ///
    /// This is required by [`GethInstance::stderr`] and [`GethInstance::wait_to_add_peer`].
    /// Caution: if the stderr handle is not continuously consumed, the child process can block.
    pub const fn keep_stderr(mut self) -> Self {
        self.keep_err = true;
        self
    }

    /// Adds an argument to pass to the `geth`.
    pub fn push_arg<T: Into<OsString>>(&mut self, arg: T) {
        self.args.push(arg.into());
    }

    /// Adds multiple arguments to pass to the `geth`.
    pub fn extend_args<I, S>(&mut self, args: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        for arg in args {
            self.push_arg(arg);
        }
    }

    /// Adds an argument to pass to `geth`.
    ///
    /// Pass any arg that is not supported by the builder.
    pub fn arg<T: Into<OsString>>(mut self, arg: T) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Adds multiple arguments to pass to `geth`.
    ///
    /// Pass any args that is not supported by the builder.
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

    /// Consumes the builder and spawns `geth`.
    ///
    /// # Panics
    ///
    /// If spawning the instance fails at any point.
    #[track_caller]
    pub fn spawn(self) -> GethInstance {
        self.try_spawn().unwrap()
    }

    /// Consumes the builder, spawns `geth`, and waits for its HTTP and active networking services
    /// to report ready.
    ///
    /// Returns an error if the process cannot be started, reports a fatal startup error, or does
    /// not become ready before the configured [`Self::timeout`] (defaulting to
    /// [`NODE_STARTUP_TIMEOUT`]) is observed. The deadline is checked
    /// between complete stderr lines; a live process that emits no newline can block this call
    /// past the deadline.
    pub fn try_spawn(mut self) -> Result<GethInstance, NodeError> {
        let bin_path = self
            .program
            .as_ref()
            .map_or_else(|| GETH.as_ref(), |bin| bin.as_os_str())
            .to_os_string();
        let mut cmd = Command::new(&bin_path);
        // `geth` uses stderr for its logs
        cmd.stderr(Stdio::piped());

        // If no port provided, let the os chose it for us
        let mut port = self.port.unwrap_or(0);
        let port_s = port.to_string();

        // If IPC is not enabled on the builder, disable it.
        if !self.ipc_enabled {
            cmd.arg("--ipcdisable");
        }

        // Open the HTTP API
        cmd.arg("--http");
        cmd.arg("--http.port").arg(&port_s);
        cmd.arg("--http.api").arg(API);

        if let Some(ref host) = self.host {
            cmd.arg("--http.addr").arg(host);
        }

        // Open the WS API
        cmd.arg("--ws");
        cmd.arg("--ws.port").arg(port_s);
        cmd.arg("--ws.api").arg(API);

        if let Some(ref host) = self.host {
            cmd.arg("--ws.addr").arg(host);
        }

        // pass insecure unlock flag if set
        let is_clique = self.is_clique();
        if self.insecure_unlock || is_clique {
            cmd.arg("--allow-insecure-unlock");
        }

        if is_clique {
            self.inner_disable_discovery();
        }

        // Set the port for authenticated APIs
        let authrpc_port = self.authrpc_port.unwrap_or_else(&mut unused_port);
        cmd.arg("--authrpc.port").arg(authrpc_port.to_string());

        // use geth init to initialize the datadir if the genesis exists
        if is_clique {
            let clique_addr = self.clique_address();
            if let Some(genesis) = &mut self.genesis {
                // set up a clique config with an instant sealing period and short (8 block) epoch
                let clique_config = CliqueConfig { period: Some(0), epoch: Some(8) };
                genesis.config.clique = Some(clique_config);

                let clique_addr = clique_addr.ok_or_else(|| {
                    NodeError::CliqueAddressError(
                        "could not calculates the address of the Clique consensus address."
                            .to_string(),
                    )
                })?;

                // set the extraData field
                let extra_data_bytes =
                    [&[0u8; 32][..], clique_addr.as_ref(), &[0u8; 65][..]].concat();
                genesis.extra_data = extra_data_bytes.into();
            }

            let clique_addr = self.clique_address().ok_or_else(|| {
                NodeError::CliqueAddressError(
                    "could not calculates the address of the Clique consensus address.".to_string(),
                )
            })?;

            self.genesis = Some(Genesis::clique_genesis(
                self.chain_id.ok_or(NodeError::ChainIdNotSet)?,
                clique_addr,
            ));

            // we must set the etherbase if using clique
            // need to use format! / Debug here because the Address Display impl doesn't show the
            // entire address
            cmd.arg("--miner.etherbase").arg(format!("{clique_addr:?}"));
        }

        if let Some(genesis) = &self.genesis {
            // create a temp dir to store the genesis file
            let temp_genesis_dir = tempdir().map_err(NodeError::CreateDirError)?;
            let temp_genesis_path = temp_genesis_dir.path().join("genesis.json");

            // create the genesis file
            let mut file = File::create(&temp_genesis_path).map_err(|_| {
                NodeError::GenesisError("could not create genesis file".to_string())
            })?;

            // serialize genesis and write to file
            serde_json::to_writer_pretty(&mut file, &genesis).map_err(|_| {
                NodeError::GenesisError("could not write genesis to file".to_string())
            })?;

            let mut init_cmd = Command::new(bin_path);
            if let Some(data_dir) = &self.data_dir {
                init_cmd.arg("--datadir").arg(data_dir);
            }

            // set the stderr to null so we don't pollute the test output
            init_cmd.stderr(Stdio::null());

            init_cmd.arg("init").arg(temp_genesis_path);
            let res = init_cmd
                .spawn()
                .map_err(NodeError::SpawnError)?
                .wait()
                .map_err(NodeError::WaitError)?;
            if !res.success() {
                return Err(NodeError::InitError);
            }

            // temp_genesis_dir is dropped here, automatically cleaning up
        }

        if let Some(data_dir) = &self.data_dir {
            cmd.arg("--datadir").arg(data_dir);

            // create the directory if it doesn't exist
            if !data_dir.exists() {
                create_dir_all(data_dir).map_err(NodeError::CreateDirError)?;
            }
        }

        // Dev mode with custom block time
        let mut p2p_port = match self.mode {
            NodeMode::Dev(DevOptions { block_time }) => {
                cmd.arg("--dev");
                // Dev mode opens no p2p listener by default, so there is nothing to map. With
                // geth's default, it only exits once its router discovery timed out after 2s.
                cmd.arg("--nat").arg("none");
                if let Some(block_time) = block_time {
                    cmd.arg("--dev.period").arg(block_time.to_string());
                }
                None
            }
            NodeMode::NonDev(PrivateNetOptions { p2p_port, discovery }) => {
                // if no port provided, let the os chose it for us
                let port = p2p_port.unwrap_or(0);
                cmd.arg("--port").arg(port.to_string());

                // disable discovery if the flag is set
                if !discovery {
                    cmd.arg("--nodiscover");
                }
                Some(port)
            }
        };

        if let Some(chain_id) = self.chain_id {
            cmd.arg("--networkid").arg(chain_id.to_string());
        }

        // debug verbosity is needed to check when peers are added
        cmd.arg("--verbosity").arg("4");

        if let Some(ipc) = &self.ipc_path {
            cmd.arg("--ipcpath").arg(ipc);
        }

        cmd.args(self.args);

        let mut child = StartupGuard::new(cmd.spawn().map_err(NodeError::SpawnError)?);

        let stderr = child.stderr.take().ok_or(NodeError::NoStderr)?;

        let timeout = self.timeout.map(Duration::from_millis).unwrap_or(NODE_STARTUP_TIMEOUT);
        let start = Instant::now();
        let mut reader = LineReader::new(stderr, self.keep_err);

        // we shouldn't need to wait for p2p to start if geth is in dev mode - p2p is disabled in
        // dev mode
        let mut p2p_started = matches!(self.mode, NodeMode::Dev(_));
        let mut ports_started = false;

        loop {
            if start.elapsed() >= timeout {
                let _ = child.kill();
                return Err(NodeError::Timeout);
            }

            let mut line = String::with_capacity(120);
            if reader.read_line(&mut line).map_err(NodeError::ReadLineError)? == 0 {
                let _ = child.kill();
                let status = child.wait().map_err(NodeError::WaitError)?;
                return Err(NodeError::Fatal(format!(
                    "geth exited before it was ready ({status})"
                )));
            }

            if matches!(self.mode, NodeMode::NonDev(_)) && line.contains("Started P2P networking") {
                p2p_started = true;
            }

            if !matches!(self.mode, NodeMode::Dev(_)) {
                // try to find the p2p port, if not in dev mode
                if line.contains("New local node record") {
                    if let Some(port) = extract_value("tcp=", &line) {
                        p2p_port = port.parse::<u16>().ok();
                    }
                }
            }

            // geth 1.9.23 uses "server started" while 1.9.18 uses "endpoint opened"
            // the unauthenticated api is used for regular non-engine API requests
            if line.contains("HTTP endpoint opened")
                || (line.contains("HTTP server started") && !line.contains("auth=true"))
            {
                // Extracts the address from the output
                if let Some(addr) = extract_endpoint("endpoint=", &line) {
                    // use the actual http port
                    port = addr.port();
                }

                ports_started = true;
            }

            // Encountered an error such as Fatal: Error starting protocol stack: listen tcp
            // 127.0.0.1:8545: bind: address already in use
            if line.contains("Fatal:") {
                let _ = child.kill();
                return Err(NodeError::Fatal(line));
            }

            // If all ports have started we are ready to be queried.
            if ports_started && p2p_started {
                break;
            }
        }

        if self.keep_err {
            // re-attach the stderr handle if requested
            child.stderr = Some(reader.into_inner());
        } else {
            // We need to consume the stderr otherwise geth is non-responsive and RPC server results
            // in connection refused.
            // See: <https://github.com/alloy-rs/alloy/issues/2091#issuecomment-2676134147>
            std::thread::spawn(move || {
                let mut buf = String::new();
                loop {
                    buf.clear();
                    match reader.read_line(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            });
        }

        Ok(GethInstance {
            pid: child.into_child(),
            host: self.host.unwrap_or_else(|| "localhost".to_string()),
            port,
            ipc: self.ipc_path,
            data_dir: self.data_dir,
            p2p_port,
            auth_port: Some(authrpc_port),
            genesis: self.genesis,
            clique_private_key: self.clique_private_key,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn respects_startup_timeout() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().unwrap();
        let program = dir.path().join("geth");
        // Emit a progress line after the default deadline, before announcing HTTP readiness.
        std::fs::write(
            &program,
            "#!/bin/sh\nsleep 11\necho 'Initializing dev chain' >&2\necho 'HTTP server started endpoint=127.0.0.1:8545 auth=false' >&2\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(matches!(Geth::at(&program).timeout(0).try_spawn(), Err(NodeError::Timeout)));
        let geth = Geth::at(&program).timeout(30_000).try_spawn().unwrap();
        assert_eq!(geth.port(), 8545);
        assert!(geth.p2p_port().is_none());
    }

    #[test]
    fn can_set_host() {
        let geth = Geth::new().host("0.0.0.0").dev().try_spawn();
        if let Ok(geth) = geth {
            assert_eq!(geth.host(), "0.0.0.0");
            assert!(geth.endpoint().starts_with("http://0.0.0.0:"));
            assert!(geth.ws_endpoint().starts_with("ws://0.0.0.0:"));
        }
    }

    #[test]
    fn default_host_is_localhost() {
        let geth = Geth::new().dev().try_spawn();
        if let Ok(geth) = geth {
            assert_eq!(geth.host(), "localhost");
            assert!(geth.endpoint().starts_with("http://localhost:"));
            assert!(geth.ws_endpoint().starts_with("ws://localhost:"));
        }
    }
}

#[cfg(all(test, unix))]
mod early_exit_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn early_exit_is_reported() {
        let dir = tempdir().unwrap();
        let program = dir.path().join("geth");
        std::fs::write(&program, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = Geth::at(&program).try_spawn().unwrap_err();
        assert!(matches!(err, NodeError::Fatal(_)), "{err:?}");
    }

    #[test]
    fn stderr_eof_is_reported_instead_of_spinning() {
        let dir = tempdir().unwrap();
        let program = dir.path().join("geth");
        // Startup looks healthy, then the process exits without ever adding the peer.
        std::fs::write(
            &program,
            "#!/bin/sh\necho 'HTTP server started endpoint=127.0.0.1:8545 auth=false' >&2\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut geth = Geth::at(&program).keep_stderr().try_spawn().unwrap();

        let start = Instant::now();
        let err = geth.wait_to_add_peer("enode://deadbeef@127.0.0.1:30303").unwrap_err();
        let elapsed = start.elapsed();

        assert!(matches!(err, NodeError::Fatal(_)), "{err:?}");
        assert!(elapsed < NODE_DIAL_LOOP_TIMEOUT, "spun until the deadline: {elapsed:?}");
    }
}

#[cfg(all(test, unix))]
mod auth_port_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn auto_selected_auth_port_is_reported() {
        let dir = tempdir().unwrap();
        let program = dir.path().join("geth");
        let args = dir.path().join("args");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"$@\" > '{}'\necho 'HTTP server started endpoint=127.0.0.1:8545 auth=false' >&2\n",
                args.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let geth = Geth::at(&program).try_spawn().unwrap();
        let args = std::fs::read_to_string(args).unwrap();
        let passed = args
            .split_whitespace()
            .skip_while(|arg| *arg != "--authrpc.port")
            .nth(1)
            .and_then(|port| port.parse::<u16>().ok());
        assert!(passed.is_some(), "no --authrpc.port in {args:?}");
        assert_eq!(geth.auth_port(), passed);
    }
}
