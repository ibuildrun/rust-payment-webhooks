use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use rust_payment_webhooks::build_router;
use rust_payment_webhooks::metrics::Metrics;
use rust_payment_webhooks::state::AppState;
use rust_payment_webhooks::store::Ledger;
use serde_json::{json, Value};
use sha2::Sha256;
use tower::ServiceExt;

const SECRET: &str = "test-webhook-secret";

fn app(max_body_bytes: usize) -> Router {
    let state = AppState {
        ledger: Arc::new(Ledger::new()),
        secret: Arc::new(SECRET.as_bytes().to_vec()),
        metrics: Arc::new(Metrics::new()),
        max_body_bytes,
    };
    build_router(state)
}

fn sign(body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

async fn send(app: Router, req: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let response = app.oneshot(req).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, body)
}

fn create_req(key: Option<&str>, amount: i64, currency: &str) -> Request<Body> {
    let body = json!({"amount_minor": amount, "currency": currency}).to_string();
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/payments")
        .header("content-type", "application/json");
    if let Some(key) = key {
        builder = builder.header("idempotency-key", key);
    }
    builder.body(Body::from(body)).unwrap()
}

fn webhook_req(body: &str, signature: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/webhooks/payments")
        .header("content-type", "application/json");
    if let Some(sig) = signature {
        builder = builder.header("x-signature", sig);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

async fn create_payment(app: &Router, key: &str, amount: i64, currency: &str) -> Value {
    let (status, _, body) = send(app.clone(), create_req(Some(key), amount, currency)).await;
    assert_eq!(status, StatusCode::CREATED, "create payment: {body}");
    body["payment"].clone()
}

fn event_body(id: &str, kind: &str, payment_id: &str, amount: i64, currency: &str) -> String {
    json!({
        "id": id,
        "type": kind,
        "payment_id": payment_id,
        "amount_minor": amount,
        "currency": currency,
    })
    .to_string()
}

#[tokio::test]
async fn health_metrics_and_payment_idempotency() {
    let app = app(1024);

    let (status, _, body) = send(
        app.clone(),
        Request::builder()
            .uri("/healthz")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");

    let (status, _, created) =
        send(app.clone(), create_req(Some("pay-key-1"), 150000, "rub")).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["payment"]["id"], "pay_1");
    assert_eq!(created["payment"]["currency"], "RUB");
    assert_eq!(created["payment"]["status"], "pending");
    assert_eq!(created["idempotent_replay"], false);

    let (status, _, replay) = send(app.clone(), create_req(Some("pay-key-1"), 150000, "RUB")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay["payment"]["id"], "pay_1");
    assert_eq!(replay["idempotent_replay"], true);

    let (status, _, conflict) =
        send(app.clone(), create_req(Some("pay-key-1"), 150001, "RUB")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["error"]["code"], "idempotency_conflict");

    let (status, _, missing) = send(app.clone(), create_req(None, 100, "RUB")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(missing["error"]["code"], "invalid_request");

    let (status, _, _) = send(app.clone(), create_req(Some("pay-key-2"), 100, "USD")).await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn metrics_endpoint_reports_all_counters() {
    let app = app(1024);
    let payment = create_payment(&app, "k1", 500, "RUB").await;
    let payment_id = payment["id"].as_str().unwrap();
    let _ = send(app.clone(), create_req(Some("k1"), 500, "RUB")).await;

    let invalid = event_body("evt_invalid", "payment.succeeded", payment_id, 500, "RUB");
    let _ = send(app.clone(), webhook_req(&invalid, Some("sha256=deadbeef"))).await;

    let ok_event = event_body("evt_ok", "payment.succeeded", payment_id, 500, "RUB");
    let _ = send(app.clone(), webhook_req(&ok_event, Some(&sign(&ok_event)))).await;
    let _ = send(app.clone(), webhook_req(&ok_event, Some(&sign(&ok_event)))).await;

    let conflict = event_body("evt_conflict", "payment.succeeded", payment_id, 501, "RUB");
    let _ = send(app.clone(), webhook_req(&conflict, Some(&sign(&conflict)))).await;

    let response = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("text/plain"));
    let text = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(text.contains("payments_created_total 1"), "{text}");
    assert!(text.contains("payments_idempotent_hits_total 1"), "{text}");
    assert!(text.contains("payment_webhooks_total 4"), "{text}");
    assert!(
        text.contains("payment_webhook_invalid_signature_total 1"),
        "{text}"
    );
    assert!(
        text.contains("payment_webhook_duplicates_total 1"),
        "{text}"
    );
    assert!(text.contains("payment_webhook_conflicts_total 1"), "{text}");
}

#[tokio::test]
async fn signed_webhook_settles_once_and_is_idempotent() {
    let app = app(4096);
    let payment = create_payment(&app, "order-1", 250000, "RUB").await;
    let payment_id = payment["id"].as_str().unwrap();
    let body = event_body("evt_1", "payment.succeeded", payment_id, 250000, "RUB");

    let (status, _, body_json) = send(app.clone(), webhook_req(&body, Some(&sign(&body)))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json["status"], "settled");
    assert_eq!(body_json["payment_status"], "paid");

    let (status, _, duplicate) = send(app.clone(), webhook_req(&body, Some(&sign(&body)))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(duplicate["status"], "duplicate");

    let (status, _, fetched) = send(
        app,
        Request::builder()
            .uri(format!("/payments/{payment_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["payment"]["status"], "paid");
    assert_eq!(fetched["payment"]["event_id"], "evt_1");
}

#[tokio::test]
async fn invalid_signature_and_invalid_payload_are_rejected() {
    let app = app(4096);
    let payment = create_payment(&app, "order-2", 1000, "RUB").await;
    let payment_id = payment["id"].as_str().unwrap();
    let body = event_body("evt_2", "payment.succeeded", payment_id, 1000, "RUB");

    let (status, _, err) = send(app.clone(), webhook_req(&body, Some("sha256=deadbeef"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(err["error"]["code"], "invalid_signature");

    let (status, _, err) = send(app.clone(), webhook_req(&body, None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(err["error"]["code"], "invalid_signature");

    let bad = "{not json";
    let (status, _, err) = send(app.clone(), webhook_req(bad, Some(&sign(bad)))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "invalid_request");

    let bad_type = event_body("evt_bad", "payment.refunded", payment_id, 1000, "RUB");
    let (status, _, err) = send(app, webhook_req(&bad_type, Some(&sign(&bad_type)))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "invalid_request");
}

#[tokio::test]
async fn webhook_conflicts_do_not_change_payment() {
    let app = app(4096);
    let payment = create_payment(&app, "order-3", 5000, "RUB").await;
    let payment_id = payment["id"].as_str().unwrap();

    let wrong_amount = event_body("evt_3", "payment.succeeded", payment_id, 4999, "RUB");
    let (status, _, err) = send(
        app.clone(),
        webhook_req(&wrong_amount, Some(&sign(&wrong_amount))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "amount_mismatch");

    let wrong_currency = event_body("evt_4", "payment.succeeded", payment_id, 5000, "USD");
    let (status, _, err) = send(
        app.clone(),
        webhook_req(&wrong_currency, Some(&sign(&wrong_currency))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "currency_mismatch");

    let unknown = event_body("evt_5", "payment.succeeded", "pay_missing", 5000, "RUB");
    let (status, _, err) = send(app.clone(), webhook_req(&unknown, Some(&sign(&unknown)))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(err["error"]["code"], "not_found");

    let (status, _, fetched) = send(
        app,
        Request::builder()
            .uri(format!("/payments/{payment_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["payment"]["status"], "pending");
}

#[tokio::test]
async fn terminal_payment_states_reject_conflicting_events() {
    let app = app(4096);
    let payment = create_payment(&app, "order-4", 7000, "RUB").await;
    let payment_id = payment["id"].as_str().unwrap();

    let paid_event = event_body("evt_paid", "payment.succeeded", payment_id, 7000, "RUB");
    let (status, _, _) = send(
        app.clone(),
        webhook_req(&paid_event, Some(&sign(&paid_event))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let failed_event = event_body("evt_late_fail", "payment.failed", payment_id, 7000, "RUB");
    let (status, _, err) = send(
        app.clone(),
        webhook_req(&failed_event, Some(&sign(&failed_event))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "invalid_transition");

    let paid_again = event_body(
        "evt_paid_again",
        "payment.succeeded",
        payment_id,
        7000,
        "RUB",
    );
    let (status, _, body) = send(
        app.clone(),
        webhook_req(&paid_again, Some(&sign(&paid_again))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "already_paid");

    let second = create_payment(&app, "order-5", 8000, "RUB").await;
    let second_id = second["id"].as_str().unwrap();
    let fail_event = event_body("evt_fail", "payment.failed", second_id, 8000, "RUB");
    let (status, _, body) = send(
        app.clone(),
        webhook_req(&fail_event, Some(&sign(&fail_event))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "settled");
    assert_eq!(body["payment_status"], "failed");

    let success_late = event_body("evt_late_ok", "payment.succeeded", second_id, 8000, "RUB");
    let (status, _, err) = send(
        app.clone(),
        webhook_req(&success_late, Some(&sign(&success_late))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "invalid_transition");

    let failed_again = event_body("evt_fail_again", "payment.failed", second_id, 8000, "RUB");
    let (status, _, body) = send(app, webhook_req(&failed_again, Some(&sign(&failed_again)))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "already_failed");
}

#[tokio::test]
async fn oversized_signed_webhook_is_rejected_with_413() {
    let app = app(64);
    let body = event_body("evt_big", "payment.succeeded", "pay_1", 100, "RUB");
    assert!(body.len() > 64);
    let (status, _, err) = send(app, webhook_req(&body, Some(&sign(&body)))).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(err["error"]["code"], "payload_too_large");
}

#[tokio::test]
async fn configured_body_limit_is_enforced_during_read_with_json_413() {
    let small_app = app(1 << 20);
    let large_payment = format!(
        "{{\"amount_minor\":1,\"currency\":\"RUB\",\"pad\":\"{}\"}}",
        "a".repeat(1_200_000)
    );
    let req = Request::builder()
        .method(Method::POST)
        .uri("/payments")
        .header("content-type", "application/json")
        .header("idempotency-key", "big-payment")
        .body(Body::from(large_payment))
        .unwrap();
    let (status, headers, err) = send(small_app.clone(), req).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(headers
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("application/json"));
    assert_eq!(err["error"]["code"], "payload_too_large");

    let large_webhook = format!("{{\"pad\":\"{}\"}}", "b".repeat(1_200_000));
    let (status, headers, err) = send(
        small_app.clone(),
        webhook_req(&large_webhook, Some(&sign(&large_webhook))),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(headers
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("application/json"));
    assert_eq!(err["error"]["code"], "payload_too_large");

    // A configured limit above Axum's 2 MiB default must actually be honored.
    let big_app = app(3 << 20);
    let payment = create_payment(&big_app, "big-limit-order", 100, "RUB").await;
    let payment_id = payment["id"].as_str().unwrap();
    let mut padded_body = event_body("evt_padded", "payment.succeeded", payment_id, 100, "RUB");
    padded_body.push_str(&" ".repeat(2_200_000));
    assert!(padded_body.len() > 2 << 20);
    let (status, _, body) = send(
        big_app,
        webhook_req(&padded_body, Some(&sign(&padded_body))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "settled");
}

#[tokio::test]
async fn altered_replay_with_same_event_id_is_a_conflict() {
    let app = app(4096);
    let payment = create_payment(&app, "order-altered", 250000, "RUB").await;
    let payment_id = payment["id"].as_str().unwrap();
    let original = event_body("evt_orig", "payment.succeeded", payment_id, 250000, "RUB");
    let (status, _, body) = send(app.clone(), webhook_req(&original, Some(&sign(&original)))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "settled");

    for altered in [
        event_body("evt_orig", "payment.failed", payment_id, 999999, "USD"),
        event_body("evt_orig", "payment.succeeded", payment_id, 250001, "RUB"),
        event_body("evt_orig", "payment.succeeded", "pay_other", 250000, "RUB"),
    ] {
        let (status, _, err) =
            send(app.clone(), webhook_req(&altered, Some(&sign(&altered)))).await;
        assert_eq!(status, StatusCode::CONFLICT, "{altered}");
        assert_eq!(err["error"]["code"], "event_id_conflict");
    }

    let (status, _, fetched) = send(
        app,
        Request::builder()
            .uri(format!("/payments/{payment_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["payment"]["status"], "paid");
    assert_eq!(fetched["payment"]["amount_minor"], 250000);
    assert_eq!(fetched["payment"]["currency"], "RUB");
}

#[tokio::test]
async fn conflicting_event_id_is_not_consumed() {
    let app = app(4096);
    let payment = create_payment(&app, "order-reuse", 4200, "RUB").await;
    let payment_id = payment["id"].as_str().unwrap();

    let wrong_amount = event_body("evt_reuse", "payment.succeeded", payment_id, 4201, "RUB");
    let (status, _, err) = send(
        app.clone(),
        webhook_req(&wrong_amount, Some(&sign(&wrong_amount))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "amount_mismatch");

    let correct = event_body("evt_reuse", "payment.succeeded", payment_id, 4200, "RUB");
    let (status, _, body) = send(app.clone(), webhook_req(&correct, Some(&sign(&correct)))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "settled");
    assert_eq!(body["payment_status"], "paid");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_key_payments_create_once() {
    const N: usize = 16;
    let app = app(4096);
    let mut handles = Vec::new();
    for _ in 0..N {
        let app = app.clone();
        handles.push(tokio::spawn(async move {
            send(app, create_req(Some("same-key"), 1234, "RUB")).await
        }));
    }
    let mut created = 0;
    let mut replayed = 0;
    let mut ids = std::collections::HashSet::new();
    for handle in handles {
        let (status, _, body) = handle.await.unwrap();
        if status == StatusCode::CREATED {
            created += 1;
        } else if status == StatusCode::OK {
            replayed += 1;
        } else {
            panic!("unexpected status {status}: {body}");
        }
        ids.insert(body["payment"]["id"].as_str().unwrap().to_string());
    }
    assert_eq!(created, 1);
    assert_eq!(replayed, N - 1);
    assert_eq!(ids.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_event_settles_once() {
    const N: usize = 16;
    let app = app(4096);
    let payment = create_payment(&app, "order-concurrent", 9000, "RUB").await;
    let payment_id = payment["id"].as_str().unwrap().to_string();
    let body = event_body("evt_same", "payment.succeeded", &payment_id, 9000, "RUB");
    let signature = sign(&body);
    let mut handles = Vec::new();
    for _ in 0..N {
        let app = app.clone();
        let body = body.clone();
        let signature = signature.clone();
        handles.push(tokio::spawn(async move {
            send(app, webhook_req(&body, Some(&signature))).await
        }));
    }
    let mut settled = 0;
    let mut duplicates = 0;
    for handle in handles {
        let (status, _, body) = handle.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        match body["status"].as_str() {
            Some("settled") => settled += 1,
            Some("duplicate") => duplicates += 1,
            other => panic!("unexpected status {other:?}: {body}"),
        }
    }
    assert_eq!(settled, 1);
    assert_eq!(duplicates, N - 1);

    let (status, _, fetched) = send(
        app,
        Request::builder()
            .uri(format!("/payments/{payment_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["payment"]["status"], "paid");
}
