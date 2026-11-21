#!/usr/bin/env python3
"""Checks that tools/check-docs.py finds what it is for: a broken link or anchor in a tracked file, a file
over its size budget, a cited heading that is gone, a slint block that is neither a whole config nor marked
a fragment, and that it reads only tracked files in a git checkout. Runs the script on small trees of its own."""
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

script = Path(__file__).resolve().parent / "check-docs.py"
failures = []


def run_check(root):
    return subprocess.run([sys.executable, "-I", str(root / "tools" / "check-docs.py")], capture_output=True, text=True)


def write(root, name, text, with_git=True):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    if with_git:
        subprocess.run(["git", "-C", str(root), "add", name], check=True)


def tree(parent, with_git):
    root = Path(tempfile.mkdtemp(dir=parent))
    (root / "tools").mkdir()
    shutil.copy(script, root / "tools" / "check-docs.py")
    if with_git:
        subprocess.run(["git", "init", "-q", str(root)], check=True)
    write(root, "README.md", "[other](docs/other.md#other)\n", with_git)
    write(root, "docs/other.md", "# Other\n", with_git)
    return root


def expect(name, result, ok, mentions=None):
    passed = (result.returncode == 0) == ok and (mentions is None or mentions in result.stderr)
    if not passed:
        failures.append(f"{name}: exit {result.returncode}, stderr {result.stderr!r}")


with tempfile.TemporaryDirectory() as scratch:
    for with_git in (True, False):
        label = "git checkout" if with_git else "tree without git"

        root = tree(scratch, with_git)
        expect(f"{label}: a good tree passes", run_check(root), ok=True)

        write(root, "README.md", "[gone](docs/missing.md)\n", with_git)
        expect(f"{label}: a broken link in a tracked file fails", run_check(root), ok=False, mentions="docs/missing.md")

        write(root, "README.md", "[gone](docs/other.md#nothing)\n", with_git)
        expect(f"{label}: a link to a heading that is gone fails", run_check(root), ok=False, mentions="no such heading")

    root = tree(scratch, with_git=True)
    (root / "NOTES.md").write_text("[gone](docs/missing.md)\n")
    expect("git checkout: a broken link in an untracked file is ignored", run_check(root), ok=True)

    for name in ("docs/architecture.md", "docs/guide/how-to/dock.md"):
        root = tree(scratch, with_git=True)
        write(root, name, "# Big\n" + "x" * 1_000_000 + "\n")
        expect(f"a file over its budget fails ({name})", run_check(root), ok=False, mentions="over its budget")

    root = tree(scratch, with_git=True)
    write(root, "crates/a.rs", '// (docs/other.md, "Other")\n')
    expect("a cited heading that exists passes", run_check(root), ok=True)
    write(root, "crates/a.rs", '// (docs/other.md, "Gone")\n')
    expect("a cited heading that is gone fails", run_check(root), ok=False, mentions='has no heading "Gone"')

    root = tree(scratch, with_git=True)
    write(root, "docs/guide/page.md", "```slint\nexport global G { in property <int> x; }\n```\n")
    expect("an unmarked slint fragment fails", run_check(root), ok=False, mentions="neither a whole config")
    write(root, "docs/guide/page.md", "```slint\n// fragment: a global\nexport global G { in property <int> x; }\n```\n")
    expect("a marked slint fragment passes", run_check(root), ok=True)

for failure in failures:
    print(failure, file=sys.stderr)
sys.exit(1 if failures else 0)
