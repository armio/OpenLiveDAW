#!/usr/bin/env python3
"""Read an AAF back with pyaaf2 (the project's AAF oracle) for the oldaw-aaf tests.

    readback.py --probe                      exit 0 and print the aaf2 version if aaf2 is importable
    readback.py FILE                         canonical JSON description of the session
    readback.py --resave IN OUT              open a copy of IN read/write with aaf2, edit it, save it as OUT,
                                             print the JSON description of OUT
    readback.py --structure FILE             per-class property sets and stored forms, as JSON
    readback.py --reference SPEC.json OUT    write the composition described by SPEC.json with aaf2 itself
    readback.py --cfb FILE                   compound-file level facts (header fields, stream sizes), as JSON
    readback.py --rawdiff OURS REFERENCE     byte-level differences, object by object and property by property

Everything is printed as one JSON document with sorted keys on stdout.
"""
import json
import os
import shutil
import struct
import sys
from urllib.parse import unquote, urlparse

try:
    import aaf2
    from aaf2 import properties as P
except Exception as exc:  # pragma: no cover - reported to the Rust test as "missing"
    if "--probe" in sys.argv:
        print("aaf2 not importable: %r" % (exc,))
        sys.exit(3)
    raise


def rational(r):
    return [int(r.numerator), int(r.denominator)]


def parse_summary(data):
    """Independent parse of the RIFF/WAVE header stored in WAVEDescriptor::Summary."""
    data = bytes(data)
    out = {"summary_len": len(data)}
    if len(data) < 12 or data[0:4] != b"RIFF" or data[8:12] != b"WAVE":
        out["summary_error"] = "not RIFF/WAVE"
        return out
    out["riff_size"] = struct.unpack_from("<I", data, 4)[0]
    pos = 12
    while pos + 8 <= len(data):
        ckid, cksz = struct.unpack_from("<4sI", data, pos)
        if ckid == b"fmt ":
            tag, ch, sr, bps, align, bits = struct.unpack_from("<HHIIHH", data, pos + 8)
            out.update(format_tag=tag, channels=ch, sample_rate=sr, byte_rate=bps, block_align=align, bits=bits)
        elif ckid == b"data":
            out["data_size"] = cksz
            break
        pos += 8 + cksz + (cksz & 1)
    return out


def describe_source(master):
    """Follow MasterMob -> file SourceMob (-> tape SourceMob)."""
    d = {"master_name": master.name, "master_class": master.classdef.class_name}
    mslot = master.slots[0]
    d["master_slot_id"] = mslot.slot_id
    d["master_edit_rate"] = rational(mslot.edit_rate)
    mclip = mslot.segment
    d["master_clip_class"] = mclip.classdef.class_name
    d["master_clip_length"] = mclip.length
    d["master_clip_start"] = mclip.start
    src = mclip.mob
    d["source_name"] = src.name
    d["source_class"] = src.classdef.class_name
    desc = src.descriptor
    d["descriptor"] = desc.classdef.class_name
    d["descriptor_sample_rate"] = rational(desc["SampleRate"].value)
    d["source_length"] = desc["Length"].value
    cf = desc["ContainerFormat"].value if "ContainerFormat" in desc else None
    d["container"] = cf.name if cf is not None else None
    locs = list(desc["Locator"].value)
    d["locator_count"] = len(locs)
    d["locator_class"] = locs[0].classdef.class_name
    url = locs[0]["URLString"].value
    d["url"] = url
    pr = urlparse(url)
    d["url_scheme"] = pr.scheme
    d["url_host"] = pr.netloc
    d["path"] = unquote(pr.path)
    d.update(parse_summary(desc["Summary"].value))
    sslot = src.slots[0]
    d["source_slot_id"] = sslot.slot_id
    d["source_edit_rate"] = rational(sslot.edit_rate)
    sclip = sslot.segment
    d["source_clip_length"] = sclip.length
    tape = sclip.mob
    if tape is None:
        d["time_reference"] = None
        d["chain_end_is_null"] = sclip.mob_id.int == 0 if hasattr(sclip.mob_id, "int") else str(sclip.mob_id).endswith("00000000.00000000.00000000.00000000")
    else:
        d["time_reference"] = sclip.start
        d["tape_class"] = tape.classdef.class_name
        d["tape_descriptor"] = tape.descriptor.classdef.class_name
        tslot = [s for s in tape.slots if s.slot_id == sclip.slot_id][0]
        d["tape_slot_edit_rate"] = rational(tslot.edit_rate)
        d["tape_slot_length"] = tslot.segment.length
        tcs = [s.segment for s in tape.slots if s.segment.classdef.class_name == "Timecode"]
        d["tape_timecode"] = [{"start": t.start, "fps": t.fps, "drop": bool(t.drop), "length": t.length} for t in tcs]
    return d


