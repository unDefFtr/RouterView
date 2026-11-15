use axum::{
    extract::{
        rejection::{JsonRejection, PathRejection, QueryRejection},
        FromRequest, FromRequestParts, Path, Query, Request,
    },
    http::{header, request::Parts, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::de::DeserializeOwned;
use serde_json::json;

/// JSON extractor that preserves Axum's status while using the application error envelope.
pub struct ApiJson<T>(pub T);

pub struct ApiQuery<T>(pub T);

pub struct ApiPath<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = AppError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        Json::<T>::from_request(request, state)
            .await
            .map(|Json(value)| Self(value))
            .map_err(|rejection: JsonRejection| AppError::InvalidRequest {
                status: rejection.status(),
                code: "invalid_json",
                message: rejection.body_text(),
            })
    }
}

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|rejection: QueryRejection| AppError::InvalidRequest {
                status: rejection.status(),
                code: "invalid_query",
                message: rejection.body_text(),
            })
    }
}

impl<S, T> FromRequestParts<S> for ApiPath<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Send,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Path::<T>::from_request_parts(parts, state)
            .await
            .map(|Path(value)| Self(value))
            .map_err(|rejection: PathRejection| AppError::InvalidRequest {
                status: rejection.status(),
                code: "invalid_path",
                message: rejection.body_text(),
            })
    }
}

/// Unified application error type.
///
/// All errors that can surface in HTTP handlers or the poll engine
/// are represented here.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("Router API error: {0}")]
    RouterApi(String),

    #[error("HTTP request failed: {0}")]
    HttpError(#[from] reqwest::Error),

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("Configuration error: {0}")]
    Config(#[from] crate::config::ConfigError),

    #[error("Router unreachable")]
    RouterUnreachable,

    #[error("Invalid data: {0}")]
    InvalidData(String),

    #[error("Invalid request: {message}")]
    InvalidRequest {
        status: StatusCode,
        code: &'static str,
        message: String,
    },

    #[error("Authentication required")]
    Unauthorized,

    #[error("Forbidden: {0}")]
    Forbidden(String),

    #[error("Conflict: {0}")]
    Conflict(String),

    #[error("Gone: {0}")]
    Gone(String),

    #[error("Too many requests")]
    RateLimited { retry_after_secs: u64 },

    #[error("Route not found")]
    NotFound,

    #[error("Method not allowed")]
    MethodNotAllowed,

    #[error("Secret storage error: {0}")]
    Secret(String),

    #[error("Database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("Internal error: {0}")]
    Internal(String),
}

impl From<crate::db::WorkspaceError> for AppError {
    fn from(error: crate::db::WorkspaceError) -> Self {
        use crate::db::WorkspaceError as Workspace;
        match error {
            Workspace::Required => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "workspace_required",
                message: "a workspace is required but none exists".into(),
            },
            Workspace::Ambiguous => AppError::InvalidRequest {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                code: "invalid_data",
                message: "workspace_id is required when no default workspace applies".into(),
            },
            Workspace::NotFound(workspace_id) => AppError::InvalidRequest {
                status: StatusCode::NOT_FOUND,
                code: "not_found",
                message: format!("workspace does not exist: {workspace_id}"),
            },
            Workspace::RegistrationWorkspaceNotFound(workspace_id) => AppError::InvalidRequest {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                code: "invalid_data",
                message: format!("workspace_id does not exist: {workspace_id}"),
            },
            Workspace::NameConflict => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "workspace_name_conflict",
                message: "a workspace with that name already exists".into(),
            },
            Workspace::RevisionConflict => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "revision_conflict",
                message: "the workspace revision does not match".into(),
            },
            Workspace::NotEmpty { devices, assets } => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "workspace_not_empty",
                message: format!(
                    "the workspace still has {devices} member devices and {assets} unmanaged assets"
                ),
            },
            Workspace::DeviceHasLinks => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "device_has_links",
                message: "the device's asset has topology links".into(),
            },
            Workspace::LimitReached { limit } => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "workspace_limit_reached",
                message: format!("the workspace limit of {limit} has been reached"),
            },
            Workspace::Invalid(message) => AppError::InvalidData(message),
            Workspace::DeviceNotFound(device_id) => AppError::InvalidRequest {
                status: StatusCode::NOT_FOUND,
                code: "not_found",
                message: format!("managed device does not exist: {device_id}"),
            },
            Workspace::DeviceNotManaged(device_id) => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "not_managed",
                message: format!("device is not managed: {device_id}"),
            },
            Workspace::Verification(message) => {
                tracing::error!(error = %message, "workspace invariant failed");
                AppError::Internal("a workspace invariant could not be satisfied".into())
            }
            Workspace::Cancelled => topology_query_cancelled(),
            Workspace::TimedOut => topology_query_timeout(),
            Workspace::Database(error) => AppError::Database(error),
        }
    }
}

