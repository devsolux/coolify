#!/usr/bin/env python3
"""Normalizes dependency version requirements in every Cargo.toml and package.json (Python 3.11+, stdlib only).

The policy (.claude/skills/dependencies/SKILL.md):

  Cargo.toml    "1.54.1" -> "1", "0.8.9" -> "0.8". Cargo reads a bare version as a caret requirement, so the upper
                bound does not move; the lockfile pins what is built. Left alone: "0.0.Z", pre-releases and build
                metadata, anything with an operator, a comma or a wildcard, `workspace = true`, `path` and `git`
                dependencies, and an entry whose own line, or the comment just above it, says `pinned` or `exact`.
  package.json  "5.60.0" -> "^5.60.0", "4" -> "^4". Left alone: anything that already has an operator or is a
                range, a protocol (workspace:, file:, git+..., npm:, ...), a dist-tag, and the packages in
                NPM_PINNED. "version", "engines", "packageManager", "resolutions" and "overrides" are never touched.

How: each file is parsed (tomllib, json) to find its dependency entries; only the version string on that entry's
own line is rewritten, so comments, key order, quoting and indentation stay byte for byte; then the new text is
parsed again and must equal the expected document, or nothing is written. Lockfiles are never touched.

  scripts/dep-ranges.py           show what would change
  scripts/dep-ranges.py --write   change it
  scripts/dep-ranges.py --check   exit 1 if anything would change (the pre-commit hook)
"""

from __future__ import annotations

import copy
import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SKIP_DIRS = {
    "node_modules", "target", ".git", "dist", "build", ".next", ".turbo", "out", "vendor",
    ".upstream", ".migration-runs",
}

# npm packages held at an exact version, with the reason. package.json has no comments, so the reasons live here and
# in the skill. Keys are paths relative to the repository root.
NPM_PINNED: dict[str, dict[str, str]] = {
    "frontend/package.json": {
        "cobe": "upstream's pin; 2.1.0 rewrote the globe shader and moves land dots (frontend skill)",
    },
}

CARGO_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")
NPM_SECTIONS = (
    "dependencies", "devDependencies", "peerDependencies", "optionalDependencies",
    "bundledDependencies", "bundleDependencies",
)
PIN_COMMENT = re.compile(r"#.*\b(pinned|exact)\b", re.IGNORECASE)
CARGO_PLAIN = re.compile(r"^(0|[1-9]\d*)(?:\.(0|[1-9]\d*))?(?:\.(0|[1-9]\d*))?$")
NPM_PLAIN = re.compile(
    r"^(0|[1-9]\d*)(?:\.(0|[1-9]\d*)(?:\.(0|[1-9]\d*)(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)?)?$"
)


class Refused(Exception):
    """The edit could not be made safely; the file is left as it is."""


# ---------------------------------------------------------------------------------------------------------------
# Version rules


def cargo_range(v: str) -> str:
    m = CARGO_PLAIN.match(v)
    if not m:  # operators, commas, wildcards, pre-releases, build metadata, anything unexpected
        return v
    major, minor = m.group(1), m.group(2)
    if major != "0":
        return major
    if minor is None or minor == "0":  # "0", "0.0", "0.0.Z": every 0.0.x release is breaking
        return v
    return f"0.{minor}"


def npm_range(v: str) -> str:
    return "^" + v if NPM_PLAIN.match(v) else v


# ---------------------------------------------------------------------------------------------------------------
# TOML: headers and keys, enough to follow Cargo manifests line by line


def split_key(s: str) -> list[str]:
    """Splits a TOML key (`target.'cfg(unix)'.dependencies`) into its parts."""
    parts, i, s = [], 0, s.strip()
    while i < len(s):
        while i < len(s) and s[i] in " \t":
            i += 1
        if i < len(s) and s[i] in "\"'":
            q = s[i]
            j = s.index(q, i + 1)
            parts.append(s[i + 1 : j])
            i = j + 1
        else:
            j = i
            while j < len(s) and s[j] not in ". \t":
                j += 1
            parts.append(s[i:j])
            i = j
        while i < len(s) and s[i] in " \t":
            i += 1
        if i < len(s):
            if s[i] != ".":
                raise Refused(f"cannot read key {s!r}")
            i += 1
    return parts


