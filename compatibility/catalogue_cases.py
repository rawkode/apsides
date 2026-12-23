"""One independent dry-run input per patchable built-in in Kubernetes v1.34.3."""

import base64
import os
import subprocess


def signing_request():
    # Only the public request enters the temporary program. Discard the key.
    result = subprocess.run(["openssl", "req", "-new", "-newkey", "rsa:2048", "-nodes",
                             "-keyout", os.devnull, "-subj", "/CN=fixture.example.invalid"],
                            check=True, capture_output=True, timeout=30)
    return base64.b64encode(result.stdout).decode("ascii")


def cases():
    objects = []

    def add(version, kind, *, cluster=False, name=None, **fields):
        meta = {"name": name or "lab-" + kind.lower()}
        if not cluster:
            meta["namespace"] = "default"
        objects.append({"apiVersion": version, "kind": kind, "metadata": meta, **fields})

    labels = {"app": "demo"}
    selector = {"matchLabels": labels}
    container = {
        "name": "demo", "image": "example.invalid/site@sha256:" + "1" * 64,
        "ports": [{"containerPort": 8080}], "readinessProbe": {"httpGet": {"path": "/", "port": 8080}},
        "resources": {"requests": {"cpu": "50m", "memory": "128Mi"}, "limits": {"memory": "192Mi"}},
        "securityContext": {"readOnlyRootFilesystem": True, "allowPrivilegeEscalation": False,
                            "capabilities": {"drop": ["ALL"]}},
    }
    pod = {"containers": [container], "automountServiceAccountToken": False,
           "securityContext": {"runAsNonRoot": True, "seccompProfile": {"type": "RuntimeDefault"}}}
    template = {"metadata": {"labels": labels}, "spec": pod}
    workload = {"selector": selector, "template": template}
    job = {"template": {**template, "spec": {**pod, "restartPolicy": "Never"}}}
    add("v1", "Namespace", cluster=True)
    add("v1", "Node", cluster=True, spec={"unschedulable": True})
    add("v1", "ServiceAccount", automountServiceAccountToken=False)
    add("v1", "ConfigMap", data={"import.sh": "#!/bin/sh\n", "index.html": "<!-- example -->"})
    add("v1", "Secret")
    add("v1", "LimitRange", spec={"limits": [{"type": "Container", "max": {"cpu": "1", "memory": "4Gi"}}]})
    add("v1", "ResourceQuota", spec={"hard": {"pods": "50"}})
    add("v1", "Pod", spec=pod)
    add("v1", "PodTemplate", template=template)
    add("v1", "ReplicationController", spec={"replicas": 2, "selector": labels, "template": template})
    add("apps/v1", "ControllerRevision", revision=2, data={"key": "string"})
    for kind in ("ReplicaSet", "DaemonSet", "Deployment"):
        add("apps/v1", kind, spec=workload)
    add("apps/v1", "StatefulSet", spec={**workload, "serviceName": "lab-service"})
    add("batch/v1", "Job", spec=job)
    add("batch/v1", "CronJob", spec={"schedule": "0 0 * * 1", "jobTemplate": {"spec": job}})
    add("policy/v1", "PodDisruptionBudget", spec={"selector": selector, "maxUnavailable": 1})
    add("coordination.k8s.io/v1", "Lease", spec={"holderIdentity": "example", "leaseDurationSeconds": 30})
    add("node.k8s.io/v1", "RuntimeClass", cluster=True, handler="sandbox")
    add("scheduling.k8s.io/v1", "PriorityClass", cluster=True, value=123, preemptionPolicy="Never")

    ref = {"apiVersion": "v1", "kind": "ConfigMap", "name": "lab-configmap", "namespace": "default"}
    add("v1", "Event", name="lab-event-core", involvedObject=ref, reason="DryRun", type="Normal",
        message="fixture", source={"component": "apsides-test"})
    add("events.k8s.io/v1", "Event", name="lab-event-modern", regarding=ref, reason="DryRun", type="Normal",
        action="Verify", note="fixture", eventTime="2026-01-01T00:00:00.000000Z",
        reportingController="lab.example.invalid", reportingInstance="unit")
    target = {"apiVersion": "apps/v1", "kind": "Deployment", "name": "lab-deployment"}
    bounds = {"minReplicas": 2, "maxReplicas": 5}
    add("autoscaling/v1", "HorizontalPodAutoscaler", name="lab-hpa-one",
        spec={**bounds, "scaleTargetRef": target, "targetCPUUtilizationPercentage": 75})
    metric = {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": 75}}
    add("autoscaling/v2", "HorizontalPodAutoscaler", name="lab-hpa-two", spec={
        **bounds, "scaleTargetRef": {**target, "kind": "StatefulSet", "name": "lab-statefulset"},
        "metrics": [{"type": "Resource", "resource": metric}]})

    add("v1", "Endpoints", subsets=[{"addresses": [{"ip": "192.0.2.38"}], "ports": [{"port": 8080}]}])
    add("v1", "Service", spec={"ports": [{"port": 80, "targetPort": 8080}], "selector": labels})
    add("discovery.k8s.io/v1", "EndpointSlice", addressType="IPv4", endpoints=[{"addresses": ["192.0.2.38"]}],
        ports=[{"name": "http", "port": 8080, "protocol": "TCP"}])
    network = "networking.k8s.io/v1"
    add(network, "IngressClass", cluster=True, spec={"controller": "lab.example.invalid/ingress"})
    add(network, "Ingress", spec={"ingressClassName": "lab-ingressclass",
                                  "defaultBackend": {"service": {"name": "lab-service", "port": {"number": 80}}}})
    add(network, "IPAddress", cluster=True, name="10.96.224.97",
        spec={"parentRef": {"resource": "services", "name": "lab-service", "namespace": "default"}})
    add(network, "NetworkPolicy", spec={"podSelector": selector, "policyTypes": ["Ingress"],
                                        "ingress": [{"from": [{"podSelector": selector}]}]})
    add(network, "ServiceCIDR", cluster=True, spec={"cidrs": ["10.97.0.0/24"]})

    driver = "storage.lab.example.invalid"
    disk = {"accessModes": ["ReadWriteOnce"], "storageClassName": "lab-storageclass"}
    add("v1", "PersistentVolumeClaim", spec={**disk, "resources": {"requests": {"storage": "1Gi"}}})
    add("v1", "PersistentVolume", cluster=True, spec={**disk, "capacity": {"storage": "1Gi"},
                                                     "csi": {"driver": driver, "volumeHandle": "sample"}})
    storage = "storage.k8s.io/v1"
    add(storage, "CSIDriver", cluster=True, name=driver, spec={"attachRequired": False})
    add(storage, "CSINode", cluster=True, name="lab-node", spec={"drivers": [{"name": driver, "nodeID": "lab-node"}]})
    add(storage, "CSIStorageCapacity", storageClassName="lab-storageclass", capacity="8Gi", nodeTopology={})
    add(storage, "StorageClass", cluster=True, provisioner=driver, reclaimPolicy="Retain",
        volumeBindingMode="WaitForFirstConsumer")
    add(storage, "VolumeAttachment", cluster=True, spec={"attacher": driver, "nodeName": "lab-node",
                                                        "source": {"persistentVolumeName": "lab-persistentvolume"}})
    add(storage, "VolumeAttributesClass", cluster=True, driverName=driver, parameters={"size": "tiny"})
    devices = "resource.k8s.io/v1"
    claim = {"devices": {"requests": [{"name": "example", "exactly": {"deviceClassName": "lab-deviceclass"}}]}}
    add(devices, "DeviceClass", cluster=True, spec={"selectors": [{"cel": {"expression": 'device.driver == "lab.invalid"'}}]})
    add(devices, "ResourceClaim", spec=claim)
    add(devices, "ResourceClaimTemplate", spec={"spec": claim})
    add(devices, "ResourceSlice", cluster=True, spec={"driver": "lab.invalid", "allNodes": True,
        "pool": {"name": "pool", "generation": 1, "resourceSliceCount": 1}, "devices": [{"name": "gpu-1"}]})

    group = "rbac.authorization.k8s.io"
    subject = {"kind": "ServiceAccount", "name": "lab-serviceaccount", "namespace": "default"}
    rule = {"apiGroups": [""], "resources": ["configmaps"], "verbs": ["get"], "resourceNames": ["lab-configmap"]}
    for role, cluster in (("Role", False), ("ClusterRole", True)):
        add(group + "/v1", role, cluster=cluster, rules=[] if cluster else [rule])
        add(group + "/v1", role + "Binding", cluster=cluster, subjects=[subject],
            roleRef={"apiGroup": group, "kind": role, "name": "lab-" + role.lower()})
    admission = "admissionregistration.k8s.io/v1"
    add(admission, "MutatingWebhookConfiguration", cluster=True, webhooks=[])
    add(admission, "ValidatingWebhookConfiguration", cluster=True, webhooks=[])
    resources = {"operations": ["CREATE"], "apiGroups": [""], "apiVersions": ["v1"], "resources": ["configmaps"]}
    add(admission, "ValidatingAdmissionPolicy", cluster=True, name="audit.lab.example.invalid", spec={
        "matchConstraints": {"resourceRules": [resources]}, "failurePolicy": "Ignore",
        "validations": [{"expression": 'object.metadata.name != "example-invalid"', "message": "reserved"}]})
    add(admission, "ValidatingAdmissionPolicyBinding", cluster=True,
        spec={"policyName": "audit.lab.example.invalid", "validationActions": ["Warn"]})
    add("certificates.k8s.io/v1", "CertificateSigningRequest", cluster=True, spec={
        "signerName": "lab.example.invalid/signer", "request": signing_request(), "usages": ["digital signature"]})
    add("apiregistration.k8s.io/v1", "APIService", cluster=True, name="v1alpha1.lab.example.invalid", spec={
        "group": "lab.example.invalid", "version": "v1alpha1", "groupPriorityMinimum": 1000, "versionPriority": 10})
    schema = {"type": "object", "properties": {"spec": {"type": "object", "properties": {"size": {"type": "integer"}}}}}
    add("apiextensions.k8s.io/v1", "CustomResourceDefinition", cluster=True, name="widgets.sample.example.invalid", spec={
        "group": "sample.example.invalid", "scope": "Namespaced",
        "names": {"plural": "widgets", "singular": "widget", "kind": "Widget"},
        "versions": [{"name": "v1", "served": True, "storage": True, "schema": {"openAPIV3Schema": schema}}]})
    flow = "flowcontrol.apiserver.k8s.io/v1"
    add(flow, "PriorityLevelConfiguration", cluster=True, spec={"type": "Limited",
        "limited": {"nominalConcurrencyShares": 2, "limitResponse": {"type": "Reject"}}})
    add(flow, "FlowSchema", cluster=True, spec={
        "priorityLevelConfiguration": {"name": "lab-prioritylevelconfiguration"}, "matchingPrecedence": 5000,
        "rules": [{"subjects": [{"kind": "User", "user": {"name": "example.invalid"}}],
                   "resourceRules": [{"verbs": ["get"], "apiGroups": [""], "resources": ["configmaps"],
                                      "namespaces": ["default"]}]}]})
    return objects
