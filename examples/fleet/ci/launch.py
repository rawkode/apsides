"""Protected runner launcher for exactly one reviewed fleet activation."""
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
import time
from urllib.parse import parse_qsl, urlencode, urlsplit

INSTALL = Path("/opt/apsides/fleet/v1")
STORE = Path("/var/lib/apsides/fleet")
RUNTIME = Path("/run/apsides/fleet")
ADMIN_UID = 0
STAGES = {"qa", "staging", "pre-production", "production", "preview"}
PATHS = {"platform", "catalog", "snapshots", "placement", "retention", "release", "ticket", "wavePolicy",
         "waveDatabase", "fencePolicy", "fenceDatabase", "identityPolicy", "providerCa", "clusterCa"}


def require(condition):
    if not condition:
        raise ValueError("fleet protection check failed")


def unique(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result)
        result[key] = value
    return result


def decode(raw):
    value = json.loads(raw, object_pairs_hook=unique)
    require(isinstance(value, dict))
    return value


def regular(path, root, directory=False):
    require(path.is_relative_to(root) and path.resolve(strict=True) == path)
    require(path.is_dir() if directory else path.is_file())
    return path


def document(path):
    with regular(path, STORE).open("rb") as stream:
        raw = stream.read(131073)
    require(len(raw) <= 131072)
    return decode(raw)


def binary(env):
    cli = regular(INSTALL / "bin" / "aps", INSTALL)
    pin = regular(INSTALL / "aps.sha256", INSTALL)
    for path in (INSTALL, cli.parent, cli, pin):
        info = path.stat()
        require(info.st_uid == ADMIN_UID and not info.st_mode & 0o022)
    expected = env["APS_FLEET_CLI_SHA256"]
    require(re.fullmatch("[0-9a-f]{64}", expected) and pin.read_text().strip() == expected)
    with cli.open("rb") as stream:
        require(hashlib.file_digest(stream, "sha256").hexdigest() == expected)
    return cli