def describe(path):
    with aaf2.open(path, "r") as f:
        out = {}
        h = f.header
        out["header"] = {
            "version": [h["Version"].value["major"], h["Version"].value["minor"]],
            "byte_order": h["ByteOrder"].value,
            "object_model_version": h["ObjectModelVersion"].value,
            "operational_pattern": str(h["OperationalPattern"].value) if "OperationalPattern" in h else None,
            "last_modified": h["LastModified"].value.isoformat(),
        }
        ident = list(h["IdentificationList"].value)[-1]
        out["identification"] = {
            "company": ident["CompanyName"].value,
            "product": ident["ProductName"].value,
            "version": ident["ProductVersionString"].value,
            "product_version": dict(ident["ProductVersion"].value) if "ProductVersion" in ident else None,
            "product_id": str(ident["ProductID"].value),
            "platform": ident["Platform"].value,
            "date": ident["Date"].value.isoformat(),
            "generation": str(ident["GenerationAUID"].value),
        }
        out["sector_size"] = f.cfb.sector_size
        counts = {}
        for mob in f.content.mobs:
            counts[mob.classdef.class_name] = counts.get(mob.classdef.class_name, 0) + 1
        out["mob_counts"] = counts
        out["datadefs"] = sorted(d.name for d in f.dictionary["DataDefinitions"].value)
        out["metadict"] = [len(f.metadict["ClassDefinitions"].references), len(f.metadict["TypeDefinitions"].references)]

        tops = list(f.content.toplevel())
        out["toplevel_count"] = len(tops)
        comp = tops[0]
        out["composition"] = {
            "name": comp.name,
            "class": comp.classdef.class_name,
            "usage": comp.usage,
            "mob_id": str(comp.mob_id),
            "created": comp["CreationTime"].value.isoformat(),
            "slot_ids": [s.slot_id for s in comp.slots],
        }
        out["tracks"] = []
        out["markers"] = []
        out["timecode"] = None
        source_cache = {}
        for slot in comp.slots:
            seg = slot.segment
            cls = seg.classdef.class_name
            kind = slot.classdef.class_name
            if cls == "Timecode":
                out["timecode"] = {
                    "start": seg.start,
                    "fps": seg.fps,
                    "drop": bool(seg.drop),
                    "length": seg.length,
                    "edit_rate": rational(slot.edit_rate),
                    "slot_id": slot.slot_id,
                    "slot_class": kind,
                    "datadef": seg["DataDefinition"].value.name,
                }
                continue
            if kind == "EventMobSlot":
                for c in seg.components:
                    m = {
                        "class": c.classdef.class_name,
                        "position": c["Position"].value,
                        "comment": c["Comment"].value,
                        "name": c["CommentMarkerUser"].value if "CommentMarkerUser" in c else None,
                        "color": [c["CommentMarkerColor"].value[k] for k in ("red", "green", "blue")] if "CommentMarkerColor" in c else None,
                        "length": c.length if "Length" in c else None,
                        "edit_rate": rational(slot.edit_rate),
                        "datadef": c["DataDefinition"].value.name,
                        "slot_id": slot.slot_id,
                    }
                    out["markers"].append(m)
                continue
            track = {
                "name": slot.name,
                "slot_id": slot.slot_id,
                "slot_class": kind,
                "physical_track": slot["PhysicalTrackNumber"].value if "PhysicalTrackNumber" in slot else None,
                "edit_rate": rational(slot.edit_rate),
                "origin": slot["Origin"].value,
                "segment": cls,
                "length": seg.length,
                "datadef": seg["DataDefinition"].value.name,
                "component_classes": [],
                "clips": [],
            }
            comps = list(seg.components) if cls == "Sequence" else [seg]
            pos = 0
            for c in comps:
                cc = c.classdef.class_name
                track["component_classes"].append(cc)
                if cc == "SourceClip":
                    master = c.mob
                    key = str(master.mob_id)
                    if key not in source_cache:
                        source_cache[key] = describe_source(master)
                    clip = dict(source_cache[key])
                    clip.update(
                        timeline_start=pos,
                        length=c.length,
                        source_offset=c.start,
                        master_slot_ref=c.slot_id,
                        datadef=c["DataDefinition"].value.name,
                    )
                    track["clips"].append(clip)
                elif cc != "Filler":
                    track.setdefault("unexpected", []).append(cc)
                pos += c.length
            track["components_total"] = pos
            out["tracks"].append(track)
        return out


