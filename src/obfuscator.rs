//! The [`Obfuscator`]: input validation, glyph selection and output encoding.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rand::Rng;
use rand::seq::SliceRandom;
use skrifa::MetadataProvider;
use skrifa::charmap::Charmap;
use skrifa::outline::OutlineGlyphCollection;
use skrifa::raw::tables::hmtx::Hmtx;
use skrifa::raw::types::GlyphId;
use skrifa::raw::{FontRef, TableProvider};

use crate::assemble::{self, GlyphSource, Identity, NewGlyph, OutlineGlyph, Replacement};
use crate::error::ObfuscateError;
use crate::font_config::FontConfig;
use crate::harden::harden_path;
use crate::outline::{glyph_bbox, glyph_path, to_simple_glyph};
use crate::text::{deduplicate_str, str_has_emoji, str_has_whitespace};

/// First code point of the Unicode Private Use Area used by `obfuscate_plus`.
const PUA_START: u32 = 0xE000;
/// Last code point of the BMP Private Use Area.
const PUA_END: u32 = 0xF8FF;
/// Number of code points in the BMP Private Use Area (U+E000–U+F8FF).
pub const PUA_SIZE: usize = (PUA_END - PUA_START + 1) as usize;

/// Tables every base font needs.
const REQUIRED_TABLES: [&[u8; 4]; 10] = [
    b"head", b"hhea", b"hmtx", b"maxp", b"cmap", b"OS/2", b"post", b"name", b"glyf", b"loca",
];

/// Checks that `font_data` can serve every mode.
fn validate_base_font(font_data: &[u8]) -> Result<(), ObfuscateError> {
    let src = Source::new(font_data)?;
    for tag in REQUIRED_TABLES {
        if src
            .font
            .table_data(skrifa::raw::types::Tag::new(tag))
            .is_none()
        {
            return Err(ObfuscateError::FontRead(format!(
                "缺少 {} 表",
                String::from_utf8_lossy(tag)
            )));
        }
    }
    if src.font.glyf().is_err() || src.font.loca(None).is_err() {
        return Err(ObfuscateError::UnsupportedOutline);
    }
    // Every mode parses these; a damaged table must fail here, not per request.
    let read = |e: skrifa::raw::ReadError| ObfuscateError::FontRead(e.to_string());
    let font = &src.font;
    font.head().map_err(read)?;
    font.hhea().map_err(read)?;
    font.hmtx().map_err(read)?;
    font.maxp().map_err(read)?;
    font.cmap().map_err(read)?;
    font.os2().map_err(read)?;
    font.post().map_err(read)?;
    font.name().map_err(read)?;
    let Some((_, gid)) = src
        .charmap
        .mappings()
        .find(|&(_, gid)| gid != GlyphId::NOTDEF && src.outlines.get(gid).is_some())
    else {
        return Err(ObfuscateError::FontRead("cmap 中没有可用字符".into()));
    };
    // Exercise the outline pipeline once (rejects e.g. cubic glyf outlines).
    src.glyph(gid, false, &mut rand::rng())?;
    Ok(())
}

/// Generates obfuscated fonts from one base font.
///
/// Cloning is cheap: the font data is shared.
#[derive(Clone)]
pub struct Obfuscator {
    font: Arc<[u8]>,
    names: FontConfig,
}

impl std::fmt::Debug for Obfuscator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Obfuscator")
            .field("font_bytes", &self.font.len())
            .field("names", &self.names)
            .finish()
    }
}

/// Default maximum number of distinct characters per request.
pub const DEFAULT_MAX_CHARS: usize = 3000;

/// Per-request options.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Skip WOFF2 encoding.
    pub only_ttf: bool,
    /// Randomize outlines and font identity against outline fingerprinting.
    pub harden: bool,
    /// Maximum number of distinct characters.
    pub max_chars: usize,
}

impl Default for Options {
    /// TTF and WOFF2, hardened, [`DEFAULT_MAX_CHARS`].
    fn default() -> Self {
        Self {
            only_ttf: false,
            harden: true,
            max_chars: DEFAULT_MAX_CHARS,
        }
    }
}

