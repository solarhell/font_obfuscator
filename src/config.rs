use std::env;

use rand::{Rng, RngExt};

/// Names written into the `name` table of generated fonts.
#[derive(Clone, Debug)]
pub struct FontConfig {
    pub family_name: String,
    pub style_name: String,
    pub copyright: String,
    pub version: String,
    pub vendor_url: String,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            family_name: "MyAwesomeFont".into(),
            style_name: "Regular".into(),
            copyright: "Created by solarhell".into(),
            version: "Version 1.0".into(),
            vendor_url: "https://solarhell.com/".into(),
        }
    }
}

impl FontConfig {
    /// Random, meaningless names so a generated font cannot be recognised
    /// by its metadata.
    pub fn anonymous<R: Rng + ?Sized>(rng: &mut R) -> Self {
        let mut family = String::with_capacity(10);
        family.push(char::from(rng.random_range(b'A'..=b'Z')));
        for _ in 0..9 {
            family.push(char::from(rng.random_range(b'a'..=b'z')));
        }
        Self {
            family_name: family,
            style_name: "Regular".into(),
            copyright: String::new(),
            version: "Version 1.000".into(),
            vendor_url: String::new(),
        }
    }
}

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

/// Default for `MAX_CHARS`.
pub const DEFAULT_MAX_CHARS: usize = 3000;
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

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    #[test]
    fn anonymous_names_are_random_and_neutral() {
        let a = FontConfig::anonymous(&mut StdRng::seed_from_u64(1));
        let b = FontConfig::anonymous(&mut StdRng::seed_from_u64(2));
        assert_ne!(a.family_name, b.family_name);
        assert_eq!(a.family_name.len(), 10);
        assert!(a.family_name.chars().all(|c| c.is_ascii_alphabetic()));
        assert!(a.copyright.is_empty() && a.vendor_url.is_empty());
    }
}
