#!/usr/bin/env python3
"""Checks the Markdown against the code: relative links and their anchors, `@` imports, repository
paths named in prose, headings that code and scripts cite, size budgets, and the guide's snippets.

A `slint` block of the guide is a whole config, which `atria check --deny-warnings` must accept
(the `// file: NAME` and `# settings.toml` blocks after it are its other files), or it starts with
`// fragment`. The tutorial's fragments are lines of their step's files. The snippets run only
with `--atria PATH`, the binary to check them with."""
import argparse
import concurrent.futures
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

root = Path(__file__).resolve().parent.parent
parser = argparse.ArgumentParser()
parser.add_argument("--atria", type=Path, help="the atria binary that checks the guide's snippets")
options = parser.parse_args()


def tracked(pattern):
    """The tracked files, so untracked local notes don't fail the check. A tree without git (the
    flake's source in the Nix sandbox) holds tracked files only, so it is walked."""
    try:
        listed = subprocess.run(
            ["git", "-C", str(root), "ls-files", "-z", "--", pattern],
            check=True, capture_output=True, text=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return sorted(p for p in root.rglob(pattern) if p.is_file() and not skipped(p))
    # a file deleted from the working tree is still listed until the deletion is staged
    return sorted(p for p in (root / name for name in listed.split("\0") if name) if p.exists())


def skipped(path):
    return bool({"target", ".git", ".direnv", "node_modules"} & set(path.relative_to(root).parts))


# vendor/ is generated from upstream's crates
pages = [p for p in tracked("*.md") if "vendor" not in p.relative_to(root).parts and not skipped(p)]
guide = root / "docs" / "guide"

# Size budgets in bytes: today's size plus about 10 %. A file over its budget fails; a directory's budget is per file.
FILE_BUDGETS = {
    "docs/architecture.md": 33_600,
    "docs/performance.md": 19_100,
    "docs/testing.md": 43_300,
    # an index: grows a row per decision
    "docs/decisions.md": 11_500,
    "docs/guide/concepts.md": 26_600,
}
DIRECTORY_BUDGETS = {"docs/guide/how-to": 6_500}

problems = []


def shown(path):
    return path.relative_to(root).as_posix()


for page in pages:
    budget = FILE_BUDGETS.get(shown(page)) or next(
        (size for directory, size in DIRECTORY_BUDGETS.items() if page.parent == root / directory), None
    )
    if budget is not None and page.stat().st_size > budget:
        problems.append(
            f"{shown(page)}: {page.stat().st_size} bytes, over its budget of {budget}: trim it, or move detail into the file it belongs to"
        )


def strip_code(text):
    return re.sub(r"```.*?```", "", text, flags=re.S)


def slug(heading):
    text = re.sub(r"[`*_]", "", heading.strip().lower())
    text = re.sub(r"[^\w\- ]", "", text)
    return text.replace(" ", "-")


def headings(page):
    found, fenced = [], False
    for line in page.read_text().splitlines():
        if line.startswith("```"):
            fenced = not fenced
        elif not fenced and line.startswith("#"):
            found.append(line.lstrip("#").strip())
    return found


def anchors(page):
    found, seen = set(), {}
    for heading in headings(page):
        base = slug(heading)
        count = seen.get(base, 0)
        seen[base] = count + 1
        found.add(base if count == 0 else f"{base}-{count}")
    return found


for page in pages:
    text = page.read_text()
    for target in re.findall(r"\]\(([^)\s]+)\)", strip_code(text)):
        if "://" in target or target.startswith("mailto:"):
            continue
        file, _, fragment = target.partition("#")
        path = page if not file else (page.parent / file)
        if not path.exists():
            problems.append(f"{shown(page)}: link to `{target}` does not exist")
        elif fragment and path.suffix == ".md" and fragment not in anchors(path):
            problems.append(f"{shown(page)}: `{target}` has no such heading")
    for imported in re.findall(r"^@(\S+\.md)$", text, flags=re.M):
        if not (page.parent / imported).exists():
            problems.append(f"{shown(page)}: import `@{imported}` does not exist")
    # `docs/x.md` and `crates/…` named in prose, from the repository root; generated pages name what they describe
    if "reference" in page.parts:
        continue
    named_paths = set(re.findall(r"`((?:docs|crates|tests/configs|tests/bench|tools|nix|examples|plugin)/[\w./-]+?)`", text))
    named_paths |= set(re.findall(r"(?<![\w/.-])(docs/[\w/-]+\.md)", text))
    for named in named_paths:
        if any(c in named for c in "*<>") or named.endswith("/"):
            continue
        if not (root / named).exists() and not (page.parent / named).exists():
            problems.append(f"{shown(page)}: `{named}` does not exist")

# a heading that code, scripts and docs cite as `docs/x.md, "Heading"`
CITED = re.compile(r'(docs/[\w./-]+\.md)\)?,? ?\\?"([^"\\\n]+)\\?"')
sources = [p for pattern in ("*.rs", "*.nix", "*.sh", "*.py", "*.toml") for p in tracked(pattern) if "vendor" not in p.relative_to(root).parts]
for file in sources + pages:
    if file.name in ("check-docs.py", "test-check-docs.py"):
        continue
    for cited, heading in CITED.findall(file.read_text()):
        target = root / cited
        if not target.exists():
            continue
        found = {slug(h) for h in headings(target)}
        if slug(heading) not in found:
            problems.append(f"{shown(file)}: `{cited}` has no heading \"{heading}\"")

# the guide's snippets
FRAGMENT = re.compile(r"//\s*(a )?fragment\b")


def blocks(text):
    """The fenced blocks of a page: language, text, the tutorial step they sit under, and the
    file name a line `` `name`: `` before the block gives."""
    found, step, current, label, previous = [], None, None, None, ""
    for line in text.splitlines():
        if current is not None:
            if line.rstrip() == "```":
                found.append(current)
                current = None
            else:
                current[1].append(line)
        elif line.startswith("```"):
            named = re.fullmatch(r"`([\w./-]+)`:", previous)
            current = [line[3:].strip(), [], step, named.group(1) if named else None]
        elif line.startswith("## "):
            match = re.match(r"## Step (\d+)", line)
            step = int(match.group(1)) if match else None
        if line.strip():
            previous = line.strip()
    return [(language, "\n".join(lines) + "\n", step, name) for language, lines, step, name in found]


def configs(page):
    """The whole configs of a page: the shell, and the files written beside it. A block names its
    file with a line `` `name`: `` before it or a first line `// file: NAME` (`# settings.toml`
    for the settings)."""
    found, files = [], None
    for language, text, step, name in blocks(page.read_text()):
        if step is not None:
            continue
        first = text.splitlines()[0] if text else ""
        if language == "slint" and first.startswith("// file: "):
            name = first[len("// file: "):].strip()
        elif language == "toml" and first == "# settings.toml":
            name = "settings.toml"
        if name and name != "shell.slint" and language in ("slint", "toml"):
            # settings after a fragment or after no config at all are a fragment of settings too
            if files is not None:
                files.append((name, text))
            elif language == "slint":
                problems.append(f"{shown(page)}: `{name}` has no complete snippet before it")
        elif language == "slint":
            if FRAGMENT.match(first):
                files = None
                continue
            if "export component" in text:
                files = []
                found.append((text, files))
            else:
                problems.append(f"{shown(page)}: a slint block is neither a whole config nor marked `// fragment`: {first!r}")
    return found


def check_config(directory):
    environment = {k: v for k, v in os.environ.items() if k not in ("WAYLAND_DISPLAY", "DISPLAY")}
    environment["HOME"] = str(directory)
    environment.pop("XDG_CONFIG_HOME", None)
    # no display, no session: the check must not need one
    result = subprocess.run(
        [str(options.atria), "check", "--deny-warnings", "--config", str(directory)],
        capture_output=True, text=True, env=environment,
    )
    return result.returncode, result.stderr


def run_snippets():
    jobs = []
    for page in pages:
        if guide not in page.parents or "reference" in page.parts or "tutorial" in page.parts:
            continue
        for number, (shell, files) in enumerate(configs(page), 1):
            jobs.append((page, number, shell, files))
    with tempfile.TemporaryDirectory() as scratch, concurrent.futures.ThreadPoolExecutor(4) as pool:
        def run(job):
            page, number, shell, files = job
            directory = Path(scratch) / f"{shown(page).replace('/', '_')}-{number}"
            directory.mkdir()
            (directory / "shell.slint").write_text(shell)
            for name, contents in files:
                (directory / name).write_text(contents)
            status, stderr = check_config(directory)
            return None if status == 0 else f"snippet {number} of {shown(page)}:\n  " + stderr.strip().replace("\n", "\n  ")
        for failure in pool.map(run, jobs):
            if failure:
                problems.append(failure)
        for step in sorted((guide / "tutorial").glob("step*")):
            status, stderr = check_config(step)
            if status != 0:
                problems.append(f"{shown(step)}:\n  " + stderr.strip().replace("\n", "\n  "))
    if len(jobs) < 15:
        problems.append(f"found {len(jobs)} complete snippets in the guide, expected at least 15")


def tutorial_fragments():
    """A fragment of a tutorial step has only lines the step's file has; comments and blank lines are free."""
    readme = guide / "tutorial" / "README.md"
    if not readme.exists():
        return
    for language, text, step, _ in blocks(readme.read_text()):
        if step is None or language not in ("slint", "toml"):
            continue
        name = "settings.toml" if language == "toml" else "shell.slint"
        path = guide / "tutorial" / f"step{step}" / name
        if not path.exists():
            problems.append(f"tutorial/README.md: step {step} has no {name}")
            continue
        lines = [line.strip() for line in path.read_text().splitlines()]
        missing = [
            line.strip() for line in text.splitlines()
            if line.strip() and not line.strip().startswith(("//", "#")) and line.strip() not in lines
        ]
        if missing:
            problems.append(f"tutorial/README.md: a fragment of step {step} has lines that step{step}/{name} lacks: {missing}")


if (guide).is_dir():
    if options.atria:
        run_snippets()
    else:
        # the shape of the blocks is checked without a binary
        for page in pages:
            if guide in page.parents and "reference" not in page.parts and "tutorial" not in page.parts:
                configs(page)
    tutorial_fragments()

for problem in problems:
    print(problem, file=sys.stderr)
sys.exit(1 if problems else 0)
