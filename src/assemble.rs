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

use std::collections::{HashMap, HashSet};

use skrifa::raw::tables::glyf::Glyph as ReadGlyph;
use skrifa::raw::types::{GlyphId, Tag, Version16Dot16};
use skrifa::raw::{FontRef, TableProvider};
use write_fonts::FontBuilder;
use write_fonts::from_obj::ToOwnedTable;
use write_fonts::tables::cmap::Cmap;
use write_fonts::tables::glyf::{Bbox, GlyfLocaBuilder, SimpleGlyph};
use write_fonts::tables::head::Head;
use write_fonts::tables::hhea::Hhea;
use write_fonts::tables::hmtx::{Hmtx, LongMetric};
use write_fonts::tables::loca::LocaFormat;
use write_fonts::tables::maxp::Maxp;
use write_fonts::tables::name::{Name, NameRecord};
use write_fonts::tables::os2::Os2;
use write_fonts::tables::post::Post;
use write_fonts::tables::vhea::Vhea;
use write_fonts::tables::vmtx::Vmtx;
use write_fonts::types::{Fixed, LongDateTime};

use crate::config::FontConfig;
use crate::core::ObfuscateError;
use crate::outline::{glyph_bbox, glyph_point_stats};

/// Optional tables that cache per-glyph data (and would be wrong once glyphs
/// are replaced) or that any modification invalidates. Without `HVAR`/`VVAR`,
/// renderers take advance variations from the `gvar` phantom points.
const DROPPED_TABLES: [&[u8; 4]; 6] = [b"DSIG", b"hdmx", b"LTSH", b"VDMX", b"HVAR", b"VVAR"];

/// Vendor ID written when the font identity is anonymized.
const ANONYMOUS_VENDOR: &[u8; 4] = b"NONE";

/// How the generated font identifies itself.
pub struct Identity<'a> {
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

/// A Windows/Unicode `name` table built from the configured names. Empty
/// values are omitted.
pub fn name_table(config: &FontConfig) -> Name {
    Name::new(name_records(config).collect())
}

/// The configured names plus the source's records with IDs ≥ 256. Those are
/// referenced by `fvar` (axis and instance names) and `STAT`, which a full
/// font keeps; they hold generic labels such as "Weight" or "Bold".
fn name_table_keeping_references(
    src: &FontRef,
    config: &FontConfig,
) -> Result<Name, ObfuscateError> {
    let name = src.name().map_err(read_err)?;
    let data = name.string_data();
    let referenced = name.name_record().iter().filter_map(|r| {
        // Unicode and Windows platforms; Macintosh encodings are legacy.
        if r.name_id().to_u16() < 256 || !matches!(r.platform_id(), 0 | 3) {
            return None;
        }
        let value: String = r.string(data).ok()?.chars().collect();
        Some(NameRecord::new(
            r.platform_id(),
            r.encoding_id(),
            r.language_id(),
            r.name_id(),
            value.into(),
        ))
    });
    // `name` records must be sorted and unique by (platform, encoding,
    // language, name ID); the source may use platforms that sort before ours.
    let mut records: Vec<NameRecord> = name_records(config).chain(referenced).collect();
    records.sort();
    records.dedup_by(|a, b| {
        (a.platform_id, a.encoding_id, a.language_id, a.name_id)
            == (b.platform_id, b.encoding_id, b.language_id, b.name_id)
    });
    Ok(Name::new(records))
}

