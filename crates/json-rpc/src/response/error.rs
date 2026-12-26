use alloy_primitives::Bytes;
use alloy_sol_types::{SolError, SolInterface};
use serde::{
    de::{DeserializeOwned, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use serde_json::{
    value::{to_raw_value, RawValue},
    Value,
};
use std::{
    borrow::{Borrow, Cow},
    fmt,
    marker::PhantomData,
};

use crate::RpcSend;

const INTERNAL_ERROR: Cow<'static, str> = Cow::Borrowed("Internal error");

/// A JSON-RPC 2.0 error object.
///
/// This response indicates that the server received and handled the request,
/// but that there was an error in the processing of it. The error should be
/// included in the `message` field of the response payload.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ErrorPayload<ErrData = Box<RawValue>> {
    /// The error code.
    pub code: i64,
    /// The error message (if any).
    pub message: Cow<'static, str>,
    /// The error data (if any).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<ErrData>,
}

impl<E> ErrorPayload<E> {
    /// Create a new error payload for a parse error.
    pub const fn parse_error() -> Self {
        Self { code: -32700, message: Cow::Borrowed("Parse error"), data: None }
    }

    /// Create a new error payload for an invalid request.
    pub const fn invalid_request() -> Self {
        Self { code: -32600, message: Cow::Borrowed("Invalid Request"), data: None }
    }

    /// Create a new error payload for a method not found error.
    pub const fn method_not_found() -> Self {
        Self { code: -32601, message: Cow::Borrowed("Method not found"), data: None }
    }

    /// Create a new error payload for an invalid params error.
    pub const fn invalid_params() -> Self {
        Self { code: -32602, message: Cow::Borrowed("Invalid params"), data: None }
    }

    /// Create a new error payload for an internal error.
    pub const fn internal_error() -> Self {
        Self { code: -32603, message: INTERNAL_ERROR, data: None }
    }

    /// Create a new error payload for an internal error with a custom message.
    pub const fn internal_error_message(message: Cow<'static, str>) -> Self {
        Self { code: -32603, message, data: None }
    }

    /// Create a new error payload for an internal error with a custom message
    /// and additional data.
    pub const fn internal_error_with_obj(data: E) -> Self
    where
        E: RpcSend,
    {
        Self { code: -32603, message: INTERNAL_ERROR, data: Some(data) }
    }

    /// Create a new error payload for an internal error with a custom message
    pub const fn internal_error_with_message_and_obj(message: Cow<'static, str>, data: E) -> Self
    where
        E: RpcSend,
    {
        Self { code: -32603, message, data: Some(data) }
    }

    /// Analyzes the [ErrorPayload] and decides if the request should be
    /// retried based on the error code or the message.
    pub fn is_retry_err(&self) -> bool {
        // alchemy throws it this way
        if self.code == 429 {
            return true;
        }

        // This is an infura error code for `exceeded project rate limit`
        if self.code == -32005 {
            return true;
        }

        // The message of a reverted call carries the revert reason, which the contract chooses, so
        // it must not be matched against the rate limit phrases below.
        if is_revert_message(&self.message) {
            return false;
        }

        // alternative alchemy error for specific IPs
        if self.code == -32016 && self.message.contains("rate limit") {
            return true;
        }

        // quick node error `"credits limited to 6000/sec"`
        // <https://github.com/foundry-rs/foundry/pull/6712#issuecomment-1951441240>
        if self.code == -32012 && self.message.contains("credits") {
            return true;
        }

        // quick node rate limit error: `100/second request limit reached - reduce calls per second
        // or upgrade your account at quicknode.com` <https://github.com/foundry-rs/foundry/issues/4894>
        if self.code == -32007 && self.message.contains("request limit reached") {
            return true;
        }

        // This is a websocket specific error for too many concurrent requests on the same
        // connection <https://github.com/ithacaxyz/relay/issues/1352>
        if self.code == 1008 {
            return true;
        }

        // This is retryable cloudflare error <https://github.com/foundry-rs/foundry/issues/11667>
        if self.code == -32055 {
            return true;
        }

        match self.message.as_ref() {
            // this is commonly thrown by infura and is apparently a load balancer issue, see also <https://github.com/MetaMask/metamask-extension/issues/7234>
            "header not found" => true,
            // Infura can return this transiently for block fetches.
            // <https://github.com/alloy-rs/alloy/issues/4477>
            "precondition failure" if self.code == -32603 => true,
            // also thrown by infura if out of budget for the day and ratelimited
            "daily request count exceeded, request rate limited" => true,
            msg => {
                msg.contains("rate limit")
                    || msg.contains("rate exceeded")
                    || msg.contains("too many requests")
                    || msg.contains("credits limited")
                    || msg.contains("request limit")
                    || msg.contains("maximum number of concurrent requests")
            }
        }
    }
}

/// Returns true if the error message reports a reverted call, e.g. `execution reverted: <reason>`.
///
/// Clients differ in case and wording, so any mention of a revert counts.
fn is_revert_message(message: &str) -> bool {
    const REVERT: &[u8] = b"revert";
    message.as_bytes().windows(REVERT.len()).any(|window| window.eq_ignore_ascii_case(REVERT))
}

impl<T> From<T> for ErrorPayload<T>
where
    T: std::error::Error + RpcSend,
{
    fn from(value: T) -> Self {
        Self { code: -32603, message: INTERNAL_ERROR, data: Some(value) }
    }
}

impl<E> ErrorPayload<E>
where
    E: RpcSend,
{
    /// Serialize the inner data into a [`RawValue`].
    pub fn serialize_payload(&self) -> serde_json::Result<ErrorPayload> {
        Ok(ErrorPayload {
            code: self.code,
            message: self.message.clone(),
            data: match self.data.as_ref() {
                Some(data) => Some(to_raw_value(data)?),
                None => None,
            },
        })
    }
}

/// Recursively traverses the value, looking for hex data that it can extract.
///
/// Inspired by ethers-js logic:
/// <https://github.com/ethers-io/ethers.js/blob/9f990c57f0486728902d4b8e049536f2bb3487ee/packages/providers/src.ts/json-rpc-provider.ts#L25-L53>
fn spelunk_revert(value: &Value) -> Option<Bytes> {
    match value {
        Value::String(s) => s.parse().ok(),
        Value::Object(o) => o.values().find_map(spelunk_revert),
        _ => None,
    }
}

impl<ErrData: fmt::Display> fmt::Display for ErrorPayload<ErrData> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "error code {}: {}{}",
            self.code,
            self.message,
            self.data.as_ref().map(|data| format!(", data: {data}")).unwrap_or_default()
        )
    }
}

