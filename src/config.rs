use std::env;

#[derive(Debug, Clone)]
pub struct Config {
    pub bind_addr: String,
    pub webhook_secret: String,
    pub max_body_bytes: usize,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|key| env::var(key))
    }

    fn from_lookup<F>(lookup: F) -> Result<Self, String>
    where
        F: Fn(&str) -> Result<String, env::VarError>,
    {
        let webhook_secret = lookup("WEBHOOK_SECRET").unwrap_or_default();
        if webhook_secret.trim().is_empty() {
            return Err("WEBHOOK_SECRET is required".to_string());
        }
        let bind_addr = lookup("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
        let max_body_bytes = match lookup("MAX_BODY_BYTES") {
            Ok(raw) => {
                let value = raw
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| "MAX_BODY_BYTES must be a positive integer".to_string())?;
                if value == 0 {
                    return Err("MAX_BODY_BYTES must be a positive integer".to_string());
                }
                value
            }
            Err(env::VarError::NotPresent) => 1 << 20,
            Err(env::VarError::NotUnicode(_)) => {
                return Err("MAX_BODY_BYTES must be valid UTF-8".to_string());
            }
        };
        Ok(Self {
            bind_addr,
            webhook_secret,
            max_body_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn config_from(pairs: &[(&str, &str)]) -> Result<Config, String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        Config::from_lookup(|key| map.get(key).cloned().ok_or(env::VarError::NotPresent))
    }

    #[test]
    fn requires_webhook_secret() {
        let err = config_from(&[]).unwrap_err();
        assert!(err.contains("WEBHOOK_SECRET"));
        let err = config_from(&[("WEBHOOK_SECRET", "   ")]).unwrap_err();
        assert!(err.contains("WEBHOOK_SECRET"));
    }

    #[test]
    fn rejects_invalid_max_body_bytes() {
        for bad in ["abc", "0", "-5", "1.5"] {
            let err = config_from(&[("WEBHOOK_SECRET", "s"), ("MAX_BODY_BYTES", bad)]).unwrap_err();
            assert!(err.contains("MAX_BODY_BYTES"), "{bad}: {err}");
        }
    }

    #[test]
    fn applies_defaults_and_parses_overrides() {
        let cfg = config_from(&[("WEBHOOK_SECRET", "s")]).unwrap();
        assert_eq!(cfg.bind_addr, "127.0.0.1:8080");
        assert_eq!(cfg.max_body_bytes, 1 << 20);

        let cfg = config_from(&[
            ("WEBHOOK_SECRET", "s"),
            ("BIND_ADDR", "0.0.0.0:9090"),
            ("MAX_BODY_BYTES", "4096"),
        ])
        .unwrap();
        assert_eq!(cfg.bind_addr, "0.0.0.0:9090");
        assert_eq!(cfg.max_body_bytes, 4096);
    }
}
