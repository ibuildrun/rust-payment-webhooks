use std::sync::atomic::Ordering;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde_json::{json, Value};

use crate::error::ApiError;
use crate::state::AppState;
use crate::store::{CreatePaymentRequest, LedgerError};

pub async fn create_payment(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let body = body.map_err(|_| ApiError::payload_too_large())?;
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if key.is_empty() || key.len() > 200 {
        return Err(ApiError::bad_request(
            "Idempotency-Key header is required (1..200 characters)",
        ));
    }
    let request: CreatePaymentRequest =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("invalid JSON body"))?;

    match state.ledger.create_payment(key, request) {
        Ok((payment, replayed)) => {
            if replayed {
                state
                    .metrics
                    .payments_idempotent_hits
                    .fetch_add(1, Ordering::Relaxed);
            } else {
                state
                    .metrics
                    .payments_created
                    .fetch_add(1, Ordering::Relaxed);
            }
            let status = if replayed {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            };
            Ok((
                status,
                Json(json!({"payment": payment, "idempotent_replay": replayed})),
            ))
        }
        Err(LedgerError::Invalid(msg)) => Err(ApiError::bad_request(msg)),
        Err(LedgerError::Conflict(code)) => Err(ApiError::conflict(
            code,
            "payment request conflicts with existing payment",
        )),
        Err(LedgerError::NotFound) => Err(ApiError::internal("payment not found")),
    }
}

pub async fn get_payment(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let payment = state
        .ledger
        .get_payment(&id)
        .ok_or_else(|| ApiError::not_found("payment not found"))?;
    Ok(Json(json!({"payment": payment})))
}
