#!/usr/bin/env python3
"""Check an AAF file against LibAAF's class table (LibAAF is the reader Ardour uses).

LibAAF only keeps the properties it has a definition for: its built-in table
(aafclass_setDefaultClasses() in src/AAFCore/AAFClass.c) plus whatever
retrieveMetaDictionaryClass() (src/AAFCore/AAFCore.c) accepts from the file's
MetaDictionary. A property without a definition is skipped with a warning,
and with it the whole strong-reference subtree below it.

This script rebuilds that table without running any LibAAF code: it parses
the three source files as text (property ids, class ids, built-in table),
replays retrieveMetaDictionaryClass() on the file's MetaDictionary and then
walks every object below Header. It prints

    ERR ...            class retrievals LibAAF abandons (see below)
    UNKNOWN PROP ...   properties LibAAF would skip      <- must be empty
    UNKNOWN CLASS ...  objects whose class LibAAF cannot find  <- must be empty

Six ERR lines are expected for every file with the standard MetaDictionary
(pyaaf2's and the AAF SDK's included): PropertyDefinition::Type is an AUID on
disk, LibAAF overlays an aafWeakRef_t on it (byte 4 = key size), and the six
properties with a legacy, non-SMPTE type id cannot be looked up that way.
The failing property stays attached and the class is revisited once per
subclass, which is why nothing the writer emits is lost.

Usage (needs pyaaf2 for its compound-file reader):

    python3 crates/oldaw-aaf/tools/libaaf_sim.py /path/to/LibAAF/LibAAF file.aaf [more.aaf ...]

where the first argument is the directory of a LibAAF checkout that contains
include/libaaf/ and src/AAFCore/. Exit status 1 if anything is unknown.
"""
import copy, re, struct, sys, uuid
from aaf2.cfb import CompoundFileBinary
if len(sys.argv) < 3:
    sys.exit(__doc__)
L = sys.argv[1]           # LibAAF dir
pids = {}
for m in re.finditer(r'#define\s+(PID_\w+)\s+(0x[0-9A-Fa-f]+)', open(L+'/include/libaaf/AAFDefs/AAFPropertyIDs.h').read()):
    pids[m.group(1)] = int(m.group(2), 16)
cls_uid = {}
txt = open(L+'/include/libaaf/AAFDefs/AAFClassDefUIDs.h').read()
for m in re.finditer(r'(AAFClassID_\w+)\s*=\s*\{\s*(0x\w+),\s*(0x\w+),\s*(0x\w+),\s*\{([^}]*)\}', txt):
    d4 = bytes(int(x, 16) for x in m.group(5).split(','))
    cls_uid[m.group(1)] = struct.pack('<IHH', int(m.group(2),16), int(m.group(3),16), int(m.group(4),16)) + d4
for m in re.finditer(r'#define\s+(AAFClassID_\w+)\s+(AAFClassID_\w+)', txt):
    if m.group(2) in cls_uid: cls_uid[m.group(1)] = cls_uid[m.group(2)]
src = open(L+'/src/AAFCore/AAFClass.c').read()
var_cls = {}; table = {}   # class key(bytes_le) -> dict(parent, props)
for m in re.finditer(r'aafClass\s*\*\s*(\w+)\s*=\s*aafclass_defineNewClass\(\s*aafd,\s*&(\w+),\s*(\w+),\s*(\w+)\s*\)', src):
    var, cid, conc, parent = m.groups()
    var_cls[var] = cls_uid[cid]
    table[cls_uid[cid]] = {'parent': var_cls.get(parent), 'props': {}, 'name': cid}
for m in re.finditer(r'attachNewProperty\(\s*aafd,\s*(\w+),\s*prop,\s*(\w+),', src):
    table[var_cls[m.group(1)]]['props'][pids[m.group(2)]] = m.group(2)
ndefault = sum(len(c['props']) for c in table.values())

def lookup(ck, pid):
    seen = 0
    while ck is not None and seen < 64:
        c = table.get(ck)
        if c is None: return False
        if pid in c['props']: return True
        ck = c['parent']; seen += 1
    return False

