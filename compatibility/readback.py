"""Independent dry-runs for reviewed, namespaced partner resources on the lab API."""
from copy import deepcopy
from ipaddress import IPv4Address

from lab import canonical, require


def admitted_spec(api, path, desired, namespace):
    """Default a separate name. Only the API-allocated Service address may differ."""
    candidate = deepcopy(desired)
    metadata = candidate["metadata"]
    require(metadata.get("namespace", namespace) == namespace and metadata["name"] == path.rsplit("/", 1)[1],
            "manifest identity changed")
    metadata.update(namespace=namespace, name="review-defaults")
    endpoint = path.rsplit("/", 1)[0] + "?dryRun=All&fieldValidation=Strict"
    return api.request(endpoint, "POST", candidate, expect=(201,))["spec"]


def matches_spec(live, reference):
    actual = live["spec"]
    if live["kind"] == "Service":
        ip = actual.get("clusterIP")
        if (not ip or ip == "None" or not IPv4Address(ip).is_private or actual.get("clusterIPs") != [ip]
                or reference.get("type") != "ClusterIP"):
            return False
        reference = {**reference, "clusterIP": ip, "clusterIPs": [ip]}
    return canonical(actual) == canonical(reference)
