"""Every integration test that needs the headless session runs in `checks.e2e` (docs/testing.md,
"End-to-end tests"): one marked `#[ignore = "end-to-end: ..."]` is a binary listed in flake.nix's
`e2eTests`, and an ignore that names the headless session without that mark says what it is instead
(`measurement:` or `manual:`)."""

import argparse
import re
import sys
from pathlib import Path

argparse.ArgumentParser(description=__doc__).parse_args()
root = Path(__file__).resolve().parent.parent
if not (root / "flake.nix").exists():
    sys.exit("check-e2e-tests: no flake.nix at the repository root, which lists the end-to-end tests")
listed = set(re.findall(r'"([\w-]+:[\w-]+)"', re.search(r"e2eTests = \{.*?\n      \};", (root / "flake.nix").read_text(), re.S).group(0)))
problems = []
found = set()

for tests in sorted([*root.glob("crates/**/tests"), *root.glob("examples/*/tests")]):
    manifest = tests.parent / "Cargo.toml"
    package = re.search(r'^name = "([^"]+)"', manifest.read_text(), re.M).group(1)
    for file in sorted(tests.glob("*.rs")):
        for reason in re.findall(r'#\[ignore = "([^"]*)"', file.read_text()):
            where = file.relative_to(root)
            if reason.startswith("end-to-end:"):
                found.add(f"{package}:{file.stem}")
                if f"{package}:{file.stem}" not in listed:
                    problems.append(f"{where}: an end-to-end test, but {package}:{file.stem} is not in e2eTests in flake.nix")
            elif "headless" in reason and not reason.startswith(("measurement:", "manual:")):
                problems.append(f"{where}: ignore reason {reason!r} names the headless session: start it with end-to-end:, measurement: or manual:")

for entry in sorted(listed - found):
    problems.append(f"flake.nix lists {entry}, which has no test marked end-to-end:")

print("\n".join(problems))
sys.exit(1 if problems else 0)
