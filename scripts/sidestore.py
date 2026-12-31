#!/usr/bin/env python3
"""Adds the IPA of the current version to sidestore.json, so SideStore offers it
as an update once that file is on the main branch and the release is published.

    scripts/build-ipa.sh
    scripts/sidestore.py "What is new"
"""

import hashlib
import json
import pathlib
import re
import sys
from datetime import datetime, timezone

root = pathlib.Path(__file__).resolve().parent.parent
source = root / "sidestore.json"
if len(sys.argv) != 2:
    sys.exit(__doc__)
version = re.search(r'^version = "(.+)"', (root / "Cargo.toml").read_text(), re.M)[1]
name = f"ColorMetr-{version}-unsigned.ipa"
ipa = (root / "dist" / name).read_bytes()

data = json.loads(source.read_text())
app = data["apps"][0]
entry = {
    "version": version,
    "buildVersion": version,
    "date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "localizedDescription": sys.argv[1],
    "downloadURL": f"{data['website']}/releases/download/v{version}/{name}",
    "size": len(ipa),
    "sha256": hashlib.sha256(ipa).hexdigest(),
    "minOSVersion": "16.0",
}
# Newest first: SideStore takes the first one as the latest.
app["versions"] = [entry] + [v for v in app["versions"] if v["version"] != version]
source.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n")
print(f"{name}: {entry['size']} bytes, {entry['sha256']}")
