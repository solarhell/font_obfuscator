//! Font obfuscation against scraping.
//!
//! An [`Obfuscator`] holds a base font and generates fonts in which the glyphs
//! of some characters are drawn for other code points, so the text in the HTML
//! differs from what readers see:
//!
//! * [`Obfuscator::obfuscate`]: a small font where each shadow character shows
//!   the glyph of the corresponding plain character;
//! * [`Obfuscator::obfuscate_plus`]: plain characters are mapped to random
//!   Private Use Area code points, returned as HTML entities;
//! * [`Obfuscator::obfuscate_full`]: the whole base font, with only the shadow
//!   characters' glyphs replaced.
//!
//! With [`Options::harden`] every generated glyph is randomized so it cannot be
//! matched against the public base font by outline.
//!
//! ```
//! use font_obfuscator::{FontConfig, Obfuscator, Options};
//!
//! let font = std::fs::read("base-font/KaiGenGothicCN-Regular.ttf")?;
//! let obfuscator = Obfuscator::new(font, FontConfig::default())?;
//!
//! // HTML says "假的", readers see "真好".
//! let files = obfuscator.obfuscate("真好", "假的", &Options::default(), &mut rand::rng())?;
//! assert!(files.woff2.is_some());
//!
//! // HTML uses the returned entities instead of the text.
//! let plus = obfuscator.obfuscate_plus("价格", &Options::default(), &mut rand::rng())?;
//! assert_eq!(plus.html_entities.len(), 2);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod assemble;
mod error;
mod font_config;
mod harden;
mod obfuscator;
mod outline;
mod text;

pub use error::ObfuscateError;
pub use font_config::FontConfig;
pub use obfuscator::{DEFAULT_MAX_CHARS, FontFiles, Obfuscator, Options, PUA_SIZE, PlusOutput};
