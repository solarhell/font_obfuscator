use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use font_obfuscator::FontFiles;

#[derive(Deserialize)]
pub struct EncryptRequest {
    pub plaintext: String,
    pub shadowtext: String,
    pub only_ttf: bool,
    /// When true, keep all characters from the original font, only swap specified pairs.
    #[serde(default)]
    pub keep_all: bool,
    /// Randomize outlines and font metadata against glyph fingerprinting.
    #[serde(default = "default_true")]
    pub harden: bool,
}

#[derive(Deserialize)]
pub struct EncryptPlusRequest {
    pub plaintext: String,
    pub only_ttf: bool,
    /// Randomize outlines and font metadata against glyph fingerprinting.
    #[serde(default = "default_true")]
    pub harden: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize)]
pub struct CommonResponse<T: Serialize> {
    pub message: String,
    pub hint: String,
    pub response: Option<T>,
}

pub fn success_response<T: Serialize>(data: T) -> CommonResponse<T> {
    CommonResponse {
        message: "success".into(),
        hint: String::new(),
        response: Some(data),
    }
}

pub fn error_response<T: Serialize>(hint: &str) -> CommonResponse<T> {
    CommonResponse {
        message: "error".into(),
        hint: hint.into(),
        response: None,
    }
}

#[derive(Serialize)]
pub struct EncryptResponse {
    pub base64ed: HashMap<String, String>,
}

/// Format name (`ttf`, `woff2`) → base64 data, as returned by the API.
pub fn base64ed(files: &FontFiles) -> HashMap<String, String> {
    let mut out = HashMap::from([("ttf".to_string(), STANDARD.encode(&files.ttf))]);
    if let Some(woff2) = &files.woff2 {
        out.insert("woff2".into(), STANDARD.encode(woff2));
    }
    out
}

#[derive(Serialize)]
pub struct EncryptPlusResponse {
    pub base64ed: HashMap<String, String>,
    pub html_entities: HashMap<String, String>,
}
