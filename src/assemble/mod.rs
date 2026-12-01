//! Font assembly: turns glyphs plus a source font into a complete TrueType
//! binary.
//!
//! * [`build_subset`] creates a small font containing only the given glyphs.
//!   Global tables (`head`, `hhea`, `OS/2`, `post`) start from the source font
//!   so vertical metrics and platform behaviour match the original, and every
//!   derived value (bounding boxes, side-bearing extremes, `maxp` limits) is
//!   recomputed from the new glyphs.
//! * [`build_full`] keeps every glyph of the source font and only replaces the
//!   glyphs listed in a plan. Untouched glyphs are copied byte for byte, so
//!   hinting and composite glyphs survive unchanged.

mod full;
mod gvar;
mod names;
mod subset;

pub use full::{build_full, composites_referencing};
pub use subset::build_subset;

use skrifa::raw::types::{GlyphId, Version16Dot16};
use skrifa::raw::{FontRef, TableProvider};
use write_fonts::from_obj::ToOwnedTable;
use write_fonts::tables::glyf::{Bbox, SimpleGlyph};
use write_fonts::tables::head::Head;
use write_fonts::tables::hhea::Hhea;
use write_fonts::tables::post::Post;

use crate::error::ObfuscateError;
use crate::font_config::FontConfig;

/// Optional tables that cache per-glyph data (and would be wrong once glyphs
/// are replaced) or that any modification invalidates. Without `HVAR`/`VVAR`,
/// renderers take advance variations from the `gvar` phantom points.
pub(crate) const DROPPED_TABLES: [&[u8; 4]; 6] =
    [b"DSIG", b"hdmx", b"LTSH", b"VDMX", b"HVAR", b"VVAR"];

/// Vendor ID written when the font identity is anonymized.
pub(crate) const ANONYMOUS_VENDOR: &[u8; 4] = b"NONE";

/// How the generated font identifies itself.
pub struct Identity<'a> {
    /// Names written into the `name` table (full fonts keep the source's
    /// records referenced by `fvar`/`STAT`).
    pub names: &'a FontConfig,
    /// Remove anything that points back to the base font (vendor, glyph
    /// names, timestamps).
    pub anonymize: bool,
}

/// A rebuilt glyph outline and the left side bearing to write for it.
pub struct OutlineGlyph {
    pub glyph: SimpleGlyph,
    pub lsb: i16,
}

/// A glyph of a subset font.
pub struct NewGlyph {
    pub outline: OutlineGlyph,
    pub advance: u16,
}

/// Where a glyph of a full font comes from.
pub enum GlyphSource {
    /// Copy the bytes of this source glyph (instructions and composite
    /// references stay intact).
    Raw(GlyphId),
    /// Use a newly built outline.
    Outline(OutlineGlyph),
}

/// A replaced glyph of a full font.
pub struct Replacement {
    pub source: GlyphSource,
    /// Glyph whose advance width/height is used.
    pub metrics_from: GlyphId,
}

fn build_err(e: impl std::fmt::Display) -> ObfuscateError {
    ObfuscateError::FontBuild(e.to_string())
}

fn read_err(e: impl std::fmt::Display) -> ObfuscateError {
    ObfuscateError::FontRead(e.to_string())
}

/// Running horizontal extents, as required by `head` and `hhea`.
#[derive(Default)]
struct Extents {
    bbox: Option<Bbox>,
    advance_max: u16,
    min_lsb: Option<i16>,
    min_rsb: Option<i16>,
    x_max_extent: Option<i16>,
}

impl Extents {
    /// Adds a glyph with its advance, the side bearing written to `hmtx`
    /// and its bounding box (`None` for glyphs without contours).
    fn add(&mut self, advance: u16, lsb: i16, bbox: Option<Bbox>) {
        self.advance_max = self.advance_max.max(advance);
        let Some(b) = bbox else { return };
        self.bbox = Some(self.bbox.map_or(b, |acc| acc.union(b)));
        let width = i32::from(b.x_max) - i32::from(b.x_min);
        let rsb = clamp_i16(i32::from(advance) - i32::from(lsb) - width);
        let extent = clamp_i16(i32::from(lsb) + width);
        self.min_lsb = Some(self.min_lsb.map_or(lsb, |v| v.min(lsb)));
        self.min_rsb = Some(self.min_rsb.map_or(rsb, |v| v.min(rsb)));
        self.x_max_extent = Some(self.x_max_extent.map_or(extent, |v| v.max(extent)));
    }

    fn apply_to_head(&self, head: &mut Head) {
        let b = self.bbox.unwrap_or_default();
        (head.x_min, head.y_min, head.x_max, head.y_max) = (b.x_min, b.y_min, b.x_max, b.y_max);
    }

    fn apply_to_hhea(&self, hhea: &mut Hhea, number_of_h_metrics: u16) {
        hhea.advance_width_max = self.advance_max.into();
        hhea.min_left_side_bearing = self.min_lsb.unwrap_or(0).into();
        hhea.min_right_side_bearing = self.min_rsb.unwrap_or(0).into();
        hhea.x_max_extent = self.x_max_extent.unwrap_or(0).into();
        hhea.number_of_h_metrics = number_of_h_metrics;
    }
}

fn clamp_i16(v: i32) -> i16 {
    i16::try_from(v).unwrap_or(if v < 0 { i16::MIN } else { i16::MAX })
}

fn to_u16(v: usize) -> u16 {
    u16::try_from(v).unwrap_or(u16::MAX)
}

/// `post` version 3 (no glyph names), keeping the source's italic angle and
/// underline metrics.
fn post_without_names(src: &FontRef) -> Result<Post, ObfuscateError> {
    let mut post: Post = src.post().map_err(read_err)?.to_owned_table();
    post.version = Version16Dot16::VERSION_3_0;
    post.num_glyphs = None;
    post.glyph_name_index = None;
    post.string_data = None;
    Ok(post)
}
