//! Console model profiles as data: channel counts, RCP addresses, scene commands and
//! the channel colour table.
//!
//! Sources (see `docs/console-yamaha.md`): channel counts from Yamaha's "DM Series OSC
//! Specifications V2.0.0" (table "Max Channel Numbers") and the Bitfocus Companion
//! Yamaha RCP module's parameter lists (`DM7 Parameters-2.txt`, `DM3 Parameters-2.txt`);
//! colour names from the same OSC specification ("Label Color" values).

use oldaw_core::Rgb;
use oldaw_core::session::ConsoleChannelKind;

/// A run of channels of one kind with the same RCP label address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelGroup {
    pub kind: ConsoleChannelKind,
    pub count: u16,
    /// Label address prefix, e.g. `"MIXER:Current/InCh/Label"`; `/Name` and `/Color`
    /// are appended.
    pub label: &'static str,
}

impl ChannelGroup {
    pub fn name_address(&self) -> String {
        format!("{}/Name", self.label)
    }
    pub fn color_address(&self) -> String {
        format!("{}/Color", self.label)
    }
}

/// How a model reports scenes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneCommands {
    /// DM7 / DM5: scene numbers are text (`"12.00"`): `scpmode sstype "text"`, then
    /// `sscurrentt_ex <list>` and `ssinfot_ex <list> <number>`.
    Text { lists: &'static [&'static str] },
    /// DM3 / TF: integer numbers: `sscurrent_ex <list>` and `ssinfo_ex <list> <n>`.
    Integer { lists: &'static [&'static str] },
}

/// Everything the link needs to know about one console model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelProfile {
    /// Stable identifier, e.g. `"dm5-compact"`.
    pub id: &'static str,
    /// Name for people, e.g. `"DM5 Compact"`.
    pub name: &'static str,
    pub groups: &'static [ChannelGroup],
    pub scenes: SceneCommands,
    /// The profile was derived from documents for exactly this model (`false` for the
    /// generic fallback).
    pub documented: bool,
}

impl ModelProfile {
    pub fn group(&self, kind: ConsoleChannelKind) -> Option<&ChannelGroup> {
        self.groups.iter().find(|g| g.kind == kind)
    }

    /// The group whose name or colour address is `address`.
    pub fn group_for_address(&self, address: &str) -> Option<(&ChannelGroup, LabelField)> {
        let (prefix, field) = address.rsplit_once('/')?;
        let field = match field {
            "Name" => LabelField::Name,
            "Color" => LabelField::Color,
            _ => return None,
        };
        self.groups
            .iter()
            .find(|g| g.label == prefix)
            .map(|g| (g, field))
    }

    pub fn channel_count(&self, kind: ConsoleChannelKind) -> u16 {
        self.group(kind).map_or(0, |g| g.count)
    }
}

/// Which label field an address refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelField {
    Name,
    Color,
}

use ConsoleChannelKind as K;

const fn g(kind: ConsoleChannelKind, count: u16, label: &'static str) -> ChannelGroup {
    ChannelGroup { kind, count, label }
}

const IN: &str = "MIXER:Current/InCh/Label";
const MIX: &str = "MIXER:Current/Mix/Label";
const MTRX: &str = "MIXER:Current/Mtrx/Label";
const ST: &str = "MIXER:Current/St/Label";
const DCA: &str = "MIXER:Current/DCA/Label";

const DM_SCENES: SceneCommands = SceneCommands::Text {
    lists: &["scene_a"],
};

pub const DM7: ModelProfile = ModelProfile {
    id: "dm7",
    name: "DM7",
    groups: &[
        g(K::Input, 120, IN),
        g(K::Mix, 48, MIX),
        g(K::Matrix, 12, MTRX),
        g(K::Main, 4, ST),
        g(K::Dca, 24, DCA),
    ],
    scenes: DM_SCENES,
    documented: true,
};

