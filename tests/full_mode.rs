//! `keep_all` mode: the whole base font with some glyphs replaced.

mod common;

use common::*;
use font_obfuscator::{FontConfig, ObfuscateError, Obfuscator};
use skrifa::MetadataProvider;
use skrifa::raw::TableProvider;
use skrifa::raw::types::{GlyphId, Tag};

fn full(name: &str, plain_text: &str, shadow_text: &str, harden: bool) -> (Vec<u8>, Vec<u8>) {
    let data = font(name);
    let opts = if harden { hardened(true) } else { plain(true) };
    let out = obfuscator(&data)
        .obfuscate_full(plain_text, shadow_text, &opts, &mut rng(1))
        .unwrap();
    (data, out.ttf)
}

#[test]
fn keeps_every_glyph_and_character() {
    let (data, ttf) = full("KaiGenGothicCN-Regular.ttf", "真好", "假的", false);
    let (src, out) = (parse(&data), parse(&ttf));
    assert_eq!(
        out.maxp().unwrap().num_glyphs(),
        src.maxp().unwrap().num_glyphs()
    );
    for c in "a0好真假的".chars() {
        assert_eq!(gid(&ttf, c), gid(&data, c), "{c}: cmap changed");
    }
    assert_same_outline(&drawn(&ttf, '假'), &drawn(&data, '真'), "假 shows 真");
    assert_same_outline(&drawn(&ttf, 'a'), &drawn(&data, 'a'), "a untouched");
}

#[test]
fn produces_woff2() {
    let data = font("Roboto-Regular.ttf");
    let opts = font_obfuscator::Options {
        harden: false,
        ..Default::default()
    };
    let out = obfuscator(&data)
        .obfuscate_full("ab", "xy", &opts, &mut rng(1))
        .unwrap();
    assert_eq!(&out.woff2.unwrap()[..4], b"wOF2");
}

#[test]
fn untouched_composites_are_copied() {
    let (data, ttf) = full("Roboto-Regular.ttf", "ab", "xy", false);
    assert_same_outline(&drawn(&ttf, 'x'), &drawn(&data, 'a'), "x shows a");
    for c in "éàüÅ".chars() {
        assert_same_outline(&drawn(&ttf, c), &drawn(&data, c), &c.to_string());
    }
}

#[test]
fn composites_using_a_replaced_glyph_keep_their_shape() {
    // 'é' is built from the 'e' glyph; replacing 'e' must not change 'é'.
    let (data, ttf) = full("Roboto-Regular.ttf", "x", "e", false);
    assert_same_outline(&drawn(&ttf, 'e'), &drawn(&data, 'x'), "e shows x");
    for c in "éèêë".chars() {
        assert_same_outline(&drawn(&ttf, c), &drawn(&data, c), &c.to_string());
    }
}

#[test]
fn a_composite_can_be_swapped_in() {
    let (data, ttf) = full("Roboto-Regular.ttf", "é", "x", false);
    assert_same_outline(&drawn(&ttf, 'x'), &drawn(&data, 'é'), "x shows é");
}

#[test]
fn variable_fonts_stay_consistent() {
    let (data, ttf) = full("Roboto-Regular.ttf", "ab", "xé", false);
    for tag in [*b"fvar", *b"gvar", *b"avar", *b"GSUB", *b"fpgm"] {
        assert!(has_table(&ttf, tag), "{}", String::from_utf8_lossy(&tag));
    }
    assert!(!has_table(&ttf, *b"HVAR"));

    // At a non-default weight a replaced glyph varies like the glyph it shows.
    let bold = |d: &[u8], c: char| {
        let location = parse(d).axes().location([("wght", 700.0)]);
        points(&drawn_at(d, c, (&location).into()))
    };
    assert_eq!(bold(&ttf, 'x'), bold(&data, 'a'));
    assert_ne!(bold(&ttf, 'x'), bold(&data, 'x'));
    assert_eq!(bold(&ttf, 'é'), bold(&data, 'b'));
    assert_eq!(bold(&ttf, 'c'), bold(&data, 'c'));
}

#[test]
fn stale_tables_are_dropped() {
    let (_, ttf) = full("MiSans-Regular.ttf", "真", "假", false);
    assert!(!has_table(&ttf, *b"DSIG"));
}

