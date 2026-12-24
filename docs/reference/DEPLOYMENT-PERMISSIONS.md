# Deployment permissions

`aps deploy` and `aps fleet` need different access.

## `aps deploy`

The controller holds what its own program needs and nothing else: no access to delete, and none to the control namespace's data. `aps compile` writes the full set the protected protocol grants as `rbac.json`; `aps deploy` leaves out the parts that read and write that protocol's records.

The job that deploys needs:

- `get`, `create` and `patch` on the controller's Deployment, `ServiceAccount`, Roles and RoleBindings, and on a ClusterRole and ClusterRoleBinding for a program with cluster-wide objects or access;
- every permission it hands to the controller, or `escalate` and `bind`, because Kubernetes refuses to let anyone grant what they do not hold;
- `list` on every type, to find dropped objects by their labels. Only metadata is requested, so no Secret value is read. A type the job may not list is named in the report under `notChecked`;
- `delete` on what `--cleanup enforce` should delete, and on the access of earlier builds; and
- `get` and `list` on pods and `get` on their logs, to say why a controller does not start.

## The protected protocol

Fleet upgrades run through privileged CI with `aps fleet transition`. CI owns generation-specific Roles and RoleBindings, controller image deployment, activation and old-writer retirement. The controller applies and deletes the program's objects. It receives its compiled, approved reconciliation capabilities; upgrading does not require granting it deployment powers. `aps compile` writes those capabilities as `rbac.json`: a Role in each namespace and a ClusterRole for cluster-wide access, covering the program's resources, inputs, reactions and handlers. The deployer creates generation-specific copies of the same rules.

An upgrade that deletes objects adds a second Role, `<service-account>-removals`, in each namespace concerned (a ClusterRole for cluster-wide objects). It allows `get` and `delete` on exactly those names, within the separate cleanup ceiling. The deployer binds it just before activation and unbinds it when the transition commits, so the controller's lasting access never includes deletion of objects it no longer declares. The unbound Role stays behind, like those of a retired generation.

The deployment review's `permissions.deployment.required` field describes Kubernetes access required by the issued deployer for the proposed transition. It includes fixed control-plane objects, generation staging, conditional old-generation retirement, managed-object cleanup and approved adoption. Runtime capabilities remain separately reported. This is a required-access report, not proof of effective RBAC or admission authorization.

Each entry specifies namespace (null means cluster scope), API group, resource/subresource, verb and resource names. Empty resource names mean unrestricted names within that scope. Intended creation names are reported separately under `creationTargets`: the deployer creates with POST, which Kubernetes cannot constrain with `resourceNames`. Pod lists and generated Pod, ReplicaSet and Node names also require broader scopes. Executor ownership and UID validation do not narrow an RBAC grant.

The `roleDelegation` entries list capabilities granted to each runtime Role. Kubernetes allows creating a Role when the caller holds its permissions or has `escalate`; binding similarly requires the permissions or `bind`. A privileged CI identity can meet these requirements directly. See the [Kubernetes RBAC authorization documentation](https://kubernetes.io/docs/reference/access-authn-authz/rbac/) for these constraints.

Bootstrap trust discovery, API discovery and credential minting use the invoking identity and are outside this issued-deployer report. Inventory database access uses a configured local SQLite file path rather than a separate credential; neither its location nor resource values are included in the report. Effective authorization, admission and live upgrade acceptance remain separate verification gates.
