use alloy_json_rpc::RequestPacket;
use alloy_transport::{TransportError, TransportErrorKind, TransportResult};
use core::fmt;

/// Serializes a request packet into an HTTP request body.
///
/// A single request is already serialized, so its buffer is reused instead of copied.
pub(crate) fn request_body(req: RequestPacket) -> TransportResult<Vec<u8>> {
    match req {
        RequestPacket::Single(req) => {
            Ok(Box::<str>::from(req.take_request()).into_string().into_bytes())
        }
        RequestPacket::Batch(batch) => serde_json::to_vec(&batch).map_err(TransportError::ser_err),
    }
}

/// Error returned when reading a response body.
#[derive(Debug)]
pub(crate) enum BodyError<E> {
    /// Reading the body failed.
    Read(E),
    /// The body exceeded [`HttpTransportSettings::max_response_size`].
    ///
    /// [`HttpTransportSettings::max_response_size`]: crate::HttpTransportSettings::max_response_size
    TooLarge(usize),
}

impl<E: std::error::Error + Send + Sync + 'static> BodyError<E> {
    /// Converts this into a [`TransportError`], keeping the read error as is.
    pub(crate) fn into_transport_error(self) -> TransportError {
        match self {
            Self::Read(err) => TransportErrorKind::custom(err),
            err @ Self::TooLarge(_) => TransportErrorKind::custom_str(&err.to_string()),
        }
    }
}

impl<E: fmt::Display> fmt::Display for BodyError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(err) => err.fmt(f),
            Self::TooLarge(max) => write!(f, "response body exceeds {max} bytes"),
        }
    }
}
