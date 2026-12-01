//! Full fonts: every glyph of the base font, with some replaced.

use std::collections::{HashMap, HashSet};

use skrifa::raw::tables::glyf::Glyph as ReadGlyph;
use skrifa::raw::types::{GlyphId, Tag};
use skrifa::raw::{FontRef, TableProvider};
use write_fonts::FontBuilder;
use write_fonts::from_obj::ToOwnedTable;
use write_fonts::tables::glyf::Bbox;
use write_fonts::tables::head::Head;
use write_fonts::tables::hhea::Hhea;
use write_fonts::tables::hmtx::{Hmtx, LongMetric};
use write_fonts::tables::maxp::Maxp;
use write_fonts::tables::os2::Os2;
use write_fonts::tables::vhea::Vhea;
use write_fonts::tables::vmtx::Vmtx;
use write_fonts::types::{Fixed, LongDateTime};

use super::gvar::rebuild_gvar;
use super::names::name_table_keeping_references;
use super::{
    ANONYMOUS_VENDOR, DROPPED_TABLES, Extents, GlyphSource, Identity, Replacement, build_err,
    clamp_i16, post_without_names, read_err, to_u16,
};
use crate::error::ObfuscateError;
use crate::outline::{glyph_bbox, glyph_point_stats};

/// Raw access to the source `glyf` data.
struct SourceGlyphs<'a> {
    glyf: &'a [u8],
    loca: skrifa::raw::tables::loca::Loca<'a>,
}

impl<'a> SourceGlyphs<'a> {
    fn new(font: &FontRef<'a>) -> Result<Self, ObfuscateError> {
        Ok(Self {
            glyf: font.glyf().map_err(read_err)?.offset_data().as_bytes(),
            loca: font.loca(None).map_err(read_err)?,
        })
    }

    fn bytes(&self, gid: GlyphId) -> Result<&'a [u8], ObfuscateError> {
        let idx = gid.to_u32() as usize;
        let start = self.loca.get_raw(idx);
        let end = self.loca.get_raw(idx + 1);
        match (start, end) {
            (Some(s), Some(e)) if s <= e && (e as usize) <= self.glyf.len() => {
                Ok(&self.glyf[s as usize..e as usize])
            }
            _ => Err(ObfuscateError::FontRead(format!("glyph {gid}: bad loca"))),
        }
    }
}

/// Bounding box from the header of an encoded glyph.
fn raw_bbox(bytes: &[u8]) -> Option<Bbox> {
    let v = |i: usize| i16::from_be_bytes([bytes[i], bytes[i + 1]]);
    (bytes.len() >= 10).then(|| Bbox {
        x_min: v(2),
        y_min: v(4),
        x_max: v(6),
        y_max: v(8),
    })
}

/// Returns all composite glyphs whose component tree references one of
/// `targets`, directly or through nested components.
pub fn composites_referencing(
    font: &FontRef,
    targets: &HashSet<GlyphId>,
) -> Result<HashSet<GlyphId>, ObfuscateError> {
    fn visit(
        gid: GlyphId,
        targets: &HashSet<GlyphId>,
        glyf: &skrifa::raw::tables::glyf::Glyf,
        loca: &skrifa::raw::tables::loca::Loca,
        memo: &mut HashMap<GlyphId, bool>,
        depth: u8,
    ) -> bool {
        if let Some(&known) = memo.get(&gid) {
            return known;
        }
        // Cycles and absurd nesting are malformed; treat them as unrelated.
        if depth > 32 {
            return false;
        }
        let hit = match loca.get_glyf(gid, glyf) {
            Ok(Some(ReadGlyph::Composite(c))) => c.component_glyphs_and_flags().any(|(g, _)| {
                targets.contains(&g) || visit(g, targets, glyf, loca, memo, depth + 1)
            }),
            _ => false,
        };
        memo.insert(gid, hit);
        hit
    }

    let glyf = font.glyf().map_err(read_err)?;
    let loca = font.loca(None).map_err(read_err)?;
    let num_glyphs = font.maxp().map_err(read_err)?.num_glyphs();
    let mut memo = HashMap::new();
    Ok((0..u32::from(num_glyphs))
        .map(GlyphId::new)
        .filter(|gid| visit(*gid, targets, &glyf, &loca, &mut memo, 0))
        .collect())
}

