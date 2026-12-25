use std::env;
use std::fmt;
use std::net::SocketAddr;

/// Runtime configuration for the HTTP health server, Telegram bot, directory sync, and policies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub db_path: String,
    pub directory_csv_path: Option<String>,
    pub sync_interval_secs: u64,
    pub telegram_bot_token: Option<String>,
    pub telegram_api_url: Option<String>,
    pub rate_limit_per_minute: u32,
    pub rate_limit_per_day: u32,
    pub audit_retention_days: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    message: String,
}

impl ConfigError {
    /// Create a configuration validation error with the given message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ConfigError {}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 7878,
            db_path: "data/directory.db".to_string(),
            directory_csv_path: None,
            sync_interval_secs: 300,
            telegram_bot_token: None,
            telegram_api_url: None,
            rate_limit_per_minute: 5,
            rate_limit_per_day: 30,
            audit_retention_days: 90,
        }
    }
}

impl Config {
    /// Load configuration from environment variables (`HOST`, `PORT`, `DB_PATH`,
    /// `DIRECTORY_CSV_PATH`, `SYNC_INTERVAL_SECS`, `TELEGRAM_BOT_TOKEN`,
    /// `TELOXIDE_TOKEN`, `TELOXIDE_API_URL`, `RATE_LIMIT_PER_MINUTE`,
    /// `RATE_LIMIT_PER_DAY`, `AUDIT_RETENTION_DAYS`), falling back to defaults when unset.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let defaults = Self::default();
        let host = lookup("HOST")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(defaults.host);

        let port = match lookup("PORT") {
            Some(raw) if !raw.trim().is_empty() => {
                raw.trim().parse::<u16>().map_err(|_| ConfigError {
                    message: format!("invalid PORT value: '{raw}'"),
                })?
            }
            _ => defaults.port,
        };

        let db_path = lookup("DB_PATH")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(defaults.db_path);

        let directory_csv_path = non_empty_trimmed(lookup("DIRECTORY_CSV_PATH"));

        let sync_interval_secs = match lookup("SYNC_INTERVAL_SECS") {
            Some(raw) if !raw.trim().is_empty() => {
                raw.trim().parse::<u64>().map_err(|_| ConfigError {
                    message: format!("invalid SYNC_INTERVAL_SECS value: '{raw}'"),
                })?
            }
            _ => defaults.sync_interval_secs,
        };

        let telegram_bot_token = non_empty_trimmed(lookup("TELEGRAM_BOT_TOKEN"))
            .or_else(|| non_empty_trimmed(lookup("TELOXIDE_TOKEN")));

        let telegram_api_url = match non_empty_trimmed(lookup("TELOXIDE_API_URL")) {
            Some(raw) => {
                let parsed = url::Url::parse(&raw).map_err(|err| ConfigError {
                    message: format!("invalid TELOXIDE_API_URL value '{raw}': {err}"),
                })?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(ConfigError {
                        message: format!(
                            "invalid TELOXIDE_API_URL value '{raw}': expected http or https scheme"
                        ),
                    });
                }
                Some(raw)
            }
            None => None,
        };

        let rate_limit_per_minute = parse_positive_u32(
            lookup("RATE_LIMIT_PER_MINUTE"),
            "RATE_LIMIT_PER_MINUTE",
            defaults.rate_limit_per_minute,
        )?;
        let rate_limit_per_day = parse_positive_u32(
            lookup("RATE_LIMIT_PER_DAY"),
            "RATE_LIMIT_PER_DAY",
            defaults.rate_limit_per_day,
        )?;
        let audit_retention_days = parse_positive_u32(
            lookup("AUDIT_RETENTION_DAYS"),
            "AUDIT_RETENTION_DAYS",
            defaults.audit_retention_days,
        )?;

        Ok(Self {
            host,
            port,
            db_path,
            directory_csv_path,
            sync_interval_secs,
            telegram_bot_token,
            telegram_api_url,
            rate_limit_per_minute,
            rate_limit_per_day,
            audit_retention_days,
        })
    }

    /// Parse the configured host and port into a `SocketAddr`.
    pub fn socket_addr(&self) -> Result<SocketAddr, ConfigError> {
        format!("{}:{}", self.host, self.port)
            .parse::<SocketAddr>()
            .map_err(|err| ConfigError {
                message: format!("invalid bind address '{}:{}': {err}", self.host, self.port),
            })
    }
}