def resave(src, dst):
    shutil.copyfile(src, dst)
    with aaf2.open(dst, "rw") as f:
        comp = next(f.content.toplevel())
        comp.name = comp.name + " (resaved)"
        # exercise object creation against the dictionaries stored in the file
        slot = comp.create_sound_slot(edit_rate=comp.slots[-1].edit_rate if len(comp.slots) else 48000)
        slot.name = "added by aaf2"
        slot.segment.components.append(f.create.Filler("sound", 10))
        slot.segment.length = 10
        mob = f.create.MasterMob("added master")
        f.content.mobs.append(mob)
        f.save()
    return describe(dst)


SF_NAMES = {
    0x82: "DATA", 0x42: "DATA_STREAM", 0x22: "STRONGREF", 0x32: "STRONGREF_VEC", 0x3A: "STRONGREF_SET",
    0x02: "WEAKREF", 0x12: "WEAKREF_VEC", 0x1A: "WEAKREF_SET",
}


def structure(path):
    """class name -> {property name: [pid, stored form, type name, value sizes]} over all objects below Header."""
    with aaf2.open(path, "r") as f:
        classes = {}
        seen = set()

        def visit(obj):
            if id(obj) in seen:
                return
            seen.add(id(obj))
            cname = obj.classdef.class_name
            obj.validate()  # pyaaf2's required-property check, normally only run when it writes an object
            props = classes.setdefault(cname, {"class_id": str(obj.class_id), "count": 0, "props": {}})
            props["count"] += 1
            for p in obj.properties():
                tname = p.typedef.type_name if p.typedef is not None else None
                rec = props["props"].setdefault(p.name, {"pid": p.pid, "sf": SF_NAMES.get(p.format, hex(p.format)), "type": tname, "n": 0})
                rec["n"] += 1
                if isinstance(p, P.StrongRefProperty):
                    visit(p.value)
                elif isinstance(p, (P.StrongRefVectorProperty,)):
                    for o in p.value:
                        visit(o)
                elif isinstance(p, P.StrongRefSetProperty):
                    for o in p.value:
                        visit(o)
                elif isinstance(p, P.WeakRefProperty):
                    rec["weakref_path"] = [hex(x) for x in f.weakref_table[p.weakref_index]]
                    rec["key_pid"] = p.key_pid
                    assert p.value is not None, "dangling weak reference %s.%s" % (cname, p.name)

        visit(f.header)
        root_props = {p.name: [p.pid, SF_NAMES.get(p.format)] for p in f.root.properties()}
        return {
            "classes": classes,
            "root": root_props,
            "weakref_table": [[hex(x) for x in path_] for path_ in f.weakref_table],
            "root_children": sorted(e.name for e in f.cfb.listdir(f.cfb.root)),
            "root_clsid": str(f.cfb.root.class_id),
        }


