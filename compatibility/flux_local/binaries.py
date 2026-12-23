"""Verify Linux amd64 controller executables independently of their image pins."""
import argparse
from contextlib import contextmanager
from hashlib import sha256
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile


PINS = {
    "source-controller": ("v1.8.2", "85ef21686d8a98ea0b52824a2e5cff68b263b77e06b2ae8687c2f663e1eaaffa"),
    "kustomize-controller": ("v1.8.3", "2e7037be8f98d5ac4f8927734d25e1920c9330f5caa43fc65e5c4d3f30f27e96"),
    "helm-controller": ("v1.5.3", "1b893a8281b7b3da17725945a156cc1d2ea382b43efb854726be8729a426692d"),
}


def verified(name, path=None):
    executable = path or shutil.which(name)
    if not executable or Path(executable).is_symlink() or not Path(executable).is_file():
        raise ValueError(f"missing {name}")
    if sha256(Path(executable).read_bytes()).hexdigest() != PINS[name][1]:
        raise ValueError(f"unpinned {name}")
    return Path(executable).resolve(strict=True)


def install(folder, *, pull, names=tuple(PINS)):
    """Extract executables without starting a container or mounting a host directory."""
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    from pins import pinned
    folder.mkdir(mode=0o700)
    for name in names:
        version, _ = PINS[name]
        repo = pinned(f"ghcr.io/fluxcd/{name}:{version}")
        if pull:
            subprocess.run(["docker", "pull", "--quiet", "--platform=linux/amd64", repo],
                           timeout=300, check=True, stdout=subprocess.DEVNULL)
        instance = subprocess.check_output(
            ["docker", "create", "--platform=linux/amd64", "--network=none", "--pull=never", repo],
            timeout=60, text=True).strip()
        if not re.fullmatch("[0-9a-f]{64}", instance):
            raise ValueError("invalid container ID")
        try:
            destination = folder / name
            subprocess.run(["docker", "cp", instance + ":/usr/local/bin/" + name, destination],
                           timeout=60, check=True)
            verified(name, destination).chmod(0o700)
        finally:
            subprocess.run(["docker", "container", "rm", instance], timeout=30, check=True,
                           stdout=subprocess.DEVNULL)


@contextmanager
def controller_directory(names=tuple(PINS)):
    """Use a verified offline mirror or extract only the requested controllers."""
    if "APSIDES_FLUX_BIN" in os.environ:
        folder = Path(os.environ["APSIDES_FLUX_BIN"]).resolve(strict=True)
        for name in names:
            verified(name, folder / name)
        yield folder
    else:
        with tempfile.TemporaryDirectory(prefix="aps-flux-") as work:
            folder = Path(work) / "bin"
            install(folder, pull=True, names=names)
            yield folder


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--pull", action="store_true", help="Retrieve the exact public OCI digests")
    args = parser.parse_args()
    install(args.folder, pull=args.pull)
