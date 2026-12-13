"""Verify the license notices in locally built release artifacts without extracting."""

import argparse
from pathlib import Path
import tarfile
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[1]


def check(path):
    project = (ROOT / "LICENSE").read_bytes()
    upstream = (ROOT / "tests/upstream/markitdown/LICENSE").read_bytes()
    third_party = (ROOT / "THIRD_PARTY_LICENSES.txt").read_bytes()
    if path.suffix == ".whl":
        with ZipFile(path) as wheel:
            for name, expected in [
                ("LICENSE.txt", project),
                ("MICROSOFT-LICENSE.txt", upstream),
                ("THIRD_PARTY_LICENSES.txt", third_party),
            ]:
                matches = [n for n in wheel.namelist() if n.endswith(f".dist-info/licenses/{name}")]
                if len(matches) != 1 or wheel.read(matches[0]) != expected:
                    raise ValueError(f"{path.name} has a missing or outdated {name}")
    elif path.suffix == ".crate":
        with tarfile.open(path, "r:gz") as archive:
            notice = archive.extractfile(f"{path.stem}/LICENSE.txt")
            if notice is None or notice.read() != project:
                raise ValueError(f"{path.name} has a missing or outdated LICENSE.txt")
    else:
        raise ValueError(f"Expected a wheel or Rust crate, got {path.name}")
    print(f"{path.name} license notices verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("artifacts", nargs="+", type=Path)
    for artifact in parser.parse_args().artifacts:
        check(artifact)
