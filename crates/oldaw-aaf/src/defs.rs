//! Identifiers from the AAF object specification (class ids, local property
//! ids, well-known definition ids) used by the writer.

use crate::om::{Auid, auid};

const fn class(n: u16) -> Auid {
    auid(
        0x0d01_0101,
        0x0101,
        n << 8,
        [0x06, 0x0e, 0x2b, 0x34, 0x02, 0x06, 0x01, 0x01],
    )
}
const fn label(d1: u32, d2: u16, d3: u16, last: u8) -> Auid {
    auid(d1, d2, d3, [0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, last])
}

/// CLSID in the compound file header for 512-byte-sector AAF files ("AAFB").
pub(crate) const FILE_KIND_512: Auid = auid(
    0x4246_4141,
    0x000d,
    0x4d4f,
    [0x06, 0x0e, 0x2b, 0x34, 0x01, 0x01, 0x01, 0xff],
);
/// CLSID in the compound file header for 4096-byte-sector AAF files.
pub(crate) const FILE_KIND_4K: Auid = auid(
    0x0d01_0201,
    0x0200,
    0x0000,
    [0x06, 0x0e, 0x2b, 0x34, 0x03, 0x02, 0x01, 0x01],
);
/// CLSID of the root storage (the AAF `Root` class).
pub(crate) const CLASS_ROOT: Auid = auid(
    0xb3b3_98a5,
    0x1c90,
    0x11d4,
    [0x80, 0x53, 0x08, 0x00, 0x36, 0x21, 0x08, 0x04],
);

pub(crate) const CLASS_FILLER: Auid = class(0x09);
pub(crate) const CLASS_SEQUENCE: Auid = class(0x0f);
pub(crate) const CLASS_SOURCE_CLIP: Auid = class(0x11);
pub(crate) const CLASS_TIMECODE: Auid = class(0x14);
pub(crate) const CLASS_CONTENT_STORAGE: Auid = class(0x18);
pub(crate) const CLASS_DATA_DEFINITION: Auid = class(0x1b);
pub(crate) const CLASS_CONTAINER_DEFINITION: Auid = class(0x20);
pub(crate) const CLASS_DICTIONARY: Auid = class(0x22);
pub(crate) const CLASS_WAVE_DESCRIPTOR: Auid = class(0x2c);
pub(crate) const CLASS_TAPE_DESCRIPTOR: Auid = class(0x2e);
pub(crate) const CLASS_HEADER: Auid = class(0x2f);
pub(crate) const CLASS_IDENTIFICATION: Auid = class(0x30);
pub(crate) const CLASS_NETWORK_LOCATOR: Auid = class(0x32);
pub(crate) const CLASS_COMPOSITION_MOB: Auid = class(0x35);
pub(crate) const CLASS_MASTER_MOB: Auid = class(0x36);
pub(crate) const CLASS_SOURCE_MOB: Auid = class(0x37);
pub(crate) const CLASS_EVENT_MOB_SLOT: Auid = class(0x39);
pub(crate) const CLASS_TIMELINE_MOB_SLOT: Auid = class(0x3b);
pub(crate) const CLASS_DESCRIPTIVE_MARKER: Auid = class(0x41);

