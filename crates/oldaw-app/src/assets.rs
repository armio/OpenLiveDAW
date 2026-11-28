//! Compile-time embedded assets (SVG icons), served to GPUI through `AssetSource`.
//!
//! `svg().path("icons/record.svg")` resolves through whatever was passed to
//! `Application::new().with_assets(..)`.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

pub struct Assets;

const FILES: &[(&str, &[u8])] = &[
    (
        "icons/record.svg",
        include_bytes!("../assets/icons/record.svg"),
    ),
    ("icons/play.svg", include_bytes!("../assets/icons/play.svg")),
    ("icons/stop.svg", include_bytes!("../assets/icons/stop.svg")),
    (
        "icons/marker.svg",
        include_bytes!("../assets/icons/marker.svg"),
    ),
];

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(FILES
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(FILES
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}
