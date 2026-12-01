//! Glyph outlines: extraction from a source font and conversion back into
//! TrueType `glyf` glyphs.
//!
//! Outlines are read with skrifa, which resolves composite glyphs (including
//! component transforms and point-matched anchors) and applies the default
//! instance of variable fonts. The result is a plain [`BezPath`] in font
//! units, which is independent of how the source stored the glyph.

use kurbo::{BezPath, PathEl};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlineGlyphCollection, OutlinePen};
use skrifa::raw::types::GlyphId;
use write_fonts::tables::glyf::{Bbox, SimpleGlyph};

use crate::error::ObfuscateError;

/// Collects skrifa drawing commands into a [`BezPath`].
#[derive(Default)]
struct PathPen(BezPath);

impl OutlinePen for PathPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to((f64::from(x), f64::from(y)));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to((f64::from(x), f64::from(y)));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.0.quad_to(
            (f64::from(cx0), f64::from(cy0)),
            (f64::from(x), f64::from(y)),
        );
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

/// Reads the unhinted outline of `gid` in font units at the default location.
///
/// Glyphs without an outline (e.g. a space) yield an empty path.
pub fn glyph_path(
    outlines: &OutlineGlyphCollection,
    gid: GlyphId,
) -> Result<BezPath, ObfuscateError> {
    let Some(glyph) = outlines.get(gid) else {
        return Ok(BezPath::new());
    };
    let mut pen = PathPen::default();
    glyph
        .draw(
            DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
            &mut pen,
        )
        .map_err(|e| ObfuscateError::FontRead(format!("glyph {gid}: {e}")))?;
    Ok(drop_redundant_closing_lines(&pen.0))
}

/// Removes a final `LineTo` that returns to the contour start right before a
/// `ClosePath`: the close already implies that segment, and keeping it would
/// produce a duplicated on-curve point in the `glyf` output.
fn drop_redundant_closing_lines(path: &BezPath) -> BezPath {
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

/// Converts a quadratic path into a TrueType simple glyph (without hinting
/// instructions). An empty path yields an empty glyph.
pub fn to_simple_glyph(path: &BezPath) -> Result<SimpleGlyph, ObfuscateError> {
    if path.elements().is_empty() {
        return Ok(SimpleGlyph::default());
    }
    if path
        .elements()
        .iter()
        .any(|el| matches!(el, PathEl::CurveTo(..)))
    {
        return Err(ObfuscateError::UnsupportedOutline);
    }
    SimpleGlyph::from_bezpath(path).map_err(|e| ObfuscateError::FontBuild(format!("glyph: {e:?}")))
}

/// Bounding box of a glyph, or `None` when it has no contours.
pub fn glyph_bbox(glyph: &SimpleGlyph) -> Option<Bbox> {
    (!glyph.contours.is_empty()).then_some(glyph.bbox)
}

/// Total number of points and contours in a glyph (for `maxp`).
pub fn glyph_point_stats(glyph: &SimpleGlyph) -> (usize, usize) {
    let points = glyph
        .contours
        .iter()
        .map(write_fonts::tables::glyf::Contour::len)
        .sum();
    (points, glyph.contours.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use skrifa::MetadataProvider;
    use skrifa::raw::{FontRef, TableProvider};

    fn font(name: &str) -> Vec<u8> {
        std::fs::read(format!("base-font/{name}")).unwrap()
    }

    #[test]
    fn composite_glyph_is_flattened() {
        let data = font("Roboto-Regular.ttf");
        let font = FontRef::new(&data).unwrap();
        let outlines = font.outline_glyphs();
        let glyph_for = |c: char| {
            let gid = font.charmap().map(c).unwrap();
            to_simple_glyph(&glyph_path(&outlines, gid).unwrap()).unwrap()
        };
        // In Roboto, 'é' is a composite of the 'e' glyph and an acute accent.
        let e = glyph_for('e');
        let e_acute = glyph_for('é');
        assert_eq!(e_acute.contours.len(), e.contours.len() + 1);
        // The accent sits above the 'e' body.
        assert!(e_acute.bbox.y_max > e.bbox.y_max + 100);
        assert_eq!(e_acute.bbox.y_min, e.bbox.y_min);
    }

    #[test]
    fn cjk_composite_glyphs_are_flattened() {
        // WenQuanYi Micro Hei builds most CJK glyphs from components.
        let data = font("WenQuanYiMicroHei.ttf");
        let font = FontRef::new(&data).unwrap();
        let gid = font.charmap().map('你').unwrap();
        let loca = font.loca(None).unwrap();
        assert!(matches!(
            loca.get_glyf(gid, &font.glyf().unwrap()),
            Ok(Some(skrifa::raw::tables::glyf::Glyph::Composite(_)))
        ));
        let glyph = to_simple_glyph(&glyph_path(&font.outline_glyphs(), gid).unwrap()).unwrap();
        assert!(glyph.contours.len() >= 2);
    }

    #[test]
    fn roundtrip_preserves_simple_glyph_points() {
        let data = font("KaiGenGothicCN-Regular.ttf");
        let font = FontRef::new(&data).unwrap();
        let gid = font.charmap().map('真').unwrap();
        let path = glyph_path(&font.outline_glyphs(), gid).unwrap();
        let rebuilt = to_simple_glyph(&path).unwrap();

        let Ok(Some(skrifa::raw::tables::glyf::Glyph::Simple(original))) = font
            .loca(None)
            .unwrap()
            .get_glyf(gid, &font.glyf().unwrap())
        else {
            panic!("expected a simple glyph");
        };
        assert_eq!(rebuilt.contours.len(), original.end_pts_of_contours().len());
        let original_bbox = (
            original.x_min(),
            original.y_min(),
            original.x_max(),
            original.y_max(),
        );
        let b = rebuilt.bbox;
        assert_eq!((b.x_min, b.y_min, b.x_max, b.y_max), original_bbox);
    }

    #[test]
    fn empty_glyph_yields_empty_path() {
        let data = font("Roboto-Regular.ttf");
        let font = FontRef::new(&data).unwrap();
        let gid = font.charmap().map(' ').unwrap();
        let path = glyph_path(&font.outline_glyphs(), gid).unwrap();
        assert!(path.elements().is_empty());
        let glyph = to_simple_glyph(&path).unwrap();
        assert!(glyph_bbox(&glyph).is_none());
    }

    #[test]
    fn cubic_outlines_are_rejected() {
        let mut path = BezPath::new();
        path.move_to((0.0, 0.0));
        path.curve_to((1.0, 1.0), (2.0, 1.0), (3.0, 0.0));
        path.close_path();
        assert!(matches!(
            to_simple_glyph(&path),
            Err(ObfuscateError::UnsupportedOutline)
        ));
    }
}
