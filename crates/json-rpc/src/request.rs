use crate::{common::Id, RpcBorrow, RpcSend};
use alloy_primitives::{keccak256, B256};
use http::Extensions;
use serde::{
    de::{DeserializeOwned, MapAccess},
    ser::SerializeMap,
    Deserialize, Serialize,
};
use serde_json::value::RawValue;
use std::{borrow::Cow, marker::PhantomData, mem::MaybeUninit, time::Duration};

/// Extension that overrides the client-wide request timeout.
#[derive(Clone, Copy, Debug)]
struct RequestTimeout(Option<Duration>);

/// `RequestMeta` contains the [`Id`] and method name of a request.
#[derive(Clone, Debug)]
pub struct RequestMeta {
    /// The method name.
    pub method: Cow<'static, str>,
    /// The request ID.
    pub id: Id,
    /// Whether the request is a subscription, other than `eth_subscribe`.
    is_subscription: bool,
    /// Optional extensions for the request that can be used by middleware
    /// or other components to attach additional metadata.
    extensions: Extensions,
}

impl RequestMeta {
    /// Create a new `RequestMeta`.
    pub fn new(method: Cow<'static, str>, id: Id) -> Self {
        Self { method, id, is_subscription: false, extensions: Extensions::new() }
    }

    /// Returns `true` if the request is a subscription.
    pub fn is_subscription(&self) -> bool {
        self.is_subscription || self.method == "eth_subscribe"
    }

    /// Indicates that the request is a non-standard subscription (i.e. not
    /// "eth_subscribe").
    pub const fn set_is_subscription(&mut self) {
        self.set_subscription_status(true);
    }

    /// Setter for `is_subscription`. Indicates to RPC clients that the request
    /// triggers a stream of notifications.
    pub const fn set_subscription_status(&mut self, sub: bool) {
        self.is_subscription = sub;
    }

    /// Returns a reference to the request extensions.
    ///
    /// These can be used to attach additional metadata to the request
    /// that can be used by middleware or other components.
    pub const fn extensions(&self) -> &Extensions {
        &self.extensions
    }

    /// Returns a mutable reference to the request extensions.
    ///
    /// These can be used to attach additional metadata to the request
    /// that can be used by middleware or other components.
    pub const fn extensions_mut(&mut self) -> &mut Extensions {
        &mut self.extensions
    }

    /// Returns a reference to the request headers, if any.
    pub fn headers(&self) -> Option<&http::HeaderMap> {
        self.extensions.get::<http::HeaderMap>()
    }

    /// Returns a mutable reference to the request headers, inserting an empty
    /// header map if one does not already exist.
    pub fn headers_mut(&mut self) -> &mut http::HeaderMap {
        self.extensions.get_or_insert_default::<http::HeaderMap>()
    }

    /// Returns the timeout set for this request, if any. `Some(None)` disables the client-wide
    /// timeout.
    pub fn timeout(&self) -> Option<Option<Duration>> {
        self.extensions.get::<RequestTimeout>().map(|timeout| timeout.0)
    }

    /// Overrides the client-wide request timeout for this request. `None` disables it.
    pub fn set_timeout(&mut self, timeout: Option<Duration>) {
        self.extensions.insert(RequestTimeout(timeout));
    }
}

impl PartialEq for RequestMeta {
    fn eq(&self, other: &Self) -> bool {
        self.method == other.method
            && self.id == other.id
            && self.is_subscription == other.is_subscription
    }
}

impl Eq for RequestMeta {}

/// A JSON-RPC 2.0 request object.
///
/// This is a generic type that can be used to represent any JSON-RPC request.
/// The `Params` type parameter is used to represent the parameters of the
/// request, and the `method` field is used to represent the method name.
///
/// ### Note
///
/// The value of `method` should be known at compile time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request<Params> {
    /// The request metadata (ID and method).
    pub meta: RequestMeta,
    /// The request parameters.
    pub params: Params,
}

impl<Params> Request<Params> {
    /// Create a new `Request`.
    pub fn new(method: impl Into<Cow<'static, str>>, id: Id, params: Params) -> Self {
        Self { meta: RequestMeta::new(method.into(), id), params }
    }

    /// Returns `true` if the request is a subscription.
    pub fn is_subscription(&self) -> bool {
        self.meta.is_subscription()
    }

