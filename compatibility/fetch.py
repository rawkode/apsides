"""Explicit, networked preparation. The test runner rechecks every byte."""
import argparse
import hashlib
import tempfile
import urllib.request
from pathlib import Path

from pins import LIVE, OFFLINE


def verify(blob, name):
    if hashlib.sha256(blob).hexdigest() != (OFFLINE | LIVE)[name][1]:
        raise ValueError(f"pinned digest mismatch: {name}")
    return blob


def fetch(cache, name, url):
    path = cache / name
    if path.exists():
        verify(path.read_bytes(), name)
        return
    # Some chart hosts refuse urllib's default agent. The digest decides what is accepted.
    request = urllib.request.Request(url, headers={"User-Agent": "apsides-compatibility"})
    with urllib.request.urlopen(request, timeout=60) as response:
        data = verify(response.read(100 * 1024 * 1024), name)
    with tempfile.TemporaryDirectory(dir=cache) as directory:
        tmp = Path(directory) / name
        tmp.write_bytes(data)
        tmp.replace(path)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", required=True, type=Path)
    parser.add_argument("--live", action="store_true", help="Include controller manifests")
    args = parser.parse_args()
    args.cache.mkdir(parents=True, exist_ok=True)
    for file, (source, _) in (OFFLINE | (LIVE if args.live else {})).items():
        fetch(args.cache, file, source)
        print("verified", file)