def strip_comment(line: str) -> str:
    """The line without a trailing comment (a `#` outside strings)."""
    q = None
    for i, c in enumerate(line):
        if q:
            if c == "\\" and q == '"':
                continue
            if c == q:
                q = None
        elif c in "\"'":
            q = c
        elif c == "#":
            return line[:i]
    return line


def dep_table_paths(doc: dict) -> list[tuple[str, ...]]:
    paths = [(t,) for t in CARGO_TABLES if t in doc]
    if "dependencies" in doc.get("workspace", {}):
        paths.append(("workspace", "dependencies"))
    for cfg, tables in doc.get("target", {}).items():
        paths += [("target", cfg, t) for t in CARGO_TABLES if t in tables]
    return paths


def lookup(doc: dict, path: tuple[str, ...]) -> dict:
    for p in path:
        doc = doc[p]
    return doc


def edit_toml(path: Path, text: str) -> tuple[str, list[str]]:
    doc = tomllib.loads(text)
    expected = copy.deepcopy(doc)
    lines = text.splitlines(keepends=True)

    # Which (table, dependency) entries change, and to what.
    plan: dict[tuple[tuple[str, ...], str], tuple[str, str]] = {}
    for tp in dep_table_paths(doc):
        for name, spec in lookup(doc, tp).items():
            if isinstance(spec, str):
                old = spec
            elif isinstance(spec, dict) and isinstance(spec.get("version"), str):
                if spec.get("workspace") or "path" in spec or "git" in spec:
                    continue
                old = spec["version"]
            else:
                continue
            new = cargo_range(old)
            if new != old:
                plan[(tp, name)] = (old, new)

    # Walk the lines, following [table] headers, and rewrite each planned entry on its own line.
    done, notes, table = set(), [], ()
    for i, line in enumerate(lines):
        code = strip_comment(line).strip()
        if code.startswith("["):
            if code.startswith("[["):
                table = ("[[array]]",)
            else:
                table = tuple(split_key(code[1:code.rindex("]")]))
            continue
        if "=" not in code:
            continue
        key = tuple(split_key(code.split("=", 1)[0]))
        full = table + key
        # `name = ...`, `name.version = ...` in a dependency table, or `version = ...` in [dependencies.name]
        for (tp, name), (old, new) in plan.items():
            if (tp, name) in done:
                continue
            if full in (tp + (name,), tp + (name, "version")):
                value = code.split("=", 1)[1]
            else:
                continue
            pinned = PIN_COMMENT.search(line[len(strip_comment(line)):]) or (
                i > 0 and lines[i - 1].lstrip().startswith("#") and PIN_COMMENT.search(lines[i - 1])
            )
            if pinned:
                notes.append(f"  kept   {'.'.join(tp)}.{name} = {old!r}: a comment says it stays pinned")
                expected_spec = None
            else:
                if value.strip().startswith("{"):
                    m = re.search(r"""(\bversion\s*=\s*)(["'])""" + re.escape(old) + r"""\2""", line)
                else:
                    m = re.search(r"""(=\s*)(["'])""" + re.escape(old) + r"""\2""", line)
                if not m:
                    raise Refused(f"{path}:{i + 1}: cannot find {old!r} for {name} on its line")
                q = m.group(2)
                lines[i] = line[: m.start()] + m.group(1) + q + new + q + line[m.end():]
                notes.append(f"  {old:>10} -> {new:<6} {'.'.join(tp)}.{name}")
                expected_spec = new
            if expected_spec is not None:
                parent = lookup(expected, tp)
                if isinstance(parent[name], str):
                    parent[name] = new
                else:
                    parent[name]["version"] = new
            done.add((tp, name))
            break

    missing = [f"{'.'.join(tp)}.{n}" for (tp, n) in plan if (tp, n) not in done]
    if missing:
        raise Refused(f"{path}: entries not found line by line (multi-line inline table?): {', '.join(missing)}")
    out = "".join(lines)
    if tomllib.loads(out) != expected:
        raise Refused(f"{path}: the edited file does not parse to the expected manifest; nothing written")
    return out, notes


