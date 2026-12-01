//! The `name` table of generated fonts.

use skrifa::raw::{FontRef, TableProvider};
use write_fonts::tables::name::{Name, NameRecord};

use super::read_err;
use crate::error::ObfuscateError;
use crate::font_config::FontConfig;

/// A Windows/Unicode `name` table built from the configured names. Empty
/// values are omitted.
pub(super) fn name_table(config: &FontConfig) -> Name {
    Name::new(name_records(config).collect())
}

/// The configured names plus the source's records with IDs ≥ 256. Those are
/// referenced by `fvar` (axis and instance names) and `STAT`, which a full
/// font keeps; they hold generic labels such as "Weight" or "Bold".
pub(super) fn name_table_keeping_references(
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

#[cfg(test)]
mod tests {
    use super::*;
    use write_fonts::FontBuilder;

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
