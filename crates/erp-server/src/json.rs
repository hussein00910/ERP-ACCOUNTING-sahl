//! JSON request-body extractor that reports failures in the API error format.

use axum::{
    Json,
    extract::{FromRequest, Request},
};
use serde::de::DeserializeOwned;

use crate::error::ApiError;

/// Drop-in replacement for [`axum::Json`] as a request extractor. Malformed
/// JSON, a wrong content type or missing/mistyped fields are rejected with
/// `422` and code `invalid_body` in the usual `{code, message_ar}` format,
/// instead of axum's plain-text rejection.
pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => {
                tracing::debug!(error = %rejection, "rejected request body");
                Err(ApiError::Unprocessable("invalid_body"))
            }
        }
    }
}
