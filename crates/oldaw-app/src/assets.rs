//! Compile-time embedded assets (SVG icons), served to GPUI through `AssetSource`.
//!
//! `svg().path(Icon::Record.path())` resolves through the source passed to
//! `Application::new().with_assets(Assets)`. The icons are original 24 px line drawings with
//! a 2 px stroke; GPUI renders them as alpha masks, so their colour comes from `text_color`.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// The embedded asset source.
pub struct Assets;

/// Every icon of the application (a few are for views that are not built yet).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Alert,
    Buffer,
    Check,
    ChevronLeft,
    ChevronRight,
    Close,
    Console,
    Critical,
    Device,
    Disk,
    Info,
    Load,
    Lock,
    Marker,
    MarkerAdd,
    Meters,
    Next,
    Play,
    Prev,
    Record,
    Session,
    Setup,
    Stop,
    Timeline,
    Tracks,
    Undo,
    Unlock,
}

impl Icon {
    /// All icons, for tests and galleries.
    #[cfg(test)]
    pub const ALL: [Icon; 27] = [
        Icon::Alert,
        Icon::Buffer,
        Icon::Check,
        Icon::ChevronLeft,
        Icon::ChevronRight,
        Icon::Close,
        Icon::Console,
        Icon::Critical,
        Icon::Device,
        Icon::Disk,
        Icon::Info,
        Icon::Load,
        Icon::Lock,
        Icon::Marker,
        Icon::MarkerAdd,
        Icon::Meters,
        Icon::Next,
        Icon::Play,
        Icon::Prev,
        Icon::Record,
        Icon::Session,
        Icon::Setup,
        Icon::Stop,
        Icon::Timeline,
        Icon::Tracks,
        Icon::Undo,
        Icon::Unlock,
    ];

    /// Asset path of the icon.
    pub const fn path(self) -> &'static str {
        match self {
            Icon::Alert => "icons/alert.svg",
            Icon::Buffer => "icons/buffer.svg",
            Icon::Check => "icons/check.svg",
            Icon::ChevronLeft => "icons/chevron-left.svg",
            Icon::ChevronRight => "icons/chevron-right.svg",
            Icon::Close => "icons/close.svg",
            Icon::Console => "icons/console.svg",
            Icon::Critical => "icons/critical.svg",
            Icon::Device => "icons/device.svg",
            Icon::Disk => "icons/disk.svg",
            Icon::Info => "icons/info.svg",
            Icon::Load => "icons/load.svg",
            Icon::Lock => "icons/lock.svg",
            Icon::Marker => "icons/marker.svg",
            Icon::MarkerAdd => "icons/marker-add.svg",
            Icon::Meters => "icons/meters.svg",
            Icon::Next => "icons/next.svg",
            Icon::Play => "icons/play.svg",
            Icon::Prev => "icons/prev.svg",
            Icon::Record => "icons/record.svg",
            Icon::Session => "icons/session.svg",
            Icon::Setup => "icons/setup.svg",
            Icon::Stop => "icons/stop.svg",
            Icon::Timeline => "icons/timeline.svg",
            Icon::Tracks => "icons/tracks.svg",
            Icon::Undo => "icons/undo.svg",
            Icon::Unlock => "icons/unlock.svg",
        }
    }
}

const FILES: &[(&str, &[u8])] = &[
    ("icons/alert.svg", include_bytes!("../assets/icons/alert.svg")),
    ("icons/buffer.svg", include_bytes!("../assets/icons/buffer.svg")),
    ("icons/check.svg", include_bytes!("../assets/icons/check.svg")),
    ("icons/chevron-left.svg", include_bytes!("../assets/icons/chevron-left.svg")),
    ("icons/chevron-right.svg", include_bytes!("../assets/icons/chevron-right.svg")),
    ("icons/close.svg", include_bytes!("../assets/icons/close.svg")),
    ("icons/console.svg", include_bytes!("../assets/icons/console.svg")),
    ("icons/critical.svg", include_bytes!("../assets/icons/critical.svg")),
    ("icons/device.svg", include_bytes!("../assets/icons/device.svg")),
    ("icons/disk.svg", include_bytes!("../assets/icons/disk.svg")),
    ("icons/info.svg", include_bytes!("../assets/icons/info.svg")),
    ("icons/load.svg", include_bytes!("../assets/icons/load.svg")),
    ("icons/lock.svg", include_bytes!("../assets/icons/lock.svg")),
    ("icons/marker.svg", include_bytes!("../assets/icons/marker.svg")),
    ("icons/marker-add.svg", include_bytes!("../assets/icons/marker-add.svg")),
    ("icons/meters.svg", include_bytes!("../assets/icons/meters.svg")),
    ("icons/next.svg", include_bytes!("../assets/icons/next.svg")),
    ("icons/play.svg", include_bytes!("../assets/icons/play.svg")),
    ("icons/prev.svg", include_bytes!("../assets/icons/prev.svg")),
    ("icons/record.svg", include_bytes!("../assets/icons/record.svg")),
    ("icons/session.svg", include_bytes!("../assets/icons/session.svg")),
    ("icons/setup.svg", include_bytes!("../assets/icons/setup.svg")),
    ("icons/stop.svg", include_bytes!("../assets/icons/stop.svg")),
    ("icons/timeline.svg", include_bytes!("../assets/icons/timeline.svg")),
    ("icons/tracks.svg", include_bytes!("../assets/icons/tracks.svg")),
    ("icons/undo.svg", include_bytes!("../assets/icons/undo.svg")),
    ("icons/unlock.svg", include_bytes!("../assets/icons/unlock.svg")),
];

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(FILES.iter().find(|(name, _)| *name == path).map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(FILES
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_is_embedded_and_is_an_svg() {
        for icon in Icon::ALL {
            let bytes = Assets.load(icon.path()).unwrap().unwrap_or_else(|| panic!("{icon:?}"));
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(text.starts_with("<svg") && text.contains("viewBox=\"0 0 24 24\""), "{icon:?}");
        }
        assert_eq!(Assets.list("icons/").unwrap().len(), Icon::ALL.len());
        assert!(Assets.load("icons/nope.svg").unwrap().is_none());
    }
}
