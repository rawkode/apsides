"""Real Argo controller and repo server with a private loopback API only."""
import argparse
import json
import os
from pathlib import Path
import sys
import traceback

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from argo_local.sandbox import launch, processes, reap, verify_private
from control_plane import control_plane
from argo_local.evidence import exercise
from argo_local.fixture import USERS, install, repository
from argo_local.images import unpack
from lab import lab


def diagnostics(root):
    # Report known classifications only. Never echo controller logs or API payloads.
    for src in ("redis", "repo", "controller"):
        path = root / (src + ".log")
        if path.is_file():
            lines = path.read_text(errors="ignore").lower()
            labels = ["fatal", "error", "warn", "forbidden", "unknown flag", "argocd-secret",
                      "permission denied", "no such file", "failed to", "kubeconfig", "gpg", "connection refused",
                      "x509", "started", "unauthorized", "redis", "healthy", "sync", "not found", "invalid"]
            print(src, [label for label in labels if label in lines], file=sys.stderr)


def private(args):
    verify_private(args.inside)
    os.umask(0o077)
    root = Path.cwd()
    unpack(args.images, root / "bin")
    users = USERS
    if args.plan:
        from argo_local.advisor import Capacity, REACTORS
        users = (*USERS, *REACTORS)
    # The Argo CD CRDs are large. Wait for the original API response on
    # slow builders so an ambiguous POST is never retried as a second write.
    with (lab(args.cache, live=True) as renderer, repository(root) as (url, commit),
          control_plane(users, request_timeout=30) as api):
        config = install(api, renderer.root / "argocd.yaml", url)
        with processes(root, config) as check:
            advisor = Capacity(api, args.plan) if args.plan else None
            return exercise(api, renderer, url, commit, check, advisor)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, required=True)
    parser.add_argument("--images", type=Path, required=True)
    parser.add_argument("--plan", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--inside", type=int, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if not args.inside:
        options = ["--cache", str(args.cache.resolve()), "--images", str(args.images.resolve())]
        if args.plan:
            options.extend(["--plan", str(args.plan.resolve())])
        sys.exit(launch(options))
    try:
        result = private(args)
    except Exception as exc:
        frames = traceback.extract_tb(exc.__traceback__)
        print(type(exc).__name__, [(Path(frame.filename).name, frame.lineno) for frame in frames],
              file=sys.stderr)
        diagnostics(Path.cwd())
        sys.exit(1)
    finally:
        reap()
    if args.plan:
        result = {"op": "done", "report": result}
    print(json.dumps(result, separators=(",", ":")), flush=True)
