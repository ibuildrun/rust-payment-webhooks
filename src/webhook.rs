use std::sync::atomic::Ordering;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::error::ApiError;
use crate::state::AppState;
use crate::store::{LedgerError, WebhookEvent, WebhookOutcome};

type HmacSha256 = Hmac<Sha256>;

/// Verifies `X-Signature` as `sha256=<hex>` or raw hex over the raw body.
pub fn verify_signature(secret: &[u8], body: &[u8], signature: &str) -> bool {
    let raw = signature.trim();
    if raw.is_empty() || secret.is_empty() {
        return false;
    }
    let hex_part = raw.strip_prefix("sha256=").unwrap_or(raw);
    let Ok(provided) = hex::decode(hex_part) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&provided).is_ok()
}

pub async fn handle_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    state.metrics.webhooks_total.fetch_add(1, Ordering::Relaxed);
    let body = body.map_err(|_| ApiError::payload_too_large())?;

    let signature = headers
        .get("x-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_signature(&state.secret, &body, signature) {
        state
            .metrics
            .webhooks_invalid_signature
            .fetch_add(1, Ordering::Relaxed);
        return Err(ApiError::unauthorized("invalid webhook signature"));
    }

    let event: WebhookEvent =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("invalid JSON body"))?;

    match state.ledger.apply_webhook(event) {
        Ok((outcome, payment)) => {
            if outcome == WebhookOutcome::Duplicate {
                state
                    .metrics
                    .webhooks_duplicate
                    .fetch_add(1, Ordering::Relaxed);
            }
            Ok((
                StatusCode::OK,
                Json(json!({
                    "status": outcome.as_str(),
                    "payment_id": payment.id,
                    "payment_status": payment.status,
                })),
            ))
        }
        Err(LedgerError::NotFound) => Err(ApiError::not_found("payment not found")),
        Err(LedgerError::Conflict(code)) => {
            state
                .metrics
                .webhooks_conflict
                .fetch_add(1, Ordering::Relaxed);
            Err(ApiError::conflict(
                code,
                "webhook conflicts with payment state",
            ))
        }
        Err(LedgerError::Invalid(msg)) => Err(ApiError::bad_request(msg)),
    }
}