/// Builds a font that keeps every glyph of `src` and applies `replacements`.
pub fn build_full(
    src: &FontRef,
    replacements: &HashMap<GlyphId, Replacement>,
    identity: &Identity,
) -> Result<Vec<u8>, ObfuscateError> {
    let source = SourceGlyphs::new(src)?;
    let hmtx = src.hmtx().map_err(read_err)?;
    let num_glyphs = src.maxp().map_err(read_err)?.num_glyphs();

    let mut glyf = Vec::with_capacity(source.glyf.len());
    let mut loca = Vec::with_capacity((usize::from(num_glyphs) + 1) * 4);
    let mut h_metrics = Vec::with_capacity(usize::from(num_glyphs));
    let mut bboxes = Vec::with_capacity(usize::from(num_glyphs));
    let mut extents = Extents::default();
    let (mut max_points, mut max_contours) = (0usize, 0usize);

    for gid in (0..u32::from(num_glyphs)).map(GlyphId::new) {
        let (bytes, metrics_from, lsb_override) = match replacements.get(&gid) {
            None => (source.bytes(gid)?.to_vec(), gid, None),
            Some(Replacement {
                source: GlyphSource::Raw(from),
                metrics_from,
            }) => (source.bytes(*from)?.to_vec(), *metrics_from, None),
            Some(Replacement {
                source: GlyphSource::Outline(outline),
                metrics_from,
            }) => {
                let (points, contours) = glyph_point_stats(&outline.glyph);
                max_points = max_points.max(points);
                max_contours = max_contours.max(contours);
                let bytes = if glyph_bbox(&outline.glyph).is_some() {
                    write_fonts::dump_table(&outline.glyph).map_err(build_err)?
                } else {
                    Vec::new()
                };
                (bytes, *metrics_from, Some(outline.lsb))
            }
        };
        let advance = hmtx.advance(metrics_from).unwrap_or(0);
        let lsb = lsb_override.unwrap_or_else(|| hmtx.side_bearing(metrics_from).unwrap_or(0));
        h_metrics.push(LongMetric {
            advance,
            side_bearing: lsb,
        });
        let bbox = raw_bbox(&bytes);
        extents.add(advance, lsb, bbox);
        bboxes.push(bbox);

        loca.extend_from_slice(&u32::try_from(glyf.len()).map_err(build_err)?.to_be_bytes());
        glyf.extend_from_slice(&bytes);
        glyf.resize(glyf.len().next_multiple_of(4), 0);
    }
    loca.extend_from_slice(&u32::try_from(glyf.len()).map_err(build_err)?.to_be_bytes());

    let mut head: Head = src.head().map_err(read_err)?.to_owned_table();
    head.index_to_loc_format = 1;
    extents.apply_to_head(&mut head);
    let mut hhea: Hhea = src.hhea().map_err(read_err)?.to_owned_table();
    extents.apply_to_hhea(&mut hhea, num_glyphs);
    let mut maxp: Maxp = src.maxp().map_err(read_err)?.to_owned_table();
    maxp.max_points = maxp.max_points.map(|v| v.max(to_u16(max_points)));
    maxp.max_contours = maxp.max_contours.map(|v| v.max(to_u16(max_contours)));
    // maxZones must be 1 or 2; some fonts (e.g. KaiGen Gothic) ship 0.
    maxp.max_zones = maxp.max_zones.map(|v| v.clamp(1, 2));

    let mut builder = FontBuilder::new();
    builder.add_raw(Tag::new(b"glyf"), glyf);
    builder.add_raw(Tag::new(b"loca"), loca);
    builder
        .add_table(&Hmtx::new(h_metrics, vec![]))
        .map_err(build_err)?;
    builder.add_table(&hhea).map_err(build_err)?;
    builder.add_table(&maxp).map_err(build_err)?;
    add_vertical_metrics(&mut builder, src, &source, replacements, &bboxes)?;
    if let Some(gvar) = src.table_data(Tag::new(b"gvar")) {
        let variation_source = |gid: GlyphId| match replacements.get(&gid) {
            None => Some(gid),
            Some(Replacement {
                source: GlyphSource::Raw(from),
                ..
            }) => Some(*from),
            Some(Replacement {
                source: GlyphSource::Outline(_),
                ..
            }) => None,
        };
        builder.add_raw(
            Tag::new(b"gvar"),
            rebuild_gvar(gvar.as_bytes(), num_glyphs, variation_source)?,
        );
    }

    // The output is a modified font, so it carries its own names (many font
    // licenses reserve the original names for unmodified versions).
    builder
        .add_table(&name_table_keeping_references(src, identity.names)?)
        .map_err(build_err)?;
    if identity.anonymize {
        head.font_revision = Fixed::from_f64(1.0);
        head.created = LongDateTime::new(0);
        head.modified = LongDateTime::new(0);
        builder
            .add_table(&post_without_names(src)?)
            .map_err(build_err)?;
        let mut os2: Os2 = src.os2().map_err(read_err)?.to_owned_table();
        os2.ach_vend_id = Tag::new(ANONYMOUS_VENDOR);
        builder.add_table(&os2).map_err(build_err)?;
    }
    builder.add_table(&head).map_err(build_err)?;

    for record in src.table_directory().table_records() {
        let tag = record.tag();
        if builder.contains(tag) || DROPPED_TABLES.iter().any(|t| Tag::new(t) == tag) {
            continue;
        }
        if let Some(data) = src.table_data(tag) {
            builder.add_raw(tag, data.as_bytes());
        }
    }
    Ok(builder.build())
}

