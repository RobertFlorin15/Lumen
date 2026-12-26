use gpui::{Rgba, rgba};

/// The four original Lumen UI themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThemeKind {
    #[default]
    CarbonDark,
    SlateDark,
    PureLight,
    PaperLight,
}

impl ThemeKind {
    pub const ALL: [ThemeKind; 4] = [
        Self::CarbonDark,
        Self::SlateDark,
        Self::PureLight,
        Self::PaperLight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::CarbonDark => "Carbon Dark",
            Self::SlateDark => "Slate Dark",
            Self::PureLight => "Pure Light",
            Self::PaperLight => "Paper Light",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::CarbonDark => "carbon-dark",
            Self::SlateDark => "slate-dark",
            Self::PureLight => "pure-light",
            Self::PaperLight => "paper-light",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim().to_ascii_lowercase().as_str() {
            "carbon-dark" | "carbon" => Some(Self::CarbonDark),
            "slate-dark" | "slate" => Some(Self::SlateDark),
            "pure-light" | "pure" => Some(Self::PureLight),
            "paper-light" | "paper" => Some(Self::PaperLight),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::CarbonDark => Self::SlateDark,
            Self::SlateDark => Self::PureLight,
            Self::PureLight => Self::PaperLight,
            Self::PaperLight => Self::CarbonDark,
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, Self::CarbonDark | Self::SlateDark)
    }

    pub fn palette(self) -> LumenTheme {
        match self {
            Self::CarbonDark => LumenTheme {
                kind: self,
                canvas_bg: rgba(0x0E0F12FF),
                surface: rgba(0x17191EE6),
                surface_solid: rgba(0x17191EFF),
                surface_hover: rgba(0x252830FF),
                border: rgba(0x2C3039FF),
                text_primary: rgba(0xF2F4F8FF),
                text_muted: rgba(0x9BA3B4FF),
                accent: rgba(0x5B9BFFFF),
                accent_text: rgba(0xFFFFFFFF),
                danger: rgba(0xE85D68FF),
                checker_a: rgba(0x1A1C22FF),
                checker_b: rgba(0x24272FFF),
            },
            Self::SlateDark => LumenTheme {
                kind: self,
                canvas_bg: rgba(0x161920FF),
                surface: rgba(0x1F242EE8),
                surface_solid: rgba(0x1F242EFF),
                surface_hover: rgba(0x2D3544FF),
                border: rgba(0x363F52FF),
                text_primary: rgba(0xE8EDF5FF),
                text_muted: rgba(0x96A4BCFF),
                accent: rgba(0x63B3EDFF),
                accent_text: rgba(0x0D1117FF),
                danger: rgba(0xF07178FF),
                checker_a: rgba(0x222731FF),
                checker_b: rgba(0x2C3340FF),
            },
            Self::PureLight => LumenTheme {
                kind: self,
                canvas_bg: rgba(0xFAFAFBFF),
                surface: rgba(0xFFFFFFEB),
                surface_solid: rgba(0xFFFFFFFF),
                surface_hover: rgba(0xEEF0F5FF),
                border: rgba(0xD8DCE6FF),
                text_primary: rgba(0x14171FFF),
                text_muted: rgba(0x5D6475FF),
                accent: rgba(0x2563EBFF),
                accent_text: rgba(0xFFFFFFFF),
                danger: rgba(0xD93848FF),
                checker_a: rgba(0xE7EAF0FF),
                checker_b: rgba(0xF4F6F9FF),
            },
            Self::PaperLight => LumenTheme {
                kind: self,
                canvas_bg: rgba(0xF4F1EAFF),
                surface: rgba(0xFAF8F3ED),
                surface_solid: rgba(0xFAF8F3FF),
                surface_hover: rgba(0xEAE4D7FF),
                border: rgba(0xD7D0C2FF),
                text_primary: rgba(0x23201BFF),
                text_muted: rgba(0x6D6558FF),
                accent: rgba(0xB45309FF),
                accent_text: rgba(0xFFFFFFFF),
                danger: rgba(0xC23B3BFF),
                checker_a: rgba(0xE3DDD0FF),
                checker_b: rgba(0xEEEAE0FF),
            },
        }
    }
}

/// Semantic color tokens for rendering Lumen's frameless chrome and floating HUD.
#[derive(Debug, Clone, Copy)]
pub struct LumenTheme {
    pub kind: ThemeKind,
    pub canvas_bg: Rgba,
    pub surface: Rgba,
    pub surface_solid: Rgba,
    pub surface_hover: Rgba,
    pub border: Rgba,
    pub text_primary: Rgba,
    pub text_muted: Rgba,
    pub accent: Rgba,
    pub accent_text: Rgba,
    pub danger: Rgba,
    pub checker_a: Rgba,
    pub checker_b: Rgba,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_cycle_and_slug_roundtrip() {
        let mut kind = ThemeKind::CarbonDark;
        for expected in [
            ThemeKind::SlateDark,
            ThemeKind::PureLight,
            ThemeKind::PaperLight,
            ThemeKind::CarbonDark,
        ] {
            kind = kind.next();
            assert_eq!(kind, expected);
            assert_eq!(ThemeKind::from_slug(kind.slug()), Some(kind));
        }
    }
}
