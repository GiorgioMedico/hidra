#!/usr/bin/env python3
"""Prints the notices of the crates compiled into the four programs, from their sources in
cargo's registry (after a build they are all there). Fails if a licence is not in ALLOWED."""

import json
import re
import subprocess
import sys
from pathlib import Path

PROGRAMS = {"hidra-gui", "hidra-daemon", "hidra-tray", "hidra-cli"}
TARGET = "x86_64-unknown-linux-gnu"
# Compatible with GPL-3.0-or-later. Before you add one: https://www.gnu.org/licenses/license-list
ALLOWED = {
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "MIT",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
}
NOTICE_FILE = re.compile(r"(un)?licen[cs]e|copying|copyright|notice", re.IGNORECASE)
HEADER = """\
The programs of Hidra contain the crates below, each under its own licence. They also contain
the Rust standard library: MIT OR Apache-2.0, https://github.com/rust-lang/rust
"""


def allowed(expression: str) -> bool:
    """Whether an SPDX expression can be satisfied with the licences in ALLOWED.

    >>> [allowed(e) for e in ("MIT", "MIT/Apache-2.0", "GPL-2.0-only OR MIT")]
    [True, True, True]
    >>> allowed("Apache-2.0 WITH LLVM-exception OR GPL-2.0-only")
    True
    >>> allowed("(MIT OR Apache-2.0) AND Unicode-3.0")
    True
    >>> [allowed(e) for e in ("", "GPL-2.0-only", "MIT AND GPL-2.0-only", "MIT OR")]
    [False, False, False, False]
    >>> allowed("(MIT OR Apache-2.0) AND CDDL-1.0")
    False
    """
    # An exception only adds permissions.
    plain = re.sub(r"\s+WITH\s+\S+(?<!\))", "", expression).replace("/", " OR ")
    words = {"AND": "and", "OR": "or", "(": "(", ")": ")"}
    tokens = re.findall(r"[()]|[^\s()]+", plain)
    try:
        # Only the words above, True and False reach eval.
        return bool(eval(" ".join(words.get(t) or str(t in ALLOWED) for t in tokens)))
    except SyntaxError:
        return False


def linked_crates() -> list[dict]:
    """The external packages that PROGRAMS need at run time."""
    command = ["cargo", "metadata", "--format-version=1", "--locked", f"--filter-platform={TARGET}"]
    metadata = json.loads(subprocess.check_output(command))
    packages = {p["id"]: p for p in metadata["packages"]}
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    todo = [i for i in metadata["workspace_members"] if packages[i]["name"] in PROGRAMS]
    assert len(todo) == len(PROGRAMS), "PROGRAMS does not match the workspace"
    seen = set()
    while todo:
        crate = todo.pop()
        if crate not in seen:
            seen.add(crate)
            # A normal dependency has no kind; the others are "build" and "dev".
            todo += [
                d["pkg"]
                for d in nodes[crate]["deps"]
                if any(k["kind"] is None for k in d["dep_kinds"])
            ]
    external = [packages[i] for i in seen if packages[i]["source"]]
    return sorted(external, key=lambda p: (p["name"], p["version"]))


def notice(crate: dict) -> str:
    """The licence files of a crate, one after the other; empty if it has none."""
    root = Path(crate["manifest_path"]).parent
    files = {f for f in root.iterdir() if f.is_file() and NOTICE_FILE.match(f.name)}
    if crate["license_file"]:
        files.add(root / crate["license_file"])
    texts = (f.read_text(encoding="utf-8", errors="replace").strip() for f in sorted(files))
    return "\n\n".join(texts)


def main() -> None:
    crates = linked_crates()
    refused = [c for c in crates if not allowed(c["license"] or "")]
    for c in refused:
        print(f"licence not allowed: {c['name']} {c['version']}: {c['license']}", file=sys.stderr)
    if refused:
        sys.exit(1)
    # Many crates have the same text: it is printed once, under all their names.
    by_text: dict[str, list[str]] = {}
    for c in crates:
        text = notice(c)
        if not text:
            text = f"No licence file. Authors: {', '.join(c['authors']) or 'not named'}"
            print(f"no licence file: {c['name']} {c['version']}: {c['license']}", file=sys.stderr)
        by_text.setdefault(text, []).append(f"{c['name']} {c['version']} ({c['license']})")
    print(HEADER)
    for text, names in by_text.items():
        print("=" * 80, *names, "-" * 80, text, "", sep="\n")


if __name__ == "__main__":
    main()
