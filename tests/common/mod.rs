//! Shared fixtures and font inspection helpers for the integration tests.
#![allow(dead_code)]

use font_obfuscator::{FontConfig, Obfuscator, Options};
use kurbo::{BezPath, PathEl, Point};
use rand::SeedableRng;
use rand::rngs::StdRng;
use skrifa::MetadataProvider;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::types::{GlyphId, Tag};
use skrifa::raw::{FontRef, TableProvider};

/// Every bundled base font.
pub const ALL_FONTS: [&str; 9] = [
    "KaiGenGothicCN-Regular.ttf",
    "Roboto-Regular.ttf",
    "NotoSansJP-Regular.ttf",
    "NotoSansKR-Regular.ttf",
    "NotoSansCJKsc-Regular.ttf",
    "WenQuanYiMicroHei.ttf",
    "Alibaba-PuHuiTi-Regular.ttf",
    "OPPOSans-R.ttf",
    "MiSans-Regular.ttf",
];

/// A script with sample (plain, shadow) pairs. A font is tested with every
/// group whose probe character it maps, so adding a font needs no other edit.
pub struct LangGroup {
    pub label: &'static str,
    pub probe: char,
    pub pairs: &'static [(&'static str, &'static str)],
    pub plus_inputs: &'static [&'static str],
}

pub const LANG_GROUPS: &[LangGroup] = &[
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

/// The language groups a font supports.
pub fn groups(data: &[u8]) -> Vec<&'static LangGroup> {
    let font = FontRef::new(data).unwrap();
    let charmap = font.charmap();
    let found: Vec<_> = LANG_GROUPS
        .iter()
        .filter(|g| charmap.map(g.probe).is_some())
        .collect();
    assert!(!found.is_empty(), "font supports no test language group");
    found
}

pub fn font(name: &str) -> Vec<u8> {
    std::fs::read(format!("base-font/{name}"))
        .unwrap_or_else(|e| panic!("base-font/{name}: {e} (run from the project root)"))
}

pub fn obfuscator(data: &[u8]) -> Obfuscator {
    Obfuscator::new(data.to_vec(), FontConfig::default()).unwrap()
}

/// Deterministic outlines (no hardening).
pub fn plain(only_ttf: bool) -> Options {
    Options {
        only_ttf,
        harden: false,
        ..Options::default()
    }
}

pub fn hardened(only_ttf: bool) -> Options {
    Options {
        only_ttf,
        harden: true,
        ..Options::default()
    }
}

pub fn rng(seed: u64) -> StdRng {
    StdRng::seed_from_u64(seed)
}

pub fn parse(data: &[u8]) -> FontRef<'_> {
    FontRef::new(data).expect("generated font must parse")
}

pub fn gid(data: &[u8], c: char) -> Option<GlyphId> {
    parse(data).charmap().map(c)
}

pub fn maps(data: &[u8], c: char) -> bool {
    gid(data, c).is_some()
}

/// Advance width and left side bearing of the glyph for `c`.
pub fn hmtx_of(data: &[u8], c: char) -> (u16, i16) {
    let f = parse(data);
    let g = f.charmap().map(c).unwrap();
    let hmtx = f.hmtx().unwrap();
    (hmtx.advance(g).unwrap(), hmtx.side_bearing(g).unwrap())
}

pub fn has_table(data: &[u8], tag: [u8; 4]) -> bool {
    parse(data).table_data(Tag::new(&tag)).is_some()
}

pub fn name_ids(data: &[u8]) -> Vec<u16> {
    let name = parse(data).name().unwrap();
    name.name_record()
        .iter()
        .map(|r| r.name_id().to_u16())
        .collect()
}

/// The first string for a name ID.
pub fn name_string(data: &[u8], id: u16) -> Option<String> {
    let name = parse(data).name().unwrap();
    name.name_record()
        .iter()
        .find(|r| r.name_id().to_u16() == id)
        .and_then(|r| r.string(name.string_data()).ok())
        .map(|s| s.to_string())
}

pub fn family_name(data: &[u8]) -> String {
    let name = parse(data).name().unwrap();
    name.name_record()
        .iter()
        .find(|r| r.name_id().to_u16() == 1)
        .map(|r| r.string(name.string_data()).unwrap().to_string())
        .unwrap()
}

#[derive(Default)]
struct PathPen(BezPath);

impl OutlinePen for PathPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to((f64::from(x), f64::from(y)));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to((f64::from(x), f64::from(y)));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.0
            .quad_to((f64::from(cx), f64::from(cy)), (f64::from(x), f64::from(y)));
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.0.curve_to(
            (f64::from(cx0), f64::from(cy0)),
            (f64::from(cx1), f64::from(cy1)),
            (f64::from(x), f64::from(y)),
        );
    }
    fn close(&mut self) {
        self.0.close_path();
    }
}

/// The outline a renderer draws for `c` at the default location.
pub fn drawn(data: &[u8], c: char) -> BezPath {
    drawn_at(data, c, LocationRef::default())
}

/// The outline drawn for `c` at a variation location.
pub fn drawn_at(data: &[u8], c: char, location: LocationRef) -> BezPath {
    let f = parse(data);
    let g = f.charmap().map(c).unwrap();
    let mut pen = PathPen::default();
    f.outline_glyphs()
        .get(g)
        .unwrap()
        .draw(DrawSettings::unhinted(Size::unscaled(), location), &mut pen)
        .unwrap();
    // A trailing line back to the start is implied by the close.
    normalize(&pen.0)
}

fn normalize(path: &BezPath) -> BezPath {
    let els = path.elements();
    let mut out = BezPath::new();
    let mut start = None;
    for (i, el) in els.iter().enumerate() {
        match *el {
            PathEl::MoveTo(p) => start = Some(p),
            PathEl::LineTo(p)
                if Some(p) == start && matches!(els.get(i + 1), Some(PathEl::ClosePath)) =>
            {
                continue;
            }
            _ => {}
        }
        out.push(*el);
    }
    out
}

pub fn points(path: &BezPath) -> Vec<Point> {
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

pub fn commands(path: &BezPath) -> Vec<char> {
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
pub fn assert_same_outline(a: &BezPath, b: &BezPath, what: &str) {
    assert_eq!(commands(a), commands(b), "{what}: commands");
    for (x, y) in points(a).iter().zip(points(b).iter()) {
        assert!(
            (x.x - y.x).abs() <= 1.0 && (x.y - y.y).abs() <= 1.0,
            "{what}: {x:?} vs {y:?}"
        );
    }
}
