//! Obfuscation entry points: validation, glyph selection and output encoding.

use std::collections::{HashMap, HashSet};

use rand::Rng;
use rand::seq::SliceRandom;
use skrifa::MetadataProvider;
use skrifa::charmap::Charmap;
use skrifa::outline::OutlineGlyphCollection;
use skrifa::raw::tables::hmtx::Hmtx;
use skrifa::raw::types::GlyphId;
use skrifa::raw::{FontRef, TableProvider};

use crate::assemble::{self, GlyphSource, Identity, NewGlyph, OutlineGlyph, Replacement};
use crate::config::FontConfig;
use crate::harden::harden_path;
use crate::outline::{glyph_bbox, glyph_path, to_simple_glyph};
use crate::utils::{deduplicate_str, str_has_emoji, str_has_whitespace};

/// First code point of the Unicode Private Use Area used by `obfuscate_plus`.
const PUA_START: u32 = 0xE000;
/// Last code point of the BMP Private Use Area.
const PUA_END: u32 = 0xF8FF;
/// Number of code points in the BMP Private Use Area (U+E000–U+F8FF).
const PUA_SIZE: usize = (PUA_END - PUA_START + 1) as usize;

#[derive(thiserror::Error, Debug)]
pub enum ObfuscateError {
    #[error("明文或阴书不允许含有空格")]
    HasWhitespace,
    #[error("明文或阴书不允许含有emoji")]
    HasEmoji,
    #[error("没有意义的混淆")]
    SameText,
    #[error("阴书的有效长度需与明文一致")]
    LengthMismatch,
    #[error("字体中不存在字符: {0}")]
    MissingChar(char),
    #[error("去重后的字符数超出上限({0})")]
    TooManyChars(usize),
    #[error("字体读取错误: {0}")]
    FontRead(String),
    #[error("字形数量超出上限(65535)")]
    TooManyGlyphs,
    #[error("暂不支持该字体的轮廓格式(仅支持 TrueType 二次曲线字体)")]
    UnsupportedOutline,
    #[error("字体构建错误: {0}")]
    FontBuild(String),
}

impl ObfuscateError {
    /// Whether the request itself is invalid (as opposed to a failure of the
    /// base font or of font generation, which is a server-side problem).
    pub fn is_client_error(&self) -> bool {
        matches!(
            self,
            Self::HasWhitespace
                | Self::HasEmoji
                | Self::SameText
                | Self::LengthMismatch
                | Self::MissingChar(_)
                | Self::TooManyChars(_)
        )
    }
}

/// Tables every base font needs.
const REQUIRED_TABLES: [&[u8; 4]; 10] = [
    b"head", b"hhea", b"hmtx", b"maxp", b"cmap", b"OS/2", b"post", b"name", b"glyf", b"loca",
];

/// Checks that `font_data` can serve every mode, so a misconfigured base font
/// is rejected at startup instead of failing every request.
pub fn validate_base_font(font_data: &[u8]) -> Result<(), ObfuscateError> {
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
    let Some((_, gid)) = src
        .charmap
        .mappings()
        .find(|&(_, gid)| gid != GlyphId::NOTDEF)
    else {
        return Err(ObfuscateError::FontRead("cmap 中没有可用字符".into()));
    };
    // Exercise the outline pipeline once (rejects e.g. cubic glyf outlines).
    src.glyph(gid, false, &mut rand::rng())?;
    Ok(())
}

/// Per-request options.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Skip WOFF2 encoding.
    pub only_ttf: bool,
    /// Randomize outlines and font identity (see [`crate::harden`]).
    pub harden: bool,
    /// Maximum number of distinct characters.
    pub max_chars: usize,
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