impl From<crate::db::TopologyError> for AppError {
    fn from(error: crate::db::TopologyError) -> Self {
        use crate::db::TopologyError as Topology;
        match error {
            Topology::WorkspaceNotFound(workspace_id) => AppError::InvalidRequest {
                status: StatusCode::NOT_FOUND,
                code: "not_found",
                message: format!("workspace does not exist: {workspace_id}"),
            },
            Topology::AssetNotFound(asset_id) => AppError::InvalidRequest {
                status: StatusCode::NOT_FOUND,
                code: "not_found",
                message: format!("asset does not exist: {asset_id}"),
            },
            Topology::PortNotFound(port_id) => AppError::InvalidRequest {
                status: StatusCode::NOT_FOUND,
                code: "not_found",
                message: format!("port does not exist: {port_id}"),
            },
            Topology::LinkNotFound(link_id) => AppError::InvalidRequest {
                status: StatusCode::NOT_FOUND,
                code: "not_found",
                message: format!("link does not exist: {link_id}"),
            },
            Topology::LayoutNotFound => AppError::InvalidRequest {
                status: StatusCode::NOT_FOUND,
                code: "not_found",
                message: "workspace topology layout does not exist".into(),
            },
            Topology::RevisionConflict => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "revision_conflict",
                message: "the stored revision does not match".into(),
            },
            Topology::AssetLimitReached { limit } => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "asset_limit_reached",
                message: format!("the manual asset limit of {limit} has been reached"),
            },
            Topology::PortLimitReached { limit } => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "port_limit_reached",
                message: format!("the manual port limit of {limit} has been reached"),
            },
            Topology::LinkLimitReached { limit } => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "link_limit_reached",
                message: format!("the manual link limit of {limit} has been reached"),
            },
            Topology::LayoutCapacityExceeded { assets, limit } => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "layout_capacity_exceeded",
                message: format!(
                    "layout writes require at most {limit} assets; the workspace has {assets}"
                ),
            },
            Topology::ManagedAssetImmutable => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "managed_asset_immutable",
                message: "managed assets are removed with their device".into(),
            },
            Topology::ObservedPortImmutable => AppError::InvalidRequest {
                status: StatusCode::CONFLICT,
                code: "observed_port_immutable",
                message: "observed ports are maintained by polling".into(),
            },
            // Observed and inferred links are reserved for discovery ingestion;
            // no public API can create them. A direct-write row is not editable
            // here, and the contract defines no dedicated public code for it.
            Topology::LinkNotManual => AppError::Conflict(
                "observed and inferred links are not editable through the API".into(),
            ),
            Topology::Invalid(message) => AppError::InvalidData(message),
            Topology::Verification(message) => {
                tracing::error!(error = %message, "topology invariant failed");
                AppError::Internal("a topology invariant could not be satisfied".into())
            }
            Topology::Cancelled => topology_query_cancelled(),
            Topology::TimedOut => topology_query_timeout(),
            Topology::Database(error) => AppError::Database(error),
        }
    }
}

pub(crate) fn topology_query_cancelled() -> AppError {
    AppError::InvalidRequest {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "topology_query_cancelled",
        message: "Topology query was cancelled because the server is shutting down".into(),
    }
}