fn name_records(config: &FontConfig) -> impl Iterator<Item = NameRecord> + '_ {
    let ps_name = format!("{}-{}", config.family_name, config.style_name);
    let full_name = format!("{} {}", config.family_name, config.style_name);
    let entries: [(u16, &str); 8] = [
        (0, &config.copyright),
        (1, &config.family_name),
        (2, &config.style_name),
        (3, &ps_name),
        (4, &full_name),
        (5, &config.version),
        (6, &ps_name),
        (11, &config.vendor_url),
    ];
    entries
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(name_id, value)| {
            NameRecord::new(
                3,      // platformID: Windows
                1,      // encodingID: Unicode BMP
                0x0409, // languageID: English (US)
                name_id.into(),
                value.to_string().into(),
            )
        })
        .collect::<Vec<_>>()
        .into_iter()
}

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

    if identity.anonymize {
        head.font_revision = Fixed::from_f64(1.0);
        head.created = LongDateTime::new(0);
        head.modified = LongDateTime::new(0);
        builder
            .add_table(&name_table_keeping_references(src, identity.names)?)
            .map_err(build_err)?;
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

/// Rebuilds `gvar` so that every glyph carries the variation data of the glyph
/// its outline was copied from. Glyphs with a rebuilt outline (`None`) get no
/// variation data and render their default shape at every location.
fn rebuild_gvar(
    data: &[u8],
    num_glyphs: u16,
    variation_source: impl Fn(GlyphId) -> Option<GlyphId>,
) -> Result<Vec<u8>, ObfuscateError> {
    let bad = || ObfuscateError::FontRead("gvar: malformed table".into());
    let u16_at = |at: usize| -> Result<u16, ObfuscateError> {
        Ok(u16::from_be_bytes(
            data.get(at..at + 2)
                .ok_or_else(bad)?
                .try_into()
                .map_err(|_| bad())?,
        ))
    };
    let u32_at = |at: usize| -> Result<u32, ObfuscateError> {
        Ok(u32::from_be_bytes(
            data.get(at..at + 4)
                .ok_or_else(bad)?
                .try_into()
                .map_err(|_| bad())?,
        ))
    };

    let axis_count = usize::from(u16_at(4)?);
    let shared_tuple_count = usize::from(u16_at(6)?);
    let shared_tuples_offset = u32_at(8)? as usize;
    let glyph_count = u16_at(12)?;
    let flags = u16_at(14)?;
    let array_offset = u32_at(16)? as usize;
    if glyph_count != num_glyphs {
        return Err(bad());
    }
    let long_offsets = flags & 1 == 1;
    let offset = |i: usize| -> Result<usize, ObfuscateError> {
        if long_offsets {
            Ok(u32_at(20 + i * 4)? as usize)
        } else {
            Ok(usize::from(u16_at(20 + i * 2)?) * 2)
        }
    };
    let glyph_data = |gid: GlyphId| -> Result<&[u8], ObfuscateError> {
        let i = gid.to_u32() as usize;
        let (start, end) = (array_offset + offset(i)?, array_offset + offset(i + 1)?);
        data.get(start..end).ok_or_else(bad)
    };
    let shared_len = shared_tuple_count * axis_count * 2;
    let shared = data
        .get(shared_tuples_offset..shared_tuples_offset + shared_len)
        .ok_or_else(bad)?;

    let count = usize::from(num_glyphs);
    let new_shared_offset = 20 + (count + 1) * 4;
    let new_array_offset = new_shared_offset + shared_len;
    let mut array = Vec::new();
    let mut offsets = Vec::with_capacity(count + 1);
    for gid in (0..u32::from(num_glyphs)).map(GlyphId::new) {
        offsets.push(u32::try_from(array.len()).map_err(build_err)?);
        if let Some(from) = variation_source(gid) {
            array.extend_from_slice(glyph_data(from)?);
            array.resize(array.len().next_multiple_of(2), 0);
        }
    }
    offsets.push(u32::try_from(array.len()).map_err(build_err)?);

    let mut out = Vec::with_capacity(new_array_offset + array.len());
    out.extend_from_slice(&data[..12]); // version, axisCount, sharedTupleCount, (offset patched below)
    out[8..12].copy_from_slice(
        &u32::try_from(new_shared_offset)
            .map_err(build_err)?
            .to_be_bytes(),
    );
    out.extend_from_slice(&num_glyphs.to_be_bytes());
    out.extend_from_slice(&(flags | 1).to_be_bytes());
    out.extend_from_slice(
        &u32::try_from(new_array_offset)
            .map_err(build_err)?
            .to_be_bytes(),
    );
    for o in offsets {
        out.extend_from_slice(&o.to_be_bytes());
    }
    out.extend_from_slice(shared);
    out.extend_from_slice(&array);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A font that only has a `name` table with the given records.
    fn font_with_names(records: Vec<NameRecord>) -> Vec<u8> {
        let mut builder = FontBuilder::new();
        builder.add_table(&Name::new(records)).unwrap();
        builder.build()
    }

    #[test]
    fn kept_name_records_are_sorted_and_valid() {
        // Platform 0 sorts before the Windows records written for the
        // anonymous names, so a plain concatenation would be unsorted.
        let data = font_with_names(vec![
            NameRecord::new(0, 4, 0, 256.into(), "Weight".to_string().into()),
            NameRecord::new(3, 1, 0x0409, 1.into(), "Base Family".to_string().into()),
            NameRecord::new(3, 1, 0x0409, 257.into(), "Bold".to_string().into()),
        ]);
        let font = FontRef::new(&data).unwrap();
        let name = name_table_keeping_references(&font, &FontConfig::default()).unwrap();

        assert!(name.name_record.is_sorted());
        write_fonts::dump_table(&name).expect("name table must pass validation");
        let ids: Vec<(u16, u16)> = name
            .name_record
            .iter()
            .map(|r| (r.platform_id, r.name_id.to_u16()))
            .collect();
        assert!(ids.contains(&(0, 256)) && ids.contains(&(3, 257)));
        // The base family name is not carried over.
        assert!(
            !name
                .name_record
                .iter()
                .any(|r| r.string.as_str() == "Base Family")
        );
    }
}