/// A [`ErrorPayload`] that has been partially deserialized, borrowing its
/// contents from the deserializer. This is used primarily for intermediate
/// deserialization. Most users will not require it.
///
/// See the [top-level docs] for more info.
///
/// [top-level docs]: crate
pub type BorrowedErrorPayload<'a> = ErrorPayload<&'a RawValue>;

impl BorrowedErrorPayload<'_> {
    /// Convert this borrowed error payload into an owned payload by copying
    /// the data from the deserializer (if necessary).
    pub fn into_owned(self) -> ErrorPayload {
        ErrorPayload {
            code: self.code,
            message: self.message,
            data: self.data.map(|data| data.to_owned()),
        }
    }
}

impl<'de, ErrData: Deserialize<'de>> Deserialize<'de> for ErrorPayload<ErrData> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        enum Field {
            Code,
            Message,
            Data,
            Unknown,
        }

        impl<'de> Deserialize<'de> for Field {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct FieldVisitor;

                impl serde::de::Visitor<'_> for FieldVisitor {
                    type Value = Field;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("`code`, `message` and `data`")
                    }

                    fn visit_str<E>(self, value: &str) -> Result<Field, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "code" => Ok(Field::Code),
                            "message" => Ok(Field::Message),
                            "data" => Ok(Field::Data),
                            _ => Ok(Field::Unknown),
                        }
                    }
                }
                deserializer.deserialize_identifier(FieldVisitor)
            }
        }

        struct ErrorPayloadVisitor<T>(PhantomData<T>);

        impl<'de, Data> Visitor<'de> for ErrorPayloadVisitor<Data>
        where
            Data: Deserialize<'de>,
        {
            type Value = ErrorPayload<Data>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "a JSON-RPC 2.0 error object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut code = None;
                let mut message = None;
                let mut data = None;

                while let Some(key) = map.next_key()? {
                    match key {
                        Field::Code => {
                            if code.is_some() {
                                return Err(serde::de::Error::duplicate_field("code"));
                            }
                            code = Some(map.next_value()?);
                        }
                        Field::Message => {
                            if message.is_some() {
                                return Err(serde::de::Error::duplicate_field("message"));
                            }
                            message = Some(map.next_value()?);
                        }
                        Field::Data => {
                            if data.is_some() {
                                return Err(serde::de::Error::duplicate_field("data"));
                            }
                            data = Some(map.next_value()?);
                        }
                        Field::Unknown => {
                            let _: serde::de::IgnoredAny = map.next_value()?;
                            // ignore
                        }
                    }
                }
                Ok(ErrorPayload {
                    code: code.ok_or_else(|| serde::de::Error::missing_field("code"))?,
                    message: message.unwrap_or_default(),
                    data,
                })
            }
        }

        deserializer.deserialize_any(ErrorPayloadVisitor(PhantomData))
    }
}

