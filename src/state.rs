use std::sync::Arc;

use crate::metrics::Metrics;
use crate::store::Ledger;

#[derive(Clone)]
pub struct AppState {
    pub ledger: Arc<Ledger>,
    pub secret: Arc<Vec<u8>>,
    pub metrics: Arc<Metrics>,
    pub max_body_bytes: usize,
}
