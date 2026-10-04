#!/usr/bin/env python3
"""Append a PEP 440 local version label to a built wheel (stdlib only).

  usage: scripts/relabel-wheel.py <wheel> <label>      e.g. ... nodus-0.0.0-...whl omp

Rewrites <name>-<ver>.dist-info to <name>-<ver>+<label>.dist-info, the Version: field of
METADATA, regenerates RECORD, and renames the file to the PEP 427 name. The original is
removed; the new path is printed. Used so the OpenMP-on wheel (07 sec. 3.2) cannot collide
with the default OpenMP-off wheel of the same release.
"""
import base64, hashlib, os, re, sys, zipfile


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    path, label = sys.argv[1], sys.argv[2]
    if not re.fullmatch(r"[a-z0-9]+(\.[a-z0-9]+)*", label):
        sys.exit("label must be a PEP 440 local segment ([a-z0-9.]): %r" % label)
    base = os.path.basename(path)
    m = re.fullmatch(r"([^-]+)-([^-]+)(-.+)\.whl", base)
    if not m:
        sys.exit("not a wheel filename: " + base)
    name, ver, rest = m.groups()
    if "+" in ver:
        sys.exit("version already has a local label: " + ver)
    newver = "%s+%s" % (ver, label)
    old_di, new_di = "%s-%s.dist-info/" % (name, ver), "%s-%s.dist-info/" % (name, newver)
    out = os.path.join(os.path.dirname(path), "%s-%s%s.whl" % (name, newver, rest))

    with zipfile.ZipFile(path) as zin:
        if not any(i.filename.startswith(old_di) for i in zin.infolist()):
            sys.exit("no %s in wheel" % old_di)
        record = []
        with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as zout:
            for info in zin.infolist():
                fn = info.filename
                if fn == old_di + "RECORD":
                    continue
                data = zin.read(fn)
                if fn.startswith(old_di):
                    fn = new_di + fn[len(old_di):]
                    if fn == new_di + "METADATA":
                        data, n = re.subn(rb"(?m)^Version: .*$", b"Version: " + newver.encode(), data, count=1)
                        if n != 1:
                            sys.exit("METADATA has no Version field")
                ni = zipfile.ZipInfo(fn, info.date_time)
                ni.external_attr, ni.compress_type = info.external_attr, zipfile.ZIP_DEFLATED
                zout.writestr(ni, data)
                digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
                record.append("%s,sha256=%s,%d" % (fn, digest, len(data)))
            rec = new_di + "RECORD"
            record.append(rec + ",,")
            zout.writestr(rec, "\n".join(record) + "\n")
    os.remove(path)
    print(out)


main()