def reference(spec_path, out_path):
    """Write the same session with aaf2's own object model (the oracle's idea of the file)."""
    with open(spec_path, "r", encoding="utf-8") as fh:
        spec = json.load(fh)
    sr = spec["sample_rate"]
    with aaf2.open(out_path, "w") as f:
        masters = []
        tape = None
        if any(s["time_reference"] is not None for s in spec["sources"]):
            tape = f.create.SourceMob(spec["name"])
            tape.descriptor = f.create.TapeDescriptor()
            ts = tape.create_timeline_slot(edit_rate=sr, slot_id=1)
            ts.name = "A1"
            ts["PhysicalTrackNumber"].value = 1
            ts.segment = f.create.SourceClip(media_kind="sound", length=sr * 86400)
            tt = tape.create_timeline_slot(edit_rate=spec["timecode_fps"], slot_id=2)
            tt.name = "TC1"
            tt["PhysicalTrackNumber"].value = 1
            tc = f.create.Timecode(spec["timecode_fps"], drop=spec["timecode_drop"], length=spec["timecode_fps"] * 86400)
            tc.start = 0
            tt.segment = tc
        for s in spec["sources"]:
            src = f.create.SourceMob(s["name"])
            f.content.mobs.append(src)
            d = f.create.WAVEDescriptor()
            block = s["bits"] // 8
            data = s["length"] * block
            d["Summary"].value = bytearray(
                b"RIFF" + struct.pack("<I", 36 + data) + b"WAVEfmt "
                + struct.pack("<IHHIIHH", 16, 3 if s["float"] else 1, 1, sr, sr * block, block, s["bits"])
                + b"data" + struct.pack("<I", data)
            )
            d["SampleRate"].value = sr
            d["Length"].value = s["length"]
            d["ContainerFormat"].value = f.dictionary.lookup_containerdef("AAF")
            loc = f.create.NetworkLocator()
            loc["URLString"].value = s["url"]
            d["Locator"].append(loc)
            src.descriptor = d
            sslot = src.create_timeline_slot(edit_rate=sr, slot_id=1)
            sslot["PhysicalTrackNumber"].value = 1
            if tape is not None and s["time_reference"] is not None:
                sslot.segment = tape.create_source_clip(slot_id=1, start=s["time_reference"], length=s["length"], media_kind="sound")
            else:
                sslot.segment = f.create.SourceClip(media_kind="sound", length=s["length"])
            mm = f.create.MasterMob(s["name"])
            f.content.mobs.append(mm)
            mslot = mm.create_timeline_slot(edit_rate=sr, slot_id=1)
            mslot.name = s["name"]
            mslot["PhysicalTrackNumber"].value = 1
            mslot.segment = src.create_source_clip(slot_id=1, start=0, length=s["length"], media_kind="sound")
            masters.append(mm)
        if tape is not None:
            f.content.mobs.append(tape)  # same mob order as the Rust writer
        comp = f.create.CompositionMob(spec["name"])
        comp.usage = "Usage_TopLevel"
        f.content.mobs.append(comp)
        total = spec["total_length"]
        tslot = comp.create_timeline_slot(edit_rate=spec["timecode_fps"], slot_id=1)
        tslot.name = "TC1"
        tslot["PhysicalTrackNumber"].value = 1
        tc = f.create.Timecode(spec["timecode_fps"], drop=spec["timecode_drop"], length=spec["timecode_length"])
        tc.start = spec["start_timecode_frames"]
        tslot.segment = tc
        for ti, t in enumerate(spec["tracks"]):
            slot = comp.create_timeline_slot(edit_rate=sr, slot_id=ti + 2)
            slot.name = t["name"]
            slot["PhysicalTrackNumber"].value = ti + 1
            seq = f.create.Sequence(media_kind="sound")
            slot.segment = seq
            pos = 0
            for c in t["clips"]:
                if c["timeline_start"] > pos:
                    seq.components.append(f.create.Filler("sound", c["timeline_start"] - pos))
                seq.components.append(masters[c["source"]].create_source_clip(slot_id=1, start=c["source_offset"], length=c["length"], media_kind="sound"))
                pos = c["timeline_start"] + c["length"]
            if total > pos or not t["clips"]:
                seq.components.append(f.create.Filler("sound", total - pos))
            seq.length = total
        if spec["markers"]:
            ev = f.create.EventMobSlot()
            ev.slot_id = len(spec["tracks"]) + 2
            ev.name = "Markers"
            ev["EditRate"].value = spec["marker_rate"]
            ev["PhysicalTrackNumber"].value = 1
            mseq = f.create.Sequence("DescriptiveMetadata")
            for m in sorted(spec["markers"], key=lambda m: m["position"]):
                dm = f.create.DescriptiveMarker()
                dm["Position"].value = m["frame"]
                dm["Comment"].value = m["text"]
                dm["CommentMarkerUser"].value = m["name"]
                dm["CommentMarkerColor"].value = {"red": 41471, "green": 12134, "blue": 6564}
                mseq.components.append(dm)
            mseq.length = spec["timecode_length"]
            ev.segment = mseq
            comp.slots.append(ev)
    return {"written": out_path}