def run(path):
    c = CompoundFileBinary(open(path, 'rb'), 'rb')
    def props(p):
        s = c.open(p + '/properties', 'r').read()
        n = struct.unpack('<H', s[2:4])[0]
        out = {}; off = 4 + 6*n
        for i in range(n):
            pid, sf, ln = struct.unpack('<HHH', s[4+i*6:10+i*6])
            out[pid] = (sf, s[off:off+ln]); off += ln
        return out
    def u16name(v): return v[:-2].decode('utf-16-le')
    def members(parent, base):
        s = c.open(parent + '/' + base + ' index', 'r').read()
        n = struct.unpack('<I', s[:4])[0]; ks = s[14]
        out = []
        for i in range(n):
            e = s[15+i*(8+ks):15+(i+1)*(8+ks)]
            out.append((bytes(e[8:]), '%s/%s{%x}' % (parent, base, struct.unpack('<I', e[:4])[0])))
        return out
    md = '/MetaDictionary-1'
    mp = props(md)
    classes = members(md, u16name(mp[3][1])); types = members(md, u16name(mp[4][1]))
    cpath = dict(classes); tkeys = [k for k, _ in types]
    errors = []; attached = []
    ROOTS = {cls_uid['AAFClassID_InterchangeObject'], cls_uid['AAFClassID_MetaDefinition'], cls_uid['AAFClassID_MetaDictionary']}
    def retrieve(key, depth=0):
        p = props(cpath[key])
        if 5 not in p or 8 not in p: errors.append(('missing id/parent', key.hex())); return None
        par = p[8][1]
        tag, kpid, ks = struct.unpack('<HHB', par[:5])
        pk = bytes(par[5:5+ks])
        if pk not in cpath: errors.append(('parent weakref unresolved', key.hex())); return None
        parent = None
        if pk != key:
            parent = retrieve(pk, depth+1)
        elif key not in ROOTS:
            errors.append(('self-parented non-root class', key.hex())); return None
        if key not in table:
            if 10 not in p: errors.append(('IsConcrete missing', key.hex())); return None
            table[key] = {'parent': parent, 'props': {}, 'name': u16name(p[6][1]), 'meta': True}
        if 9 in p:
            for pkey, ppath in members(cpath[key], u16name(p[9][1])):
                pp = props(ppath)
                if 0xd not in pp or 0xc not in pp: errors.append(('LocalId/IsOptional missing', ppath)); return None
                pid = struct.unpack('<H', pp[0xd][1])[0]
                if pid in table[key]['props']: continue
                nm = u16name(pp[6][1]) if 6 in pp else None
                table[key]['props'][pid] = nm
                attached.append((pid, nm, table[key]['name']))
                if 0xb not in pp: errors.append(('Type missing', nm)); return None
                t = pp[0xb][1]
                size = t[4]; ident = bytes(t[5:5+size])
                # memcmp(entry_id, ident, size): entry ids are 16 bytes, value has 11 bytes after the header
                ok = any(k[:min(size, 16)] == ident[:16] for k in tkeys) if size <= 11 else False
                if not ok:
                    errors.append(('Type not resolvable by LibAAF', '%s pid %#06x class %s type %s' % (nm, pid, table[key]['name'], str(uuid.UUID(bytes_le=bytes(t))))))
                    return None
        return key
    for key, _ in classes: retrieve(key)
    # object tree
    unknown = {}; nobj = 0; noclass = set()
    def walk(p, e):
        nonlocal nobj
        ck = uuid.UUID(str(e.class_id)).bytes_le
        nobj += 1
        if ck not in table: noclass.add(str(e.class_id))
        for pid in props(p):
            if not lookup(ck, pid):
                unknown.setdefault((table.get(ck, {}).get('name', str(e.class_id)), pid), 0)
                unknown[(table.get(ck, {}).get('name', str(e.class_id)), pid)] += 1
        for ch in c.listdir(p):
            if ch.isdir(): walk(p + '/' + ch.name, ch)
    for ch in c.listdir('/'):
        if ch.name.startswith('Header'): walk('/' + ch.name, ch)
    errs = sorted(set(errors))
    print(path.split('/')[-1], ': classes', len(classes), 'types', len(types), 'objects', nobj,
          'meta-attached props', len(set(attached)), 'errors', len(errs))
    for e in errs: print('  ERR', e)
    for k, n in sorted(unknown.items()): print('  UNKNOWN PROP', k[0], hex(k[1]), 'x', n)
    for k in sorted(noclass): print('  UNKNOWN CLASS', k)
    return errs, unknown, noclass
print('LibAAF built-in table: %d classes, %d properties' % (len(table), ndefault))
base = copy.deepcopy(table)
bad = False
for f in sys.argv[2:]:
    table = copy.deepcopy(base)
    errs, unknown, noclass = run(f)
    bad = bad or bool(unknown) or bool(noclass)
sys.exit(1 if bad else 0)
