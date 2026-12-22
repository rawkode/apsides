"""Select regular files from verified linux/amd64 layers of the two pinned images."""
import argparse
from hashlib import sha256
import io
import json
from pathlib import Path
import re
import sys
import tarfile
from urllib.request import Request, urlopen

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from pins import IMAGES

ARGO = "quay.io/argoproj/argocd:v3.3.8"
REDIS = "public.ecr.aws/docker/library/redis:8.2.3-alpine"
FILES = {
    ARGO: {11: {"usr/local/bin/argocd": "argocd"}, 3: {"usr/local/bin/helm": "helm"},
           2: {"usr/local/bin/git-verify-wrapper.sh": "git-verify-wrapper.sh",
               "usr/local/bin/gpg-wrapper.sh": "gpg-wrapper.sh"}},
    REDIS: {
        0: {"lib/ld-musl-x86_64.so.1": "loader", "usr/lib/libssl.so.3": "libssl.so.3",
            "usr/lib/libcrypto.so.3": "libcrypto.so.3"},
        3: {"usr/local/bin/redis-server": "redis-server", "usr/lib/libgcc_s.so.1": "libgcc_s.so.1",
            "usr/lib/libstdc++.so.6.0.33": "libstdc++.so.6"},
    },
}
ACCEPT = ",".join(("application/vnd.oci.image.index.v1+json",
                  "application/vnd.docker.distribution.manifest.list.v2+json",
                  "application/vnd.oci.image.manifest.v1+json",
                  "application/vnd.docker.distribution.manifest.v2+json"))


def checked(blob, digest, size):
    if len(blob) > size or sha256(blob).hexdigest() != digest:
        raise ValueError("unexpected OCI content")
    return blob


def read(cache, image, descriptor, kind, download):
    digest = descriptor["digest"].removeprefix("sha256:")
    if not re.fullmatch("[0-9a-f]{64}", digest):
        raise ValueError("invalid OCI digest")
    path = cache / digest
    size = descriptor.get("size", 2_000_000)
    if path.is_file() or not download:
        with path.open("rb") as source:
            return checked(source.read(size + 1), digest, size)
    repo = image.rsplit(":", 1)[0]
    host, name = repo.split("/", 1)
    req = Request(f"https://{host}/v2/{name}/{kind}/sha256:{digest}", headers={"Accept": ACCEPT})
    if image == REDIS:
        # Anonymous public pull only. Never forward the token on a registry redirect.
        with urlopen("https://public.ecr.aws/token/?service=public.ecr.aws&scope=aws", timeout=30) as response:
            token = json.load(response)["token"]
        req.add_unredirected_header("Authorization", "Bearer " + token)
    with urlopen(req, timeout=120) as response:
        blob = checked(response.read(size + 1), digest, size)
    with path.open("xb") as output:
        output.write(blob)
    return blob


def layers(cache, *, download=False):
    for image, mapping in FILES.items():
        index = json.loads(read(cache, image, {"digest": IMAGES[image]}, "manifests", download))
        entry, = (item for item in index["manifests"] if item["platform"]["os"] == "linux"
                  and item["platform"]["architecture"] == "amd64")
        manifest = json.loads(read(cache, image, entry, "manifests", download))
        for number, paths in mapping.items():
            yield read(cache, image, manifest["layers"][number], "blobs", download), paths


def unpack(cache, folder):
    folder.mkdir(mode=0o700)
    for blob, paths in layers(cache):
        with tarfile.open(fileobj=io.BytesIO(blob)) as archive:
            for source, target in paths.items():
                member = archive.getmember(source)
                if not member.isfile():
                    raise ValueError("expected a regular file")
                out = folder / target
                with out.open("xb") as stream:
                    stream.write(archive.extractfile(member).read())
                out.chmod(0o700)
    for command in ("argocd-application-controller", "argocd-repo-server"):
        (folder / command).symlink_to("argocd")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, required=True)
    args = parser.parse_args()
    args.cache.mkdir(mode=0o700, parents=True, exist_ok=True)
    for _, _paths in layers(args.cache, download=True):
        pass
    print("Verified Argo CD and Redis OCI layer cache")