fn non_empty_trimmed(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_positive_u32(
    raw_opt: Option<String>,
    env_name: &str,
    default: u32,
) -> Result<u32, ConfigError> {
    match raw_opt {
        Some(raw) if !raw.trim().is_empty() => {
            let value = raw.trim().parse::<u32>().map_err(|_| ConfigError {
                message: format!("invalid {env_name} value: '{raw}'"),
            })?;
            if value == 0 {
                return Err(ConfigError {
                    message: format!("invalid {env_name} value: must be greater than 0"),
                });
            }
            Ok(value)
        }
        _ => Ok(default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_defaults_when_env_unset() {
        let cfg = Config::from_lookup(|_| None).expect("default config should succeed");
        assert_eq!(cfg.host, "0.0.0.0");
        assert_eq!(cfg.port, 7878);
        assert_eq!(cfg.telegram_bot_token, None);
        assert_eq!(cfg.telegram_api_url, None);
        assert_eq!(cfg.rate_limit_per_minute, 5);
        assert_eq!(cfg.rate_limit_per_day, 30);
        assert_eq!(cfg.audit_retention_days, 90);
    }

    #[test]
    fn reads_host_and_port_from_env() {
        let cfg = Config::from_lookup(|key| match key {
            "HOST" => Some("127.0.0.1".to_string()),
            "PORT" => Some("3000".to_string()),
            _ => None,
        })
        .expect("valid env config should succeed");

        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, 3000);
        assert_eq!(
            cfg.socket_addr().expect("valid socket addr"),
            "127.0.0.1:3000".parse::<SocketAddr>().unwrap()
        );
    }

    #[test]
    fn rejects_invalid_port() {
        let err = Config::from_lookup(|key| match key {
            "PORT" => Some("not-a-number".to_string()),
            _ => None,
        })
        .expect_err("invalid port must fail");

        assert!(err.to_string().contains("invalid PORT"));
    }

    #[test]
    fn reads_telegram_token_with_fallback_and_precedence() {
        let cfg = Config::from_lookup(|key| match key {
            "TELEGRAM_BOT_TOKEN" => Some(" primary-token ".to_string()),
            "TELOXIDE_TOKEN" => Some("fallback-token".to_string()),
            _ => None,
        })
        .expect("telegram token precedence should succeed");
        assert_eq!(cfg.telegram_bot_token.as_deref(), Some("primary-token"));

        let cfg_fallback = Config::from_lookup(|key| match key {
            "TELEGRAM_BOT_TOKEN" => Some("   ".to_string()),
            "TELOXIDE_TOKEN" => Some("fallback-token".to_string()),
            _ => None,
        })
        .expect("TELOXIDE_TOKEN fallback should succeed");
        assert_eq!(
            cfg_fallback.telegram_bot_token.as_deref(),
            Some("fallback-token")
        );
    }

    #[test]
    fn validates_teloxide_api_url() {
        let valid = Config::from_lookup(|key| match key {
            "TELOXIDE_API_URL" => Some(" http://127.0.0.1:8081 ".to_string()),
            _ => None,
        })
        .expect("valid api url should succeed");
        assert_eq!(
            valid.telegram_api_url.as_deref(),
            Some("http://127.0.0.1:8081")
        );

        let err = Config::from_lookup(|key| match key {
            "TELOXIDE_API_URL" => Some("not a valid url".to_string()),
            _ => None,
        })
        .expect_err("invalid api url must fail");
        assert!(err.to_string().contains("invalid TELOXIDE_API_URL"));

        let bad_scheme = Config::from_lookup(|key| match key {
            "TELOXIDE_API_URL" => Some("ftp://example.com".to_string()),
            _ => None,
        })
        .expect_err("non-http api url must fail");
        assert!(bad_scheme.to_string().contains("invalid TELOXIDE_API_URL"));
    }

    #[test]
    fn rejects_invalid_or_zero_limits_and_retention() {
        for key in [
            "RATE_LIMIT_PER_MINUTE",
            "RATE_LIMIT_PER_DAY",
            "AUDIT_RETENTION_DAYS",
        ] {
            let zero_err = Config::from_lookup(|k| (k == key).then(|| "0".to_string()))
                .expect_err("zero value must fail");
            assert!(zero_err.to_string().contains(key));

            let bad_err = Config::from_lookup(|k| (k == key).then(|| "abc".to_string()))
                .expect_err("non-numeric value must fail");
            assert!(bad_err.to_string().contains(key));
        }
    }
}
