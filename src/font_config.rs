//! Names written into generated fonts.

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