def private_write(path, data):
    # An existing marker, result or token always requires operator recovery.
    with tempfile.NamedTemporaryFile(dir=path.parent) as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())
        os.link(stream.name, path)
    fd = os.open(path.parent, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def check_lifetime(lifetime):
    started, deadline, monotonic_end = lifetime
    require(started <= time.time() < deadline and time.monotonic() < monotonic_end)


def ticket_digest(ticket):
    # All ticket fields use ASCII keys and integral values in the Rust contract.
    raw = json.dumps(ticket, ensure_ascii=False, allow_nan=False, sort_keys=True, separators=(",", ":"))
    return "sha256:" + hashlib.sha256(raw.encode()).hexdigest()


def oidc(env, audience, lifetime):
    """Use the runner's one-job OIDC channel. No proxy, redirects or retries."""
    url = urlsplit(env["ACTIONS_ID_TOKEN_REQUEST_URL"])
    require(url.scheme == "https" and url.netloc == url.hostname and not url.fragment)
    require(url.hostname.endswith(".actions.githubusercontent.com"))
    require(url.path.startswith("/") and not url.path.startswith("//"))
    require(all(k.lower() != "audience" for k, _ in parse_qsl(url.query, keep_blank_values=True)))
    query = (url.query + "&" if url.query else "") + urlencode({"audience": audience})
    token = env["ACTIONS_ID_TOKEN_REQUEST_TOKEN"]
    require(token and token.isascii() and token.isprintable())
    channel = http.client.HTTPSConnection(url.hostname, timeout=10)
    try:
        channel.connect()
        check_lifetime(lifetime)
        channel.request("GET", url.path + "?" + query, headers={"Authorization": "Bearer " + token})
        reply = channel.getresponse()
        require(reply.status == 200 and reply.headers.get_content_type() == "application/json")
        body = reply.read(65537)
        require(len(body) <= 65536)
        jwt = decode(body)["value"]
        require(len(jwt) <= 32768 and re.fullmatch(r"[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+){2}", jwt))
        check_lifetime(lifetime)
        return jwt.encode("ascii")
    finally:
        channel.close()


def reservation(env):
    target, stage = env["APS_FLEET_TARGET"], env["APS_FLEET_STAGE"]
    require(re.fullmatch("[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", target))
    require(stage in STAGES and env["APS_FLEET_ENABLED"] == "enabled-" + stage)
    require(env["GITHUB_EVENT_NAME"] == "push" and env["GITHUB_REF"] == "refs/heads/main")
    require(env["GITHUB_REF_PROTECTED"] == "true" and env["RUNNER_ENVIRONMENT"] == "self-hosted")
    repo, run, attempt = (env["GITHUB_" + key] for key in ("REPOSITORY_ID", "RUN_ID", "RUN_ATTEMPT"))
    require(all(re.fullmatch("[1-9][0-9]{0,19}", n) for n in (repo, run, attempt)))
    slot = Path(repo) / run / attempt / target
    work = STORE / "runs" / slot
    private = regular(work / "private", STORE, directory=True)
    scratch = regular(RUNTIME / slot, RUNTIME, directory=True)
    for directory in (scratch, private):
        require(directory.stat().st_uid == os.geteuid() and stat.S_IMODE(directory.stat().st_mode) == 0o700)
        require(not any(directory.iterdir()))
    context = work / "context.json"
    paths = document(context)
    require(set(paths) == PATHS | {"activationPermit", "idTokenFile"})
    require(isinstance(paths["activationPermit"], str) and paths["activationPermit"])
    release = Path(paths["release"])
    require(not work.is_relative_to(release))
    for field in PATHS:
        path = regular(Path(paths[field]), STORE, field in {"snapshots", "release"})
        require(not path.is_relative_to(private))
        require(field == "release" or not path.is_relative_to(release))
    require(Path(paths["idTokenFile"]) == scratch / "subject.jwt")
    require(Path(paths["identityPolicy"]) == work / "identity.json")
    require(Path(paths["ticket"]) == work / "ticket.json")
    policy = document(work / "identity.json")
    ticket = document(work / "ticket.json")
    require(ticket["executor"] == f"github-{run}-{attempt}" and ticket["subject"]["target"] == target)
    repository = env["GITHUB_REPOSITORY"]
    caller = repository + "/.github/workflows/rollout.yml@refs/heads/main"
    require(env["GITHUB_WORKFLOW_REF"] == caller and env["GITHUB_WORKFLOW_SHA"] == env["GITHUB_SHA"])
    expected = {
        "issuer": "https://token.actions.githubusercontent.com",
        "target": target, "purpose": "deploy", "environment": stage, "repository": repository,
        "repositoryId": repo, "repositoryOwnerId": env["GITHUB_REPOSITORY_OWNER_ID"],
        "gitRef": env["GITHUB_REF"], "eventName": "push", "sha": env["GITHUB_SHA"],
        "workflowRef": caller, "workflowSha": env["GITHUB_WORKFLOW_SHA"],
        "actor": env["GITHUB_ACTOR"], "actorId": env["GITHUB_ACTOR_ID"],
        "runnerEnvironment": "self-hosted",
    }
    require(all(policy[k] == v for k, v in expected.items()))
    require(re.fullmatch("[0-9a-f]{40}", policy["jobWorkflowSha"]))
    require(policy["jobWorkflowRef"].endswith("/.github/workflows/fleet-deploy.yml@" + policy["jobWorkflowSha"]))
    audience = ":".join(["urn:apsides", policy["clusterBinding"], target, policy["domain"],
                         policy["namespace"], "deploy"])
    require(policy["audience"] == audience)
    return context, private, paths, ticket, audience


def invoke(cli, private, args):
    # The child never inherits the runner's OIDC request credential, git
    # settings, kubeconfig, proxies or credentials for unrelated providers.
    database = regular(STORE / "inventory.db", STORE)
    child = {"PATH": "/usr/bin:/bin", "HOME": str(private), "TMPDIR": str(private),
             "APSIDES_INVENTORY_DATABASE": str(database)}
    result = subprocess.run([str(cli), "fleet", *args], cwd=private, env=child,
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, timeout=300, check=True)
    return decode(result.stdout)


def progress(status, ticket):
    subject = ticket["subject"]
    require(status["revision"] == subject["revision"])
    return status["progress"][subject["target"]]


def observed(status, ticket, now):
    state = progress(status, ticket)
    if status["anchored"] is not True or "committed" not in state or "health" not in state:
        return False
    receipt, health = state["committed"], state["health"]
    subject = ticket["subject"]
    release = subject["release"]
    # Rust checks the enrolled host, profile digest, lifetime and the same
    # evidence used by promotion. Negative samples intentionally remain stored.
    require(subject["target"] in status["verified"])
    require("pending" not in state and receipt["ticket"] == ticket)
    require(receipt["generation"] == release["generation"])
    require(receipt["artifactDigest"] == release["releaseDigest"])
    require(health["subject"] == subject and health["healthy"] is True)
    require(health["observedGeneration"] == release["generation"])
    require(health["observedInput"] == subject["inputDigest"])
    require(health["observedCandidate"] == subject["candidateDigest"])
    require(receipt["observedAt"] <= health["observedAt"] <= now)
    require(now < min(health["expiresAt"], health["tlsValidUntil"]))
    return True


def deploy(env):
    cli = binary(env)
    context, private, paths, ticket, audience = reservation(env)
    journal = ["--policy", paths["wavePolicy"], "--database", paths["waveDatabase"]]
    begin = time.monotonic()
    started = time.time()
    before = invoke(cli, private, ["waves", *journal])
    state = progress(before, ticket)
    require(before["anchored"] is True and state["pending"] == ticket)
    if env["APS_FLEET_STAGE"] == "production":
        approval = state["approval"]
        require(approval["subject"] == ticket["subject"])
        require(approval["issuedAt"] <= time.time() < approval["expiresAt"])
    preflight = invoke(cli, private, ["preflight", "--context", str(context)])
    assessment = preflight["assessment"]
    require(assessment["ticketDigest"] == ticket_digest(ticket))
    deadline = min(preflight["validUntil"], assessment["validUntil"])
    if env["APS_FLEET_STAGE"] == "production":
        deadline = min(deadline, state["approval"]["expiresAt"])
    lifetime = started, deadline, begin + (deadline - started)
    pin = assessment["evidenceDigest"]
    require(assessment["holds"] == [])
    check_lifetime(lifetime)
    require(re.fullmatch("sha256:[0-9a-f]{64}", pin))
    retention = preflight["retentionDigest"]
    require(re.fullmatch("sha256:[0-9a-f]{64}", retention))
    private_write(private / "started", b"await independent read-back\n")
    token = Path(paths["idTokenFile"])
    check_lifetime(lifetime)
    private_write(token, oidc(env, audience, lifetime))
    try:
        result = invoke(cli, private, ["deploy", "--context", str(context), "--placement-digest", pin,
                                       "--retention-digest", retention])
    finally:
        token.unlink()
    require(result["schemaVersion"] == "apsides.dev/fleet-attempt/v1")
    require(result["placement"] == assessment and result["retentionDigest"] == retention)
    require(result["requiresIndependentReceipt"] is True and result["ticket"] == ticket)
    require(result["outcome"]["status"] in {"committed", "already-committed"})
    require(result["outcome"]["releaseDigest"] == ticket["subject"]["release"]["releaseDigest"])
    require(result["actor"]["runId"] == env["GITHUB_RUN_ID"])
    require(result["actor"]["runAttempt"] == env["GITHUB_RUN_ATTEMPT"])
    private_write(private / "attempt.json", json.dumps(result, separators=(",", ":")).encode())
    # Neither a CLI success nor an unanchored receipt can advance a wave.
    for _ in range(60):
        status = invoke(cli, private, ["waves", *journal])
        if observed(status, ticket, time.time()):
            audit = invoke(cli, private, ["audit-waves", *journal])
            require(audit["replayed"] is True and audit["anchored"] is True)
            current = invoke(cli, private, ["waves", *journal])
            require(audit["head"] == status["head"] == current["head"])
            require(observed(current, ticket, time.time()))
            return
        time.sleep(5)
    raise TimeoutError("independent observation deadline")


if __name__ == "__main__":
    os.umask(0o077)
    try:
        deploy(os.environ)
    except Exception:
        # Keep both child output and exception details out of workflow logs.
        raise SystemExit("Fleet job stopped. Inspect the protected reservation before recovery.") from None
    print("Independent receipt, health and audit checkpoint verified.")