/// Rebuilds `vmtx`/`vhea` (if present) so replaced glyphs carry the vertical
/// metrics of the glyph they now show. `bboxes` are the final glyph bounds.
fn add_vertical_metrics(
    builder: &mut FontBuilder,
    src: &FontRef,
    source: &SourceGlyphs,
    replacements: &HashMap<GlyphId, Replacement>,
    bboxes: &[Option<Bbox>],
) -> Result<(), ObfuscateError> {
    let (Ok(vmtx), Ok(vhea)) = (src.vmtx(), src.vhea()) else {
        return Ok(());
    };
    let num_glyphs = src.maxp().map_err(read_err)?.num_glyphs();
    let mut metrics = Vec::with_capacity(usize::from(num_glyphs));
    let mut advance_max = 0u16;
    let (mut min_tsb, mut min_bsb, mut y_max_extent) = (None::<i16>, None::<i16>, None::<i16>);
    for (gid, bbox) in (0..u32::from(num_glyphs)).map(GlyphId::new).zip(bboxes) {
        let replacement = replacements.get(&gid);
        let from = replacement.map_or(gid, |r| r.metrics_from);
        let advance = vmtx.advance(from).unwrap_or(0);
        let mut tsb = vmtx.side_bearing(from).unwrap_or(0);
        // The top side bearing is measured from the vertical origin to yMax;
        // keep the origin fixed when a rebuilt outline's yMax changed.
        if let Some(Replacement {
            source: GlyphSource::Outline(_),
            ..
        }) = replacement
            && let Some(new) = bbox
            && let Some(old) = raw_bbox(source.bytes(from)?)
        {
            tsb = clamp_i16(i32::from(tsb) + i32::from(old.y_max) - i32::from(new.y_max));
        }
        metrics.push(LongMetric {
            advance,
            side_bearing: tsb,
        });

        advance_max = advance_max.max(advance);
        if let Some(b) = bbox {
            let height = i32::from(b.y_max) - i32::from(b.y_min);
            let bsb = clamp_i16(i32::from(advance) - i32::from(tsb) - height);
            let extent = clamp_i16(i32::from(tsb) + height);
            min_tsb = Some(min_tsb.map_or(tsb, |v| v.min(tsb)));
            min_bsb = Some(min_bsb.map_or(bsb, |v| v.min(bsb)));
            y_max_extent = Some(y_max_extent.map_or(extent, |v| v.max(extent)));
        }
    }
    let mut vhea: Vhea = vhea.to_owned_table();
    vhea.number_of_long_ver_metrics = num_glyphs;
    vhea.advance_height_max = advance_max.into();
    vhea.min_top_side_bearing = min_tsb.unwrap_or(0).into();
    vhea.min_bottom_side_bearing = min_bsb.unwrap_or(0).into();
    vhea.y_max_extent = y_max_extent.unwrap_or(0).into();
    builder.add_table(&vhea).map_err(build_err)?;
    builder
        .add_table(&Vmtx::new(metrics, vec![]))
        .map_err(build_err)?;
    Ok(())
}