# ---------------------------------------------------------------------------------------------------------------
# JSON


def find_object(text: str, key: str) -> tuple[int, int] | None:
    """Start and end offsets of the top-level object `"key": { ... }`."""
    depth, i, n = 0, 0, len(text)
    while i < n:
        c = text[i]
        if c == '"':
            j = i + 1
            while text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            s = json.loads(text[i : j + 1])
            k = j + 1
            while k < n and text[k] in " \t\r\n":
                k += 1
            if depth == 1 and s == key and k < n and text[k] == ":":
                k += 1
                while text[k] in " \t\r\n":
                    k += 1
                if text[k] != "{":
                    return None
                start, d, m = k, 0, k
                while True:
                    if text[m] == '"':
                        m += 1
                        while text[m] != '"':
                            m += 2 if text[m] == "\\" else 1
                    elif text[m] == "{":
                        d += 1
                    elif text[m] == "}":
                        d -= 1
                        if d == 0:
                            return start, m + 1
                    m += 1
            i = j + 1
            continue
        if c in "{[":
            depth += 1
        elif c in "}]":
            depth -= 1
        i += 1
    return None


def edit_json(path: Path, text: str) -> tuple[str, list[str]]:
    doc = json.loads(text)
    expected = copy.deepcopy(doc)
    rel = str(path.relative_to(ROOT))
    pinned = NPM_PINNED.get(rel, {})
    notes = []
    for section in NPM_SECTIONS:
        deps = doc.get(section)
        if not isinstance(deps, dict):  # bundledDependencies as a list of names is left alone
            continue
        for name, old in deps.items():
            if not isinstance(old, str):
                continue
            new = npm_range(old)
            if new == old:
                continue
            if name in pinned:
                notes.append(f"  kept   {section}.{name} = {old!r}: {pinned[name]}")
                continue
            span = find_object(text, section)
            if span is None:
                raise Refused(f"{path}: cannot find the {section} object")
            a, b = span
            body = text[a:b]
            m = re.search(re.escape(json.dumps(name)) + r'(\s*:\s*)"' + re.escape(old) + '"', body)
            if not m:
                raise Refused(f"{path}: cannot find {name} in {section}")
            body = body[: m.start()] + json.dumps(name) + m.group(1) + json.dumps(new) + body[m.end():]
            text = text[:a] + body + text[b:]
            expected[section][name] = new
            notes.append(f"  {old:>10} -> {new:<10} {section}.{name}")
    if json.loads(text) != expected or list(json.loads(text)) != list(expected):
        raise Refused(f"{path}: the edited file does not parse to the expected manifest; nothing written")
    return text, notes


# ---------------------------------------------------------------------------------------------------------------


def manifests() -> list[Path]:
    found = []
    for p in sorted(ROOT.rglob("*")):
        rel = p.relative_to(ROOT).parts
        if any(part in SKIP_DIRS for part in rel[:-1]):
            continue
        if p.name in ("Cargo.toml", "package.json") and p.is_file():
            found.append(p)
    return found


def main(argv: list[str]) -> int:
    mode = argv[1] if len(argv) > 1 else "--dry-run"
    if mode not in ("--dry-run", "--write", "--check"):
        print(__doc__)
        return 2
    changed, failed = 0, 0
    for path in manifests():
        text = path.read_text()
        try:
            out, notes = (edit_toml if path.name == "Cargo.toml" else edit_json)(path, text)
        except Refused as e:
            print(f"error: {e}", file=sys.stderr)
            failed += 1
            continue
        if out != text:
            changed += 1
        if notes and (out != text or mode == "--dry-run"):
            print(path.relative_to(ROOT))
            print("\n".join(notes))
        if out != text and mode == "--write":
            path.write_text(out)
    if failed:
        return 1
    if mode == "--check" and changed:
        print(f"{changed} manifest(s) have pinned versions; run scripts/dep-ranges.py --write (make deps-ranges)")
        return 1
    print(f"{changed} manifest(s) {'changed' if mode == '--write' else 'to change'}.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