    /// Indicates that the request is a non-standard subscription (i.e. not
    /// "eth_subscribe").
    pub const fn set_is_subscription(&mut self) {
        self.meta.set_is_subscription()
    }

    /// Setter for `is_subscription`. Indicates to RPC clients that the request
    /// triggers a stream of notifications.
    pub const fn set_subscription_status(&mut self, sub: bool) {
        self.meta.set_subscription_status(sub);
    }

    /// Change type of the request parameters.
    pub fn map_params<NewParams>(
        self,
        map: impl FnOnce(Params) -> NewParams,
    ) -> Request<NewParams> {
        Request { meta: self.meta, params: map(self.params) }
    }

    /// Change the metadata of the request.
    pub fn map_meta<F>(self, f: F) -> Self
    where
        F: FnOnce(RequestMeta) -> RequestMeta,
    {
        Self { meta: f(self.meta), params: self.params }
    }
}

/// A [`Request`] that has been partially serialized.
///
/// The request parameters have been serialized, and are represented as a boxed [`RawValue`]. This
/// is useful for collections containing many requests, as it erases the `Param` type. It can be
/// created with [`Request::box_params()`].
///
/// See the [top-level docs] for more info.
///
/// [top-level docs]: crate
pub type PartiallySerializedRequest = Request<Box<RawValue>>;

impl<Params> Request<Params>
where
    Params: RpcSend,
{
    /// Serialize the request parameters as a boxed [`RawValue`].
    ///
    /// # Panics
    ///
    /// If serialization of the params fails.
    pub fn box_params(self) -> PartiallySerializedRequest {
        Request { meta: self.meta, params: serde_json::value::to_raw_value(&self.params).unwrap() }
    }

    /// Serialize the request, including the request parameters.
    pub fn serialize(self) -> serde_json::Result<SerializedRequest> {
        let request = serde_json::value::to_raw_value(&self)?;
        Ok(SerializedRequest { meta: self.meta, request })
    }
}

impl<Params> Request<&Params>
where
    Params: ToOwned,
    Params::Owned: RpcSend,
{
    /// Clone the request, including the request parameters.
    pub fn into_owned_params(self) -> Request<Params::Owned> {
        Request { meta: self.meta, params: self.params.to_owned() }
    }
}

impl<'a, Params> Request<Params>
where
    Params: AsRef<RawValue> + 'a,
{
    /// Attempt to deserialize the params.
    ///
    /// To borrow from the params via the deserializer, use
    /// [`Request::try_borrow_params_as`].
    ///
    /// # Returns
    /// - `Ok(T)` if the params can be deserialized as `T`
    /// - `Err(e)` if the params cannot be deserialized as `T`
    pub fn try_params_as<T: DeserializeOwned>(&self) -> serde_json::Result<T> {
        serde_json::from_str(self.params.as_ref().get())
    }

    /// Attempt to deserialize the params, borrowing from the params
    ///
    /// # Returns
    /// - `Ok(T)` if the params can be deserialized as `T`
    /// - `Err(e)` if the params cannot be deserialized as `T`
    pub fn try_borrow_params_as<T: Deserialize<'a>>(&'a self) -> serde_json::Result<T> {
        serde_json::from_str(self.params.as_ref().get())
    }
}

// manually implemented to avoid adding a type for the protocol-required
// `jsonrpc` field
impl<Params> Serialize for Request<Params>
where
    Params: RpcSend,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let sized_params = std::mem::size_of::<Params>() != 0;

        let mut map = serializer.serialize_map(Some(3 + sized_params as usize))?;
        map.serialize_entry("method", &self.meta.method[..])?;

        // Params may be omitted if it is 0-sized
        if sized_params {
            map.serialize_entry("params", &self.params)?;
        }

        map.serialize_entry("id", &self.meta.id)?;
        map.serialize_entry("jsonrpc", "2.0")?;
        map.end()
    }
}