/// Generated font binaries.
#[derive(Debug)]
pub struct FontFiles {
    pub ttf: Vec<u8>,
    pub woff2: Option<Vec<u8>>,
}

impl FontFiles {
    fn encode(ttf: Vec<u8>, only_ttf: bool) -> Result<Self, ObfuscateError> {
        let woff2 = if only_ttf {
            None
        } else {
            // Without the optional glyf/loca transform the decoder only has to
            // decompress the tables. With it, ttf2woff2 output is rejected by
            // the WOFF2 decoder browsers use for some fonts (reconstructed
            // glyf larger than the declared length, or composite glyphs).
            Some(
                ttf2woff2::encode_no_transform(&ttf, ttf2woff2::BrotliQuality::default())
                    .map_err(|e| ObfuscateError::FontBuild(format!("woff2 encoding: {e}")))?,
            )
        };
        Ok(Self { ttf, woff2 })
    }
}

/// Result of [`Obfuscator::obfuscate_plus`].
#[derive(Debug)]
pub struct PlusOutput {
    pub files: FontFiles,
    /// Plain character → HTML entity (without the trailing `;`).
    pub html_entities: HashMap<String, String>,
}

/// Rejects text with spaces or emoji.
fn check_text(text: &str) -> Result<(), ObfuscateError> {
    if str_has_whitespace(text) {
        return Err(ObfuscateError::HasWhitespace);
    }
    if str_has_emoji(text) {
        return Err(ObfuscateError::HasEmoji);
    }
    Ok(())
}

fn check_count(chars: &[char], max: usize) -> Result<(), ObfuscateError> {
    if chars.len() > max {
        return Err(ObfuscateError::TooManyChars(max));
    }
    Ok(())
}

/// Validates a plain/shadow pair and returns their de-duplicated characters.
fn validate_pair(
    plain: &str,
    shadow: &str,
    max_chars: usize,
) -> Result<(Vec<char>, Vec<char>), ObfuscateError> {
    check_text(plain)?;
    check_text(shadow)?;
    let plain = deduplicate_str(plain);
    let shadow = deduplicate_str(shadow);
    if plain == shadow {
        return Err(ObfuscateError::SameText);
    }
    let plain: Vec<char> = plain.chars().collect();
    let shadow: Vec<char> = shadow.chars().collect();
    if plain.len() != shadow.len() {
        return Err(ObfuscateError::LengthMismatch);
    }
    check_count(&plain, max_chars)?;
    Ok((plain, shadow))
}

/// The parsed base font.
struct Source<'a> {
    font: FontRef<'a>,
    charmap: Charmap<'a>,
    outlines: OutlineGlyphCollection<'a>,
    hmtx: Hmtx<'a>,
    units_per_em: u16,
}

impl<'a> Source<'a> {
    fn new(data: &'a [u8]) -> Result<Self, ObfuscateError> {
        let read = |e: skrifa::raw::ReadError| ObfuscateError::FontRead(e.to_string());
        let font = FontRef::new(data).map_err(read)?;
        Ok(Self {
            charmap: font.charmap(),
            outlines: font.outline_glyphs(),
            hmtx: font.hmtx().map_err(read)?,
            units_per_em: font.head().map_err(read)?.units_per_em(),
            font,
        })
    }

    /// The glyph for `c`. A mapping to a glyph the font does not contain is
    /// treated as missing, so it can never produce a blank glyph.
    fn gid(&self, c: char) -> Result<GlyphId, ObfuscateError> {
        self.charmap
            .map(c)
            .filter(|&gid| self.outlines.get(gid).is_some())
            .ok_or(ObfuscateError::MissingChar(c))
    }

    /// Looks up every character, failing on the first missing one.
    fn gids(&self, chars: &[char]) -> Result<Vec<GlyphId>, ObfuscateError> {
        chars.iter().map(|&c| self.gid(c)).collect()
    }

    fn advance(&self, gid: GlyphId) -> u16 {
        self.hmtx.advance(gid).unwrap_or(0)
    }

