//! The `name` table of generated fonts.

use std::collections::BTreeSet;

use skrifa::raw::{FontRef, TableProvider};
use write_fonts::from_obj::ToOwnedObj;
use write_fonts::tables::name::{LangTagRecord, Name, NameRecord};

use super::read_err;
use crate::error::ObfuscateError;
use crate::font_config::FontConfig;

/// Name IDs written from the configuration.
const CONFIGURED_IDS: [u16; 8] = [0, 1, 2, 3, 4, 5, 6, 11];

/// Characters not allowed in a PostScript name (besides non-printable ASCII).
const POSTSCRIPT_FORBIDDEN: &str = "[](){}<>/%";

/// Maximum length of a PostScript name.
const POSTSCRIPT_MAX_LEN: usize = 63;

/// A Windows/Unicode `name` table built from the configured names. Empty
/// values are omitted.
pub(super) fn name_table(config: &FontConfig) -> Name {
    Name::new(name_records(config).collect())
}

/// The configured names plus the source records that kept tables refer to.
///
/// A full font keeps `fvar`, `STAT` and the layout tables, which refer to
/// name records by ID: axis, instance and style names (`fvar`, `STAT`, any
/// ID) and feature names (IDs ≥ 256). Those records are copied, with the
/// source family name replaced by the configured one, since the output is a
/// different, modified font.
pub(super) fn name_table_keeping_references(
    src: &FontRef,
    config: &FontConfig,
) -> Result<Name, ObfuscateError> {
    let name = src.name().map_err(read_err)?;
    let data = name.string_data();
    let referenced = referenced_name_ids(src);
    let renames = family_renames(src, config);

    let kept = name.name_record().iter().filter_map(|r| {
        let id = r.name_id().to_u16();
        let keep = id >= 256 || (referenced.contains(&id) && !CONFIGURED_IDS.contains(&id));
        // Unicode and Windows platforms; Macintosh encodings are legacy.
        if !keep || !matches!(r.platform_id(), 0 | 3) {
            return None;
        }
        let mut value: String = r.string(data).ok()?.chars().collect();
        for (from, to) in &renames {
            value = value.replace(from.as_str(), to);
        }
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
    let mut records: Vec<NameRecord> = name_records(config).chain(kept).collect();
    records.sort();
    records.dedup_by(|a, b| {
        (a.platform_id, a.encoding_id, a.language_id, a.name_id)
            == (b.platform_id, b.encoding_id, b.language_id, b.name_id)
    });
    // Language IDs ≥ 0x8000 index the language-tag records; keep them as is.
    let lang_tag_record = name.lang_tag_record().map(|tags| {
        tags.iter()
            .map(|t| -> LangTagRecord { t.to_owned_obj(data) })
            .collect()
    });
    Ok(Name {
        name_record: records,
        lang_tag_record,
    })
}

/// Name IDs referenced by `fvar` and `STAT`.
fn referenced_name_ids(src: &FontRef) -> BTreeSet<u16> {
    let mut ids = BTreeSet::new();
    if let Ok(fvar) = src.fvar() {
        if let Ok(axes) = fvar.axes() {
            ids.extend(axes.iter().map(|a| a.axis_name_id().to_u16()));
        }
        if let Ok(instances) = fvar.instances() {
            for instance in instances.iter().flatten() {
                ids.insert(instance.subfamily_name_id.to_u16());
                ids.extend(
                    instance
                        .post_script_name_id
                        .map(skrifa::raw::types::NameId::to_u16),
                );
            }
        }
    }
    if let Ok(stat) = src.stat() {
        if let Ok(axes) = stat.design_axes() {
            ids.extend(axes.iter().map(|a| a.axis_name_id().to_u16()));
        }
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

/// Source family names (as written in records, and as used in PostScript
/// names) paired with their replacements, longest first.
fn family_renames(src: &FontRef, config: &FontConfig) -> Vec<(String, String)> {
    let mut renames = Vec::new();
    if let Ok(name) = src.name() {
        let data = name.string_data();
        for r in name.name_record() {
            // Family (1), typographic family (16), PostScript name (6).
            let id = r.name_id().to_u16();
            let Some(value) = r.string(data).ok().map(|s| s.chars().collect::<String>()) else {
                continue;
            };
            match id {
                1 | 16 => {
                    renames.push((value.clone(), config.family_name.clone()));
                    renames.push((value.replace(' ', ""), postscript_part(&config.family_name)));
                }
                6 => {
                    if let Some((family, _)) = value.split_once('-') {
                        renames.push((family.to_string(), postscript_part(&config.family_name)));
                    }
                }
                _ => {}
            }
        }
    }
    renames.retain(|(from, _)| !from.is_empty());
    renames.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
    renames.dedup_by(|a, b| a.0 == b.0);
    renames
}

/// `text` reduced to the characters allowed in a PostScript name.
fn postscript_part(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_graphic() && !POSTSCRIPT_FORBIDDEN.contains(*c))
        .collect()
}

/// A valid PostScript name (name ID 6): printable ASCII without
/// `[](){}<>/%` or spaces, at most 63 characters.
fn postscript_name(config: &FontConfig) -> String {
    let family = postscript_part(&config.family_name);
    let family = if family.is_empty() {
        "Font".to_string()
    } else {
        family
    };
    let style = postscript_part(&config.style_name);
    let mut name = if style.is_empty() {
        family
    } else {
        format!("{family}-{style}")
    };
    name.truncate(POSTSCRIPT_MAX_LEN);
    name
}

fn name_records(config: &FontConfig) -> impl Iterator<Item = NameRecord> + '_ {
    let ps_name = postscript_name(config);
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

    #[test]
    fn postscript_names_are_valid() {
        let named = |family: &str, style: &str| FontConfig {
            family_name: family.into(),
            style_name: style.into(),
            ..FontConfig::default()
        };
        assert_eq!(
            postscript_name(&FontConfig::default()),
            "MyAwesomeFont-Regular"
        );
        assert_eq!(postscript_name(&named("My Font", "Bold")), "MyFont-Bold");
        assert_eq!(postscript_name(&named("真好字体", "常规")), "Font");
        assert_eq!(postscript_name(&named("A(b)[c]/d%e", "R")), "Abcde-R");
        let long = postscript_name(&named(&"x".repeat(100), "Regular"));
        assert_eq!(long.len(), POSTSCRIPT_MAX_LEN);
    }
}