def cfb_facts(path):
    with open(path, "rb") as fh:
        head = fh.read(512)
    minor, major, bom, sshift, mshift = struct.unpack_from("<5H", head, 24)
    ndir, nfat, dirstart, txsig, cutoff, mfstart, nmf, difstart, ndif = struct.unpack_from("<9I", head, 40)
    out = {
        "major": major, "minor": minor, "sector_shift": sshift, "mini_shift": mshift, "num_dir_sectors": ndir,
        "num_fat_sectors": nfat, "num_difat_sectors": ndif, "mini_cutoff": cutoff, "file_size": os.path.getsize(path),
    }
    with aaf2.open(path, "r") as f:
        n_stream = n_storage = total = 0
        biggest = 0
        for root, storages, streams in f.cfb.walk():
            n_storage += len(storages)
            n_stream += len(streams)
            for s in streams:
                data = s.open("r").read()
                assert len(data) == s.byte_size
                total += len(data)
                biggest = max(biggest, len(data))
        out.update(streams=n_stream, storages=n_storage, stream_bytes=total, biggest_stream=biggest)
        out["mobs"] = len(f.content.mobs)
    return out


def _props(entry):
    """Parse a 'properties' stream into {pid: (stored form, bytes)}."""
    data = entry.open("r").read()
    assert data[0] == 0x4C and data[1] == 0x20, "bad properties header"
    (count,) = struct.unpack_from("<H", data, 2)
    off = 4 + 6 * count
    out = {}
    for i in range(count):
        pid, sf, length = struct.unpack_from("<HHH", data, 4 + 6 * i)
        assert pid not in out, "duplicate pid"
        out[pid] = (sf, bytes(data[off:off + length]))
        off += length
    assert off == len(data), "properties stream has trailing bytes"
    return out


def rawdiff(ours_path, ref_path):
    """Byte-level comparison of two AAF files, object by object.

    Storages are matched by path (both writers use the same naming rules),
    'properties' streams are compared per property id (order-independent),
    every other stream byte for byte.
    """
    diffs = []
    with aaf2.open(ours_path, "r") as fa, aaf2.open(ref_path, "r") as fb:

        def walk(a, b, path):
            ca = {e.name: e for e in a.listdir()}
            cb = {e.name: e for e in b.listdir()}
            for name in sorted(set(ca) | set(cb)):
                p = path + "/" + name
                if name not in ca:
                    diffs.append({"path": p, "kind": "only-in-reference"})
                    continue
                if name not in cb:
                    diffs.append({"path": p, "kind": "only-in-ours"})
                    continue
                ea, eb = ca[name], cb[name]
                if ea.isdir() != eb.isdir():
                    diffs.append({"path": p, "kind": "type"})
                    continue
                if ea.isdir():
                    if str(ea.class_id) != str(eb.class_id):
                        diffs.append({"path": p, "kind": "clsid", "ours": str(ea.class_id), "ref": str(eb.class_id)})
                    walk(ea, eb, p)
                elif name == "properties":
                    pa, pb = _props(ea), _props(eb)
                    for pid in sorted(set(pa) | set(pb)):
                        if pid not in pa:
                            diffs.append({"path": p, "kind": "prop-only-in-reference", "pid": pid})
                        elif pid not in pb:
                            diffs.append({"path": p, "kind": "prop-only-in-ours", "pid": pid})
                        elif pa[pid] != pb[pid]:
                            diffs.append({"path": p, "kind": "prop-value", "pid": pid, "sf": [pa[pid][0], pb[pid][0]],
                                          "ours": pa[pid][1].hex(), "ref": pb[pid][1].hex()})
                else:
                    da, db = ea.open("r").read(), eb.open("r").read()
                    if da != db:
                        diffs.append({"path": p, "kind": "stream", "ours_len": len(da), "ref_len": len(db)})

        walk(fa.cfb.root, fb.cfb.root, "")
    return {"diffs": diffs}


def main(argv):
    if argv[:1] == ["--probe"]:
        print(aaf2.__version__)
        return 0
    if argv[:1] == ["--resave"]:
        result = resave(argv[1], argv[2])
    elif argv[:1] == ["--structure"]:
        result = structure(argv[1])
    elif argv[:1] == ["--reference"]:
        result = reference(argv[1], argv[2])
    elif argv[:1] == ["--rawdiff"]:
        result = rawdiff(argv[1], argv[2])
    elif argv[:1] == ["--cfb"]:
        result = cfb_facts(argv[1])
    else:
        result = describe(argv[0])
    json.dump(result, sys.stdout, sort_keys=True, ensure_ascii=True)
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
