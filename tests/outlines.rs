//! Outlines and metrics of generated subset fonts.

mod common;

use common::*;
use kurbo::Shape;
use skrifa::raw::TableProvider;
use skrifa::raw::types::Tag;

#[test]
fn unhardened_fonts_reproduce_source_outlines_and_metrics() {
    for (name, plain_text, shadow_text) in [
        ("KaiGenGothicCN-Regular.ttf", "真好abc9", "假的wxyz"),
        // composite glyphs
        ("Roboto-Regular.ttf", "éÅabc9", "vwxyz8"),
        ("WenQuanYiMicroHei.ttf", "你好真", "我的假"),
        // variable font: default instance
        ("NotoSansJP-Regular.ttf", "日本", "語文"),
    ] {
        let data = font(name);
        let out = obfuscator(&data)
            .obfuscate(plain_text, shadow_text, &plain(true), &mut rng(1))
            .unwrap();
        for (p, s) in plain_text.chars().zip(shadow_text.chars()) {
            let what = format!("{name} {p}");
            assert_same_outline(&drawn(&out.ttf, s), &drawn(&data, p), &what);
            assert_eq!(hmtx_of(&out.ttf, s), hmtx_of(&data, p), "{what}: hmtx");
        }
    }
}

#[test]
fn hardened_outlines_change_but_look_the_same() {
    let data = font("KaiGenGothicCN-Regular.ttf");
    let out = obfuscator(&data)
        .obfuscate("真好价格", "假的元角", &hardened(true), &mut rng(2))
        .unwrap();
    for (p, s) in "真好价格".chars().zip("假的元角".chars()) {
        let (original, generated) = (drawn(&data, p), drawn(&out.ttf, s));
        assert_ne!(points(&original), points(&generated), "{p} unchanged");
        let (a, b) = (original.bounding_box(), generated.bounding_box());
        for (x, y) in [(a.x0, b.x0), (a.y0, b.y0), (a.x1, b.x1), (a.y1, b.y1)] {
            assert!((x - y).abs() < 20.0, "{p}: {a:?} vs {b:?}");
        }
        let (area_a, area_b) = (original.area().abs(), generated.area().abs());
        assert!((area_a - area_b).abs() / area_a < 0.05, "{p}: area");
        let (advance, lsb) = hmtx_of(&out.ttf, s);
        assert_eq!(advance, hmtx_of(&data, p).0, "{p}: advance");
        // KaiGen's lsb equals xMin, so it follows the new outline.
        assert_eq!(f64::from(lsb), b.x0.round(), "{p}: lsb");
    }
}

#[test]
fn hardened_fonts_differ_per_request_and_hide_identity() {
    let data = font("KaiGenGothicCN-Regular.ttf");
    let o = obfuscator(&data);
    let run = |seed| {
        o.obfuscate("真", "假", &hardened(true), &mut rng(seed))
            .unwrap()
            .ttf
    };
    let (a, b) = (run(1), run(2));
    assert_ne!(a, b);
    let text = String::from_utf8_lossy(&a);
    assert!(!text.contains("solarhell") && !text.contains("MyAwesomeFont"));
    assert_eq!(parse(&a).os2().unwrap().ach_vend_id(), Tag::new(b"NONE"));
    assert_ne!(family_name(&a), family_name(&b));
}

#[test]
fn unhardened_fonts_use_the_configured_names() {
    let data = font("KaiGenGothicCN-Regular.ttf");
    let out = obfuscator(&data)
        .obfuscate("真", "假", &plain(true), &mut rng(3))
        .unwrap();
    assert_eq!(family_name(&out.ttf), "MyAwesomeFont");
}

#[test]
fn head_and_hhea_cover_the_glyphs() {
    let data = font("MiSans-Regular.ttf");
    let out = obfuscator(&data)
        .obfuscate("真好", "假的", &hardened(true), &mut rng(4))
        .unwrap();
    let f = parse(&out.ttf);
    let (head, hhea) = (f.head().unwrap(), f.hhea().unwrap());
    let b = drawn(&out.ttf, '假').bounding_box();
    assert!(f64::from(head.y_max()) >= b.y1.floor());
    assert!(f64::from(head.x_min()) <= b.x0.ceil());
    assert!(hhea.advance_width_max().to_u16() >= hmtx_of(&out.ttf, '假').0);
    assert_eq!(
        f.os2().unwrap().us_first_char_index(),
        u16::try_from(u32::from('假')).unwrap()
    );
}
