#!/usr/bin/env python3
"""Writes THIRD-PARTY-LICENSES.txt: every library in the two apps, with its
licence texts. Run it after changing dependencies."""

import collections
import json
import pathlib
import subprocess

root = pathlib.Path(__file__).resolve().parent.parent
APPS = [("colormetr-desktop", "x86_64-pc-windows-gnu"), ("colormetr-ios", "aarch64-apple-ios")]
NAMES = ("licen", "copying", "copyright", "notice", "unlicense", "ofl", "ufl")

used = {}
for app, target in APPS:
    def cargo(*args):
        return subprocess.run(["cargo", *args], cwd=root, check=True, capture_output=True, text=True).stdout

    tree = cargo("tree", "-e", "normal", "--target", target, "-p", app, "--prefix", "none", "-f", "{p}")
    names = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
    meta = json.loads(cargo("metadata", "--format-version", "1", "--filter-platform", target))
    for p in meta["packages"]:
        if p["source"] and (p["name"], "v" + p["version"]) in names:
            used[p["name"], p["version"]] = p

texts = collections.defaultdict(list)
missing = []
for (name, version), p in sorted(used.items()):
    folder = pathlib.Path(p["manifest_path"]).parent
    files = [f for f in sorted(folder.rglob("*")) if f.is_file() and f.name.lower().startswith(NAMES)
             and f.suffix.lower() not in (".rs", ".toml", ".html", ".py")]
    for f in files:
        text = "\n".join(line.rstrip() for line in f.read_text(errors="replace").strip().splitlines())
        if text and f"{name} {version}" not in texts[text]:
            texts[text].append(f"{name} {version}")
    if not files:
        missing.append(p)

out = ["ColorMetr contains these libraries. Thank you to everyone who made them.", ""]
out += [f"{n} {v}: {p['license'] or 'see below'}, {p['repository'] or 'crates.io'}" for (n, v), p in sorted(used.items())]
if missing:
    out += ["", "These come without a licence file of their own. Their authors, as they name themselves:", ""]
    out += [f"{p['name']} {p['version']}: {p['license']}, {', '.join(a.split(' <')[0] for a in p['authors']) or 'not named'}" for p in missing]
for text, names in sorted(texts.items(), key=lambda t: t[1]):
    out += ["", "=" * 78, ", ".join(names), "=" * 78, "", text]
(root / "THIRD-PARTY-LICENSES.txt").write_text("\n".join(out) + "\n")
print(len(used), "libraries,", len(texts), "texts,", len(missing), "without a file")