impl<'de, Params> Deserialize<'de> for Request<Params>
where
    Params: RpcBorrow<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        enum Field {
            Id,
            Params,
            Method,
            Jsonrpc,
        }

        // Matches keys without borrowing them, so owned input such as `serde_json::Value` and
        // keys containing escapes deserialize too.
        impl<'de> Deserialize<'de> for Field {
            #[inline]
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct FieldVisitor;

                impl serde::de::Visitor<'_> for FieldVisitor {
                    type Value = Field;

                    fn expecting(
                        &self,
                        formatter: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        formatter.write_str("`id`, `params`, `method` or `jsonrpc`")
                    }

                    #[inline]
                    fn visit_str<E>(self, value: &str) -> Result<Field, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "id" => Ok(Field::Id),
                            "params" => Ok(Field::Params),
                            "method" => Ok(Field::Method),
                            "jsonrpc" => Ok(Field::Jsonrpc),
                            other => {
                                Err(E::unknown_field(other, &["id", "params", "method", "jsonrpc"]))
                            }
                        }
                    }
                }

                deserializer.deserialize_identifier(FieldVisitor)
            }
        }

        struct Visitor<Params>(PhantomData<Params>);
        impl<'de, Params> serde::de::Visitor<'de> for Visitor<Params>
        where
            Params: RpcBorrow<'de>,
        {
            type Value = Request<Params>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(
                    formatter,
                    "a JSON-RPC 2.0 request object with params of type {}",
                    std::any::type_name::<Params>()
                )
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut id = None;
                let mut params = None;
                let mut method = None;
                let mut jsonrpc = None;

                while let Some(key) = map.next_key()? {
                    match key {
                        Field::Id => {
                            if id.is_some() {
                                return Err(serde::de::Error::duplicate_field("id"));
                            }
                            id = Some(map.next_value()?);
                        }
                        Field::Params => {
                            if params.is_some() {
                                return Err(serde::de::Error::duplicate_field("params"));
                            }
                            params = Some(map.next_value()?);
                        }
                        Field::Method => {
                            if method.is_some() {
                                return Err(serde::de::Error::duplicate_field("method"));
                            }
                            method = Some(map.next_value()?);
                        }
                        Field::Jsonrpc => {
                            let version: String = map.next_value()?;
                            if version != "2.0" {
                                return Err(serde::de::Error::custom(format!(
                                    "unsupported JSON-RPC version: {version}"
                                )));
                            }
                            jsonrpc = Some(());
                        }
                    }
                }
                if jsonrpc.is_none() {
                    return Err(serde::de::Error::missing_field("jsonrpc"));
                }
                if method.is_none() {
                    return Err(serde::de::Error::missing_field("method"));
                }

                if params.is_none() {
                    if std::mem::size_of::<Params>() == 0 {
                        // SAFETY: params is a ZST, so it's safe to fail to initialize it
                        unsafe { params = Some(MaybeUninit::<Params>::zeroed().assume_init()) }
                    } else {
                        return Err(serde::de::Error::missing_field("params"));
                    }
                }

                Ok(Request {
                    meta: RequestMeta::new(method.unwrap(), id.unwrap_or(Id::None)),
                    params: params.unwrap(),
                })
            }
        }

        deserializer.deserialize_map(Visitor(PhantomData))
    }
}

/// A JSON-RPC 2.0 request object that has been serialized, with its [`Id`] and
/// method preserved.
///
/// This struct is used to represent a request that has been serialized, but
/// not yet sent. It is used by RPC clients to build batch requests and manage
/// in-flight requests.
///
/// The metadata is stored separately from the serialized JSON. The ID and method
/// cannot be mutated after serialization. To change a wire field, modify the
/// original [`Request`] and serialize it again. Extensions, headers, and
/// subscription status can still be changed because they are metadata-only.
#[derive(Clone, Debug)]
pub struct SerializedRequest {
    meta: RequestMeta,
    request: Box<RawValue>,
}

impl<Params> TryFrom<Request<Params>> for SerializedRequest
where
    Params: RpcSend,
{
    type Error = serde_json::Error;

    fn try_from(value: Request<Params>) -> Result<Self, Self::Error> {
        value.serialize()
    }
}

impl SerializedRequest {
    /// Returns the request metadata (ID and Method).
    pub const fn meta(&self) -> &RequestMeta {
        &self.meta
    }

    /// Returns a reference to the request extensions.
    pub const fn extensions(&self) -> &Extensions {
        self.meta.extensions()
    }

    /// Returns a mutable reference to the request extensions.
    pub const fn extensions_mut(&mut self) -> &mut Extensions {
        self.meta.extensions_mut()
    }