fn vmtx_of(d: &[u8], c: char) -> (u16, i16) {
    let f = parse(d);
    let v = f.vmtx().unwrap();
    let g = f.charmap().map(c).unwrap();
    (v.advance(g).unwrap(), v.side_bearing(g).unwrap())
}

#[test]
fn vertical_metrics_follow_the_shown_glyph() {
    let (data, ttf) = full("MiSans-Regular.ttf", "一", "鬱", false);
    assert_eq!(vmtx_of(&ttf, '鬱'), vmtx_of(&data, '一'));
}

#[test]
fn vhea_matches_vmtx_after_hardening() {
    let (data, ttf) = full("MiSans-Regular.ttf", "一", "鬱", true);
    // The advance follows the shown glyph; the hardened outline may shift tsb.
    assert_eq!(vmtx_of(&ttf, '鬱').0, vmtx_of(&data, '一').0);

    let f = parse(&ttf);
    let (vmtx, vhea) = (f.vmtx().unwrap(), f.vhea().unwrap());
    let (glyf, loca) = (f.glyf().unwrap(), f.loca(None).unwrap());
    let min_tsb = (0..u32::from(f.maxp().unwrap().num_glyphs()))
        .map(GlyphId::new)
        .filter(|&g| matches!(loca.get_glyf(g, &glyf), Ok(Some(_))))
        .map(|g| vmtx.side_bearing(g).unwrap())
        .min()
        .unwrap();
    assert_eq!(vhea.min_top_side_bearing().to_i16(), min_tsb);
}

#[test]
fn hhea_extents_match_hmtx() {
    let (_, ttf) = full("Roboto-Regular.ttf", "é", "x", true);
    let f = parse(&ttf);
    let (hmtx, hhea) = (f.hmtx().unwrap(), f.hhea().unwrap());
    let (glyf, loca) = (f.glyf().unwrap(), f.loca(None).unwrap());
    let (mut min_lsb, mut min_rsb) = (i16::MAX, i16::MAX);
    for g in (0..u32::from(f.maxp().unwrap().num_glyphs())).map(GlyphId::new) {
        let Ok(Some(glyph)) = loca.get_glyf(g, &glyf) else {
            continue;
        };
        let lsb = hmtx.side_bearing(g).unwrap();
        let width = glyph.x_max() - glyph.x_min();
        min_lsb = min_lsb.min(lsb);
        min_rsb = min_rsb.min(hmtx.advance(g).unwrap().cast_signed() - lsb - width);
    }
    assert_eq!(hhea.min_left_side_bearing().to_i16(), min_lsb);
    assert_eq!(hhea.min_right_side_bearing().to_i16(), min_rsb);
}

#[test]
fn hardening_changes_only_replaced_glyphs() {
    let (data, ttf) = full("KaiGenGothicCN-Regular.ttf", "真", "假", true);
    assert_ne!(points(&drawn(&ttf, '假')), points(&drawn(&data, '真')));
    assert_same_outline(&drawn(&ttf, '好'), &drawn(&data, '好'), "好 untouched");
    assert_eq!(parse(&ttf).os2().unwrap().ach_vend_id(), Tag::new(b"NONE"));
    // maxZones of KaiGen (0) is corrected.
    assert_eq!(parse(&ttf).maxp().unwrap().max_zones(), Some(1));
}

#[test]
fn a_seed_reproduces_the_same_font() {
    // Glyph replacement must not depend on hash iteration order.
    let data = font("Roboto-Regular.ttf");
    let o = obfuscator(&data);
    let run = || {
        o.obfuscate_full("éabc9", "xyzw8", &hardened(true), &mut rng(7))
            .unwrap()
            .ttf
    };
    let first = run();
    for _ in 0..5 {
        assert!(run() == first, "same seed, different font");
    }
}

#[test]
fn unhardened_full_fonts_carry_the_configured_names() {
    let data = font("Roboto-Regular.ttf");
    let names = FontConfig {
        family_name: "Custom Family".into(),
        ..FontConfig::default()
    };
    let out = Obfuscator::new(data, names)
        .unwrap()
        .obfuscate_full("a", "x", &plain(true), &mut rng(1))
        .unwrap();
    assert_eq!(family_name(&out.ttf), "Custom Family");
    assert_eq!(
        name_string(&out.ttf, 6).as_deref(),
        Some("CustomFamily-Regular")
    );
}