impl<'a, Data> ErrorPayload<Data>
where
    Data: Borrow<RawValue> + 'a,
{
    /// Deserialize the error's `data` field, borrowing from the data field if
    /// necessary.
    ///
    /// # Returns
    ///
    /// - `None` if the error has no `data` field.
    /// - `Some(Ok(data))` if the error has a `data` field that can be deserialized.
    /// - `Some(Err(err))` if the error has a `data` field that can't be deserialized.
    pub fn try_data_as<T: Deserialize<'a>>(&'a self) -> Option<serde_json::Result<T>> {
        self.data.as_ref().map(|data| serde_json::from_str(data.borrow().get()))
    }

    /// Attempt to deserialize the data field.
    ///
    /// # Returns
    ///
    /// - `Ok(ErrorPayload<T>)` if the data field can be deserialized
    /// - `Err(self)` if the data field can't be deserialized, or if there is no data field.
    pub fn deser_data<T: DeserializeOwned>(self) -> Result<ErrorPayload<T>, Self> {
        match self.try_data_as::<T>() {
            Some(Ok(data)) => {
                Ok(ErrorPayload { code: self.code, message: self.message, data: Some(data) })
            }
            _ => Err(self),
        }
    }

    /// Attempt to extract revert data from the JSON-RPC error by recursively
    /// traversing the error's data field
    ///
    /// Returns the first hex string found in the data object; behavior may change
    /// with `serde_json` internal changes.
    ///
    /// If no hex value is found, returns `None` even if the message indicates a
    /// revert.
    ///
    /// Inspired by ethers-js logic:
    /// <https://github.com/ethers-io/ethers.js/blob/9f990c57f0486728902d4b8e049536f2bb3487ee/packages/providers/src.ts/json-rpc-provider.ts#L25-L53>
    pub fn as_revert_data(&self) -> Option<Bytes> {
        if self.message.contains("revert") {
            let value = Value::deserialize(self.data.as_ref()?.borrow()).ok()?;
            spelunk_revert(&value)
        } else {
            None
        }
    }

    /// Extracts revert data and tries decoding it into given custom errors set present in the
    /// [`SolInterface`].
    pub fn as_decoded_interface_error<E: SolInterface>(&self) -> Option<E> {
        self.as_revert_data().and_then(|data| E::abi_decode(&data).ok())
    }

    /// Extracts revert data and tries decoding it into custom [`SolError`].
    pub fn as_decoded_error<E: SolError>(&self) -> Option<E> {
        self.as_revert_data().and_then(|data| E::abi_decode(&data).ok())
    }
}

#[cfg(test)]
mod test {
    use alloy_primitives::{B256, U256};
    use alloy_sol_types::sol;
    use serde_json::value::RawValue;

    use super::BorrowedErrorPayload;
    use crate::{ErrorPayload, RpcError};

    #[test]
    fn smooth_borrowing() {
        let json = r#"{ "code": -32000, "message": "b", "data": null }"#;
        let payload: BorrowedErrorPayload<'_> = serde_json::from_str(json).unwrap();

        assert_eq!(payload.code, -32000);
        assert_eq!(payload.message, "b");
        assert_eq!(payload.data.unwrap().get(), "null");
    }

    #[test]
    fn smooth_deser() {
        #[derive(Debug, PartialEq, serde::Deserialize)]
        struct TestData {
            a: u32,
            b: Option<String>,
        }

        let json = r#"{ "code": -32000, "message": "b", "data": { "a": 5, "b": null } }"#;

        let payload: BorrowedErrorPayload<'_> = serde_json::from_str(json).unwrap();
        let data: TestData = payload.try_data_as().unwrap().unwrap();
        assert_eq!(data, TestData { a: 5, b: None });
    }

    #[test]
    fn missing_data() {
        let json = r#"{"code":-32007,"message":"20/second request limit reached - reduce calls per second or upgrade your account at quicknode.com"}"#;
        let payload: ErrorPayload = serde_json::from_str(json).unwrap();

        assert_eq!(payload.code, -32007);
        assert_eq!(payload.message, "20/second request limit reached - reduce calls per second or upgrade your account at quicknode.com");
        assert!(payload.data.is_none());
    }