    /// Returns a reference to the request headers, if any.
    pub fn headers(&self) -> Option<&http::HeaderMap> {
        self.meta.headers()
    }

    /// Returns a mutable reference to the request headers, inserting an empty
    /// header map if one does not already exist.
    pub fn headers_mut(&mut self) -> &mut http::HeaderMap {
        self.meta.headers_mut()
    }

    /// Returns the request ID.
    pub const fn id(&self) -> &Id {
        &self.meta.id
    }

    /// Returns the request method.
    pub fn method(&self) -> &str {
        &self.meta.method
    }

    /// Returns the request method.
    pub fn method_clone(&self) -> Cow<'static, str> {
        self.meta.method.clone()
    }

    /// Mark the request as a non-standard subscription (i.e. not
    /// `eth_subscribe`)
    pub const fn set_is_subscription(&mut self) {
        self.meta.set_is_subscription();
    }

    /// Sets whether the request triggers a stream of notifications.
    pub const fn set_subscription_status(&mut self, sub: bool) {
        self.meta.set_subscription_status(sub);
    }

    /// Returns `true` if the request is a subscription.
    pub fn is_subscription(&self) -> bool {
        self.meta.is_subscription()
    }

    /// Returns the serialized request.
    pub const fn serialized(&self) -> &RawValue {
        &self.request
    }

    /// Consume the serialized request, returning the underlying [`RawValue`].
    pub fn into_serialized(self) -> Box<RawValue> {
        self.request
    }

    /// Consumes the serialized request, returning the underlying
    /// [`RequestMeta`] and the [`RawValue`].
    pub fn decompose(self) -> (RequestMeta, Box<RawValue>) {
        (self.meta, self.request)
    }

    /// Take the serialized request, consuming the [`SerializedRequest`].
    pub fn take_request(self) -> Box<RawValue> {
        self.request
    }

    /// Get a reference to the serialized request's params.
    ///
    /// This partially deserializes the request, and should be avoided if
    /// possible.
    pub fn params(&self) -> Option<&RawValue> {
        #[derive(Deserialize)]
        struct Req<'a> {
            #[serde(borrow)]
            params: Option<&'a RawValue>,
        }

        let req: Req<'_> = serde_json::from_str(self.request.get()).unwrap();
        req.params
    }

    /// Get the hash of the serialized request's params.
    ///
    /// This partially deserializes the request, and should be avoided if
    /// possible.
    pub fn params_hash(&self) -> B256 {
        self.params().map_or_else(|| keccak256(""), |params| keccak256(params.get()))
    }
}

impl Serialize for SerializedRequest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.request.serialize(serializer)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::RpcObject;

    fn test_inner<T: RpcObject + PartialEq>(t: T) {
        let ser = serde_json::to_string(&t).unwrap();
        let de: T = serde_json::from_str(&ser).unwrap();
        let reser = serde_json::to_string(&de).unwrap();
        assert_eq!(de, t, "deser error for {}", std::any::type_name::<T>());
        assert_eq!(ser, reser, "reser error for {}", std::any::type_name::<T>());
    }

    #[test]
    fn test_ser_deser() {
        test_inner(Request::<()>::new("test", 1.into(), ()));
        test_inner(Request::<u64>::new("test", "hello".to_string().into(), 1));
        test_inner(Request::<String>::new("test", Id::None, "test".to_string()));
        test_inner(Request::<Vec<u64>>::new("test", u64::MAX.into(), vec![1, 2, 3]));
    }

    #[test]
    fn serialized_metadata_updates_preserve_wire_fields() {
        let mut request = Request::new("test", 1.into(), ()).serialize().unwrap();
        let serialized = request.serialized().get().to_owned();

        request.extensions_mut().insert(42u64);
        request.headers_mut().insert("x-test", http::HeaderValue::from_static("value"));
        request.set_subscription_status(true);
        assert!(request.is_subscription());
        request.set_subscription_status(false);
        assert!(!request.is_subscription());

        assert_eq!(request.extensions().get::<u64>(), Some(&42));
        assert_eq!(request.headers().unwrap()["x-test"], "value");
        assert_eq!(request.id(), &Id::Number(1));
        assert_eq!(request.method(), "test");
        assert_eq!(request.serialized().get(), serialized);
    }
}