    /// The outline of `gid` as a simple glyph, optionally hardened.
    ///
    /// The left side bearing keeps the source's offset from `xMin` (zero in
    /// most fonts), so an unhardened glyph gets exactly the source value.
    fn glyph<R: Rng + ?Sized>(
        &self,
        gid: GlyphId,
        harden: bool,
        rng: &mut R,
    ) -> Result<OutlineGlyph, ObfuscateError> {
        let path = glyph_path(&self.outlines, gid)?;
        let original = to_simple_glyph(&path)?;
        let source_lsb = self.hmtx.side_bearing(gid).unwrap_or(0);
        let offset =
            glyph_bbox(&original).map_or(0, |b| i32::from(source_lsb) - i32::from(b.x_min));
        let glyph = if harden {
            to_simple_glyph(&harden_path(&path, self.units_per_em, rng))?
        } else {
            original
        };
        let lsb = glyph_bbox(&glyph).map_or(source_lsb, |b| {
            i16::try_from(i32::from(b.x_min) + offset).unwrap_or(b.x_min)
        });
        Ok(OutlineGlyph { glyph, lsb })
    }
}

/// Builds a subset font where each `(code point, source glyph)` entry maps the
/// code point to a copy of the source glyph.
fn subset_font<R: Rng + ?Sized>(
    src: &Source,
    mut entries: Vec<(char, GlyphId)>,
    config: &FontConfig,
    harden: bool,
    rng: &mut R,
) -> Result<Vec<u8>, ObfuscateError> {
    if harden {
        // Glyph order would otherwise follow the order of the plain text.
        entries.shuffle(rng);
    }
    let mut glyphs = Vec::with_capacity(entries.len() + 1);
    glyphs.push(NewGlyph {
        outline: src.glyph(GlyphId::NOTDEF, false, rng)?,
        advance: src.advance(GlyphId::NOTDEF),
    });
    let mut mappings = Vec::with_capacity(entries.len());
    for (i, &(c, gid)) in entries.iter().enumerate() {
        glyphs.push(NewGlyph {
            outline: src.glyph(gid, harden, rng)?,
            advance: src.advance(gid),
        });
        let new_gid = u32::try_from(i + 1).map_err(|_| ObfuscateError::TooManyGlyphs)?;
        mappings.push((c, GlyphId::new(new_gid)));
    }
    let anonymous;
    let names = if harden {
        anonymous = FontConfig::anonymous(rng);
        &anonymous
    } else {
        config
    };
    assemble::build_subset(
        &src.font,
        &glyphs,
        &mappings,
        &Identity {
            names,
            anonymize: harden,
        },
    )
}

impl Obfuscator {
    /// Loads a base font, checking that it can serve every mode, so a
    /// misconfigured font is rejected up front instead of failing every
    /// request. `names` are written into fonts generated without hardening.
    pub fn new(font_data: impl Into<Arc<[u8]>>, names: FontConfig) -> Result<Self, ObfuscateError> {
        let font = font_data.into();
        validate_base_font(&font)?;
        Ok(Self { font, names })
    }

    /// Standard obfuscation: a font that contains only the shadow characters,
    /// each drawn with the glyph of the corresponding plain character.
    pub fn obfuscate<R: Rng + ?Sized>(
        &self,
        plain_text: &str,
        shadow_text: &str,
        options: &Options,
        rng: &mut R,
    ) -> Result<FontFiles, ObfuscateError> {
        let (plain, shadow) = validate_pair(plain_text, shadow_text, options.max_chars)?;
        let src = Source::new(&self.font)?;
        let plain_gids = src.gids(&plain)?;
        src.gids(&shadow)?;
        let entries = shadow.into_iter().zip(plain_gids).collect();
        let ttf = subset_font(&src, entries, &self.names, options.harden, rng)?;
        FontFiles::encode(ttf, options.only_ttf)
    }