/// Name IDs referenced by `fvar` and `STAT`.
fn referenced_ids(data: &[u8]) -> Vec<u16> {
    let f = parse(data);
    let mut ids = Vec::new();
    if let Ok(fvar) = f.fvar() {
        ids.extend(
            fvar.axes()
                .unwrap()
                .iter()
                .map(|a| a.axis_name_id().to_u16()),
        );
        for i in fvar.instances().unwrap().iter().flatten() {
            ids.push(i.subfamily_name_id.to_u16());
            ids.extend(
                i.post_script_name_id
                    .map(skrifa::raw::types::NameId::to_u16),
            );
        }
    }
    if let Ok(stat) = f.stat() {
        ids.extend(
            stat.design_axes()
                .unwrap()
                .iter()
                .map(|a| a.axis_name_id().to_u16()),
        );
        if let Some(Ok(values)) = stat.offset_to_axis_values() {
            ids.extend(
                values
                    .axis_values()
                    .iter()
                    .flatten()
                    .map(|v| v.value_name_id().to_u16()),
            );
        }
        ids.extend(
            stat.elided_fallback_name_id()
                .map(skrifa::raw::types::NameId::to_u16),
        );
    }
    ids
}

#[test]
fn names_referenced_by_kept_tables_resolve_and_hide_the_base_family() {
    for name in [
        "Roboto-Regular.ttf",
        "NotoSansJP-Regular.ttf",
        "NotoSansKR-Regular.ttf",
    ] {
        let data = font(name);
        let base_family = family_name(&data);
        let o = obfuscator(&data);
        for opts in [plain(true), hardened(true)] {
            let what = format!("{name} harden={}", opts.harden);
            let ttf = o.obfuscate_full("a", "x", &opts, &mut rng(1)).unwrap().ttf;
            let ids = name_ids(&ttf);
            let referenced = referenced_ids(&ttf);
            assert!(
                !referenced.is_empty(),
                "{what}: variable font without references"
            );
            for id in referenced {
                assert!(
                    ids.contains(&id),
                    "{what}: name ID {id} referenced but missing"
                );
            }
            for id in ids {
                let value = name_string(&ttf, id).unwrap_or_default();
                for family in [base_family.clone(), base_family.replace(' ', "")] {
                    assert!(
                        !value.contains(&family),
                        "{what}: ID {id} {value:?} leaks {family:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn shadow_characters_sharing_a_glyph_are_rejected() {
    // Find two characters the base font draws with the same glyph.
    let data = font("KaiGenGothicCN-Regular.ttf");
    let f = parse(&data);
    let mut seen = std::collections::HashMap::new();
    let (first, second) = f
        .charmap()
        .mappings()
        .filter_map(|(cp, g)| char::from_u32(cp).map(|c| (c, g)))
        .filter(|&(c, _)| c.is_alphanumeric())
        .find_map(|(c, g)| seen.insert(g, c).map(|other| (other, c)))
        .expect("KaiGen maps some characters to a shared glyph");
    let err = obfuscator(&data)
        .obfuscate_full(
            "真好",
            &format!("{first}{second}"),
            &plain(true),
            &mut rng(1),
        )
        .unwrap_err();
    assert!(
        matches!(err, ObfuscateError::SharedShadowGlyph(a, b) if a == first && b == second),
        "{err:?}"
    );
    assert!(err.is_client_error());
}

#[test]
fn anonymized_fonts_keep_names_used_by_fvar() {
    let (_, ttf) = full("Roboto-Regular.ttf", "a", "x", true);
    let ids = name_ids(&ttf);
    let fvar = parse(&ttf).fvar().unwrap();
    for axis in fvar.axes().unwrap() {
        assert!(ids.contains(&axis.axis_name_id().to_u16()), "axis name");
    }
    for instance in fvar.instances().unwrap().iter().flatten() {
        assert!(
            ids.contains(&instance.subfamily_name_id.to_u16()),
            "instance name"
        );
    }
    assert_ne!(family_name(&ttf), "Roboto");
}
