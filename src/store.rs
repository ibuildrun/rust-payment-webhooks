use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PaymentStatus {
    Pending,
    Paid,
    Failed,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Payment {
    pub id: String,
    pub amount_minor: i64,
    pub currency: String,
    pub status: PaymentStatus,
    pub event_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreatePaymentRequest {
    pub amount_minor: i64,
    pub currency: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WebhookEvent {
    pub id: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub payment_id: String,
    pub amount_minor: i64,
    pub currency: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookOutcome {
    Settled,
    AlreadyPaid,
    AlreadyFailed,
    Duplicate,
}

impl WebhookOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            WebhookOutcome::Settled => "settled",
            WebhookOutcome::AlreadyPaid => "already_paid",
            WebhookOutcome::AlreadyFailed => "already_failed",
            WebhookOutcome::Duplicate => "duplicate",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerError {
    NotFound,
    Conflict(&'static str),
    Invalid(String),
}

struct Inner {
    payments: HashMap<String, Payment>,
    idempotency: HashMap<String, String>,
    events: HashMap<String, EventRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EventRecord {
    payment_id: String,
    event_type: String,
    amount_minor: i64,
    currency: String,
}

pub struct Ledger {
    inner: Mutex<Inner>,
    next_id: AtomicU64,
}

impl Default for Ledger {
    fn default() -> Self {
        Self::new()
    }
}

fn valid_currency(raw: &str) -> Option<String> {
    let currency = raw.trim().to_ascii_uppercase();
    if currency.len() == 3 && currency.chars().all(|c| c.is_ascii_uppercase()) {
        Some(currency)
    } else {
        None
    }
}

impl Ledger {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                payments: HashMap::new(),
                idempotency: HashMap::new(),
                events: HashMap::new(),
            }),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn create_payment(
        &self,
        idempotency_key: &str,
        req: CreatePaymentRequest,
    ) -> Result<(Payment, bool), LedgerError> {
        let key = idempotency_key.trim();
        if key.is_empty() || key.len() > 200 {
            return Err(LedgerError::Invalid(
                "Idempotency-Key must be 1..200 characters".to_string(),
            ));
        }
        if req.amount_minor <= 0 {
            return Err(LedgerError::Invalid("amount_minor must be > 0".to_string()));
        }
        let currency = valid_currency(&req.currency)
            .ok_or_else(|| LedgerError::Invalid("currency must be 3 letters".to_string()))?;

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(payment_id) = inner.idempotency.get(key) {
            let existing = inner
                .payments
                .get(payment_id)
                .cloned()
                .ok_or(LedgerError::NotFound)?;
            if existing.amount_minor == req.amount_minor && existing.currency == currency {
                return Ok((existing, true));
            }
            return Err(LedgerError::Conflict("idempotency_conflict"));
        }

        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payment = Payment {
            id: format!("pay_{n}"),
            amount_minor: req.amount_minor,
            currency,
            status: PaymentStatus::Pending,
            event_id: None,
        };
        inner.payments.insert(payment.id.clone(), payment.clone());
        inner
            .idempotency
            .insert(key.to_string(), payment.id.clone());
        Ok((payment, false))
    }

    pub fn get_payment(&self, id: &str) -> Option<Payment> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.payments.get(id).cloned()
    }

    pub fn apply_webhook(
        &self,
        event: WebhookEvent,
    ) -> Result<(WebhookOutcome, Payment), LedgerError> {
        let event_id = event.id.trim();
        if event_id.is_empty() || event_id.len() > 200 {
            return Err(LedgerError::Invalid(
                "event id must be 1..200 characters".to_string(),
            ));
        }
        if event.payment_id.trim().is_empty() {
            return Err(LedgerError::Invalid("payment_id is required".to_string()));
        }
        if event.amount_minor <= 0 {
            return Err(LedgerError::Invalid("amount_minor must be > 0".to_string()));
        }
        let currency = valid_currency(&event.currency)
            .ok_or_else(|| LedgerError::Invalid("currency must be 3 letters".to_string()))?;
        if event.event_type != "payment.succeeded" && event.event_type != "payment.failed" {
            return Err(LedgerError::Invalid(
                "type must be payment.succeeded or payment.failed".to_string(),
            ));
        }

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        if let Some(recorded) = inner.events.get(event_id) {
            if recorded.payment_id != event.payment_id
                || recorded.event_type != event.event_type
                || recorded.amount_minor != event.amount_minor
                || recorded.currency != currency
            {
                return Err(LedgerError::Conflict("event_id_conflict"));
            }
            let payment = inner
                .payments
                .get(&recorded.payment_id)
                .cloned()
                .ok_or(LedgerError::NotFound)?;
            return Ok((WebhookOutcome::Duplicate, payment));
        }

        let payment = inner
            .payments
            .get(&event.payment_id)
            .cloned()
            .ok_or(LedgerError::NotFound)?;
        if payment.amount_minor != event.amount_minor {
            return Err(LedgerError::Conflict("amount_mismatch"));
        }
        if payment.currency != currency {
            return Err(LedgerError::Conflict("currency_mismatch"));
        }

        let record = EventRecord {
            payment_id: payment.id.clone(),
            event_type: event.event_type.clone(),
            amount_minor: event.amount_minor,
            currency: currency.clone(),
        };
        let outcome = match (event.event_type.as_str(), &payment.status) {
            ("payment.succeeded", PaymentStatus::Pending) => {
                let updated = Payment {
                    status: PaymentStatus::Paid,
                    event_id: Some(event_id.to_string()),
                    ..payment.clone()
                };
                inner.payments.insert(updated.id.clone(), updated.clone());
                inner.events.insert(event_id.to_string(), record);
                inner
                    .payments
                    .get(&updated.id)
                    .cloned()
                    .map(|p| (WebhookOutcome::Settled, p))
            }
            ("payment.failed", PaymentStatus::Pending) => {
                let updated = Payment {
                    status: PaymentStatus::Failed,
                    event_id: Some(event_id.to_string()),
                    ..payment.clone()
                };
                inner.payments.insert(updated.id.clone(), updated.clone());
                inner.events.insert(event_id.to_string(), record);
                inner
                    .payments
                    .get(&updated.id)
                    .cloned()
                    .map(|p| (WebhookOutcome::Settled, p))
            }
            ("payment.succeeded", PaymentStatus::Paid) => {
                inner.events.insert(event_id.to_string(), record);
                Some((WebhookOutcome::AlreadyPaid, payment.clone()))
            }
            ("payment.failed", PaymentStatus::Failed) => {
                inner.events.insert(event_id.to_string(), record);
                Some((WebhookOutcome::AlreadyFailed, payment.clone()))
            }
            _ => None,
        };
        match outcome {
            Some(result) => Ok(result),
            None => Err(LedgerError::Conflict("invalid_transition")),
        }
    }
}