pub const DM7_COMPACT: ModelProfile = ModelProfile {
    id: "dm7-compact",
    name: "DM7 Compact",
    groups: &[
        g(K::Input, 72, IN),
        g(K::Mix, 48, MIX),
        g(K::Matrix, 12, MTRX),
        g(K::Main, 4, ST),
        g(K::Dca, 24, DCA),
    ],
    scenes: DM_SCENES,
    documented: true,
};

pub const DM5: ModelProfile = ModelProfile {
    id: "dm5",
    name: "DM5",
    groups: &[
        g(K::Input, 60, IN),
        g(K::Mix, 24, MIX),
        g(K::Matrix, 12, MTRX),
        g(K::Main, 4, ST),
        g(K::Dca, 24, DCA),
    ],
    scenes: DM_SCENES,
    documented: true,
};

pub const DM5_COMPACT: ModelProfile = ModelProfile {
    id: "dm5-compact",
    name: "DM5 Compact",
    groups: &[
        g(K::Input, 48, IN),
        g(K::Mix, 24, MIX),
        g(K::Matrix, 12, MTRX),
        g(K::Main, 4, ST),
        g(K::Dca, 24, DCA),
    ],
    scenes: DM_SCENES,
    documented: true,
};

pub const DM3: ModelProfile = ModelProfile {
    id: "dm3",
    name: "DM3",
    groups: &[
        g(K::Input, 16, IN),
        g(K::StereoInput, 2, "MIXER:Current/StInCh/Label"),
        g(K::Other, 4, "MIXER:Current/FxRtnCh/Label"),
        g(K::Mix, 6, MIX),
        g(K::Matrix, 2, MTRX),
        g(K::Main, 2, ST),
    ],
    scenes: SceneCommands::Integer {
        lists: &["scene_a", "scene_b"],
    },
    documented: true,
};

/// Used when the console reports a product name no profile matches: DM-series
/// addresses with generous counts (channels the console does not have answer with an
/// error, which the link ignores).
pub const GENERIC: ModelProfile = ModelProfile {
    id: "generic",
    name: "Yamaha console",
    groups: &[
        g(K::Input, 64, IN),
        g(K::Mix, 24, MIX),
        g(K::Matrix, 8, MTRX),
        g(K::Main, 2, ST),
    ],
    scenes: DM_SCENES,
    documented: false,
};

/// Every profile, most specific first.
pub const PROFILES: [&ModelProfile; 6] = [&DM7_COMPACT, &DM5_COMPACT, &DM7, &DM5, &DM3, &GENERIC];

/// Look a profile up by its [`ModelProfile::id`].
pub fn profile_by_id(id: &str) -> Option<&'static ModelProfile> {
    PROFILES.iter().copied().find(|p| p.id == id)
}

/// Pick the profile for the product name a console reports (`devinfo productname`).
/// The exact strings the DM consoles send are not documented, so this matches loosely:
/// `"DM5 Compact"`, `"DM5C"`, `"DM5-Compact"` all select the DM5 Compact profile.
pub fn profile_for_product(product: &str) -> &'static ModelProfile {
    let n: String = product
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let compact = n.contains("compact") || n.ends_with('c') && n.len() <= 6;
    if n.contains("dm7") {
        if compact { &DM7_COMPACT } else { &DM7 }
    } else if n.contains("dm5") {
        if compact { &DM5_COMPACT } else { &DM5 }
    } else if n.contains("dm3") {
        &DM3
    } else {
        &GENERIC
    }
}

/// One entry of the console colour table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConsoleColor {
    /// The name the console uses (`"SkyBlue"`).
    pub name: &'static str,
    /// The track colour used for it. Each is the nearest colour of the app's 24-colour
    /// track palette, so console-coloured tracks show as a named swatch there.
    pub rgb: Rgb,
}