    /// Enhanced obfuscation: each plain character is mapped to a random code point
    /// in the Private Use Area; the HTML entities to use are returned.
    pub fn obfuscate_plus<R: Rng + ?Sized>(
        &self,
        plain_text: &str,
        options: &Options,
        rng: &mut R,
    ) -> Result<PlusOutput, ObfuscateError> {
        check_text(plain_text)?;
        let plain: Vec<char> = deduplicate_str(plain_text).chars().collect();
        check_count(&plain, options.max_chars.min(PUA_SIZE))?;
        let src = Source::new(&self.font)?;
        let plain_gids = src.gids(&plain)?;

        let mut codes: Vec<u32> = (PUA_START..=PUA_END).collect();
        codes.shuffle(rng);

        let mut entries = Vec::with_capacity(plain.len());
        let mut html_entities = HashMap::with_capacity(plain.len());
        for ((&c, gid), cp) in plain.iter().zip(plain_gids).zip(codes) {
            let private = char::from_u32(cp).expect("PUA code points are valid chars");
            entries.push((private, gid));
            html_entities.insert(c.to_string(), format!("&#x{cp:x}"));
        }
        let ttf = subset_font(&src, entries, &self.names, options.harden, rng)?;
        Ok(PlusOutput {
            files: FontFiles::encode(ttf, options.only_ttf)?,
            html_entities,
        })
    }

    /// Full-font obfuscation: keeps every glyph of the base font and only swaps
    /// the shapes of the shadow characters for those of the plain characters.
    pub fn obfuscate_full<R: Rng + ?Sized>(
        &self,
        plain_text: &str,
        shadow_text: &str,
        options: &Options,
        rng: &mut R,
    ) -> Result<FontFiles, ObfuscateError> {
        let (plain, shadow) = validate_pair(plain_text, shadow_text, options.max_chars)?;
        let src = Source::new(&self.font)?;
        let plain_gids = src.gids(&plain)?;
        let shadow_gids = src.gids(&shadow)?;

        // Two shadow characters drawn by the same glyph can only show one shape.
        let mut shown: HashMap<GlyphId, (char, GlyphId)> = HashMap::new();
        for ((&c, &shadow_gid), &plain_gid) in shadow.iter().zip(&shadow_gids).zip(&plain_gids) {
            match shown.get(&shadow_gid) {
                Some(&(other, other_plain)) if other_plain != plain_gid => {
                    return Err(ObfuscateError::SharedShadowGlyph(other, c));
                }
                Some(_) => {}
                None => {
                    shown.insert(shadow_gid, (c, plain_gid));
                }
            }
        }

        // (shadow glyph, glyph whose shape it should show), in input order so
        // the random draws (and thus a seeded result) do not depend on hash
        // iteration order.
        let swaps: Vec<(GlyphId, GlyphId)> = shadow_gids.into_iter().zip(plain_gids).collect();
        let targets: HashSet<GlyphId> = swaps.iter().map(|&(shadow, _)| shadow).collect();
        // Composite glyphs that use a replaced glyph as a component would change
        // shape too; they are flattened from the original outlines.
        let referencing = assemble::composites_referencing(&src.font, &targets)?;

        let mut replacements = HashMap::with_capacity(swaps.len() + referencing.len());
        for &gid in referencing.difference(&targets) {
            replacements.insert(
                gid,
                Replacement {
                    source: GlyphSource::Outline(src.glyph(gid, false, rng)?),
                    metrics_from: gid,
                },
            );
        }
        for &(shadow_gid, plain_gid) in &swaps {
            let source = if options.harden || referencing.contains(&plain_gid) {
                GlyphSource::Outline(src.glyph(plain_gid, options.harden, rng)?)
            } else {
                GlyphSource::Raw(plain_gid)
            };
            replacements.insert(
                shadow_gid,
                Replacement {
                    source,
                    metrics_from: plain_gid,
                },
            );
        }

        let anonymous;
        let names = if options.harden {
            anonymous = FontConfig::anonymous(rng);
            &anonymous
        } else {
            &self.names
        };
        let ttf = assemble::build_full(
            &src.font,
            &replacements,
            &Identity {
                names,
                anonymize: options.harden,
            },
        )?;
        FontFiles::encode(ttf, options.only_ttf)
    }
}
