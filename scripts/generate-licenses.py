#!/usr/bin/env python3
"""Writes the licence list the app shows, from THIRD_PARTY_NOTICES.md and the
crates in Cargo.lock.

Run it after changing dependencies or the notices:  python3 scripts/generate-licenses.py
It reads the sources cargo already downloaded (`cargo fetch` if any is
missing) and uses no network itself.
"""

import json
import pathlib
import subprocess
from collections import Counter

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "crates/perihelion-engine/assets/licenses.json"
PREFIXES = ("license", "licence", "copying", "notice", "unlicense")

metadata = json.loads(
    subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--offline"],
        cwd=ROOT,
    )
)
packages = {package["id"]: package for package in metadata["packages"]}
nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}

# What the app is built from: normal dependencies only, on every platform.
queue = [i for i, p in packages.items() if p["name"] == "perihelion-desktop"]
used = set()
while queue:
    current = queue.pop()
    if current in used:
        continue
    used.add(current)
    for dependency in nodes[current]["deps"]:
        if any(kind["kind"] is None for kind in dependency["dep_kinds"]):
            queue.append(dependency["pkg"])


def licence_files(package):
    folder = pathlib.Path(package["manifest_path"]).parent
    found = [
        path
        for path in folder.iterdir()
        if path.is_file() and path.name.lower().startswith(PREFIXES)
    ]
    if package.get("license_file"):
        found.append(folder / package["license_file"])
    return sorted({path.resolve() for path in found if path.is_file()})


def read(path):
    text = path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n")
    return text.strip()


third_party = sorted(
    (packages[i] for i in used if packages[i]["source"] is not None),
    key=lambda p: (p["name"].lower(), p["version"]),
)
files = {p["id"]: licence_files(p) for p in third_party}

# The Apache text names no author, so it can stand in for a crate that declares
# that licence but ships no copy of it.
apache = Counter(
    read(path)
    for paths in files.values()
    for path in paths
    if "apache" in path.name.lower()
).most_common(1)[0][0]

texts = []
numbers = {}


def number(text):
    if text not in numbers:
        numbers[text] = len(texts)
        texts.append(text)
    return numbers[text]


# What Perihelion took from others besides crates, first, under its own heading:
# MIT asks for the notice to travel with the app. They have no version.
notices = (ROOT / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
listed = []
for section in notices.replace("\r\n", "\n").split("\n## ")[1:]:
    heading, body = section.split("\n", 1)
    body = "\n".join(l for l in body.splitlines() if not l.startswith("```"))
    listed.append(
        {
            "name": heading.strip(),
            "version": "",
            "license": "MIT" if "MIT License" in body else "",
            "texts": [number(body.strip())],
        }
    )

for package in third_party:
    licence = package["license"] or "See licence file"
    used_texts = [number(read(path)) for path in files[package["id"]]]
    if not used_texts:
        note = "This package ships no licence file."
        if package["authors"]:
            note += "\nAuthors: " + ", ".join(package["authors"])
        if package["repository"]:
            note += "\nSource: " + package["repository"]
        used_texts = [number(note)]
        if "Apache-2.0" in licence:
            used_texts.append(number(apache))
    listed.append(
        {
            "name": package["name"],
            "version": package["version"],
            "license": licence,
            "texts": used_texts,
        }
    )

OUTPUT.write_text(
    json.dumps({"packages": listed, "texts": texts}, separators=(",", ":")) + "\n",
    encoding="utf-8",
)
print(f"{len(listed)} packages, {len(texts)} texts, {OUTPUT.stat().st_size} bytes")
