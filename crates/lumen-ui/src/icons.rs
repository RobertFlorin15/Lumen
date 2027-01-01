//! Line icons for the window chrome, served to GPUI from memory.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

pub const PREV: &str = "icons/prev.svg";
pub const NEXT: &str = "icons/next.svg";
pub const MORE: &str = "icons/more.svg";
pub const MINUS: &str = "icons/minus.svg";
pub const PLUS: &str = "icons/plus.svg";
pub const MAXIMIZE: &str = "icons/maximize.svg";
pub const CLOSE: &str = "icons/close.svg";

/// GPUI paints SVGs as alpha masks, so the stroke color here is irrelevant.
macro_rules! icon {
    ($body:literal) => {
        concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" "##,
            r##"stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">"##,
            $body,
            "</svg>"
        )
    };
}

const ICONS: &[(&str, &str)] = &[
    (PREV, icon!(r#"<path d="M10 3.5 5.5 8l4.5 4.5"/>"#)),
    (NEXT, icon!(r#"<path d="M6 3.5 10.5 8 6 12.5"/>"#)),
    (
        MORE,
        icon!(r#"<path d="M3.5 8h.01M8 8h.01M12.5 8h.01" stroke-width="2.2"/>"#),
    ),
    (MINUS, icon!(r#"<path d="M4 8h8"/>"#)),
    (PLUS, icon!(r#"<path d="M4 8h8M8 4v8"/>"#)),
    (
        MAXIMIZE,
        icon!(r#"<rect x="4.5" y="4.5" width="7" height="7" rx="1"/>"#),
    ),
    (CLOSE, icon!(r#"<path d="m4.5 4.5 7 7m0-7-7 7"/>"#)),
];

/// Asset source the application registers so `svg().path(...)` can find the icons.
pub struct LumenAssets;

impl AssetSource for LumenAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, svg)| Cow::Borrowed(svg.as_bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p))
            .collect())
    }
}