/// DM-series channel colours ("Label Color" values in the DM OSC specification:
/// Blue/Green/Orange/Pink/Purple/Red/SkyBlue/Yellow/Cyan/Magenta/Off). The order of the
/// first nine follows the Companion module's list (`rcpNames.json`, `chColors`), used to
/// interpret a numeric colour value should a console send one.
pub const COLORS: [ConsoleColor; 11] = [
    ConsoleColor {
        name: "Blue",
        rgb: Rgb::from_u32(0x3B82F6),
    },
    ConsoleColor {
        name: "Orange",
        rgb: Rgb::from_u32(0xFB923C),
    },
    ConsoleColor {
        name: "Yellow",
        rgb: Rgb::from_u32(0xFACC15),
    },
    ConsoleColor {
        name: "Purple",
        rgb: Rgb::from_u32(0xA78BFA),
    },
    ConsoleColor {
        name: "Cyan",
        rgb: Rgb::from_u32(0x22D3EE),
    },
    ConsoleColor {
        name: "Magenta",
        rgb: Rgb::from_u32(0xD946EF),
    },
    ConsoleColor {
        name: "Red",
        rgb: Rgb::from_u32(0xF87171),
    },
    ConsoleColor {
        name: "Green",
        rgb: Rgb::from_u32(0x34D399),
    },
    // "Off": no colour on the console; the session's neutral track colour.
    ConsoleColor {
        name: "Off",
        rgb: oldaw_core::color::NEUTRAL_TRACK_COLOR,
    },
    ConsoleColor {
        name: "SkyBlue",
        rgb: Rgb::from_u32(0x60A5FA),
    },
    ConsoleColor {
        name: "Pink",
        rgb: Rgb::from_u32(0xF472B6),
    },
];

/// Map a console colour value to a table entry. Accepts the names in any case and
/// spacing (`"Sky Blue"`, `"skyblue"`) and a numeric index into [`COLORS`].
pub fn color_for(value: &str) -> Option<&'static ConsoleColor> {
    let key: String = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    if let Ok(i) = key.parse::<usize>() {
        return COLORS.get(i);
    }
    let key = match key.as_str() {
        "lightblue" => "skyblue",
        "none" | "black" => "off",
        k => k,
    };
    COLORS.iter().find(|c| c.name.eq_ignore_ascii_case(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_names_select_profiles() {
        assert_eq!(profile_for_product("DM5 Compact").id, "dm5-compact");
        assert_eq!(profile_for_product("DM5C").id, "dm5-compact");
        assert_eq!(profile_for_product("DM5").id, "dm5");
        assert_eq!(profile_for_product("DM7 Compact").id, "dm7-compact");
        assert_eq!(profile_for_product("DM7").id, "dm7");
        assert_eq!(profile_for_product("DM3 Standard").id, "dm3");
        assert_eq!(profile_for_product("DM3").id, "dm3");
        assert_eq!(profile_for_product("CL5").id, "generic");
        assert_eq!(DM5_COMPACT.channel_count(K::Input), 48);
        assert_eq!(DM5_COMPACT.channel_count(K::Mix), 24);
        assert_eq!(DM5_COMPACT.channel_count(K::Matrix), 12);
        for p in PROFILES {
            assert_eq!(profile_by_id(p.id), Some(p));
        }
    }

    #[test]
    fn addresses_resolve() {
        let (grp, f) = DM5
            .group_for_address("MIXER:Current/Mix/Label/Color")
            .unwrap();
        assert_eq!((grp.kind, f), (K::Mix, LabelField::Color));
        assert!(
            DM5.group_for_address("MIXER:Current/Mix/Fader/On")
                .is_none()
        );
    }

    #[test]
    fn colours_resolve() {
        assert_eq!(color_for("SkyBlue").unwrap().name, "SkyBlue");
        assert_eq!(color_for("sky blue").unwrap().name, "SkyBlue");
        assert_eq!(color_for("0").unwrap().name, "Blue");
        assert_eq!(color_for("8").unwrap().name, "Off");
        assert!(color_for("Mauve").is_none());
        assert!(color_for("").is_none());
        // Every console colour is a distinct track colour.
        let mut rgbs: Vec<u32> = COLORS.iter().map(|c| c.rgb.to_u32()).collect();
        rgbs.sort();
        rgbs.dedup();
        assert_eq!(rgbs.len(), COLORS.len());
    }
}
