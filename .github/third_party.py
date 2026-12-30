"""Write the licences of all crates compiled into the program to one file.

    python .github/third_party.py <target> <output>
"""

import json
import subprocess
import sys
from pathlib import Path

target, output = sys.argv[1:]
command = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target]
metadata = json.loads(subprocess.run(command, stdout=subprocess.PIPE, check=True).stdout)
used = {node["id"] for node in metadata["resolve"]["nodes"]}
prefixes = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")

parts = ["rustpdf contains the following software.\n"]
for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
    if package["id"] not in used or package["name"] == "rustpdf":
        continue
    parts.append("=" * 78)
    parts.append(f"{package['name']} {package['version']}")
    parts.append(f"License: {package['license'] or 'see below'}")
    parts.append(f"Source: {package['repository'] or 'https://crates.io/crates/' + package['name']}\n")
    folder = Path(package["manifest_path"]).parent
    for file in sorted(folder.iterdir()):
        if file.is_file() and file.name.upper().startswith(prefixes):
            parts.append(f"--- {file.name}\n")
            parts.append(file.read_text(encoding="utf-8", errors="replace").strip() + "\n")
Path(output).write_text("\n".join(parts), encoding="utf-8")
