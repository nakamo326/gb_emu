"""文書やコメントが、存在しないファイルを案内していないことを確かめる。"""

import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FILES = [
    ROOT / name
    for name in subprocess.run(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard"],
        cwd=ROOT, capture_output=True, text=True, check=True,
    ).stdout.splitlines()  # fmt: skip
    if (ROOT / name).is_file()
]
MARKDOWN = [f for f in FILES if f.suffix == ".md"]
TEXT = MARKDOWN + [f for f in FILES if f.suffix in {".rs", ".toml", ".py", ".sh", ".yml"} or f.name == "Makefile"]

# `core/src/ppu.rs:12` のような、リポジトリの最上位から書かれたファイル名
TOP_LEVEL = "|".join(re.escape(d.name) for d in ROOT.iterdir() if d.is_dir() and d.name not in {".git", "target"})
REPO_PATH = re.compile(rf"(?<![\w./-])(?:{TOP_LEVEL})/[\w./-]*\.(?:rs|py|sh|md|toml|yml)\b")


class References(unittest.TestCase):
    def check(self, files, find_missing):
        missing = []
        for file in files:
            for number, line in enumerate(file.read_text().splitlines(), 1):
                missing += [f"{file.relative_to(ROOT)}:{number}: {what}" for what in find_missing(file, line)]
        self.assertFalse(missing, "\n" + "\n".join(missing))

    def test_markdown_links_exist(self):
        def find(file, line):
            for target in re.findall(r"\]\(([^)\s]+)\)", line):
                path = target.split("#")[0]
                if path and not re.match(r"https?://|mailto:", target) and not (file.parent / path).exists():
                    yield target

        self.check(MARKDOWN, find)

    def test_repo_paths_exist(self):
        self.check(TEXT, lambda _, line: [p for p in REPO_PATH.findall(line) if not (ROOT / p).exists()])

    def test_cargo_examples_exist(self):
        examples = {f.stem for f in FILES if f.parent.name == "examples"}
        examples |= {f.parent.name for f in FILES if f.name == "main.rs" and f.parent.parent.name == "examples"}
        self.check(TEXT, lambda _, line: set(re.findall(r"--example (\w+)", line)) - examples)

    def test_no_broken_characters(self):
        self.check(TEXT, lambda _, line: ["文字化け (U+FFFD)"] if "\ufffd" in line else [])


if __name__ == "__main__":
    unittest.main()
