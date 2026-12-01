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

impl AppConfig {
    pub fn from_env() -> Self {
        Self {
            port: parse_env("PORT").unwrap_or(1323),
            listen_addr: env::var("LISTEN_ADDR").unwrap_or_else(|_| "127.0.0.1".into()),
            font: FontConfig::default(),
            base_font_path: env::var("BASE_FONT_PATH")
                .unwrap_or_else(|_| "base-font/KaiGenGothicCN-Regular.ttf".into()),
            max_chars: parse_env("MAX_CHARS")
                .filter(|&n| n > 0)
                .unwrap_or(DEFAULT_MAX_CHARS),
            max_concurrency: parse_env("MAX_CONCURRENCY")
                .filter(|&n| n > 0)
                .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from))
                .min(MAX_CONCURRENCY_LIMIT),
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
