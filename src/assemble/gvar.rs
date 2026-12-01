//! Per-glyph rebuild of the `gvar` table of variable fonts.

use skrifa::raw::types::GlyphId;

use super::build_err;
use crate::error::ObfuscateError;

/// Rebuilds `gvar` so that every glyph carries the variation data of the glyph
/// its outline was copied from. Glyphs with a rebuilt outline (`None`) get no
/// variation data and render their default shape at every location.
pub(super) fn rebuild_gvar(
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