// Root
pub(crate) const PID_ROOT_METADICTIONARY: u16 = 0x0001;
pub(crate) const PID_ROOT_HEADER: u16 = 0x0002;
// Component
pub(crate) const PID_COMPONENT_DATADEFINITION: u16 = 0x0201;
pub(crate) const PID_COMPONENT_LENGTH: u16 = 0x0202;
// Event
pub(crate) const PID_EVENT_POSITION: u16 = 0x0601;
pub(crate) const PID_EVENT_COMMENT: u16 = 0x0602;
// Sequence
pub(crate) const PID_SEQUENCE_COMPONENTS: u16 = 0x1001;
// SourceReference / SourceClip
pub(crate) const PID_SOURCEREF_SOURCEID: u16 = 0x1101;
pub(crate) const PID_SOURCEREF_SOURCEMOBSLOTID: u16 = 0x1102;
pub(crate) const PID_SOURCECLIP_STARTTIME: u16 = 0x1201;
// Timecode
pub(crate) const PID_TIMECODE_START: u16 = 0x1501;
pub(crate) const PID_TIMECODE_FPS: u16 = 0x1502;
pub(crate) const PID_TIMECODE_DROP: u16 = 0x1503;
// ContentStorage
pub(crate) const PID_CONTENT_MOBS: u16 = 0x1901;
// DefinitionObject
pub(crate) const PID_DEF_IDENTIFICATION: u16 = 0x1b01;
pub(crate) const PID_DEF_NAME: u16 = 0x1b02;
pub(crate) const PID_DEF_DESCRIPTION: u16 = 0x1b03;
// Dictionary
pub(crate) const PID_DICT_DATADEFINITIONS: u16 = 0x2605;
pub(crate) const PID_DICT_CONTAINERDEFINITIONS: u16 = 0x2608;
// EssenceDescriptor / FileDescriptor / WAVEDescriptor / NetworkLocator
pub(crate) const PID_ESSENCEDESC_LOCATOR: u16 = 0x2f01;
pub(crate) const PID_FILEDESC_SAMPLERATE: u16 = 0x3001;
pub(crate) const PID_FILEDESC_LENGTH: u16 = 0x3002;
pub(crate) const PID_FILEDESC_CONTAINERFORMAT: u16 = 0x3004;
pub(crate) const PID_WAVEDESC_SUMMARY: u16 = 0x3801;
pub(crate) const PID_NETLOC_URLSTRING: u16 = 0x4001;
// Header
pub(crate) const PID_HEADER_BYTEORDER: u16 = 0x3b01;
pub(crate) const PID_HEADER_LASTMODIFIED: u16 = 0x3b02;
pub(crate) const PID_HEADER_CONTENT: u16 = 0x3b03;
pub(crate) const PID_HEADER_DICTIONARY: u16 = 0x3b04;
pub(crate) const PID_HEADER_VERSION: u16 = 0x3b05;
pub(crate) const PID_HEADER_IDENTIFICATIONLIST: u16 = 0x3b06;
pub(crate) const PID_HEADER_OBJECTMODELVERSION: u16 = 0x3b07;
pub(crate) const PID_HEADER_OPERATIONALPATTERN: u16 = 0x3b09;
// Identification
pub(crate) const PID_IDENT_COMPANYNAME: u16 = 0x3c01;
pub(crate) const PID_IDENT_PRODUCTNAME: u16 = 0x3c02;
pub(crate) const PID_IDENT_PRODUCTVERSION: u16 = 0x3c03;
pub(crate) const PID_IDENT_PRODUCTVERSIONSTRING: u16 = 0x3c04;
pub(crate) const PID_IDENT_PRODUCTID: u16 = 0x3c05;
pub(crate) const PID_IDENT_DATE: u16 = 0x3c06;
pub(crate) const PID_IDENT_PLATFORM: u16 = 0x3c08;
pub(crate) const PID_IDENT_GENERATIONAUID: u16 = 0x3c09;
// Mob / SourceMob
pub(crate) const PID_MOB_MOBID: u16 = 0x4401;
pub(crate) const PID_MOB_NAME: u16 = 0x4402;
pub(crate) const PID_MOB_SLOTS: u16 = 0x4403;
pub(crate) const PID_MOB_LASTMODIFIED: u16 = 0x4404;
pub(crate) const PID_MOB_CREATIONTIME: u16 = 0x4405;
pub(crate) const PID_MOB_USAGECODE: u16 = 0x4408;
pub(crate) const PID_SOURCEMOB_ESSENCEDESCRIPTION: u16 = 0x4701;
// MobSlot / TimelineMobSlot / EventMobSlot
pub(crate) const PID_MOBSLOT_SLOTID: u16 = 0x4801;
pub(crate) const PID_MOBSLOT_SLOTNAME: u16 = 0x4802;
pub(crate) const PID_MOBSLOT_SEGMENT: u16 = 0x4803;
pub(crate) const PID_MOBSLOT_PHYSICALTRACKNUMBER: u16 = 0x4804;
pub(crate) const PID_EVENTMOBSLOT_EDITRATE: u16 = 0x4901;
pub(crate) const PID_TIMELINEMOBSLOT_EDITRATE: u16 = 0x4b01;
pub(crate) const PID_TIMELINEMOBSLOT_ORIGIN: u16 = 0x4b02;

/// Property paths (from the root object) of the two Dictionary sets weak
/// references point into.
pub(crate) const PATH_DATADEFINITIONS: [u16; 3] = [
    PID_ROOT_HEADER,
    PID_HEADER_DICTIONARY,
    PID_DICT_DATADEFINITIONS,
];
pub(crate) const PATH_CONTAINERDEFINITIONS: [u16; 3] = [
    PID_ROOT_HEADER,
    PID_HEADER_DICTIONARY,
    PID_DICT_CONTAINERDEFINITIONS,
];

