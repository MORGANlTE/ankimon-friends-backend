#!/usr/bin/env python3
from pathlib import Path

ROOT = Path(".")
TARGETS = [
    ROOT / "Dockerfile",
    ROOT / "src",
    ROOT / "tests",
]

# Skip binary/media files just in case
SKIP_SUFFIXES = {
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico",
    ".pdf", ".zip", ".tar", ".gz", ".wasm", ".so", ".dylib", ".dll", ".exe",
}


def iter_files():
    for target in TARGETS:
        if not target.exists():
            continue
        if target.is_file():
            yield target
        else:
            for path in sorted(target.rglob("*")):
                if path.is_file() and path.suffix.lower() not in SKIP_SUFFIXES:
                    yield path


def main():
    chunks = []
    for path in iter_files():
        rel = "/" + path.as_posix().lstrip("./")
        try:
            content = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            content = path.read_text(encoding="utf-8", errors="replace")

        chunks.append(f"# {rel}\n{content.rstrip()}\n")

    combined = "\n".join(chunks)
    print(combined)


if __name__ == "__main__":
    main()
