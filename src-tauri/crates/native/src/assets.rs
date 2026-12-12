//! The icons, in the binary: what [`gpui::AssetSource`] answers for an
//! `svg()` element, built by `build.rs` from `assets/icons/`.

use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

include!(concat!(env!("OUT_DIR"), "/icons.rs"));

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(FILES
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, markup)| Cow::Borrowed(*markup)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(FILES
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::new(*name))
            .collect())
    }
}

/// The family the page's `font-sans` resolves to on this machine.
///
/// The Studio skin sets no typeface of its own: the classic layout is
/// written in Tailwind's `--font-sans`, `-apple-system, BlinkMacSystemFont,
/// "Segoe UI", Roboto, "Helvetica Neue", "Noto Sans", Arial, sans-serif`,
/// and the webview draws in the first of them the system has. The same
/// family, resolved the same way, is what makes a line of text as wide here
/// as it is there. On Apple's systems the first of the stack is the system
/// UI font itself, which GPUI names `.SystemUI`.
pub fn ui_family(cx: &gpui::App) -> SharedString {
    if cfg!(target_os = "macos") {
        return ".SystemUI".into();
    }
    let installed = cx.text_system().all_font_names();
    let has = |family: &str| {
        installed
            .iter()
            .any(|name| name.eq_ignore_ascii_case(family))
    };
    ["Segoe UI", "Roboto", "Helvetica Neue", "Noto Sans", "Arial"]
        .into_iter()
        .find(|family| has(family))
        .map_or_else(|| ".SystemUI".into(), SharedString::from)
}
