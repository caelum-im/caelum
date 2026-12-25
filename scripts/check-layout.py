#!/usr/bin/env python3
"""Finds what the interface lays out by hand instead of with the shared sizes.

    scripts/check-layout.py             # all of crates/caelum-ui/src
    scripts/check-layout.py FILE...     # only those
    scripts/check-layout.py --self-test # that each rule finds what it should

Alignment gets lost where a caller has to remember a distance. So text takes
a style of the scale in theme.rs, what stands at a pane's edge is moved there
by layout.rs, and what is smaller than a finger grows what can be tapped, not
what is drawn (`tap_height`).

Where none of that fits, say why on the line itself or right above it:

    // layout: the thumb is centered on where the video is
    .ml(px(-7.))

An excuse for nothing is reported too, so that none outlives its reason.
Tests are not checked.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCES = ROOT / "crates/caelum-ui/src"
EXCUSE = re.compile(r"//\s*layout:\s*(.*)")

PX = r"(?:(?:crate::zoom|gpui|zoom)::)?px"
TARGET = r"(?:crate::(?:widgets|layout)::)?target_size"
# (what it matches, what to do instead, the files that define it)
RULES = [
    (
        re.compile(r"\.text_(?:xs|sm|base|lg|xl|[23]xl)\(\)|\.text_size\("),
        "text takes a style of the scale: t_meta, t_small, t_body, t_name, t_title or t_heading",
        {"theme.rs"},
    ),
    (
        re.compile(rf"\.m[xlr]\(\s*(?:-|{PX}\(\s*-)|\.neg_m[xlr]_|\.m[xlr]_neg_"),
        "what stands at an edge is moved there by layout::Edge",
        {"layout.rs"},
    ),
    (
        re.compile(rf"\.(?:h|min_h|size)\(\s*{TARGET}\(\s*(?:[12]?\d)(?:\.\d*)?\s*\)"),
        "this is drawn as large as a finger on phones: tap_height keeps its shape",
        {"layout.rs"},
    ),
    (
        re.compile(rf"\.h\(\s*{PX}\(\s*48\.0*\s*\)"),
        "a header is layout::header(), or as high as space::HEADER",
        {"layout.rs"},
    ),
]
BUTTON = re.compile(r"\bButton::new\(")
CALL = re.compile(r"\s*\.\s*(\w+)\s*(?:::<[^>]*>)?\(")
FIXED = re.compile(rf"\s*{PX}\(\s*(\d+(?:\.\d*)?)\s*\)\s*")
SMALL_BUTTON = "a finger can't reach all of this button: use tap_height or target_size"
FINGER = 44


def blank(source):
    """`source` with its comments and strings blanked, at the same offsets."""
    token = re.compile(
        r'//[^\n]*|/\*.*?\*/|r(#*)".*?"\1|"(?:\\.|[^"\\])*"|\'(?:\\.[^\']*|[^\'\\])\'', re.S
    )
    return token.sub(lambda m: re.sub(r"[^\n]", " ", m.group()), source)


def closing(code, at):
    """The offset after the parenthesis that closes the one before `at`."""
    depth = 1
    while depth and at < len(code):
        depth += {"(": 1, ")": -1}.get(code[at], 0)
        at += 1
    return at


def small_buttons(code):
    """Where a button's own height is fixed and too small for a finger."""
    for button in BUTTON.finditer(code):
        at = closing(code, button.end())
        fixed, reached = None, False
        while call := CALL.match(code, at):
            end = closing(code, call.end())
            name, argument = call.group(1), code[call.end() : end - 1]
            if name in ("h", "size") and (size := FIXED.fullmatch(argument)):
                if float(size.group(1)) < FINGER:
                    fixed = call.start(1)
            reached = reached or name == "tap_height"
            at = end
        if fixed is not None and not reached:
            yield fixed


def check(name, source):
    """(line, what is wrong) of all in `source`, a file called `name`."""
    code = blank(source)
    lines = source.split("\n")
    line_of = lambda at: code.count("\n", 0, at) + 1
    found = []
    for pattern, advice, defines in RULES:
        if name not in defines:
            for m in pattern.finditer(code):
                # Where the call is, not the line before it.
                found.append((line_of(m.start()), advice))
    found += [(line_of(at), SMALL_BUTTON) for at in small_buttons(code)]

    excuses = {}
    for number, line in enumerate(lines, 1):
        if m := EXCUSE.search(line):
            # Above the call, it may go on for a few lines.
            covers = number
            while covers <= len(lines) and lines[covers - 1].lstrip().startswith("//"):
                covers += 1
            excuses[covers] = (number, m.group(1).strip())
    problems = [(line, advice) for line, advice in found if line not in excuses]
    used = {line for line, _ in found}
    for covers, (number, reason) in excuses.items():
        if covers not in used:
            problems.append((number, "nothing here needs an excuse any more"))
        elif not reason:
            problems.append((number, "say why after `layout:`"))
    return sorted(set(problems))


def self_test():
    cases = [
        ("div().text_sm()", 1),
        ("div().t_small()", 0),
        ("div().text_size(px(13.))", 1),
        ("d.ml(px(-4.))", 1),
        ("d.mr(-button_inset())", 1),
        ("d.mt(px(-4.))", 0),
        ("d.ml(px(4.))", 0),
        ("d.h(target_size(24.))", 1),
        ("d.size(crate::widgets::target_size(28.))", 1),
        ("d.h(target_size(36.))", 0),
        ("d.h(px(48.))", 1),
        ("Button::new(id(1)).flex().h(px(26.)).child(x)", 1),
        ("Button::new(id)\n.h(px(26.))\n.hover_fade(a, b)\n.tap_height(26.)", 0),
        ("Button::new(id).child(div().h(px(3.)))", 0),
        ("Button::new(id).h(px(56.))", 0),
        ('d.child("a .text_sm() b") // .text_sm()', 0),
        ("// layout: it is a glyph\nd.text_sm()", 0),
        ("d.text_sm() // layout: it is a glyph", 0),
        ("// layout: it is a glyph\n// of the font\nd.text_sm()", 0),
        ("// layout:\nd.text_sm()", 1),
        ("// layout: it was one\nd.t_small()", 1),
    ]
    failed = [(s, n, check("x.rs", s)) for s, n in cases if len(check("x.rs", s)) != n]
    for source, wanted, got in failed:
        print(f"{source!r}: {wanted} expected, not {got}", file=sys.stderr)
    return bool(failed)


def main(arguments):
    if arguments == ["--self-test"]:
        return self_test()
    files = [Path(a).resolve() for a in arguments] or sorted(SOURCES.rglob("*.rs"))
    count = 0
    for path in files:
        if path.name.endswith("tests.rs"):
            continue
        shown = path.relative_to(ROOT) if path.is_relative_to(ROOT) else path
        for line, advice in check(path.name, path.read_text()):
            print(f"{shown}:{line}: {advice}", file=sys.stderr)
            count += 1
    if count:
        print(f"{count} laid out by hand; see the top of {Path(__file__).name}", file=sys.stderr)
        return 1
    print("the interface takes its sizes from theme.rs and layout.rs")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
