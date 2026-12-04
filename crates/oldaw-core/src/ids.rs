//! Strongly typed identifiers.
//!
//! Ids are small integers allocated by the [`Session`](crate::session::Session) that
//! owns the object. They are stable for the life of the session and never reused.

use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident, $prefix:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub u32);

        impl $name {
            /// The raw numeric value.
            #[inline]
            pub const fn get(self) -> u32 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!($prefix, "{}"), self.0)
            }
        }

        impl From<u32> for $name {
            fn from(v: u32) -> Self {
                $name(v)
            }
        }
    };
}

id_type!(
    /// Identifies a track within a session.
    TrackId,
    "T"
);
id_type!(
    /// Identifies a take (one continuous record pass) within a session.
    TakeId,
    "K"
);
id_type!(
    /// Identifies a marker within a session.
    MarkerId,
    "M"
);
id_type!(
    /// Identifies a region (song / loop range) within a session.
    RegionId,
    "R"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_and_serde_are_stable() {
        assert_eq!(TrackId(12).to_string(), "T12");
        assert_eq!(TakeId(3).to_string(), "K3");
        assert_eq!(serde_json::to_string(&MarkerId(7)).unwrap(), "7");
        let id: RegionId = serde_json::from_str("42").unwrap();
        assert_eq!(id, RegionId(42));
    }
}
