//! Structure of generated subset fonts, for every bundled base font and every
//! language group it supports, with and without hardening.

mod common;

use std::collections::HashSet;

use common::*;
use font_obfuscator::{FontFiles, Options};
use skrifa::raw::tables::glyf::Glyph;
use skrifa::raw::types::GlyphId;
use skrifa::raw::{FontRef, TableProvider};

/// Checks a generated subset font against its source.
fn assert_valid_subset(ttf: &[u8], source: &[u8], glyph_count: usize, what: &str) {
    assert_eq!(&ttf[..4], &[0, 1, 0, 0], "{what}: TrueType sfVersion");
    let g = parse(ttf);
    let s = FontRef::new(source).unwrap();

    for (table, ok) in [
        ("head", g.head().is_ok()),
        ("hhea", g.hhea().is_ok()),
        ("hmtx", g.hmtx().is_ok()),
        ("maxp", g.maxp().is_ok()),
        ("OS/2", g.os2().is_ok()),
        ("cmap", g.cmap().is_ok()),
        ("glyf", g.glyf().is_ok()),
        ("loca", g.loca(None).is_ok()),
        ("post", g.post().is_ok()),
        ("name", g.name().is_ok()),
    ] {
        assert!(ok, "{what}: missing/invalid {table}");
    }
    let ids = name_ids(ttf);
    for id in [1, 2, 4, 6] {
        assert!(ids.contains(&id), "{what}: name ID {id} missing");
    }

    let (head, src_head) = (g.head().unwrap(), s.head().unwrap());
    assert_eq!(head.magic_number(), 0x5F0F_3CF5, "{what}: head magic");
    assert_eq!(head.units_per_em(), src_head.units_per_em(), "{what}: upm");

    // .notdef + one glyph per mapped character; maxp 1.0 for TrueType outlines.
    let maxp = g.maxp().unwrap();
    assert_eq!(
        usize::from(maxp.num_glyphs()),
        glyph_count + 1,
        "{what}: glyph count"
    );
    let (glyf, loca) = (g.glyf().unwrap(), g.loca(None).unwrap());
    let real_max_points = (0..maxp.num_glyphs())
        .filter_map(|i| match loca.get_glyf(GlyphId::new(i.into()), &glyf) {
            Ok(Some(Glyph::Simple(s))) => Some(s.num_points()),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let max_points = maxp.max_points().expect("maxp must be version 1.0");
    assert!(
        usize::from(max_points) >= real_max_points,
        "{what}: maxPoints"
    );

    // Metrics follow the source font.
    let (hhea, src_hhea) = (g.hhea().unwrap(), s.hhea().unwrap());
    assert_eq!(hhea.ascender(), src_hhea.ascender(), "{what}: ascender");
    assert_eq!(hhea.descender(), src_hhea.descender(), "{what}: descender");
    assert_eq!(
        usize::from(hhea.number_of_h_metrics()),
        g.hmtx().unwrap().h_metrics().len(),
        "{what}: hhea/hmtx"
    );
    let (os2, src_os2) = (g.os2().unwrap(), s.os2().unwrap());
    assert_eq!(
        os2.us_win_ascent(),
        src_os2.us_win_ascent(),
        "{what}: winAscent"
    );
    assert_eq!(
        os2.us_win_descent(),
        src_os2.us_win_descent(),
        "{what}: winDescent"
    );
    assert_eq!(
        os2.s_typo_ascender(),
        src_os2.s_typo_ascender(),
        "{what}: typoAscender"
    );
}

fn assert_woff2(files: &FontFiles, what: &str) {
    let woff2 = files
        .woff2
        .as_ref()
        .unwrap_or_else(|| panic!("{what}: no WOFF2"));
    assert_eq!(&woff2[..4], b"wOF2", "{what}: WOFF2 signature");
    assert!(woff2.len() < files.ttf.len(), "{what}: WOFF2 not smaller");
}

fn unique(text: &str) -> HashSet<char> {
    text.chars().collect()
}

#[test]
fn standard_mode_for_every_font_and_script() {
    for name in ALL_FONTS {
        let data = font(name);
        let o = obfuscator(&data);
        for group in groups(&data) {
            for &(p, s) in group.pairs {
                for opts in [plain(true), hardened(true)] {
                    let what = format!("{name}/{}/{p} harden={}", group.label, opts.harden);
                    let out = o.obfuscate(p, s, &opts, &mut rng(1)).unwrap();
                    assert_valid_subset(&out.ttf, &data, unique(p).len(), &what);
                    for c in s.chars() {
                        assert!(maps(&out.ttf, c), "{what}: shadow {c} unmapped");
                    }
                    for c in unique(p).difference(&unique(s)) {
                        assert!(!maps(&out.ttf, *c), "{what}: plain {c} leaked");
                    }
                    assert!(out.woff2.is_none(), "{what}: only_ttf ignored");
                }
            }
        }
    }
}

#[test]
fn plus_mode_for_every_font_and_script() {
    for name in ALL_FONTS {
        let data = font(name);
        let o = obfuscator(&data);
        for group in groups(&data) {
            for &input in group.plus_inputs {
                for opts in [plain(true), hardened(true)] {
                    let what = format!("{name}/{}/{input} harden={}", group.label, opts.harden);
                    let out = o.obfuscate_plus(input, &opts, &mut rng(2)).unwrap();
                    let chars = unique(input);
                    assert_valid_subset(&out.files.ttf, &data, chars.len(), &what);
                    assert_eq!(out.html_entities.len(), chars.len(), "{what}: entities");
                    for c in &chars {
                        let entity = &out.html_entities[&c.to_string()];
                        let cp = u32::from_str_radix(entity.trim_start_matches("&#x"), 16).unwrap();
                        assert!((0xE000..=0xF8FF).contains(&cp), "{what}: {entity} not PUA");
                        assert!(
                            maps(&out.files.ttf, char::from_u32(cp).unwrap()),
                            "{what}: {entity}"
                        );
                        assert!(!maps(&out.files.ttf, *c), "{what}: plain {c} leaked");
                    }
                }
            }
        }
    }
}

#[test]
fn woff2_for_every_font() {
    for name in ALL_FONTS {
        let data = font(name);
        let o = obfuscator(&data);
        let (p, s) = groups(&data)[0].pairs[0];
        let opts = Options {
            only_ttf: false,
            ..Options::default()
        };
        assert_woff2(&o.obfuscate(p, s, &opts, &mut rng(3)).unwrap(), name);
        assert_woff2(
            &o.obfuscate_plus(p, &opts, &mut rng(3)).unwrap().files,
            name,
        );
    }
}

#[test]
fn duplicate_characters_get_one_glyph() {
    let data = font("KaiGenGothicCN-Regular.ttf");
    let out = obfuscator(&data)
        .obfuscate_plus("aabbcc", &plain(true), &mut rng(4))
        .unwrap();
    assert_eq!(out.html_entities.len(), 3);
    assert_eq!(parse(&out.files.ttf).maxp().unwrap().num_glyphs(), 4);
}
