//! Error type of the library.

#[derive(thiserror::Error, Debug)]
pub enum ObfuscateError {
    #[error("明文或阴书不允许含有空格")]
    HasWhitespace,
    #[error("明文或阴书不允许含有emoji")]
    HasEmoji,
    #[error("没有意义的混淆")]
    SameText,
    #[error("阴书的有效长度需与明文一致")]
    LengthMismatch,
    #[error("字体中不存在字符: {0}")]
    MissingChar(char),
    #[error("阴书中的「{0}」和「{1}」在字体中是同一个字形，无法分别显示不同的明文")]
    SharedShadowGlyph(char, char),
    #[error("去重后的字符数超出上限({0})")]
    TooManyChars(usize),
    #[error("字体读取错误: {0}")]
    FontRead(String),
    #[error("字形数量超出上限(65535)")]
    TooManyGlyphs,
    #[error("暂不支持该字体的轮廓格式(仅支持 TrueType 二次曲线字体)")]
    UnsupportedOutline,
    #[error("字体构建错误: {0}")]
    FontBuild(String),
}

impl ObfuscateError {
    /// Whether the request itself is invalid (as opposed to a failure of the
    /// base font or of font generation, which is a server-side problem).
    pub fn is_client_error(&self) -> bool {
        matches!(
            self,
            Self::HasWhitespace
                | Self::HasEmoji
                | Self::SameText
                | Self::LengthMismatch
                | Self::MissingChar(_)
                | Self::SharedShadowGlyph(..)
                | Self::TooManyChars(_)
        )
    }
}
