//! Subset fonts: `.notdef` plus the requested glyphs.

use skrifa::raw::types::{GlyphId, Tag};
use skrifa::raw::{FontRef, TableProvider};
use write_fonts::FontBuilder;
use write_fonts::from_obj::ToOwnedTable;
use write_fonts::tables::cmap::Cmap;
use write_fonts::tables::glyf::GlyfLocaBuilder;
use write_fonts::tables::head::Head;
use write_fonts::tables::hhea::Hhea;
use write_fonts::tables::hmtx::{Hmtx, LongMetric};
use write_fonts::tables::loca::LocaFormat;
use write_fonts::tables::maxp::Maxp;
use write_fonts::tables::os2::Os2;
use write_fonts::types::{Fixed, LongDateTime};

use super::names::name_table;
use super::{
    ANONYMOUS_VENDOR, Extents, Identity, NewGlyph, build_err, post_without_names, read_err, to_u16,
};
use crate::error::ObfuscateError;
use crate::outline::{glyph_bbox, glyph_point_stats};

/// Builds a font that contains `.notdef` plus the given glyphs.
///
/// `glyphs[0]` must be `.notdef`; `mappings` refer to indices in `glyphs`.
pub fn build_subset(
    src: &FontRef,
    glyphs: &[NewGlyph],
    mappings: &[(char, GlyphId)],
    identity: &Identity,
) -> Result<Vec<u8>, ObfuscateError> {
    let num_glyphs = u16::try_from(glyphs.len()).map_err(|_| ObfuscateError::TooManyGlyphs)?;

    let mut glyf_builder = GlyfLocaBuilder::new();
    let mut h_metrics = Vec::with_capacity(glyphs.len());
    let mut extents = Extents::default();
    let (mut max_points, mut max_contours) = (0usize, 0usize);
    for g in glyphs {
        let glyph = &g.outline.glyph;
        glyf_builder.add_glyph(glyph).map_err(build_err)?;
        h_metrics.push(LongMetric {
            advance: g.advance,
            side_bearing: g.outline.lsb,
        });
        extents.add(g.advance, g.outline.lsb, glyph_bbox(glyph));
        let (points, contours) = glyph_point_stats(glyph);
        max_points = max_points.max(points);
        max_contours = max_contours.max(contours);
    }
    let (glyf, loca, loca_format) = glyf_builder.build();

    let mut head: Head = src.head().map_err(read_err)?.to_owned_table();
    head.font_revision = Fixed::from_f64(1.0);
    head.created = LongDateTime::new(0);
    head.modified = LongDateTime::new(0);
    head.index_to_loc_format = match loca_format {
        LocaFormat::Short => 0,
        LocaFormat::Long => 1,
    };
    extents.apply_to_head(&mut head);

    let mut hhea: Hhea = src.hhea().map_err(read_err)?.to_owned_table();
    extents.apply_to_hhea(&mut hhea, num_glyphs);

    let maxp = Maxp {
        num_glyphs,
        max_points: Some(to_u16(max_points)),
        max_contours: Some(to_u16(max_contours)),
        max_composite_points: Some(0),
        max_composite_contours: Some(0),
        max_zones: Some(1),
        max_twilight_points: Some(0),
        max_storage: Some(0),
        max_function_defs: Some(0),
        max_instruction_defs: Some(0),
        max_stack_elements: Some(0),
        max_size_of_instructions: Some(0),
        max_component_elements: Some(0),
        max_component_depth: Some(0),
    };

    let cmap = Cmap::from_mappings(mappings.iter().copied())
        .map_err(|e| ObfuscateError::FontBuild(format!("cmap: {e:?}")))?;

    let mut builder = FontBuilder::new();
    builder.add_table(&head).map_err(build_err)?;
    builder.add_table(&hhea).map_err(build_err)?;
    builder.add_table(&maxp).map_err(build_err)?;
    builder
        .add_table(&subset_os2(src, mappings, identity)?)
        .map_err(build_err)?;
    builder
        .add_table(&name_table(identity.names))
        .map_err(build_err)?;
    builder.add_table(&cmap).map_err(build_err)?;
    builder
        .add_table(&post_without_names(src)?)
        .map_err(build_err)?;
    builder
        .add_table(&Hmtx::new(h_metrics, vec![]))
        .map_err(build_err)?;
    builder.add_table(&glyf).map_err(build_err)?;
    builder.add_table(&loca).map_err(build_err)?;
    Ok(builder.build())
}

/// `OS/2` copied from the source (keeping its vertical metrics, weight and
/// embedding flags) with the character range of the new `cmap`.
fn subset_os2(
    src: &FontRef,
    mappings: &[(char, GlyphId)],
    identity: &Identity,
) -> Result<Os2, ObfuscateError> {
    let mut os2: Os2 = src.os2().map_err(read_err)?.to_owned_table();
    let cps = mappings.iter().map(|&(c, _)| u32::from(c).min(0xFFFF));
    os2.us_first_char_index = cps.clone().min().map_or(0, to_u16_cp);
    os2.us_last_char_index = cps.max().map_or(0, to_u16_cp);
    // Layout tables are not carried over.
    if os2.us_max_context.is_some() {
        os2.us_max_context = Some(0);
    }
    if identity.anonymize {
        os2.ach_vend_id = Tag::new(ANONYMOUS_VENDOR);
    }
    Ok(os2)
}

fn to_u16_cp(cp: u32) -> u16 {
    u16::try_from(cp).unwrap_or(u16::MAX)
}
