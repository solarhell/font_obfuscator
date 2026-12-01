//! Server configuration from environment variables.

use std::env;

use font_obfuscator::{DEFAULT_MAX_CHARS, FontConfig};

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub port: u16,
    pub listen_addr: String,
    pub font: FontConfig,
    pub base_font_path: String,
    /// Maximum number of distinct characters per request.
    pub max_chars: usize,
    /// Maximum number of fonts generated at the same time.
    pub max_concurrency: usize,
}

/// Upper bound for `MAX_CONCURRENCY`.
pub const MAX_CONCURRENCY_LIMIT: usize = 1024;

impl Default for AppConfig {
    /// Built-in defaults, independent of the environment.
    fn default() -> Self {
        Self {
            port: 1323,
            listen_addr: "127.0.0.1".into(),
            font: FontConfig::default(),
            base_font_path: "base-font/KaiGenGothicCN-Regular.ttf".into(),
            max_chars: DEFAULT_MAX_CHARS,
            max_concurrency: std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(MAX_CONCURRENCY_LIMIT),
        }
    }
}

impl AppConfig {
    /// Defaults overridden by environment variables.
    pub fn from_env() -> Self {
        let d = Self::default();
        let text = |key: &str, default: String| env::var(key).unwrap_or(default);
        Self {
            port: parse_env("PORT").unwrap_or(d.port),
            listen_addr: text("LISTEN_ADDR", d.listen_addr),
            font: FontConfig {
                family_name: text("FONT_FAMILY_NAME", d.font.family_name),
                copyright: text("FONT_COPYRIGHT", d.font.copyright),
                vendor_url: text("FONT_VENDOR_URL", d.font.vendor_url),
                ..d.font
            },
            base_font_path: text("BASE_FONT_PATH", d.base_font_path),
            max_chars: parse_env("MAX_CHARS")
                .filter(|&n| n > 0)
                .unwrap_or(d.max_chars),
            max_concurrency: parse_env("MAX_CONCURRENCY")
                .filter(|&n| n > 0)
                .map_or(d.max_concurrency, |n: usize| n.min(MAX_CONCURRENCY_LIMIT)),
        }
    }
}

fn parse_env<T: std::str::FromStr>(key: &str) -> Option<T> {
    env::var(key).ok().and_then(|v| v.parse().ok())
}
