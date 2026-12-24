"""Explicit, networked preparation. The test runner rechecks every byte."""
import argparse
import hashlib
import tempfile
import urllib.request
from pathlib import Path

from pins import EXAMPLES, LIVE, OFFLINE


def verify(blob, name, pins=None):
    if hashlib.sha256(blob).hexdigest() != (pins or OFFLINE | LIVE)[name][1]:
        raise ValueError(f"pinned digest mismatch: {name}")
    return blob


def fetch(cache, name, url, pins=None):
    path = cache / name
    if path.exists():
        verify(path.read_bytes(), name, pins)
        return
    # Some chart hosts refuse the default agent. Verify every download against its pin.
    request = urllib.request.Request(url, headers={"User-Agent": "Apsides compatibility laboratory/1.0"})
    with urllib.request.urlopen(request, timeout=60) as response:
        data = verify(response.read(100 * 1024 * 1024), name, pins)
    with tempfile.TemporaryDirectory(dir=cache) as directory:
        tmp = Path(directory) / name
        tmp.write_bytes(data)
        tmp.replace(path)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", required=True, type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--live", action="store_true", help="Include controller manifests")
    mode.add_argument("--examples", action="store_true", help="Only the CRDs used by the example API lab")
    mode.add_argument("--gitops", action="store_true", help="Academy and Waddle sources, schemas and local OCI tools")
    args = parser.parse_args()
    args.cache.mkdir(parents=True, exist_ok=True)
    pins = OFFLINE | (LIVE if args.live else {})
    if args.examples:
        pins = EXAMPLES
    if args.gitops:
        from gitops.oci import TOOLS
        from gitops.sources import GATEWAY_SCHEMAS, SCHEMAS, fetch_diskpool, fetch_projects
        pins = SCHEMAS | TOOLS | {"flux.yaml": LIVE["flux.yaml"]}
        pins.update({f"{name}-gateway-api.yaml": pin for name, pin in GATEWAY_SCHEMAS.items()})
        fetch_projects(args.cache)
        print("verified", fetch_diskpool(args.cache).name)
    for file, (source, _) in pins.items():
        fetch(args.cache, file, source, pins)
        print("verified", file)