// Data definitions
pub(crate) const DATADEF_PICTURE: Auid = label(0x0103_0202, 0x0100, 0x0000, 0x01);
pub(crate) const DATADEF_SOUND: Auid = label(0x0103_0202, 0x0200, 0x0000, 0x01);
pub(crate) const DATADEF_TIMECODE: Auid = label(0x0103_0201, 0x0100, 0x0000, 0x01);
pub(crate) const DATADEF_DESCRIPTIVE_METADATA: Auid = label(0x0103_0201, 0x1000, 0x0000, 0x01);
pub(crate) const DATADEF_LEGACY_PICTURE: Auid = auid(
    0x6f3c_8ce1,
    0x6cef,
    0x11d2,
    [0x80, 0x7d, 0x00, 0x60, 0x08, 0x14, 0x3e, 0x6f],
);
pub(crate) const DATADEF_LEGACY_SOUND: Auid = auid(
    0x78e1_ebe1,
    0x6cef,
    0x11d2,
    [0x80, 0x7d, 0x00, 0x60, 0x08, 0x14, 0x3e, 0x6f],
);
pub(crate) const DATADEF_LEGACY_TIMECODE: Auid = auid(
    0x7f27_5e81,
    0x77e5,
    0x11d2,
    [0x80, 0x7f, 0x00, 0x60, 0x08, 0x14, 0x3e, 0x6f],
);

/// (id, name, description) of the data definitions written to the Dictionary.
/// The modern ids are the ones referenced; the legacy ones are listed so that
/// tools appending legacy-typed objects find them.
pub(crate) const DATA_DEFINITIONS: [(Auid, &str, &str); 7] = [
    (DATADEF_PICTURE, "DataDef_Picture", "Picture data"),
    (DATADEF_SOUND, "DataDef_Sound", "Sound data"),
    (DATADEF_TIMECODE, "DataDef_Timecode", "Timecode data"),
    (
        DATADEF_DESCRIPTIVE_METADATA,
        "DataDef_DescriptiveMetadata",
        "Descriptive metadata",
    ),
    (
        DATADEF_LEGACY_PICTURE,
        "DataDef_LegacyPicture",
        "Picture data (legacy)",
    ),
    (
        DATADEF_LEGACY_SOUND,
        "DataDef_LegacySound",
        "Sound data (legacy)",
    ),
    (
        DATADEF_LEGACY_TIMECODE,
        "DataDef_LegacyTimecode",
        "Timecode data (legacy)",
    ),
];

/// `ContainerDef_AAF`: what Pro Tools puts on the descriptor of an external WAV.
pub(crate) const CONTAINERDEF_AAF: Auid = auid(
    0x4313_b571,
    0xd8ba,
    0x11d2,
    [0x80, 0x9b, 0x00, 0x60, 0x08, 0x14, 0x3e, 0x6f],
);
/// `ContainerDef_External`.
pub(crate) const CONTAINERDEF_EXTERNAL: Auid = auid(
    0x4313_b572,
    0xd8ba,
    0x11d2,
    [0x80, 0x9b, 0x00, 0x60, 0x08, 0x14, 0x3e, 0x6f],
);
pub(crate) const CONTAINER_DEFINITIONS: [(Auid, &str, &str); 2] = [
    (
        CONTAINERDEF_EXTERNAL,
        "ContainerDef_External",
        "External Container",
    ),
    (CONTAINERDEF_AAF, "ContainerDef_AAF", "AAF Container"),
];

/// `Usage_TopLevel`: marks the composition an importer should open.
pub(crate) const USAGE_TOP_LEVEL: Auid = label(0x0d01_0102, 0x0101, 0x0700, 0x01);
/// Operational pattern "AAF Edit Protocol".
pub(crate) const OPDEF_EDIT_PROTOCOL: Auid = label(0x0d01_1201, 0x0100, 0x0000, 0x05);

/// First 16 bytes of every mob id written: SMPTE UMID label (12 bytes),
/// length 0x13, instance number 0. The remaining 16 bytes are a UUID.
pub(crate) const UMID_PREFIX: [u8; 16] = [
    0x06, 0x0a, 0x2b, 0x34, 0x01, 0x01, 0x01, 0x05, 0x01, 0x01, 0x0f, 0x20, 0x13, 0x00, 0x00, 0x00,
];

/// `CommentMarkerColor` written on every marker: an `RGBColor` record of
/// three little-endian `u16` (the red Media Composer uses by default).
/// Markers exported by Media Composer and Resolve always carry a colour next
/// to the name, so importers may expect the pair.
pub(crate) const MARKER_COLOR: [u8; 6] = {
    let (r, g, b) = (
        41_471u16.to_le_bytes(),
        12_134u16.to_le_bytes(),
        6_564u16.to_le_bytes(),
    );
    [r[0], r[1], g[0], g[1], b[0], b[1]]
};
