"""Single-use same-UID Linux network namespace. No host-side listeners."""
from contextlib import contextmanager
import ctypes
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

BASE_PATH = "/usr/local/bin:/usr/bin:/bin:/usr/sbin"
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1] / "examples/fleet/lab"))
from control_plane import ports, stop, tls


def launch(args):
    if os.getuid() == 0:
        raise RuntimeError("run as an unprivileged user")
    with TemporaryDirectory(prefix="argo-private-") as tmp:
        tools = Path(tmp) / "tools"
        tools.mkdir()
        for name in ("kube-apiserver", "etcd"):
            binary = shutil.which(name)
            if not binary:
                raise RuntimeError(f"missing {name} on PATH")
            (tools / name).symlink_to(Path(binary).resolve())
        env = {"HOME": tmp, "TMPDIR": tmp, "PATH": f"{tools}:{BASE_PATH}", "LANG": "C.UTF-8"}
        # --keep-caps applies to the newly created user namespace alone. Enable
        # only its lo, then drop every capability before running any lab code.
        bootstrap = """ip link set dev lo up
exec setpriv --ambient-caps=-all --inh-caps=-all --bounding-set=-all --no-new-privs "$@"
"""
        return subprocess.run(["unshare", "--user", "--map-current-user", "--net", "--keep-caps",
            "/bin/sh", "-ec", bootstrap, "isolate", sys.executable, "-IB", HERE / "run.py",
            "--inside", str(os.stat("/proc/self/ns/net").st_ino), *args], env=env, cwd=tmp, check=False).returncode


def verify_private(parent):
    status = dict(line.split(":", 1) for line in Path("/proc/self/status").read_text().splitlines())
    caps = ("CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb")
    if (os.getuid() == 0 or any(int(status[k], 16) for k in caps) or int(status["NoNewPrivs"]) != 1
            or [name for _, name in socket.if_nameindex()] != ["lo"]
            or os.stat("/proc/self/ns/net").st_ino == parent):
        raise RuntimeError("network or privilege isolation unavailable")
    root = Path.cwd()
    if (Path.home() != root or os.environ.get("TMPDIR") != str(root) or root.stat().st_mode & 0o077
            or not root.name.startswith("argo-private-")):
        raise RuntimeError("private working directory unavailable")
    # Adopt only our own orphaned descendants (GnuPG detaches its agent).
    if ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) != 0:  # PR_SET_CHILD_SUBREAPER
        raise RuntimeError("cannot reap detached helpers")


def reap():
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        try:
            if os.waitpid(-1, os.WNOHANG)[0] == 0:
                time.sleep(.05)
        except ChildProcessError:
            return
    raise RuntimeError("detached helper failed to stop")


@contextmanager
def processes(root, kubeconfig):
    repo, repo_metrics, controller_metrics, redis = ports(4)
    password = secrets.token_hex(32)
    credentials = root / "credentials"
    credentials.mkdir()
    (credentials / "auth").write_text(password)
    redis_conf = root / "redis.conf"
    redis_conf.write_text(f'bind 127.0.0.1\nport {redis}\nprotected-mode yes\nrequirepass {password}\n'
                          'save ""\nappendonly no\n')
    config = root / "conf"
    server = config / "reposerver/tls"
    client = config / "controller/tls"
    server.mkdir(parents=True)
    client.mkdir(parents=True)
    tls(server)
    (server / "server.key").rename(server / "tls.key")
    (server / "server.crt").rename(server / "tls.crt")
    for name in ("ca.crt", "tls.crt"):
        shutil.copyfile(server / name, client / name)
    binary = root / "bin"
    env = {"PATH": f"{binary}:{BASE_PATH}", "HOME": str(root), "TMPDIR": str(root),
           "GOMAXPROCS": "2", "LANG": "C.UTF-8"}
    running = []

    def start(name, command, environment):
        with (root / (name + ".log")).open("wb") as log:
            running.append((name, subprocess.Popen(command, env=environment, cwd=root,
                            stdin=subprocess.DEVNULL, stdout=log, stderr=log)))

    def check():
        for name, process in running:
            if process.poll() is not None:
                raise RuntimeError("stopped " + name)

    def listen(port):
        for _ in range(150):
            check()
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=.2):
                    return
            except OSError:
                time.sleep(.1)
        raise RuntimeError("component startup timed out")

    try:
        start("redis", [binary / "loader", "--library-path", binary, binary / "redis-server", redis_conf], env)
        listen(redis)
        args = ["--redis", f"127.0.0.1:{redis}", "--logformat", "json"]
        argo = {**env, "REDIS_CREDS_DIR_PATH": str(credentials), "ARGOCD_APP_CONF_PATH": str(config)}
        (root / "plugins").mkdir()
        (root / "gpg-source").mkdir()
        (root / "keys").mkdir()
        start("repo", [binary / "argocd-repo-server", *args, "--address", "127.0.0.1", "--port", str(repo),
                       "--metrics-address", "127.0.0.1", "--metrics-port", str(repo_metrics)],
              {**argo, "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0",
               "ARGOCD_ASK_PASS_SOCK": str(root / "ask.sock"), "ARGOCD_GNUPGHOME": str(root / "keys"),
               "ARGOCD_GPG_DATA_PATH": str(root / "gpg-source"), "ARGOCD_PLUGINSOCKFILEPATH": str(root / "plugins")})
        listen(repo)
        start("controller", [binary / "argocd-application-controller", *args, "-n", "argocd",
              "--kubeconfig", kubeconfig, "--repo-server", f"127.0.0.1:{repo}", "--repo-server-strict-tls",
              "--metrics-port", str(controller_metrics), "--app-resync", "10", "--app-resync-jitter", "0",
              "--self-heal-timeout-seconds", "2", "--status-processors", "2", "--operation-processors", "1"], argo)
        listen(controller_metrics)
        yield check
    finally:
        for _, process in reversed(running):
            stop(process)
        if (root / "keys").is_dir():
            subprocess.run(["gpgconf", "--homedir", root / "keys", "--kill", "gpg-agent"],
                           env=env, capture_output=True, check=True, timeout=10)