    #[test]
    fn roundtrip_typed_data() {
        for payload in [ErrorPayload::invalid_params(), ErrorPayload::internal_error_with_obj(42)] {
            let json = serde_json::to_string(&payload).unwrap();
            let decoded: ErrorPayload<u64> = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, payload);
        }
    }

    #[test]
    fn roundtrip_missing_data() {
        let payload: ErrorPayload = ErrorPayload::invalid_params();
        let json = serde_json::to_value(&payload).unwrap();
        assert!(json.get("data").is_none());

        let decoded: ErrorPayload = serde_json::from_value(json).unwrap();
        assert!(decoded.data.is_none());
    }

    #[test]
    fn roundtrip_null_data() {
        let payload = ErrorPayload::internal_error_with_obj(RawValue::NULL.to_owned());
        let json = serde_json::to_string(&payload).unwrap();
        let decoded: ErrorPayload = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.data.unwrap().get(), "null");
    }

    #[test]
    fn custom_error_decoding() {
        sol!(
            #[derive(Debug, PartialEq, Eq)]
            library Errors {
                error SomeCustomError(uint256 a);
            }
        );

        let json = r#"{"code":3,"message":"execution reverted: ","data":"0x810f00230000000000000000000000000000000000000000000000000000000000000001"}"#;
        let payload: ErrorPayload = serde_json::from_str(json).unwrap();

        let Errors::ErrorsErrors::SomeCustomError(value) =
            payload.as_decoded_interface_error::<Errors::ErrorsErrors>().unwrap();

        assert_eq!(value.a, U256::from(1));

        let decoded_err = payload.as_decoded_error::<Errors::SomeCustomError>().unwrap();

        assert_eq!(decoded_err, Errors::SomeCustomError { a: U256::from(1) });
    }

    #[test]
    fn max_concurrent_requests() {
        let json = r#"{"code":1008,"message":"You have exceeded the maximum number of concurrent requests on a single WebSocket. At most 200 concurrent requests are allowed per WebSocket."}"#;
        let payload: ErrorPayload = serde_json::from_str(json).unwrap();
        assert!(payload.is_retry_err());
    }

    #[test]
    fn infura_precondition_failure() {
        for (code, message, retryable) in [
            (-32603, "precondition failure", true),
            (-32603, "internal error", false),
            (-32602, "precondition failure", false),
        ] {
            let payload: ErrorPayload = ErrorPayload { code, message: message.into(), data: None };
            assert_eq!(payload.is_retry_err(), retryable, "{payload}");
        }
    }

    #[test]
    fn revert_reason_is_not_retry_err() {
        let data = RawValue::from_string(r#""0x08c379a0""#.into()).unwrap();
        for (code, message) in [
            (3, "execution reverted: rate limit exceeded"),
            (3, "execution reverted: max rate exceeded"),
            (3, "execution reverted: withdraw request limit reached"),
            (-32000, "execution reverted: too many requests"),
            (-32603, "execution reverted: credits limited"),
            (-32000, "Execution reverted: rate limit exceeded"),
            (-32000, "VM Exception while processing transaction: revert rate limit exceeded"),
            (-32016, "execution reverted: rate limit exceeded"),
            (-32012, "execution reverted: credits limited"),
            (-32007, "execution reverted: request limit reached"),
        ] {
            let payload: ErrorPayload =
                ErrorPayload { code, message: message.into(), data: Some(data.clone()) };
            assert!(!payload.is_retry_err(), "{payload}");
        }

        let payload: ErrorPayload =
            ErrorPayload { code: -32000, message: "rate limit exceeded".into(), data: None };
        assert!(payload.is_retry_err());
    }

    #[test]
    fn extract_transaction_hash_box_raw_value() {
        let tx_hash = "0x1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef";
        let json = format!(r#"{{"code":5,"message":"insufficient funds","data":"{}"}}"#, tx_hash);

        let error_payload: ErrorPayload = serde_json::from_str(&json).unwrap();
        let rpc_error: RpcError<(), Box<RawValue>> = RpcError::ErrorResp(error_payload);

        let extracted_hash = rpc_error.tx_hash_data();
        assert!(extracted_hash.is_some());
        assert_eq!(extracted_hash.unwrap(), tx_hash.parse::<B256>().unwrap());
    }
}
