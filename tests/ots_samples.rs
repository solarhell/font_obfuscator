//! Writes fonts from every mode for representative base fonts into
//! `$OTS_SAMPLES_DIR`. The CI `ots` job checks them with OTS, the font
//! sanitizer browsers run before using a web font.

mod common;

use common::*;
use font_obfuscator::{FontFiles, Options};

#[test]
#[ignore = "run explicitly by the CI OTS job"]
fn write_ots_samples() {
    let dir = std::env::var("OTS_SAMPLES_DIR").expect("OTS_SAMPLES_DIR must be set");
    let dir = std::path::Path::new(&dir);
    std::fs::create_dir_all(dir).unwrap();
    let write = |name: &str, files: &FontFiles| {
        std::fs::write(dir.join(format!("{name}.ttf")), &files.ttf).unwrap();
        if let Some(woff2) = &files.woff2 {
            std::fs::write(dir.join(format!("{name}.woff2")), woff2).unwrap();
        }
    };
    // (font, plain, shadow, WOFF2 for keep_all: slow for large fonts)
    let samples = [
        (
            "KaiGenGothicCN-Regular.ttf",
            "真好价格9",
            "假的元角8",
            false,
        ), // CJK
        ("WenQuanYiMicroHei.ttf", "真好你9", "假的我8", true), // composite glyphs
        ("Roboto-Regular.ttf", "éabc9", "xyzw8", true),        // variable font
        ("MiSans-Regular.ttf", "真好价格9", "假的元角8", false), // vmtx, DSIG
    ];
    for (file, plain_text, shadow_text, full_woff2) in samples {
        let data = font(file);
        let o = obfuscator(&data);
        let stem = file.trim_end_matches(".ttf");
        for harden in [false, true] {
            let opts = Options {
                only_ttf: false,
                harden,
                ..Options::default()
            };
            let tag = if harden { "hardened" } else { "plain" };
            let r = &mut rng(17);
            let name = |mode: &str| format!("{stem}.{mode}.{tag}");
            write(
                &name("subset"),
                &o.obfuscate(plain_text, shadow_text, &opts, r).unwrap(),
            );
            write(
                &name("plus"),
                &o.obfuscate_plus(plain_text, &opts, r).unwrap().files,
            );
            let full_opts = Options {
                only_ttf: !full_woff2,
                ..opts
            };
            write(
                &name("full"),
                &o.obfuscate_full(plain_text, shadow_text, &full_opts, r)
                    .unwrap(),
            );
        }
    }
}
