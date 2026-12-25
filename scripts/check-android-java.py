#!/usr/bin/env python3
"""Checks that the Android app's Java and Rust still fit together.

JNI names are only looked up while the app runs, so a method renamed on one
side builds fine and crashes on a phone. This compares both sides:

- each `native` method in the app's Java has a Rust function exporting its
  name, with as many parameters, and
- the classes the app copies unchanged from gpui-mobile are still the same as
  in patches/gpui-mobile.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
JAVA = ROOT / "android/app/src/main/java"
VENDORED = ROOT / "patches/gpui-mobile/src"
RUST = [ROOT / "crates/caelum-android/src", VENDORED]
UNCHANGED = {
    "GpuiPathPicker.java": "android/java/dev/gpui/mobile/GpuiPathPicker.java",
    "GpuiClipboard.java": "packages/clipboard/java/dev/gpui/mobile/GpuiClipboard.java",
}


def parameters(text):
    return len([part for part in text.split(",") if part.strip()])


def code(path):
    text = path.read_text()
    return text[re.search(r"^package ", text, re.M).start() :]


def main():
    problems = []
    exported = {}
    for source in (path for root in RUST for path in root.rglob("*.rs")):
        for name, args in re.findall(
            r"fn (Java_\w+)\s*(?:<[^>]*>)?\s*\((.*?)\)\s*(?:->|\{)", source.read_text(), re.S
        ):
            # The JNI environment and the class or object come first.
            exported[name] = parameters(args) - 2

    count = 0
    for source in JAVA.rglob("*.java"):
        package = ".".join(source.parent.relative_to(JAVA).parts)
        prefix = f"Java_{package.replace('.', '_')}_{source.stem}_"
        for method, args in re.findall(
            r"\bnative\s+[\w\[\]<>]+\s+(\w+)\s*\((.*?)\)\s*;", source.read_text(), re.S
        ):
            count += 1
            name = prefix + method
            if name not in exported:
                problems.append(f"{source.name}: no Rust function {name}")
            elif exported[name] != parameters(args):
                problems.append(
                    f"{source.name}: {method} has {parameters(args)} parameters, "
                    f"but {name} takes {exported[name]}"
                )

    for name, original in UNCHANGED.items():
        # Ours starts with a note on where it comes from.
        ours = code(JAVA / "dev/gpui/mobile" / name)
        if ours != code(VENDORED / original):
            problems.append(f"{name}: differs from patches/gpui-mobile/src/{original}")

    if not count:
        problems.append("found no native methods: has the layout changed?")
    for problem in problems:
        print(problem)
    if problems:
        sys.exit(1)
    print(f"{count} native methods and {len(UNCHANGED)} copied classes match")


if __name__ == "__main__":
    main()