pub(crate) fn topology_query_timeout() -> AppError {
    AppError::InvalidRequest {
        status: StatusCode::GATEWAY_TIMEOUT,
        code: "topology_query_timeout",
        message: "Topology query exceeded the 10 second processing limit".into(),
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code, message) = match &self {
            AppError::RouterApi(_) => (
                StatusCode::BAD_GATEWAY,
                "router_api_error",
                "The router request failed".to_string(),
            ),
            AppError::HttpError(_) => (
                StatusCode::BAD_GATEWAY,
                "router_unreachable",
                "The router request failed".to_string(),
            ),
            AppError::Serialization(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "serialization_error",
                "An internal serialization error occurred".to_string(),
            ),
            AppError::Config(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "configuration_error",
                e.to_string(),
            ),
            AppError::RouterUnreachable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "router_unreachable",
                "Router is unreachable".into(),
            ),
            AppError::Database(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "database_error",
                "A database operation failed".to_string(),
            ),
            AppError::InvalidData(msg) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_data",
                msg.clone(),
            ),
            AppError::InvalidRequest {
                status,
                code,
                message,
            } => (*status, *code, message.clone()),
            AppError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Authentication required".to_string(),
            ),
            AppError::Forbidden(msg) => (StatusCode::FORBIDDEN, "forbidden", msg.clone()),
            AppError::Conflict(msg) => (StatusCode::CONFLICT, "conflict", msg.clone()),
            AppError::Gone(msg) => (StatusCode::GONE, "gone", msg.clone()),
            AppError::RateLimited { .. } => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many authentication attempts".to_string(),
            ),
            AppError::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "Route not found".to_string(),
            ),
            AppError::MethodNotAllowed => (
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "Method not allowed".to_string(),
            ),
            AppError::Secret(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "secret_error",
                "Credential storage is unavailable".to_string(),
            ),
            AppError::Internal(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "An internal error occurred".to_string(),
            ),
        };

        if status.is_server_error() {
            tracing::error!(error = %self, "request failed");
        }

        let request_id = uuid::Uuid::new_v4().to_string();

        let body = Json(json!({
            "error": {
                "code": code,
                "message": message,
                "fields": {},
                "request_id": request_id,
            }
        }));

        let mut response = (status, body).into_response();
        if let AppError::RateLimited { retry_after_secs } = self {
            if let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
        }
        response
    }
}

pub async fn not_found() -> AppError {
    AppError::NotFound
}

pub async fn method_not_allowed() -> AppError {
    AppError::MethodNotAllowed
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct ExampleBody {
        _name: String,
    }

    #[tokio::test]
    async fn api_json_maps_rejections_to_app_error() {
        let request = Request::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{"))
            .unwrap();
        let error = ApiJson::<ExampleBody>::from_request(request, &())
            .await
            .err()
            .unwrap();
        assert!(matches!(
            error,
            AppError::InvalidRequest {
                status: StatusCode::BAD_REQUEST,
                code: "invalid_json",
                ..
            }
        ));
    }

    #[test]
    fn rate_limit_response_has_retry_after() {
        let response = AppError::RateLimited {
            retry_after_secs: 7,
        }
        .into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[header::RETRY_AFTER], "7");
    }

    #[test]
    fn fallback_errors_have_expected_statuses() {
        assert_eq!(
            AppError::NotFound.into_response().status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            AppError::MethodNotAllowed.into_response().status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }

    #[tokio::test]
    async fn workspace_errors_map_to_the_documented_statuses_and_codes() {
        use crate::db::WorkspaceError as Workspace;

        let cases = [
            (
                Workspace::Required,
                StatusCode::CONFLICT,
                "workspace_required",
            ),
            (
                Workspace::Ambiguous,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_data",
            ),
            (
                Workspace::NotFound("workspace".into()),
                StatusCode::NOT_FOUND,
                "not_found",
            ),
            (
                Workspace::RegistrationWorkspaceNotFound("workspace".into()),
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_data",
            ),
            (
                Workspace::NameConflict,
                StatusCode::CONFLICT,
                "workspace_name_conflict",
            ),
            (
                Workspace::RevisionConflict,
                StatusCode::CONFLICT,
                "revision_conflict",
            ),
            (
                Workspace::NotEmpty {
                    devices: 3,
                    assets: 2,
                },
                StatusCode::CONFLICT,
                "workspace_not_empty",
            ),
            (
                Workspace::DeviceHasLinks,
                StatusCode::CONFLICT,
                "device_has_links",
            ),
            (
                Workspace::LimitReached { limit: 64 },
                StatusCode::CONFLICT,
                "workspace_limit_reached",
            ),
            (
                Workspace::Invalid("bad metadata".into()),
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_data",
            ),
            (
                Workspace::DeviceNotFound("device".into()),
                StatusCode::NOT_FOUND,
                "not_found",
            ),
            (
                Workspace::DeviceNotManaged("device".into()),
                StatusCode::CONFLICT,
                "not_managed",
            ),
        ];
        for (error, expected_status, expected_code) in cases {
            let response = AppError::from(error).into_response();
            assert_eq!(response.status(), expected_status);
            let body = axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["error"]["code"], expected_code);
        }
    }

    #[tokio::test]
    async fn workspace_verification_failures_are_sanitized() {
        let response = AppError::from(crate::db::WorkspaceError::Verification(
            "router 7 is not managed with exactly one membership in workspace 3".into(),
        ))
        .into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("internal_error"));
        assert!(!text.contains("router 7"));
        assert!(!text.contains("membership"));
    }
}
