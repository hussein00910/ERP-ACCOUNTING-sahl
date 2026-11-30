use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

/// API error. Clients receive `{"code": "...", "message_ar": "..."}`:
/// a stable English `code` and an Arabic user-facing message.
#[derive(Debug)]
pub enum ApiError {
    Unauthorized,
    Forbidden,
    NotFound,
    /// State conflict; the payload is the stable English `code`.
    Conflict(&'static str),
    /// Business-rule violation; the payload is the stable English `code`.
    Unprocessable(&'static str),
    Internal,
}

impl ApiError {
    fn parts(&self) -> (StatusCode, &'static str, &'static str) {
        match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "غير مصرح. يرجى تسجيل الدخول",
            ),
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "forbidden",
                "ليست لديك صلاحية لتنفيذ هذا الإجراء",
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "العنصر المطلوب غير موجود",
            ),
            Self::Conflict(code) => (StatusCode::CONFLICT, code, "تعارض مع حالة البيانات الحالية"),
            Self::Unprocessable(code) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "تعذر معالجة الطلب لمخالفته القواعد المحاسبية",
            ),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "حدث خطأ داخلي في الخادم",
            ),
        }
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        tracing::error!(error = %err, "database error");
        Self::Internal
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message_ar) = self.parts();
        (
            status,
            Json(json!({ "code": code, "message_ar": message_ar })),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn render(err: ApiError) -> (StatusCode, serde_json::Value) {
        let response = err.into_response();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn variants_map_to_status_and_code() {
        let cases = [
            (
                ApiError::Unauthorized,
                StatusCode::UNAUTHORIZED,
                "unauthorized",
            ),
            (ApiError::Forbidden, StatusCode::FORBIDDEN, "forbidden"),
            (ApiError::NotFound, StatusCode::NOT_FOUND, "not_found"),
            (
                ApiError::Conflict("duplicate_code"),
                StatusCode::CONFLICT,
                "duplicate_code",
            ),
            (
                ApiError::Unprocessable("unbalanced_entry"),
                StatusCode::UNPROCESSABLE_ENTITY,
                "unbalanced_entry",
            ),
            (
                ApiError::Internal,
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
            ),
        ];
        for (err, expected_status, expected_code) in cases {
            let (status, body) = render(err).await;
            assert_eq!(status, expected_status);
            assert_eq!(body["code"], expected_code);
            assert!(!body["message_ar"].as_str().unwrap().is_empty());
        }
    }
}
