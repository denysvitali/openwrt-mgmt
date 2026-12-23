//! What all parts of the API share: messages, as protobuf or JSON, and errors.

use crate::App;
use axum::body::Bytes;
use axum::extract::{FromRequest, Request};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use openwrt_mgmt_proto::{DESCRIPTORS, Message, Name};
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor, SerializeOptions};
use std::borrow::Cow;
use std::sync::LazyLock;

pub enum Error {
    Internal(Box<dyn std::error::Error + Send + Sync>),
    Refused(StatusCode, Cow<'static, str>),
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for Error {
    fn from(e: E) -> Self {
        Self::Internal(e.into())
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        match self {
            Self::Internal(e) => {
                tracing::error!("request failed: {e}");
                (StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong").into_response()
            }
            Self::Refused(status, text) => (status, text).into_response(),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn refuse(reason: impl Into<Cow<'static, str>>) -> Error {
    Error::Refused(StatusCode::BAD_REQUEST, reason.into())
}

pub fn forbid(reason: &'static str) -> Error {
    Error::Refused(StatusCode::FORBIDDEN, reason.into())
}

pub fn missing(what: &str) -> Error {
    Error::Refused(
        StatusCode::NOT_FOUND,
        format!("This {what} does not exist").into(),
    )
}

/// An answer. Protobuf, until `into_json` changes it.
pub struct Proto<T>(pub T);

#[derive(Clone)]
struct TypeName(String);

impl<T: Message + Name> IntoResponse for Proto<T> {
    fn into_response(self) -> Response {
        let kind = [(header::CONTENT_TYPE, "application/protobuf")];
        let mut response = (kind, self.0.encode_to_vec()).into_response();
        let name = TypeName(T::full_name());
        response.extensions_mut().insert(name);
        response
    }
}

/// A request body, as protobuf or JSON.
pub struct Body<T>(pub T);

impl<T: Message + Name + Default> FromRequest<App> for Body<T> {
    type Rejection = Response;

    async fn from_request(request: Request, app: &App) -> std::result::Result<Self, Response> {
        let json = is_json(request.headers().get(header::CONTENT_TYPE));
        let bytes = Bytes::from_request(request, app)
            .await
            .map_err(IntoResponse::into_response)?;
        // An empty body is a message without fields either way.
        let decoded = if json && !bytes.is_empty() {
            from_json(&bytes).map_err(refuse)
        } else {
            T::decode(bytes).map_err(|_| refuse("Reload the page, the server was updated"))
        };
        decoded.map(Self).map_err(IntoResponse::into_response)
    }
}

static TYPES: LazyLock<DescriptorPool> =
    LazyLock::new(|| DescriptorPool::decode(DESCRIPTORS).expect("made by the build script"));

fn descriptor(name: &str) -> MessageDescriptor {
    let found = TYPES.get_message_by_name(name);
    found.expect("all messages are in the same files")
}

fn from_json<T: Message + Name + Default>(json: &[u8]) -> std::result::Result<T, String> {
    let mut parser = serde_json::Deserializer::from_slice(json);
    let message = DynamicMessage::deserialize(descriptor(&T::full_name()), &mut parser)
        .and_then(|message| parser.end().map(|()| message))
        .map_err(|e| format!("Invalid JSON: {e}"))?;
    message.transcode_to().map_err(|e| e.to_string())
}

fn is_json(kind: Option<&HeaderValue>) -> bool {
    kind.is_some_and(|k| k.as_bytes().starts_with(b"application/json"))
}

pub fn wants_json(headers: &HeaderMap) -> bool {
    is_json(headers.get(header::ACCEPT))
}

pub async fn into_json(response: Response) -> Response {
    let Some(TypeName(name)) = response.extensions().get().cloned() else {
        return response;
    };
    let convert = async || -> Result<Response> {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let message = DynamicMessage::decode(descriptor(&name), bytes)?;
        let options = SerializeOptions::new().skip_default_fields(false);
        let mut json = serde_json::Serializer::new(Vec::new());
        message.serialize_with_options(&mut json, &options)?;
        let kind = [(header::CONTENT_TYPE, "application/json")];
        Ok((kind, json.into_inner()).into_response())
    };
    convert().await.unwrap_or_else(IntoResponse::into_response)
}
