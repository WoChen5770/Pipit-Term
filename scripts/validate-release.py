import pathlib
import re
import sys
import tomllib


def main():
    root = pathlib.Path(__file__).resolve().parents[1]
    version = sys.argv[1].removeprefix("v")
    if not re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?", version):
        raise ValueError("Release version must be a semantic version")
    workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8-sig"))["workspace"]["package"]["version"]
    if version != workspace:
        raise ValueError(f"Release version {version} differs from workspace version {workspace}")
    if not (root / "packaging/update-public-key.txt").read_text().strip():
        raise ValueError("The update verification public key is missing")
    print(f"Release configuration verified: {version}")


if __name__ == "__main__":
    main()
