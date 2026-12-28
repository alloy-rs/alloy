#![allow(dead_code)]
#![allow(missing_docs)]

mod mock;

#[cfg(feature = "ws")]
mod timeouts;
#[cfg(feature = "ws")]
mod ws;
