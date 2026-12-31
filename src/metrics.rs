use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Default)]
pub struct Metrics {
    pub webhooks_total: AtomicU64,
    pub webhooks_duplicate: AtomicU64,
    pub webhooks_invalid_signature: AtomicU64,
    pub webhooks_conflict: AtomicU64,
    pub payments_created: AtomicU64,
    pub payments_idempotent_hits: AtomicU64,
}

impl Metrics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn write_prometheus(&self) -> String {
        let mut out = String::new();
        let rows = [
            (
                "payment_webhooks_total",
                self.webhooks_total.load(Ordering::Relaxed),
            ),
            (
                "payment_webhook_duplicates_total",
                self.webhooks_duplicate.load(Ordering::Relaxed),
            ),
            (
                "payment_webhook_invalid_signature_total",
                self.webhooks_invalid_signature.load(Ordering::Relaxed),
            ),
            (
                "payment_webhook_conflicts_total",
                self.webhooks_conflict.load(Ordering::Relaxed),
            ),
            (
                "payments_created_total",
                self.payments_created.load(Ordering::Relaxed),
            ),
            (
                "payments_idempotent_hits_total",
                self.payments_idempotent_hits.load(Ordering::Relaxed),
            ),
        ];
        for (name, value) in rows {
            out.push_str(&format!("# TYPE {name} counter\n{name} {value}\n"));
        }
        out
    }
}
