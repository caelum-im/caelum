#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
"""Collects the licenses of what the apps are built from, for their licenses
screen, into apps/<app>/licenses.json.

    scripts/licenses.py          # after changing dependencies
    scripts/licenses.py check    # whether the files are up to date, for CI

One list per app covers all of its platforms. Where a crate offers a choice
of licenses, the first of PREFERRED is taken. The texts are those that come
with each crate. Where one has none, that of a crate from the same repository
stands in, or else the license's usual text with the crate's authors.

What Cargo does not know of is listed in EXTRA: change it along with
android/app/build.gradle.kts, the bundled fonts and scripts/build-web.sh.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TEXTS = ROOT / "scripts/licenses"
APPS = ["anemo", "vireo"]
PARTS = ["desktop", "android", "web", "web-wake"]
OWN = re.compile(r"^(caelum|anemo|vireo)-")
SOURCE = "https://github.com/caelum-im/caelum"

APACHE = ROOT / "android/app/src/main/java/dev/gpui/mobile/LICENSE-APACHE"
# From the most to the least liked of a choice. Apache-2.0 needs no text of
# its own for every crate.
PREFERRED = ["Apache-2.0", "MIT", "BSD-3-Clause", "BSD-2-Clause", "ISC", "Zlib"]

# Licenses of code bundled in a crate, besides those at the crate's top.
NESTED = {
    "aws-lc-sys": ["aws-lc/LICENSE", "aws-lc/third_party/fiat/LICENSE"],
    "freetype-sys": ["freetype2/LICENSE.TXT", "freetype2/docs/FTL.TXT"],
    "opusic-sys": ["opus/COPYING"],
    "ring": ["third_party/fiat/LICENSE"],
    "vk-mem": [TEXTS / "VulkanMemoryAllocator-MIT.txt"],
    "zstd-sys": ["zstd/LICENSE"],
}

MAVEN = "https://central.sonatype.com/artifact/"
# (name, version, license, page, file with the text)
EXTRA = [
    ("Rust standard library", "", "Apache-2.0", "https://www.rust-lang.org", APACHE),
    (
        "Inter",
        "4.1",
        "OFL-1.1",
        "https://github.com/rsms/inter",
        ROOT / "crates/caelum-ui/assets/inter/LICENSE.txt",
    ),
    (
        "Noto Color Emoji (Android)",
        "2.042",
        "OFL-1.1",
        "https://github.com/googlefonts/noto-emoji",
        ROOT / "android/app/src/main/assets/fonts/NotoColorEmoji-OFL.txt",
    ),
    (
        "Noto Sans and Noto Sans Mono (web)",
        "",
        "OFL-1.1",
        "https://github.com/notofonts",
        TEXTS / "NotoSans-OFL.txt",
    ),
    (
        "Protocol Buffers for Java (Android)",
        "4.33.6",
        "BSD-3-Clause",
        "https://github.com/protocolbuffers/protobuf",
        TEXTS / "protobuf-java-BSD.txt",
    ),
    *(
        (f"{name} (Android)", version, "Apache-2.0", MAVEN + page, APACHE)
        for name, version, page in [
            ("UnifiedPush connector", "3.3.6", "org.unifiedpush.android/connector"),
            ("Tink", "1.24.0", "com.google.crypto.tink/tink"),
            ("Gson", "2.13.2", "com.google.code.gson/gson"),
            (
                "Error Prone annotations",
                "2.41.0",
                "com.google.errorprone/error_prone_annotations",
            ),
            ("JSR 305 annotations", "3.0.2", "com.google.code.findbugs/jsr305"),
            ("Kotlin standard library", "2.2.10", "org.jetbrains.kotlin/kotlin-stdlib"),
            ("JetBrains annotations", "13.0", "org.jetbrains/annotations"),
        ]
    ),
]

MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""

# The first of SIGNS come alone in a file, though their texts may name other
# licenses. The rest can be together in one.
ALONE = 6
# Words that only the text of each license has.
SIGNS = [
    ("MPL-2.0", "mozilla public license version 2.0"),
    ("MPL-2.0", "mozilla public license, version 2.0"),
    ("AGPL-3.0-or-later", "gnu affero general public license version 3"),
    ("GPL-3.0-or-later", "gnu general public license version 3"),
    ("GPL-2.0-only", "gnu general public license version 2"),
    ("LGPL-2.1-or-later", "gnu lesser general public license"),
    ("Apache-2.0", "apache license version 2.0"),
    ("Unlicense", "this is free and unencumbered software"),
    ("CC0-1.0", "cc0 1.0 universal"),
    ("Unicode-3.0", "unicode license v3"),
    ("CDLA-Permissive-2.0", "community data license agreement"),
    ("BSL-1.0", "boost software license"),
    ("BSD-3-Clause", "endorse or promote products"),
    ("BSD-2-Clause", "redistributions in binary form"),
    ("Zlib", "altered source versions must be plainly marked"),
    ("MIT", "shall be included in all copies or substantial portions"),
    ("ISC", "copyright notice and this permission notice appear in all copies"),
    ("0BSD", "permission to use, copy, modify, and/or distribute"),
    ("MIT-0", "permission is hereby granted, free of charge"),
]


def flat(text):
    return " ".join(text.split())


def kinds(text):
    """The licenses whose text this is, or none if it is none known."""
    words = flat(text).lower()
    # Those name others further down, as MPL-2.0 does its secondary licenses:
    # their title is what counts.
    for name, sign in SIGNS[:ALONE]:
        if sign in words[:300]:
            return {name}
    found = {name for name, sign in SIGNS[ALONE:] if sign in words}
    if "BSD-3-Clause" in found:
        found.discard("BSD-2-Clause")
    if "MIT" in found:
        found.discard("MIT-0")
    if "ISC" in found:
        found.discard("0BSD")
    return found


def choose(expression):
    """The licenses taken of an SPDX expression, and whether it left a choice."""
    tokens = re.findall(r"[()]|[^\s()/]+|/", expression)
    left = False

    def either():
        nonlocal left
        options = [both()]
        while tokens and tokens[0] in ("OR", "/"):
            tokens.pop(0)
            options.append(both())
            left = True

        def liked(option):
            return max(
                PREFERRED.index(o) if o in PREFERRED else len(PREFERRED) for o in option
            )

        return min(options, key=liked)

    def both():
        taken = one()
        while tokens and tokens[0] == "AND":
            tokens.pop(0)
            taken = taken + [x for x in one() if x not in taken]
        return taken

    def one():
        token = tokens.pop(0)
        if token == "(":
            inside = either()
            assert tokens.pop(0) == ")", expression
            return inside
        if tokens and tokens[0] == "WITH":
            tokens.pop(0)
            token += " WITH " + tokens.pop(0)
        return ["MPL-2.0" if token == "MPL-2.0+" else token]

    taken = either()
    assert not tokens, expression
    return taken, left


def files(package):
    """The license texts at the top of a crate, by file name."""
    top = Path(package["manifest_path"]).parent
    names = re.compile(r"^(licen[sc]e|copying|notice|unlicense)", re.I)
    found = {
        f.name: f.read_text(errors="replace")
        for f in sorted(top.iterdir())
        if f.is_file() and names.match(f.name) and f.suffix != ".rs"
    }
    return {name: text for name, text in found.items() if len(flat(text)) > 60}


class Collector:
    def __init__(self):
        run = ["cargo", "metadata", "--locked", "--format-version", "1"]
        out = subprocess.run(run, cwd=ROOT, check=True, capture_output=True).stdout
        packages = json.loads(out)["packages"]
        self.packages = {(p["name"], p["version"]): p for p in packages}
        self.usual = {"Apache-2.0": APACHE.read_text()}
        self.by_repository = {}
        for package in packages:
            if OWN.match(package["name"]):
                continue
            for text in files(package).values():
                kind = kinds(text)
                if kind == {"MPL-2.0"} and len(text) > 15000:
                    self.usual.setdefault("MPL-2.0", text)
                if len(kind) == 1 and (repository := self.repository(package)):
                    self.by_repository.setdefault((repository, *kind), text)

    @staticmethod
    def repository(package):
        page = (package["repository"] or "").removesuffix("/")
        return re.sub(r"(\.git|/tree/.*)$", "", page).lower()

    def texts(self, package):
        """The licenses taken and the texts to show with them."""
        expression = package["license"]
        assert expression, f"{package['name']} names no license"
        taken, choice = choose(expression)
        own = files(package)
        shown, missing = [], []
        for name in taken:
            if usual := self.usual.get(name):
                shown.append(usual)
        for file, text in own.items():
            kind = kinds(text)
            if kind and kind <= self.usual.keys():
                continue
            # Texts of licenses not taken stay out; notices and what is not
            # recognized stay in.
            if file.lower().startswith("notice") or not kind or kind & set(taken):
                if kind or file.lower().startswith("notice") or not choice:
                    shown.append(text)
        covered = set(self.usual).union(*(kinds(text) for text in shown))
        for name in taken:
            if name in covered:
                continue
            if text := self.by_repository.get((self.repository(package), name)):
                shown.append(text)
            elif name == "MIT":
                authors = [re.sub(r"\s*<.*>", "", a) for a in package["authors"]]
                who = ", ".join(authors) or f"the {package['name']} authors"
                shown.append(f"Copyright (c) {who}\n\n{MIT}")
            else:
                missing.append(name)
        top = Path(package["manifest_path"]).parent
        for path in NESTED.get(package["name"], []):
            shown.append((top / path).read_text(errors="replace"))
        assert not missing, f"no text of {missing} for {package['name']}"
        return " AND ".join(taken), shown

    def crates(self, app):
        """What is linked into any of an app's programs. Macros are not."""
        found = set()
        for part in PARTS:
            run = ["cargo", "tree", "--locked", "--prefix", "none", "--target", "all"]
            run += ["-e", "normal,no-proc-macro", "-p", f"{app}-{part}"]
            out = subprocess.run(run, cwd=ROOT, check=True, capture_output=True, text=True)
            for line in out.stdout.splitlines():
                name, version = line.split()[:2]
                if not OWN.match(name):
                    found.add((name, version.removeprefix("v")))
        return [self.packages[key] for key in sorted(found)]

    def render(self, app):
        texts, index, components = [], {}, []

        def number(text):
            text = "\n".join(line.rstrip() for line in text.strip("\n").splitlines())
            if (key := flat(text)) not in index:
                index[key] = len(texts)
                texts.append(text)
            return index[key]

        entries = [
            (name, version, license, page, [file.read_text()], False)
            for name, version, license, page, file in EXTRA
        ]
        for package in self.crates(app):
            license, shown = self.texts(package)
            name, version = package["name"], package["version"]
            changed = Path(package["manifest_path"]).is_relative_to(ROOT / "patches")
            page = f"{SOURCE}/tree/main/patches/{name}" if changed else None
            page = page or package["repository"] or f"https://crates.io/crates/{name}"
            entries.append((name, version, license, page, shown, changed))
        entries.sort(key=lambda e: (e[0].lower(), e[1]))
        for name, version, license, page, shown, changed in entries:
            component = {"name": name, "version": version, "license": license, "page": page}
            if changed:
                component["changed"] = True
            component["texts"] = list(dict.fromkeys(number(text) for text in shown))
            components.append(json.dumps(component, ensure_ascii=False))
        # One component or text a line, for diffs that can be read.
        lines = ",\n".join(components)
        quoted = ",\n".join(json.dumps(text, ensure_ascii=False) for text in texts)
        return f'{{"components": [\n{lines}\n],\n"texts": [\n{quoted}\n]}}\n'


def main():
    check = sys.argv[1:] == ["check"]
    if sys.argv[1:] and not check:
        sys.exit(__doc__)
    collector = Collector()
    stale = []
    for app in APPS:
        path = ROOT / f"apps/{app}/licenses.json"
        text = collector.render(app)
        if not check:
            path.write_text(text)
            print(f"{path.relative_to(ROOT)}: {len(text) // 1024} KB")
        elif not path.exists() or path.read_text() != text:
            stale.append(str(path.relative_to(ROOT)))
    if stale:
        sys.exit(f"out of date: {', '.join(stale)}. Run scripts/licenses.py")


if __name__ == "__main__":
    main()
