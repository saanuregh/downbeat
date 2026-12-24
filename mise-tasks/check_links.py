"""Checks every relative Markdown link and its anchor in the Markdown files git tracks in the
repository given as the first argument. Prints each broken link and exits 1 when there is one.

Limits, accepted because the docs do not use these forms: links with a title or in reference
style are not checked; `~~~` and indented code blocks, setext headings, `<a id>` anchors and
headings with a closing `#` run may be reported wrongly."""

import os
import re
import subprocess
import sys

root = sys.argv[1]
listed = subprocess.run(
    ["git", "-C", root, "ls-files", "--cached", "--others", "--exclude-standard", "*.md"],
    capture_output=True,
    text=True,
    check=True,
)
files = [os.path.join(root, name) for name in listed.stdout.splitlines() if os.path.exists(os.path.join(root, name))]

LINK = re.compile(r"(?<!!)\[[^\]]*\]\(([^)\s]+)\)")
FENCE = re.compile(r"^[ \t]*(`{3,})[^\n]*\n.*?^[ \t]*\1[ \t]*$", re.M | re.S)


def strip_fences(text):
    return FENCE.sub("", text)


def strip_code(text):
    return re.sub(r"`[^`\n]*`", "", strip_fences(text))


def slug(heading):
    """The anchor GitHub gives a heading."""
    heading = re.sub(r"`", "", heading.strip().lower())
    heading = re.sub(r"[^\w\- ]", "", heading)
    return heading.replace(" ", "-")


anchors_cache = {}


def anchors(path):
    if path not in anchors_cache:
        with open(path, encoding="utf-8") as handle:
            text = strip_fences(handle.read())
        seen, found = {}, set()
        for line in text.splitlines():
            match = re.match(r"#{1,6}\s+(.*)", line)
            if match:
                base = slug(match.group(1))
                count = seen.get(base, 0)
                found.add(base if count == 0 else f"{base}-{count}")
                seen[base] = count + 1
        anchors_cache[path] = found
    return anchors_cache[path]


broken = []
for file in sorted(files):
    with open(file, encoding="utf-8") as handle:
        text = strip_code(handle.read())
    for target in LINK.findall(text):
        if re.match(r"[a-z]+:", target) or target.startswith("<"):
            continue
        path_part, _, anchor = target.partition("#")
        resolved = os.path.normpath(os.path.join(os.path.dirname(file), path_part)) if path_part else file
        relative = os.path.relpath(file, root)
        if not os.path.exists(resolved):
            broken.append(f"{relative}: {target} (no such file)")
        elif anchor and resolved.endswith(".md") and anchor not in anchors(resolved):
            broken.append(f"{relative}: {target} (no such anchor)")
if broken:
    print("broken links:", *broken, sep="\n", file=sys.stderr)
    sys.exit(1)
