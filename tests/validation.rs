//! Input validation of every mode, and base font validation at load time.

mod common;

use common::*;
use font_obfuscator::{FontConfig, ObfuscateError, Obfuscator, Options, PUA_SIZE};

/// Runs the plain/shadow modes (standard and `keep_all`) on one input.
fn both_pair_modes(
    o: &Obfuscator,
    plain_text: &str,
    shadow_text: &str,
    opts: &Options,
) -> [Result<(), ObfuscateError>; 2] {
    [
        o.obfuscate(plain_text, shadow_text, opts, &mut rng(1))
            .map(drop),
        o.obfuscate_full(plain_text, shadow_text, opts, &mut rng(1))
            .map(drop),
    ]
}

fn kaigen() -> Obfuscator {
    obfuscator(&font("KaiGenGothicCN-Regular.ttf"))
}

/// An invalid input and a check that the error is the expected one.
type Case = (&'static str, &'static str, fn(&ObfuscateError) -> bool);

#[test]
fn pair_modes_reject_invalid_input() {
    let o = kaigen();
    let opts = plain(true);
    let cases: [Case; 6] = [
        ("hello world", "abcdefghijk", |e| {
            matches!(e, ObfuscateError::HasWhitespace)
        }),
        ("helloworld", "abcde fghij", |e| {
            matches!(e, ObfuscateError::HasWhitespace)
        }),
        ("hello😀", "abcdef", |e| {
            matches!(e, ObfuscateError::HasEmoji)
        }),
        ("abc", "abc", |e| matches!(e, ObfuscateError::SameText)),
        ("abc", "de", |e| matches!(e, ObfuscateError::LengthMismatch)),
        ("\u{10FFFD}", "a", |e| {
            matches!(e, ObfuscateError::MissingChar(_))
        }),
    ];
    for (plain_text, shadow_text, expected) in cases {
        for result in both_pair_modes(&o, plain_text, shadow_text, &opts) {
            let err = result.expect_err(plain_text);
            assert!(expected(&err), "{plain_text}/{shadow_text}: {err:?}");
            assert!(err.is_client_error(), "{err:?} must be a client error");
        }
    }
}

#[test]
fn duplicates_are_removed_before_length_check() {
    // "aabb" → "ab" and "xxyy" → "xy" have the same length.
    let o = kaigen();
    for result in both_pair_modes(&o, "aabb", "xxyy", &plain(true)) {
        result.unwrap();
    }
}

#[test]
fn char_limit_applies_to_every_mode() {
    let o = kaigen();
    let opts = Options {
        max_chars: 2,
        ..plain(true)
    };
    for result in both_pair_modes(&o, "abc", "xyz", &opts) {
        assert!(matches!(result, Err(ObfuscateError::TooManyChars(2))));
    }
    let err = o.obfuscate_plus("abc", &opts, &mut rng(1)).unwrap_err();
    assert!(matches!(err, ObfuscateError::TooManyChars(2)));
}

#[test]
fn plus_mode_rejects_invalid_input() {
    let o = kaigen();
    let opts = plain(true);
    let err = o
        .obfuscate_plus("hello world", &opts, &mut rng(1))
        .unwrap_err();
    assert!(matches!(err, ObfuscateError::HasWhitespace));
    let err = o.obfuscate_plus("hello😀", &opts, &mut rng(1)).unwrap_err();
    assert!(matches!(err, ObfuscateError::HasEmoji));
}

#[test]
fn plus_mode_never_exceeds_private_use_area() {
    let data = font("KaiGenGothicCN-Regular.ttf");
    let text: String = (0x4E00u32..0x9FFF)
        .filter_map(char::from_u32)
        .filter(|&c| maps(&data, c))
        .take(PUA_SIZE + 1)
        .collect();
    let opts = Options {
        max_chars: 100_000,
        ..plain(true)
    };
    let err = obfuscator(&data)
        .obfuscate_plus(&text, &opts, &mut rng(1))
        .unwrap_err();
    assert!(matches!(err, ObfuscateError::TooManyChars(PUA_SIZE)));
}

#[test]
fn every_bundled_base_font_loads() {
    for name in ALL_FONTS {
        Obfuscator::new(font(name), FontConfig::default())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn unusable_base_fonts_are_rejected_at_load() {
    let err = Obfuscator::new(b"not a font".to_vec(), FontConfig::default()).unwrap_err();
    assert!(!err.is_client_error());

    // A parseable font without outlines.
    let mut builder = write_fonts::FontBuilder::new();
    builder
        .add_table(&write_fonts::tables::maxp::Maxp::new(1))
        .unwrap();
    assert!(Obfuscator::new(builder.build(), FontConfig::default()).is_err());
}

/// A small valid font (3 glyphs) with one table replaced by raw bytes.
fn with_table(tag: [u8; 4], bytes: Vec<u8>) -> Vec<u8> {
    use skrifa::raw::FontRef;
    use skrifa::raw::types::Tag;
    let base = obfuscator(&font("KaiGenGothicCN-Regular.ttf"))
        .obfuscate("真好", "假的", &plain(true), &mut rng(1))
        .unwrap()
        .ttf;
    let src = FontRef::new(&base).unwrap();
    let mut builder = write_fonts::FontBuilder::new();
    builder.add_raw(Tag::new(&tag), bytes);
    for record in src.table_directory().table_records() {
        if record.tag() != Tag::new(&tag) {
            let data = src.table_data(record.tag()).unwrap();
            builder.add_raw(record.tag(), data.as_bytes().to_vec());
        }
    }
    builder.build()
}

/// A small valid font whose cmap is replaced by `mappings`.
fn with_cmap(mappings: &[(char, u32)]) -> Vec<u8> {
    use skrifa::raw::types::GlyphId;
    let cmap = write_fonts::tables::cmap::Cmap::from_mappings(
        mappings.iter().map(|&(c, g)| (c, GlyphId::new(g))),
    )
    .unwrap();
    with_table(*b"cmap", write_fonts::dump_table(&cmap).unwrap())
}

#[test]
fn fonts_with_a_damaged_table_are_rejected_at_load() {
    assert!(Obfuscator::new(with_table(*b"cmap", Vec::new()), FontConfig::default()).is_err());
    for tag in [*b"OS/2", *b"post", *b"name", *b"hhea"] {
        let data = with_table(tag, vec![0]);
        assert!(
            Obfuscator::new(data, FontConfig::default()).is_err(),
            "damaged {} accepted",
            String::from_utf8_lossy(&tag)
        );
    }
}

#[test]
fn characters_mapped_to_missing_glyphs_count_as_missing() {
    // 'z' points past the last glyph (the font has 3).
    let data = with_cmap(&[('假', 1), ('的', 2), ('z', 99)]);
    let o = Obfuscator::new(data, FontConfig::default()).unwrap();
    let err = o
        .obfuscate("z", "假", &plain(true), &mut rng(1))
        .unwrap_err();
    assert!(matches!(err, ObfuscateError::MissingChar('z')), "{err:?}");
    let err = o
        .obfuscate_plus("z", &plain(true), &mut rng(1))
        .unwrap_err();
    assert!(matches!(err, ObfuscateError::MissingChar('z')), "{err:?}");
}

#[test]
fn fonts_without_any_usable_mapping_are_rejected_at_load() {
    let data = with_cmap(&[('z', 99)]);
    assert!(Obfuscator::new(data, FontConfig::default()).is_err());
}
