#!/usr/bin/env python3
"""Generate crates/oldaw-aaf/assets/metadict.bin.

The AAF MetaDictionary (class, property and type definitions) is a fixed
table: it does not depend on the session being exported.  Instead of
re-implementing the whole meta-model serialiser in Rust, the storage subtree
`/MetaDictionary-1` of an empty file written by pyaaf2 (the project's AAF
oracle) is captured once and embedded in the crate with `include_bytes!`.
The Rust writer copies it verbatim into every AAF it writes and builds
everything else (Header, Dictionary, ContentStorage, Mobs ...) itself.

Run (from anywhere; needs `pip install pyaaf2==1.7.1`):

    python3 crates/oldaw-aaf/tools/gen_template.py

The output is deterministic for a given pyaaf2 version; the script refuses to
run with another version unless --any-version is given.  With --check nothing
is written: the script exits non-zero if the committed asset differs from
what it would generate (the test suite runs this when pyaaf2 is installed).

Blob layout (all integers little-endian):

    magic      16 bytes  b"OLDAW-AAF-TPL-1\\0"
    u32        n_consts
      n x { u8 name_len, name (ASCII), u32 value }
    u16        n_clsids
      n x 16 bytes        (CLSID exactly as stored in a directory entry)
    u32        n_top_level_nodes
      nodes, depth first:
        kind u8 = 0  storage: u8 name_len, name, u16 clsid_index, u32 n_children, children
        kind u8 = 1  stream : u8 name_len, name, u32 len, bytes
        kind u8 = 2  stream named "properties": u32 len, bytes

Constants:
    pid.<Class>.<Property>   dynamically allocated local property ids (>= 0x8000)
    count.classdefs / count.typedefs   informational
"""
import io
import os
import shutil
import struct
import sys
import tempfile

import aaf2

EXPECTED_VERSION = "1.7.1"
MAGIC = b"OLDAW-AAF-TPL-1\0"
HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "assets", "metadict.bin")

# Extension properties the Rust writer uses (class name, property name).
WANTED_DYNAMIC = [
    ("CommentMarker", "CommentMarkerUser"),
    ("CommentMarker", "CommentMarkerColor"),
]


def build_template(path):
    """Write the file the MetaDictionary is captured from: pyaaf2 defaults
    (4096-byte sectors, Avid extensions registered) plus one throw-away mob."""
    with aaf2.open(path, "w") as f:
        # Touch the two Dictionary sets the writer points weak references at, so
        # that pyaaf2 allocates their entries in the "referenced properties" table.
        desc = f.create.WAVEDescriptor()
        desc["Summary"].value = bytearray(b"RIFF")
        desc["SampleRate"].value = 48000
        desc["Length"].value = 1
        desc["ContainerFormat"].value = f.dictionary.lookup_containerdef("AAF")
        mob = f.create.SourceMob("template")
        mob.descriptor = desc
        slot = mob.create_timeline_slot(edit_rate=48000, slot_id=1)
        slot.segment = f.create.Filler("sound", 1)
        f.content.mobs.append(mob)


def main():
    if aaf2.__version__ != EXPECTED_VERSION and "--any-version" not in sys.argv:
        sys.exit("pyaaf2 %s expected, found %s (pass --any-version to override)" % (EXPECTED_VERSION, aaf2.__version__))

    tmpdir = tempfile.mkdtemp(prefix="oldaw-aaf-tpl-")
    path = os.path.join(tmpdir, "template.aaf")
    build_template(path)
    consts = {}
    clsids = []
    clsid_index = {}
    out = io.BytesIO()

    with aaf2.open(path, "r") as f:
        md = f.metadict
        consts["count.classdefs"] = len(md["ClassDefinitions"].references)
        consts["count.typedefs"] = len(md["TypeDefinitions"].references)
        for cname, pname in WANTED_DYNAMIC:
            cd = md.classdefs_by_name[cname]
            found = [p for p in cd["Properties"].values() if p.property_name == pname]
            assert len(found) == 1, (cname, pname)
            assert found[0].pid >= 0x8000
            consts["pid.%s.%s" % (cname, pname)] = found[0].pid
        table = [list(p) for p in f.weakref_table]
        assert table[0] == [0x0001, 0x0003], table
        assert table[1] == [0x0001, 0x0004], table
        assert [0x0002, 0x3B04, 0x2605] in table and [0x0002, 0x3B04, 0x2608] in table, table

        def emit(entry):
            name = entry.name
            raw = name.encode("ascii")
            assert 0 < len(raw) < 32
            if entry.isdir():
                cid = bytes(entry.class_id.bytes_le) if entry.class_id is not None else b"\0" * 16
                if cid not in clsid_index:
                    clsid_index[cid] = len(clsids)
                    clsids.append(cid)
                children = sorted(entry.listdir(), key=lambda e: (len(e.name), e.name.upper()))
                out.write(struct.pack("<BB", 0, len(raw)) + raw + struct.pack("<HI", clsid_index[cid], len(children)))
                for c in children:
                    emit(c)
            else:
                payload = entry.open("r").read()
                assert len(payload) == entry.byte_size
                if name == "properties":
                    out.write(struct.pack("<BI", 2, len(payload)) + payload)
                else:
                    out.write(struct.pack("<BB", 1, len(raw)) + raw + struct.pack("<I", len(payload)) + payload)

        tops = [f.cfb.find("/MetaDictionary-1"), f.cfb.find("/referenced properties")]
        for t in tops:
            emit(t)

    blob = io.BytesIO()
    blob.write(MAGIC)
    blob.write(struct.pack("<I", len(consts)))
    for k in sorted(consts):
        kb = k.encode("ascii")
        blob.write(struct.pack("<B", len(kb)) + kb + struct.pack("<I", consts[k]))
    blob.write(struct.pack("<H", len(clsids)))
    for c in clsids:
        blob.write(c)
    blob.write(struct.pack("<I", 2))
    blob.write(out.getvalue())

    if "--check" in sys.argv:
        shutil.rmtree(tmpdir, ignore_errors=True)
        with open(OUT, "rb") as fh:
            current = fh.read()
        if current != blob.getvalue():
            sys.exit("%s is out of date: regenerate it with this script" % os.path.normpath(OUT))
        print("%s is up to date (%d bytes)" % (os.path.normpath(OUT), len(current)))
        return

    with open(OUT, "wb") as fh:
        fh.write(blob.getvalue())
    shutil.rmtree(tmpdir, ignore_errors=True)
    print("wrote %s: %d bytes, consts=%s, clsids=%d" % (os.path.normpath(OUT), blob.tell(), consts, len(clsids)))


if __name__ == "__main__":
    main()
