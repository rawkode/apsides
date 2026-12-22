"""Start just the v1.34.3 scheduling and workload controllers in the lab."""
from contextlib import ExitStack, contextmanager
from hashlib import sha256
from pathlib import Path
import shutil
import subprocess
import sys
import time
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "examples/fleet/lab"))
from control_plane import control_plane, stop

PINS = {
    "kube-scheduler": "0432f37ce0e55367dc291f6da8d5a81d0d8cdb0047d20dfefb8d795911852acd",
    "kube-controller-manager": "17fcb41d1dd2217b104d3069aeec173475a2cf06c26e69582ea3971093114df8",
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def tools():
    paths = {}
    for command, pin in PINS.items():
        found = shutil.which(command)
        require(found and sha256(Path(found).read_bytes()).hexdigest() == pin,
                f"missing or unpinned {command}")
        paths[command] = Path(found).resolve(strict=True)
    return paths


def until(check, label, seconds=35):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(.12)
    raise TimeoutError(label)


@contextmanager
def scheduled_api(users=(), *, webhook_port=None, audit_deployments=False):
    binaries = tools()
    with control_plane(users, webhook_port=webhook_port,
                       audit_deployments=audit_deployments) as api, ExitStack() as stack:
        require(api.request("/version")["gitVersion"] == "v1.34.3"
                and urlsplit(api.endpoint).hostname == "127.0.0.1", "unexpected cluster")
        config = api.kubeconfig()
        processes = []
        for command, path in binaries.items():
            args = [path, "--kubeconfig=" + str(config), "--leader-elect=false",
                    "--secure-port=0", "--bind-address=127.0.0.1", "--profiling=false",
                    "--authentication-skip-lookup=true"]
            if command == "kube-controller-manager":
                args.append("--controllers=deployment-controller,replicaset-controller")
            log = stack.enter_context((api.folder / (command + ".log")).open("wb"))
            process = subprocess.Popen(args, cwd=api.folder, env={"HOME": str(api.folder),
                                       "GOMAXPROCS": "2", "TMPDIR": str(api.folder)},
                                       stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
            stack.callback(stop, process)
            processes.append(process)
        yield api
        require(all(p.poll() is None for p in processes), "workload controller exited early")