/// Result of [`obfuscate_plus`].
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

    fn gid(&self, c: char) -> Result<GlyphId, ObfuscateError> {
        self.charmap.map(c).ok_or(ObfuscateError::MissingChar(c))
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

/// Standard obfuscation: a font that contains only the shadow characters,
/// each drawn with the glyph of the corresponding plain character.
pub fn obfuscate<R: Rng + ?Sized>(
    plain_text: &str,
    shadow_text: &str,
    font_data: &[u8],
    font_config: &FontConfig,
    options: &Options,
    rng: &mut R,
) -> Result<FontFiles, ObfuscateError> {
    let (plain, shadow) = validate_pair(plain_text, shadow_text, options.max_chars)?;
    let src = Source::new(font_data)?;
    let plain_gids = src.gids(&plain)?;
    src.gids(&shadow)?;
    let entries = shadow.into_iter().zip(plain_gids).collect();
    let ttf = subset_font(&src, entries, font_config, options.harden, rng)?;
    FontFiles::encode(ttf, options.only_ttf)
}

/// Enhanced obfuscation: each plain character is mapped to a random code point
/// in the Private Use Area; the HTML entities to use are returned.
pub fn obfuscate_plus<R: Rng + ?Sized>(
    plain_text: &str,
    font_data: &[u8],
    font_config: &FontConfig,
    options: &Options,
    rng: &mut R,
) -> Result<PlusOutput, ObfuscateError> {
    check_text(plain_text)?;
    let plain: Vec<char> = deduplicate_str(plain_text).chars().collect();
    check_count(&plain, options.max_chars.min(PUA_SIZE))?;
    let src = Source::new(font_data)?;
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
    let ttf = subset_font(&src, entries, font_config, options.harden, rng)?;
    Ok(PlusOutput {
        files: FontFiles::encode(ttf, options.only_ttf)?,
        html_entities,
    })
}

/// Full-font obfuscation: keeps every glyph of the base font and only swaps
/// the shapes of the shadow characters for those of the plain characters.
pub fn obfuscate_full<R: Rng + ?Sized>(
    plain_text: &str,
    shadow_text: &str,
    font_data: &[u8],
    options: &Options,
    rng: &mut R,
) -> Result<FontFiles, ObfuscateError> {
    let (plain, shadow) = validate_pair(plain_text, shadow_text, options.max_chars)?;
    let src = Source::new(font_data)?;
    if src.font.glyf().is_err() {
        return Err(ObfuscateError::UnsupportedOutline);
    }
    let plain_gids = src.gids(&plain)?;
    let shadow_gids = src.gids(&shadow)?;

    // shadow glyph → glyph whose shape it should show
    let swaps: HashMap<GlyphId, GlyphId> = shadow_gids.into_iter().zip(plain_gids).collect();
    let targets: HashSet<GlyphId> = swaps.keys().copied().collect();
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
    for (&shadow_gid, &plain_gid) in &swaps {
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

    let names = FontConfig::anonymous(rng);
    let ttf = assemble::build_full(
        &src.font,
        &replacements,
        &Identity {
            names: &names,
            anonymize: options.harden,
        },
    )?;
    FontFiles::encode(ttf, options.only_ttf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FontConfig;
    use rand::SeedableRng;
    use rand::rngs::StdRng;
    use skrifa::raw::tables::cmap::Cmap;

    /// Look up a code point in a generated font's cmap.
    fn cmap_lookup(cmap: &Cmap, codepoint: u32) -> Option<GlyphId> {
        cmap.encoding_records().iter().find_map(|record| {
            let subtable = record.subtable(cmap.offset_data()).ok()?;
            subtable.map_codepoint(codepoint)
        })
    }

    /// Deterministic options for structural tests: no hardening.
    fn opts(only_ttf: bool) -> Options {
        Options {
            only_ttf,
            harden: false,
            max_chars: crate::config::DEFAULT_MAX_CHARS,
        }
    }

    fn rng() -> StdRng {
        StdRng::seed_from_u64(0x5eed)
    }

    trait Generated {
        fn ttf_bytes(&self) -> Vec<u8>;
        fn woff2_bytes(&self) -> Option<Vec<u8>>;
    }

    impl Generated for FontFiles {
        fn ttf_bytes(&self) -> Vec<u8> {
            self.ttf.clone()
        }
        fn woff2_bytes(&self) -> Option<Vec<u8>> {
            self.woff2.clone()
        }
    }

    impl Generated for PlusOutput {
        fn ttf_bytes(&self) -> Vec<u8> {
            self.files.ttf.clone()
        }
        fn woff2_bytes(&self) -> Option<Vec<u8>> {
            self.files.woff2.clone()
        }
    }

    fn load_base_font() -> Vec<u8> {
        std::fs::read("base-font/KaiGenGothicCN-Regular.ttf")
            .expect("base font must exist for tests (run from project root)")
    }

    fn default_config() -> FontConfig {
        FontConfig::default()
    }

    fn load_font(path: &str) -> Vec<u8> {
        std::fs::read(path).unwrap_or_else(|e| panic!("font not found at {path}: {e}"))
    }

    // ── obfuscate validation tests ──

    #[test]
    fn obfuscate_rejects_whitespace_in_plain() {
        let font = load_base_font();
        let err = obfuscate(
            "hello world",
            "abcdefghijk",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap_err();
        assert!(matches!(err, ObfuscateError::HasWhitespace));
    }

    #[test]
    fn obfuscate_rejects_whitespace_in_shadow() {
        let font = load_base_font();
        let err = obfuscate(
            "abcde",
            "a b c",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap_err();
        assert!(matches!(err, ObfuscateError::HasWhitespace));
    }

    #[test]
    fn obfuscate_rejects_emoji() {
        let font = load_base_font();
        let err = obfuscate(
            "hello😀",
            "abcdef",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap_err();
        assert!(matches!(err, ObfuscateError::HasEmoji));
    }

    #[test]
    fn obfuscate_rejects_same_text() {
        let font = load_base_font();
        let err = obfuscate(
            "abc",
            "abc",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap_err();
        assert!(matches!(err, ObfuscateError::SameText));
    }

    #[test]
    fn obfuscate_rejects_length_mismatch() {
        let font = load_base_font();
        let err = obfuscate(
            "abc",
            "de",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap_err();
        assert!(matches!(err, ObfuscateError::LengthMismatch));
    }

    #[test]
    fn obfuscate_deduplicates_then_checks_length() {
        let font = load_base_font();
        // "aabb" dedup -> "ab", "cd" dedup -> "cd" — lengths match
        let result = obfuscate(
            "aabb",
            "ccdd",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        );
        assert!(result.is_ok());
    }

    // ── obfuscate success + font validity tests ──

    #[test]
    fn obfuscate_produces_valid_ttf() {
        let font = load_base_font();
        let result = obfuscate(
            "abc",
            "xyz",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        assert!(!result.ttf_bytes().is_empty());

        // Parse the generated font and verify it's valid
        let generated = result.ttf_bytes();
        let gen_font = FontRef::new(&generated).expect("generated TTF should be parseable");

        // Should have required tables
        assert!(gen_font.head().is_ok());
        assert!(gen_font.hhea().is_ok());
        assert!(gen_font.maxp().is_ok());
        assert!(gen_font.cmap().is_ok());
        assert!(gen_font.glyf().is_ok());
    }

    #[test]
    fn obfuscate_cmap_maps_shadow_chars() {
        let font = load_base_font();
        let result = obfuscate(
            "abc",
            "xyz",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        let generated = result.ttf_bytes();
        let gen_font = FontRef::new(&generated).unwrap();
        let cmap = gen_font.cmap().unwrap();

        // Shadow chars (x, y, z) should be in cmap
        assert!(cmap_lookup(&cmap, 'x' as u32).is_some());
        assert!(cmap_lookup(&cmap, 'y' as u32).is_some());
        assert!(cmap_lookup(&cmap, 'z' as u32).is_some());

        // Plain chars (a, b, c) should NOT be in cmap
        assert!(cmap_lookup(&cmap, 'a' as u32).is_none());
        assert!(cmap_lookup(&cmap, 'b' as u32).is_none());
        assert!(cmap_lookup(&cmap, 'c' as u32).is_none());
    }

    #[test]
    fn obfuscate_with_cjk_chars() {
        let font = load_base_font();
        let result = obfuscate(
            "真好",
            "假的",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        let generated = result.ttf_bytes();
        let gen_font = FontRef::new(&generated).unwrap();
        let cmap = gen_font.cmap().unwrap();

        assert!(cmap_lookup(&cmap, '假' as u32).is_some());
        assert!(cmap_lookup(&cmap, '的' as u32).is_some());
        assert!(cmap_lookup(&cmap, '真' as u32).is_none());
        assert!(cmap_lookup(&cmap, '好' as u32).is_none());
    }

    #[test]
    fn obfuscate_with_digits() {
        let font = load_base_font();
        let result = obfuscate(
            "0123456789",
            "9876543210",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        let generated = result.ttf_bytes();
        let gen_font = FontRef::new(&generated).unwrap();
        let maxp = gen_font.maxp().unwrap();
        // .notdef + 10 digits = 11 glyphs
        assert_eq!(maxp.num_glyphs(), 11);
    }

    #[test]
    fn obfuscate_generates_woff2_when_requested() {
        let font = load_base_font();
        let result = obfuscate(
            "abc",
            "xyz",
            &font,
            &default_config(),
            &opts(false),
            &mut rng(),
        )
        .unwrap();

        assert!(!result.ttf_bytes().is_empty());
        assert!(result.woff2_bytes().is_some());

        let woff2_data = result.woff2_bytes().unwrap();
        // WOFF2 magic number: 'wOF2' = 0x774F4632
        assert_eq!(&woff2_data[..4], b"wOF2");
        // WOFF2 should be smaller than TTF
        let ttf_data = result.ttf_bytes();
        assert!(woff2_data.len() < ttf_data.len());
    }

    #[test]
    fn obfuscate_only_ttf_skips_woff2() {
        let font = load_base_font();
        let result = obfuscate(
            "abc",
            "xyz",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        assert!(!result.ttf_bytes().is_empty());
        assert!(!result.woff2_bytes().is_some());
    }

    // ── obfuscate_plus tests ──

    #[test]
    fn obfuscate_plus_rejects_whitespace() {
        let font = load_base_font();
        let err = obfuscate_plus(
            "hello world",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap_err();
        assert!(matches!(err, ObfuscateError::HasWhitespace));
    }

    #[test]
    fn obfuscate_plus_rejects_emoji() {
        let font = load_base_font();
        let err = obfuscate_plus("hello😀", &font, &default_config(), &opts(true), &mut rng())
            .unwrap_err();
        assert!(matches!(err, ObfuscateError::HasEmoji));
    }

    #[test]
    fn obfuscate_plus_produces_valid_font_and_entities() {
        let font = load_base_font();
        let result = obfuscate_plus(
            "价格998元",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        // Should have TTF file
        assert!(!result.ttf_bytes().is_empty());

        // Should have html_entities for each unique char
        let unique_chars: Vec<char> = deduplicate_str("价格998元").chars().collect();
        assert_eq!(result.html_entities.len(), unique_chars.len());
        for c in &unique_chars {
            let entity = &result.html_entities[&c.to_string()];
            assert!(
                entity.starts_with("&#x"),
                "entity should start with &#x: {entity}"
            );
        }
    }

    #[test]
    fn obfuscate_plus_uses_private_use_area() {
        let font = load_base_font();
        let result =
            obfuscate_plus("abc", &font, &default_config(), &opts(true), &mut rng()).unwrap();

        let generated = result.ttf_bytes();
        let gen_font = FontRef::new(&generated).unwrap();
        let cmap = gen_font.cmap().unwrap();

        // Regular ASCII chars should NOT be in cmap
        assert!(cmap_lookup(&cmap, 'a' as u32).is_none());
        assert!(cmap_lookup(&cmap, 'b' as u32).is_none());
        assert!(cmap_lookup(&cmap, 'c' as u32).is_none());

        // Parse the entity codepoints and verify they're in Private Use Area
        for entity in result.html_entities.values() {
            let hex_str = entity.trim_start_matches("&#x");
            let cp = u32::from_str_radix(hex_str, 16).unwrap();
            assert!(
                (0xE000..=0xF8FF).contains(&cp),
                "codepoint {cp:#x} not in PUA"
            );
            // And they should be in the font's cmap
            let ch = char::from_u32(cp).unwrap();
            assert!(cmap_lookup(&cmap, ch as u32).is_some());
        }
    }

    #[test]
    fn obfuscate_plus_generates_woff2() {
        let font = load_base_font();
        let result =
            obfuscate_plus("abc", &font, &default_config(), &opts(false), &mut rng()).unwrap();

        assert!(result.woff2_bytes().is_some());
        let woff2_data = result.woff2_bytes().unwrap();
        assert_eq!(&woff2_data[..4], b"wOF2");
    }

    #[test]
    fn obfuscate_plus_deduplicates_input() {
        let font = load_base_font();
        let result = obfuscate_plus(
            "aaabbbccc",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        // Should only have 3 entities (a, b, c)
        assert_eq!(result.html_entities.len(), 3);

        let generated = result.ttf_bytes();
        let gen_font = FontRef::new(&generated).unwrap();
        let maxp = gen_font.maxp().unwrap();
        // .notdef + 3 glyphs = 4
        assert_eq!(maxp.num_glyphs(), 4);
    }

    // ── font metadata tests ──

    #[test]
    fn obfuscate_preserves_metrics() {
        let font_data = load_base_font();
        let source = FontRef::new(&font_data).unwrap();
        let source_hhea = source.hhea().unwrap();
        let result = obfuscate(
            "abc",
            "xyz",
            &font_data,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        let generated = result.ttf_bytes();
        let gen_font = FontRef::new(&generated).unwrap();
        let gen_hhea = gen_font.hhea().unwrap();

        assert_eq!(
            gen_hhea.ascender().to_i16(),
            source_hhea.ascender().to_i16()
        );
        assert_eq!(
            gen_hhea.descender().to_i16(),
            source_hhea.descender().to_i16()
        );

        let gen_head = gen_font.head().unwrap();
        let source_head = source.head().unwrap();
        assert_eq!(gen_head.units_per_em(), source_head.units_per_em());
    }

    // ── obfuscate_full tests ──

    #[test]
    fn obfuscate_full_produces_valid_ttf() {
        let font = load_base_font();
        let result = obfuscate_full("真好", "假的", &font, &opts(true), &mut rng()).unwrap();

        let generated = result.ttf_bytes();
        let gen_font = FontRef::new(&generated).expect("generated TTF should be parseable");
        assert!(gen_font.head().is_ok());
        assert!(gen_font.cmap().is_ok());
        assert!(gen_font.glyf().is_ok());
    }

    #[test]
    fn obfuscate_full_preserves_all_chars() {
        let font_data = load_base_font();
        let source = FontRef::new(&font_data).unwrap();
        let source_maxp = source.maxp().unwrap();
        let result = obfuscate_full("真好", "假的", &font_data, &opts(true), &mut rng()).unwrap();

        let generated = result.ttf_bytes();
        let gen_font = FontRef::new(&generated).unwrap();
        let gen_maxp = gen_font.maxp().unwrap();

        // Full font should have the same number of glyphs as the original
        assert_eq!(gen_maxp.num_glyphs(), source_maxp.num_glyphs());
    }

    #[test]
    fn obfuscate_full_keeps_unrelated_chars_in_cmap() {
        let font_data = load_base_font();
        let result = obfuscate_full("真", "假", &font_data, &opts(true), &mut rng()).unwrap();

        let generated = result.ttf_bytes();
        let gen_font = FontRef::new(&generated).unwrap();
        let cmap = gen_font.cmap().unwrap();

        // Unrelated chars should still be in the font
        assert!(cmap_lookup(&cmap, 'a' as u32).is_some());
        assert!(cmap_lookup(&cmap, '0' as u32).is_some());
        assert!(cmap_lookup(&cmap, '好' as u32).is_some());
        // Both plain and shadow chars remain in cmap (original cmap preserved)
        assert!(cmap_lookup(&cmap, '真' as u32).is_some());
        assert!(cmap_lookup(&cmap, '假' as u32).is_some());
    }

    #[test]
    fn obfuscate_full_rejects_whitespace() {
        let font = load_base_font();
        let err = obfuscate_full("hello world", "abcdefghijk", &font, &opts(true), &mut rng())
            .unwrap_err();
        assert!(matches!(err, ObfuscateError::HasWhitespace));
    }

    #[test]
    fn obfuscate_full_rejects_length_mismatch() {
        let font = load_base_font();
        let err = obfuscate_full("abc", "de", &font, &opts(true), &mut rng()).unwrap_err();
        assert!(matches!(err, ObfuscateError::LengthMismatch));
    }

    #[test]
    fn obfuscate_full_generates_woff2() {
        let font = load_base_font();
        let result = obfuscate_full("ab", "xy", &font, &opts(false), &mut rng()).unwrap();

        assert!(result.woff2_bytes().is_some());
        let woff2_data = result.woff2_bytes().unwrap();
        assert_eq!(&woff2_data[..4], b"wOF2");
    }

    // ── missing char test ──

    #[test]
    fn obfuscate_rejects_missing_char() {
        let font = load_base_font();
        let rare = '\u{10FFFD}';
        let err = obfuscate(
            &rare.to_string(),
            "a",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap_err();
        assert!(matches!(err, ObfuscateError::MissingChar(_)));
    }

    // ── TTF structural validity tests (related to #96) ──

    /// Verify the TTF file has a valid TrueType header (sfVersion = 0x00010000)
    #[test]
    fn ttf_has_valid_header() {
        let font = load_base_font();
        let result = obfuscate(
            "abc",
            "xyz",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        let data = result.ttf_bytes();
        // TrueType sfVersion: 00 01 00 00
        assert!(data.len() > 12, "TTF file too small");
        assert_eq!(
            &data[0..4],
            &[0x00, 0x01, 0x00, 0x00],
            "invalid TrueType sfVersion"
        );
    }

    /// Verify all required TrueType tables are present and parseable
    #[test]
    fn ttf_has_all_required_tables() {
        let font = load_base_font();
        let result = obfuscate(
            "真好棒",
            "假的坏",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        let data = result.ttf_bytes();
        let gen_font = FontRef::new(&data).unwrap();

        // All tables required for a valid TrueType font on Windows
        assert!(gen_font.head().is_ok(), "missing/invalid head table");
        assert!(gen_font.hhea().is_ok(), "missing/invalid hhea table");
        assert!(gen_font.maxp().is_ok(), "missing/invalid maxp table");
        assert!(gen_font.os2().is_ok(), "missing/invalid OS/2 table");
        assert!(gen_font.cmap().is_ok(), "missing/invalid cmap table");
        assert!(gen_font.glyf().is_ok(), "missing/invalid glyf table");
        assert!(gen_font.post().is_ok(), "missing/invalid post table");

        let head = gen_font.head().unwrap();
        let loca_is_long = head.index_to_loc_format() == 1;
        assert!(
            gen_font.loca(Some(loca_is_long)).is_ok(),
            "missing/invalid loca table"
        );
        assert!(gen_font.hmtx().is_ok(), "missing/invalid hmtx table");

        // Check name table has required entries
        let name = gen_font.name().expect("missing name table");
        let name_records: Vec<u16> = name
            .name_record()
            .iter()
            .map(|r| r.name_id().to_u16())
            .collect();
        assert!(
            name_records.contains(&1),
            "name table missing familyName (ID 1)"
        );
        assert!(
            name_records.contains(&2),
            "name table missing styleName (ID 2)"
        );
        assert!(
            name_records.contains(&4),
            "name table missing fullName (ID 4)"
        );
        assert!(
            name_records.contains(&6),
            "name table missing psName (ID 6)"
        );
    }

    /// Verify head table has valid magic number and unitsPerEm
    #[test]
    fn ttf_head_table_valid() {
        let font = load_base_font();
        let result = obfuscate(
            "ab",
            "xy",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        let data = result.ttf_bytes();
        let gen_font = FontRef::new(&data).unwrap();
        let head = gen_font.head().unwrap();

        assert_eq!(head.magic_number(), 0x5F0F3CF5, "invalid head magic number");
        assert!(
            head.units_per_em() >= 16 && head.units_per_em() <= 16384,
            "unitsPerEm out of valid range: {}",
            head.units_per_em()
        );
        assert!(
            head.index_to_loc_format() == 0 || head.index_to_loc_format() == 1,
            "invalid index_to_loc_format: {}",
            head.index_to_loc_format()
        );
    }

    /// Verify maxp `num_glyphs` matches actual glyf entries
    #[test]
    fn ttf_maxp_matches_glyph_count() {
        let font = load_base_font();
        let result = obfuscate(
            "abcde",
            "vwxyz",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        let data = result.ttf_bytes();
        let gen_font = FontRef::new(&data).unwrap();
        let maxp = gen_font.maxp().unwrap();
        let head = gen_font.head().unwrap();
        let loca = gen_font
            .loca(Some(head.index_to_loc_format() == 1))
            .unwrap();

        // loca has num_glyphs + 1 entries
        assert_eq!(maxp.num_glyphs(), 6); // .notdef + 5 chars

        // Verify loca can resolve all glyph IDs
        let glyf = gen_font.glyf().unwrap();
        for gid in 0..maxp.num_glyphs() as u32 {
            // Should not panic - every glyph ID should be resolvable
            let _ = loca.get_glyf(GlyphId::new(gid), &glyf);
        }
    }

    /// Verify `hhea.number_of_h_metrics` matches hmtx
    #[test]
    fn ttf_hhea_hmtx_consistent() {
        let font = load_base_font();
        let result = obfuscate(
            "abc",
            "xyz",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        let data = result.ttf_bytes();
        let gen_font = FontRef::new(&data).unwrap();
        let hhea = gen_font.hhea().unwrap();
        let hmtx = gen_font.hmtx().unwrap();

        let num_h = hhea.number_of_h_metrics() as usize;
        let num_metrics = hmtx.h_metrics().len();
        assert_eq!(
            num_h, num_metrics,
            "hhea.number_of_h_metrics ({num_h}) != hmtx entries ({num_metrics})"
        );
    }

    /// Verify the generated font can be re-read and re-written (round-trip)
    #[test]
    fn ttf_roundtrip_parseable() {
        let font = load_base_font();
        let result = obfuscate(
            "真0123456789好",
            "假6982075431的",
            &font,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap();

        let data = result.ttf_bytes();

        // First parse
        let font1 = FontRef::new(&data).unwrap();
        let cmap1 = font1.cmap().unwrap();

        // Verify cmap is consistent
        for shadow_c in "假6982075431的".chars() {
            assert!(
                cmap_lookup(&cmap1, shadow_c as u32).is_some(),
                "cmap missing shadow char '{shadow_c}' on first parse"
            );
        }

        // Second parse (just ensure it doesn't panic)
        let font2 = FontRef::new(&data).unwrap();
        let cmap2 = font2.cmap().unwrap();
        for shadow_c in "假6982075431的".chars() {
            let gid1 = cmap_lookup(&cmap1, shadow_c as u32);
            let gid2 = cmap_lookup(&cmap2, shadow_c as u32);
            assert_eq!(
                gid1, gid2,
                "cmap inconsistent between parses for '{shadow_c}'"
            );
        }
    }

    // ── Multi-font auto-detect tests ──
    //
    // Test pairs are defined per language group. For each font, we probe its
    // cmap to find which groups it supports, then run only those tests.
    // Adding a new font = one line in FONT_PATHS. No manual coverage mapping.

    /// A language group with (plaintext, shadowtext) test pairs and a probe char
    /// used to detect whether the font supports this group.
    struct LangGroup {
        label: &'static str,
        /// A char that must be in the font's cmap for this group to apply.
        probe: char,
        /// (plain, shadow) pairs to test with `obfuscate()`.
        pairs: &'static [(&'static str, &'static str)],
        /// Input strings to test with `obfuscate_plus()`.
        plus_inputs: &'static [&'static str],
    }

    const LANG_GROUPS: &[LangGroup] = &[
        LangGroup {
            label: "latin",
            probe: 'a',
            pairs: &[("abcdefgh", "stuvwxyz"), ("ABCDEFGH", "STUVWXYZ")],
            plus_inputs: &["HelloWorld"],
        },
        LangGroup {
            label: "digits",
            probe: '0',
            pairs: &[("0123456789", "9876543210")],
            plus_inputs: &["Rust2026"],
        },
        LangGroup {
            label: "hiragana",
            probe: 'あ',
            pairs: &[("あいうえお", "かきくけこ"), ("さしすせそ", "たちつてと")],
            plus_inputs: &["おはよう"],
        },
        LangGroup {
            label: "katakana",
            probe: 'ア',
            pairs: &[("アイウエオ", "カキクケコ"), ("サシスセソ", "タチツテト")],
            plus_inputs: &["テスト"],
        },
        LangGroup {
            label: "cjk_common",
            probe: '你',
            pairs: &[("你好世界", "他坏天地"), ("价格数量", "商品折扣")],
            plus_inputs: &["价格998元"],
        },
        LangGroup {
            label: "cjk_kanji",
            probe: '東',
            pairs: &[("東京大阪", "南北左右")],
            plus_inputs: &["東京大学"],
        },
        LangGroup {
            label: "hangul",
            probe: '가',
            pairs: &[("가나다라마", "바사아자차"), ("한글테스트", "대한민국인")],
            plus_inputs: &["서울부산"],
        },
    ];

    const FONT_PATHS: &[(&str, &str)] = &[
        ("KaiGenGothicCN", "base-font/KaiGenGothicCN-Regular.ttf"),
        ("Roboto", "base-font/Roboto-Regular.ttf"),
        ("NotoSansJP", "base-font/NotoSansJP-Regular.ttf"),
        ("NotoSansKR", "base-font/NotoSansKR-Regular.ttf"),
        ("NotoSansCJKsc", "base-font/NotoSansCJKsc-Regular.ttf"),
        ("WenQuanYiMicroHei", "base-font/WenQuanYiMicroHei.ttf"),
        ("AlibabaPuHuiTi", "base-font/Alibaba-PuHuiTi-Regular.ttf"),
        ("OPPOSans", "base-font/OPPOSans-R.ttf"),
        ("MiSans", "base-font/MiSans-Regular.ttf"),
    ];

    /// Probe font cmap to find supported language groups.
    fn detect_groups(font_data: &[u8]) -> Vec<&'static LangGroup> {
        let font = FontRef::new(font_data).expect("font parse failed in detect_groups");
        let cmap = font.cmap().expect("font has no cmap");
        LANG_GROUPS
            .iter()
            .filter(|g| cmap_lookup(&cmap, g.probe as u32).is_some())
            .collect()
    }

    // ── Assert helpers ──

    fn assert_obfuscate(font_data: &[u8], font_name: &str, plain: &str, shadow: &str, label: &str) {
        let result = obfuscate(
            plain,
            shadow,
            font_data,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap_or_else(|e| panic!("{font_name}/{label}: obfuscate failed: {e}"));

        let data = result.ttf_bytes();
        let parsed = FontRef::new(&data)
            .unwrap_or_else(|e| panic!("{font_name}/{label}: parse failed: {e}"));
        let cmap = parsed.cmap().unwrap();
        for c in shadow.chars() {
            assert!(
                cmap_lookup(&cmap, c as u32).is_some(),
                "{font_name}/{label}: shadow char '{c}' missing in cmap"
            );
        }
    }

    fn assert_obfuscate_plus(font_data: &[u8], font_name: &str, input: &str, label: &str) {
        let result = obfuscate_plus(input, font_data, &default_config(), &opts(true), &mut rng())
            .unwrap_or_else(|e| panic!("{font_name}/{label}/plus({input}): failed: {e}"));

        let unique: Vec<char> = deduplicate_str(input).chars().collect();
        assert_eq!(
            result.html_entities.len(),
            unique.len(),
            "{font_name}/{label}/plus: entity count mismatch"
        );

        let data = result.ttf_bytes();
        let parsed = FontRef::new(&data).unwrap();
        let cmap = parsed.cmap().unwrap();
        for (ch, entity) in &result.html_entities {
            let cp = u32::from_str_radix(entity.trim_start_matches("&#x"), 16)
                .unwrap_or_else(|_| panic!("{font_name}/plus: bad entity {entity}"));
            assert!(
                (0xE000..=0xF8FF).contains(&cp),
                "{font_name}/plus: '{ch}' -> {cp:#x} not in PUA"
            );
            assert!(
                cmap_lookup(&cmap, cp).is_some(),
                "{font_name}/plus: PUA {cp:#x} missing in cmap"
            );
        }
    }

    fn assert_ttf_structure(font_data: &[u8], font_name: &str, plain: &str, shadow: &str) {
        let result = obfuscate(
            plain,
            shadow,
            font_data,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap_or_else(|e| panic!("{font_name}/struct: {e}"));

        let data = result.ttf_bytes();
        assert_eq!(
            &data[0..4],
            &[0x00, 0x01, 0x00, 0x00],
            "{font_name}: invalid TrueType sfVersion"
        );
        let parsed = FontRef::new(&data).unwrap();
        for (table, ok) in [
            ("head", parsed.head().is_ok()),
            ("hhea", parsed.hhea().is_ok()),
            ("maxp", parsed.maxp().is_ok()),
            ("os2", parsed.os2().is_ok()),
            ("cmap", parsed.cmap().is_ok()),
            ("glyf", parsed.glyf().is_ok()),
            ("post", parsed.post().is_ok()),
            ("hmtx", parsed.hmtx().is_ok()),
        ] {
            assert!(ok, "{font_name}: missing/invalid {table}");
        }
        assert_eq!(
            parsed.head().unwrap().magic_number(),
            0x5F0F3CF5,
            "{font_name}: bad head magic"
        );
    }

    fn assert_preserves_metrics(font_data: &[u8], font_name: &str, plain: &str, shadow: &str) {
        let source = FontRef::new(font_data).unwrap();
        let src_head = source.head().unwrap();
        let src_hhea = source.hhea().unwrap();
        let result = obfuscate(
            plain,
            shadow,
            font_data,
            &default_config(),
            &opts(true),
            &mut rng(),
        )
        .unwrap_or_else(|e| panic!("{font_name}/metrics: {e}"));

        let data = result.ttf_bytes();
        let parsed = FontRef::new(&data).unwrap();
        assert_eq!(
            parsed.head().unwrap().units_per_em(),
            src_head.units_per_em(),
            "{font_name}: unitsPerEm mismatch"
        );
        assert_eq!(
            parsed.hhea().unwrap().ascender().to_i16(),
            src_hhea.ascender().to_i16(),
            "{font_name}: ascender mismatch"
        );
        assert_eq!(
            parsed.hhea().unwrap().descender().to_i16(),
            src_hhea.descender().to_i16(),
            "{font_name}: descender mismatch"
        );
    }

    // ── Test entry points ──

    #[test]
    fn multi_font_obfuscate() {
        for &(name, path) in FONT_PATHS {
            let font_data = load_font(path);
            let groups = detect_groups(&font_data);
            assert!(!groups.is_empty(), "{name}: no language groups detected");
            for group in &groups {
                for &(plain, shadow) in group.pairs {
                    assert_obfuscate(&font_data, name, plain, shadow, group.label);
                }
            }
        }
    }

    #[test]
    fn multi_font_obfuscate_plus() {
        for &(name, path) in FONT_PATHS {
            let font_data = load_font(path);
            for group in detect_groups(&font_data) {
                for input in group.plus_inputs {
                    assert_obfuscate_plus(&font_data, name, input, group.label);
                }
            }
        }
    }

    #[test]
    fn multi_font_ttf_structure() {
        for &(name, path) in FONT_PATHS {
            let font_data = load_font(path);
            let groups = detect_groups(&font_data);
            let (plain, shadow) = groups[0].pairs[0];
            assert_ttf_structure(&font_data, name, plain, shadow);
        }
    }

    #[test]
    fn multi_font_preserves_metrics() {
        for &(name, path) in FONT_PATHS {
            let font_data = load_font(path);
            let groups = detect_groups(&font_data);
            let (plain, shadow) = groups[0].pairs[0];
            assert_preserves_metrics(&font_data, name, plain, shadow);
        }
    }

    #[test]
    fn multi_font_woff2() {
        for &(name, path) in FONT_PATHS {
            let font_data = load_font(path);
            let groups = detect_groups(&font_data);
            let (plain, shadow) = groups[0].pairs[0];
            let result = obfuscate(
                plain,
                shadow,
                &font_data,
                &default_config(),
                &opts(false),
                &mut rng(),
            )
            .unwrap_or_else(|e| panic!("{name}/woff2: {e}"));

            assert!(result.woff2_bytes().is_some(), "{name}: no woff2");
            let woff2 = result.woff2_bytes().unwrap();
            assert_eq!(&woff2[..4], b"wOF2", "{name}: bad woff2 magic");
        }
    }
}

/// End-to-end checks of the generated outlines and tables.
#[cfg(test)]
mod output_tests {
    use super::*;
    use kurbo::{BezPath, PathEl, Shape};
    use rand::SeedableRng;
    use rand::rngs::StdRng;
    use skrifa::raw::types::Tag;

    fn font(name: &str) -> Vec<u8> {
        std::fs::read(format!("base-font/{name}")).unwrap()
    }

    fn options(harden: bool) -> Options {
        Options {
            only_ttf: true,
            harden,
            max_chars: crate::config::DEFAULT_MAX_CHARS,
        }
    }

    fn rng(seed: u64) -> StdRng {
        StdRng::seed_from_u64(seed)
    }

    /// Outline drawn for `c` by a font, as a renderer would see it.
    fn drawn(data: &[u8], c: char) -> BezPath {
        let font = FontRef::new(data).unwrap();
        let gid = font.charmap().map(c).unwrap();
        glyph_path(&font.outline_glyphs(), gid).unwrap()
    }

    fn points(path: &BezPath) -> Vec<kurbo::Point> {
        path.elements()
            .iter()
            .flat_map(|el| match *el {
                PathEl::MoveTo(p) | PathEl::LineTo(p) => vec![p],
                PathEl::QuadTo(a, b) => vec![a, b],
                PathEl::CurveTo(a, b, c) => vec![a, b, c],
                PathEl::ClosePath => vec![],
            })
            .collect()
    }

    fn commands(path: &BezPath) -> Vec<char> {
        path.elements()
            .iter()
            .map(|el| match el {
                PathEl::MoveTo(_) => 'M',
                PathEl::LineTo(_) => 'L',
                PathEl::QuadTo(..) => 'Q',
                PathEl::CurveTo(..) => 'C',
                PathEl::ClosePath => 'Z',
            })
            .collect()
    }

    /// Same drawing commands with coordinates equal up to integer rounding.
    fn assert_same_outline(a: &BezPath, b: &BezPath, what: &str) {
        assert_eq!(commands(a), commands(b), "{what}: commands");
        let (pa, pb) = (points(a), points(b));
        assert_eq!(pa.len(), pb.len(), "{what}: point count");
        for (x, y) in pa.iter().zip(&pb) {
            assert!(
                (x.x - y.x).abs() <= 1.0 && (x.y - y.y).abs() <= 1.0,
                "{what}: {x:?} vs {y:?}"
            );
        }
    }

    fn hmtx_of(data: &[u8], c: char) -> (u16, i16) {
        let font = FontRef::new(data).unwrap();
        let gid = font.charmap().map(c).unwrap();
        let hmtx = font.hmtx().unwrap();
        (hmtx.advance(gid).unwrap(), hmtx.side_bearing(gid).unwrap())
    }

    fn has_table(data: &[u8], tag: [u8; 4]) -> bool {
        FontRef::new(data)
            .unwrap()
            .table_data(Tag::new(&tag))
            .is_some()
    }

    #[test]
    fn unhardened_subset_reproduces_source_outlines() {
        for (name, plain, shadow) in [
            ("KaiGenGothicCN-Regular.ttf", "真好", "假的"),
            ("Roboto-Regular.ttf", "éÅ", "xy"),
            ("WenQuanYiMicroHei.ttf", "你好", "我的"),
            ("NotoSansJP-Regular.ttf", "日本", "語文"),
        ] {
            let data = font(name);
            let out = obfuscate(
                plain,
                shadow,
                &data,
                &FontConfig::default(),
                &options(false),
                &mut rng(1),
            )
            .unwrap();
            for (p, s) in plain.chars().zip(shadow.chars()) {
                assert_same_outline(
                    &drawn(&out.ttf, s),
                    &drawn(&data, p),
                    &format!("{name} {p}"),
                );
                assert_eq!(hmtx_of(&out.ttf, s).0, hmtx_of(&data, p).0);
            }
        }
    }

    #[test]
    fn hardened_subset_changes_outlines_but_not_appearance() {
        let data = font("KaiGenGothicCN-Regular.ttf");
        let out = obfuscate(
            "真好价格",
            "假的元角",
            &data,
            &FontConfig::default(),
            &options(true),
            &mut rng(2),
        )
        .unwrap();
        for (p, s) in "真好价格".chars().zip("假的元角".chars()) {
            let (original, hardened) = (drawn(&data, p), drawn(&out.ttf, s));
            assert_ne!(points(&original), points(&hardened), "{p} unchanged");
            let (a, b) = (original.bounding_box(), hardened.bounding_box());
            for (x, y) in [(a.x0, b.x0), (a.y0, b.y0), (a.x1, b.x1), (a.y1, b.y1)] {
                assert!((x - y).abs() < 20.0, "{p}: {a:?} vs {b:?}");
            }
            let (area_a, area_b) = (original.area().abs(), hardened.area().abs());
            assert!((area_a - area_b).abs() / area_a < 0.05, "{p}: area");
            let (advance, lsb) = hmtx_of(&out.ttf, s);
            assert_eq!(advance, hmtx_of(&data, p).0);
            assert_eq!(f64::from(lsb), b.x0.round(), "{p}: lsb must equal xMin");
        }
    }

    #[test]
    fn hardened_fonts_differ_per_request_and_hide_identity() {
        let data = font("KaiGenGothicCN-Regular.ttf");
        let run = |seed| {
            obfuscate(
                "真",
                "假",
                &data,
                &FontConfig::default(),
                &options(true),
                &mut rng(seed),
            )
            .unwrap()
            .ttf
        };
        let (a, b) = (run(1), run(2));
        assert_ne!(a, b);
        let text = String::from_utf8_lossy(&a);
        assert!(!text.contains("solarhell") && !text.contains("MyAwesomeFont"));
        let os2 = FontRef::new(&a).unwrap().os2().unwrap();
        assert_eq!(os2.ach_vend_id(), Tag::new(b"NONE"));
    }

    #[test]
    fn subset_tables_follow_source_and_glyphs() {
        let data = font("MiSans-Regular.ttf");
        let src = FontRef::new(&data).unwrap();
        let out = obfuscate(
            "真好",
            "假的",
            &data,
            &FontConfig::default(),
            &options(true),
            &mut rng(3),
        )
        .unwrap();
        let generated = FontRef::new(&out.ttf).unwrap();

        // Vertical metrics come from the source (an all-zero OS/2 clips text on Windows).
        let (s, g) = (src.os2().unwrap(), generated.os2().unwrap());
        assert_eq!(g.us_win_ascent(), s.us_win_ascent());
        assert_eq!(g.us_win_descent(), s.us_win_descent());
        assert_eq!(g.s_typo_ascender(), s.s_typo_ascender());
        assert_eq!(
            g.us_first_char_index(),
            u16::try_from(u32::from('假')).unwrap()
        );

        // TrueType outlines require maxp 1.0 (browsers reject 0.5).
        let maxp = generated.maxp().unwrap();
        assert!(maxp.max_points().is_some());
        let glyf = generated.glyf().unwrap();
        let loca = generated.loca(None).unwrap();
        let mut real_max = 0;
        for gid in 0..maxp.num_glyphs() {
            if let Ok(Some(skrifa::raw::tables::glyf::Glyph::Simple(g))) =
                loca.get_glyf(GlyphId::new(gid.into()), &glyf)
            {
                real_max = real_max.max(g.num_points());
            }
        }
        assert!(usize::from(maxp.max_points().unwrap()) >= real_max);

        // head/hhea extents cover the glyphs.
        let head = generated.head().unwrap();
        let hhea = generated.hhea().unwrap();
        let b = drawn(&out.ttf, '假').bounding_box();
        assert!(f64::from(head.y_max()) >= b.y1.floor());
        assert!(hhea.advance_width_max().to_u16() >= hmtx_of(&out.ttf, '假').0);
    }

    #[test]
    fn full_mode_keeps_composites_intact() {
        let data = font("Roboto-Regular.ttf");
        let out = obfuscate_full("ab", "xy", &data, &options(false), &mut rng(4)).unwrap();
        assert_same_outline(&drawn(&out.ttf, 'x'), &drawn(&data, 'a'), "x shows a");
        // Untouched composite glyphs are copied as they are.
        for c in "éàüÅ".chars() {
            assert_same_outline(&drawn(&out.ttf, c), &drawn(&data, c), &c.to_string());
        }
    }

    #[test]
    fn full_mode_composites_using_a_swapped_glyph_keep_their_shape() {
        // 'é' is built from the 'e' glyph; swapping 'e' must not change 'é'.
        let data = font("Roboto-Regular.ttf");
        let out = obfuscate_full("x", "e", &data, &options(false), &mut rng(5)).unwrap();
        assert_same_outline(&drawn(&out.ttf, 'e'), &drawn(&data, 'x'), "e shows x");
        for c in "éèêë".chars() {
            assert_same_outline(&drawn(&out.ttf, c), &drawn(&data, c), &c.to_string());
        }
    }

    #[test]
    fn full_mode_swaps_in_a_composite_glyph() {
        // The plain glyph is itself a composite.
        let data = font("Roboto-Regular.ttf");
        let out = obfuscate_full("é", "x", &data, &options(false), &mut rng(6)).unwrap();
        assert_same_outline(&drawn(&out.ttf, 'x'), &drawn(&data, 'é'), "x shows é");
    }

    #[test]
    fn full_mode_keeps_variations_consistent() {
        let roboto = font("Roboto-Regular.ttf");
        let out = obfuscate_full("ab", "xé", &roboto, &options(false), &mut rng(7)).unwrap();
        for tag in [*b"fvar", *b"gvar", *b"avar", *b"GSUB", *b"fpgm"] {
            assert!(
                has_table(&out.ttf, tag),
                "{}",
                String::from_utf8_lossy(&tag)
            );
        }
        assert!(!has_table(&out.ttf, *b"HVAR"));

        // At a non-default weight the swapped glyph must vary like the glyph it shows.
        let bold = |data: &[u8], c: char| {
            let f = FontRef::new(data).unwrap();
            let loc = f.axes().location([("wght", 700.0)]);
            let gid = f.charmap().map(c).unwrap();
            let mut pen = BoldPen::default();
            f.outline_glyphs()
                .get(gid)
                .unwrap()
                .draw(
                    skrifa::outline::DrawSettings::unhinted(
                        skrifa::instance::Size::unscaled(),
                        &loc,
                    ),
                    &mut pen,
                )
                .unwrap();
            pen.0
        };
        assert_eq!(bold(&out.ttf, 'x'), bold(&roboto, 'a'));
        assert_ne!(bold(&out.ttf, 'x'), bold(&roboto, 'x'));
        // 'é' (a composite) shows 'b'; the untouched 'c' keeps its own variations.
        assert_eq!(bold(&out.ttf, 'é'), bold(&roboto, 'b'));
        assert_eq!(bold(&out.ttf, 'c'), bold(&roboto, 'c'));
    }

    /// Records drawn coordinates (rounded) for comparisons at a location.
    #[derive(Default)]
    struct BoldPen(Vec<(f32, f32)>);

    impl skrifa::outline::OutlinePen for BoldPen {
        fn move_to(&mut self, x: f32, y: f32) {
            self.0.push((x.round(), y.round()));
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.0.push((x.round(), y.round()));
        }
        fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
            self.0.push((cx.round(), cy.round()));
            self.0.push((x.round(), y.round()));
        }
        fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, x: f32, y: f32) {
            self.0.push((x.round(), y.round()));
        }
        fn close(&mut self) {}
    }

    #[test]
    fn full_mode_drops_stale_tables() {
        let misans = font("MiSans-Regular.ttf");
        let out = obfuscate_full("真", "假", &misans, &options(false), &mut rng(8)).unwrap();
        assert!(!has_table(&out.ttf, *b"DSIG"));
    }

    #[test]
    fn full_mode_swaps_vertical_metrics() {
        let data = font("MiSans-Regular.ttf");
        let out = obfuscate_full("一", "鬱", &data, &options(false), &mut rng(9)).unwrap();
        let vmtx = |d: &[u8], c: char| {
            let f = FontRef::new(d).unwrap();
            let gid = f.charmap().map(c).unwrap();
            let v = f.vmtx().unwrap();
            (v.advance(gid).unwrap(), v.side_bearing(gid).unwrap())
        };
        assert_eq!(vmtx(&out.ttf, '鬱'), vmtx(&data, '一'));
    }

    #[test]
    fn full_mode_harden_changes_only_swapped_glyphs() {
        let data = font("KaiGenGothicCN-Regular.ttf");
        let out = obfuscate_full("真", "假", &data, &options(true), &mut rng(10)).unwrap();
        assert_ne!(points(&drawn(&out.ttf, '假')), points(&drawn(&data, '真')));
        assert_same_outline(&drawn(&out.ttf, '好'), &drawn(&data, '好'), "好 untouched");
        let os2 = FontRef::new(&out.ttf).unwrap().os2().unwrap();
        assert_eq!(os2.ach_vend_id(), Tag::new(b"NONE"));
    }

    #[test]
    fn side_bearings_keep_the_source_values() {
        for (name, plain, shadow) in [
            ("KaiGenGothicCN-Regular.ttf", "真好abc9", "假的wxyz"),
            ("Roboto-Regular.ttf", "abcé9", "vwxyz"),
            ("WenQuanYiMicroHei.ttf", "你好真", "我的假"),
        ] {
            let data = font(name);
            let out = obfuscate(
                plain,
                shadow,
                &data,
                &FontConfig::default(),
                &options(false),
                &mut rng(13),
            )
            .unwrap();
            for (p, s) in plain.chars().zip(shadow.chars()) {
                assert_eq!(hmtx_of(&out.ttf, s), hmtx_of(&data, p), "{name} {p}");
            }
        }
    }

    #[test]
    fn hhea_extents_match_hmtx() {
        let data = font("Roboto-Regular.ttf");
        let out = obfuscate_full("é", "x", &data, &options(true), &mut rng(14)).unwrap();
        let f = FontRef::new(&out.ttf).unwrap();
        let (hmtx, hhea) = (f.hmtx().unwrap(), f.hhea().unwrap());
        let (glyf, loca) = (f.glyf().unwrap(), f.loca(None).unwrap());
        let (mut min_lsb, mut min_rsb) = (i16::MAX, i16::MAX);
        for gid in (0..u32::from(f.maxp().unwrap().num_glyphs())).map(GlyphId::new) {
            let Ok(Some(g)) = loca.get_glyf(gid, &glyf) else {
                continue;
            };
            let lsb = hmtx.side_bearing(gid).unwrap();
            let width = g.x_max() - g.x_min();
            min_lsb = min_lsb.min(lsb);
            min_rsb = min_rsb.min(hmtx.advance(gid).unwrap().cast_signed() - lsb - width);
        }
        assert_eq!(hhea.min_left_side_bearing().to_i16(), min_lsb);
        assert_eq!(hhea.min_right_side_bearing().to_i16(), min_rsb);
    }

    #[test]
    fn vhea_extents_match_vmtx() {
        let data = font("MiSans-Regular.ttf");
        let out = obfuscate_full("真好", "假的", &data, &options(true), &mut rng(15)).unwrap();
        let f = FontRef::new(&out.ttf).unwrap();
        let (vmtx, vhea) = (f.vmtx().unwrap(), f.vhea().unwrap());
        let (glyf, loca) = (f.glyf().unwrap(), f.loca(None).unwrap());
        let mut min_tsb = i16::MAX;
        for gid in (0..u32::from(f.maxp().unwrap().num_glyphs())).map(GlyphId::new) {
            if let Ok(Some(_)) = loca.get_glyf(gid, &glyf) {
                min_tsb = min_tsb.min(vmtx.side_bearing(gid).unwrap());
            }
        }
        assert_eq!(vhea.min_top_side_bearing().to_i16(), min_tsb);
    }

    #[test]
    fn anonymized_full_font_keeps_names_used_by_fvar() {
        let data = font("Roboto-Regular.ttf");
        let out = obfuscate_full("a", "x", &data, &options(true), &mut rng(16)).unwrap();
        let f = FontRef::new(&out.ttf).unwrap();
        let name = f.name().unwrap();
        let ids: std::collections::HashSet<u16> = name
            .name_record()
            .iter()
            .map(|r| r.name_id().to_u16())
            .collect();
        let fvar = f.fvar().unwrap();
        for axis in fvar.axes().unwrap() {
            assert!(
                ids.contains(&axis.axis_name_id().to_u16()),
                "axis name missing"
            );
        }
        for instance in fvar.instances().unwrap().iter().flatten() {
            assert!(
                ids.contains(&instance.subfamily_name_id.to_u16()),
                "instance name missing"
            );
        }
        // The family itself is still anonymous.
        let family = name
            .name_record()
            .iter()
            .find(|r| r.name_id().to_u16() == 1)
            .map(|r| r.string(name.string_data()).unwrap().to_string())
            .unwrap();
        assert_ne!(family, "Roboto");
    }

    /// Writes fonts from every mode for representative base fonts into
    /// `$OTS_SAMPLES_DIR`; CI checks them with OTS, the sanitizer browsers use.
    #[test]
    #[ignore = "run explicitly by the CI OTS job"]
    fn write_ots_samples() {
        let dir = std::env::var("OTS_SAMPLES_DIR").expect("OTS_SAMPLES_DIR must be set");
        let dir = std::path::Path::new(&dir);
        std::fs::create_dir_all(dir).unwrap();
        let write = |name: &str, files: &FontFiles| {
            std::fs::write(dir.join(format!("{name}.ttf")), &files.ttf).unwrap();
            if let Some(woff2) = &files.woff2 {
                std::fs::write(dir.join(format!("{name}.woff2")), woff2).unwrap();
            }
        };
        // (font, plain, shadow, WOFF2 for keep_all — slow for large fonts)
        for (file, plain, shadow, full_woff2) in [
            (
                "KaiGenGothicCN-Regular.ttf",
                "真好价格9",
                "假的元角8",
                false,
            ),
            ("WenQuanYiMicroHei.ttf", "真好你9", "假的我8", true),
            ("Roboto-Regular.ttf", "éabc9", "xyzw8", true),
            ("MiSans-Regular.ttf", "真好价格9", "假的元角8", false),
        ] {
            let data = font(file);
            let stem = file.trim_end_matches(".ttf");
            for harden in [false, true] {
                let opts = Options {
                    only_ttf: false,
                    harden,
                    max_chars: crate::config::DEFAULT_MAX_CHARS,
                };
                let tag = if harden { "hardened" } else { "plain" };
                let names = FontConfig::default();
                let r = &mut rng(17);
                write(
                    &format!("{stem}.subset.{tag}"),
                    &obfuscate(plain, shadow, &data, &names, &opts, r).unwrap(),
                );
                write(
                    &format!("{stem}.plus.{tag}"),
                    &obfuscate_plus(plain, &data, &names, &opts, r)
                        .unwrap()
                        .files,
                );
                let full_opts = Options {
                    only_ttf: !full_woff2,
                    ..opts
                };
                write(
                    &format!("{stem}.full.{tag}"),
                    &obfuscate_full(plain, shadow, &data, &full_opts, r).unwrap(),
                );
            }
        }
    }

    #[test]
    fn char_limit_is_enforced() {
        let data = font("KaiGenGothicCN-Regular.ttf");
        let mut opts = options(false);
        opts.max_chars = 2;
        let err = obfuscate(
            "abc",
            "xyz",
            &data,
            &FontConfig::default(),
            &opts,
            &mut rng(11),
        )
        .unwrap_err();
        assert!(matches!(err, ObfuscateError::TooManyChars(2)));
    }

    #[test]
    fn plus_mode_never_exceeds_private_use_area() {
        let data = font("KaiGenGothicCN-Regular.ttf");
        let src = FontRef::new(&data).unwrap();
        let text: String = (0x4E00u32..0x9FFF)
            .filter_map(char::from_u32)
            .filter(|&c| src.charmap().map(c).is_some())
            .take(PUA_SIZE + 1)
            .collect();
        let mut opts = options(false);
        opts.max_chars = 100_000;
        let err =
            obfuscate_plus(&text, &data, &FontConfig::default(), &opts, &mut rng(12)).unwrap_err();
        assert!(matches!(err, ObfuscateError::TooManyChars(PUA_SIZE)));
    }
}
