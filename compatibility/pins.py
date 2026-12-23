"""Byte locks for the Linux x86-64 compatibility lab. No mutable version lookup."""

ARGO = "8088f4c0d970abb09e250248cc97e35623447cb5"
FLUX = "4f1a5b1051b469108d1bdf0ebec6c814427e3834"
TENANTS = "16752eb2929feb1d0e7de6ad4fa0a2e1972825ac"
PODINFO = "6.17.0"
KUBE = "1.34.3"

# Same immutable operator release as crates/acceptance/src/cnpg.rs.
EXAMPLES = {
    "cnpg.yaml": ("https://github.com/cloudnative-pg/cloudnative-pg/releases/download/v1.30.0/cnpg-1.30.0.yaml",
                  "f8bede43fe4ee0d478c2355b204a36876b2ae4faac60f2a9452280b293da3b88"),
    **{f"{name}.yaml": (
        "https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/"
        f"config/crd/bases/postgresql.cnpg.io_{name}.yaml", digest)
        for name, digest in (
            ("clusters", "ae47f4a00f6e998faef57e480f9a3960cd48ea16a79270861fc7442601507472"),
            ("backups", "694bafce2eda4603629657c2141a89189c15250c74215002a6987538d3d78ff5"),
        )},
}

# Each chart archive includes all of the dependencies used by helm template.
OFFLINE = {
    "helm.tar.gz": ("https://get.helm.sh/helm-v3.17.3-linux-amd64.tar.gz",
                    "ee88b3c851ae6466a3de507f7be73fe94d54cbf2987cbaa3d1a3832ea331f2cd"),
    "kubectl": (f"https://dl.k8s.io/release/v{KUBE}/bin/linux/amd64/kubectl",
                "ab60ca5f0fd60c1eb81b52909e67060e3ba0bd27e55a8ac147cbc2172ff14212"),
    "argo.tar.gz": (f"https://codeload.github.com/argoproj/argocd-example-apps/tar.gz/{ARGO}",
                    "8d1eadf6c288404d8510e3c6ece072a5df3502b7eb6b81475b2e8b6b3f81ebc9"),
    "flux.tar.gz": (f"https://codeload.github.com/fluxcd/flux2-kustomize-helm-example/tar.gz/{FLUX}",
                    "e3cef25c91a01db23e7d6575327378efcaef118f0138d0b7355d73f0ac2a2bf0"),
    "tenants.tar.gz": (f"https://codeload.github.com/fluxcd/flux2-multi-tenancy/tar.gz/{TENANTS}",
                       "ce936da230c845df99195b387389367855ce04ab6d245d9cd38b49d0d5079e1f"),
    "podinfo.tgz": (f"https://stefanprodan.github.io/podinfo/podinfo-{PODINFO}.tgz",
                    "d3d67f460f9f94bb6d10950315fc0953799efc0ee60332e3c475e755e99c0e04"),
    "cert-manager.tgz": ("https://charts.jetstack.io/charts/cert-manager-v1.18.2.tgz",
                         "daddf7af7b1f0eaaa10edd790aefa0bd8c2b07830febf659460d843217f5b3c5"),
    "external-secrets.tgz": ("https://github.com/external-secrets/external-secrets/releases/download/helm-chart-0.19.2/external-secrets-0.19.2.tgz",
                             "a976d18bb355f9ced07af482862d6009478e3bf029da5d8589fff334a693f32d"),
    "grafana.tgz": ("https://github.com/grafana/helm-charts/releases/download/grafana-9.2.10/grafana-9.2.10.tgz",
                    "d7947416e076968cf5b38020a7b131130086e3cc75ede254fe074d8f0f360c3d"),
    "prometheus.tgz": ("https://github.com/prometheus-community/helm-charts/releases/download/prometheus-27.30.0/prometheus-27.30.0.tgz",
                       "76fbe749b6b9b2e5c325fc53545236f6c075f5e4e401fe621ed7bbfb33ae1d87"),
    "ingress-nginx.tgz": ("https://github.com/kubernetes/ingress-nginx/releases/download/helm-chart-4.13.3/ingress-nginx-4.13.3.tgz",
                          "616437d8121bd8b558bd3651c00ded094649235f714f0a6980fbb76bf5ba59b0"),
}
SCHEMA_SOURCES = {
    "flux.yaml": ("https://github.com/fluxcd/flux2/releases/download/v2.8.5/install.yaml",
                  "0dbac9ec9765afb4c7127194458ed53cae8f5a2652568b9b3239293d4cbf54d5"),
    "envoy.yaml": ("https://github.com/envoyproxy/gateway/releases/download/v1.8.1/install.yaml",
                   "d1bf4e4854c4f701cd8dc676d0a110a43b6c64cefee15fdf5c305ecdf8bcce5b"),
}
# The offline import tests use the served Flux and Gateway API schemas.
OFFLINE = OFFLINE | SCHEMA_SOURCES
LIVE = {
    **SCHEMA_SOURCES,
    "argocd.yaml": ("https://raw.githubusercontent.com/argoproj/argo-cd/v3.3.8/manifests/install.yaml",
                    "75390e0cc232195d6d1a9614631f2beb0baa23ef227db380351ea235904a1f0d"),
}
IMAGES = {
    "docker.io/openebs/mayastor-operator-diskpool:v2.10.0": "e39d11762a20b08db61e8e73ab4935b90fe4c5a662fd88070ee057d4bf4f8ebd",
    "docker.io/library/bash:5.2.37": "3bee76a96d86d5d2d5efc7c1c570e5a7c95db22348a26944e0e546fa174e3324",
    "gcr.io/google-samples/gb-frontend:v5": "a908df8486ff66f2c4daa0d3d8a2fa09846a1fc8efd65649c0109695c7c5cbff",
    "ghcr.io/stefanprodan/podinfo:6.17.0": "fa2f27c1a8561097e5144bfc0853eba6054d743b68b03de4cad4675616ddefb0",
    "public.ecr.aws/docker/library/redis:8.6.2": "832d7785830f3f4b559300e6191fc914b15642c1935252338825cf4332200148",
    "docker.io/library/python:3.12.13-bookworm": "3cd9086bdb30f7c9bc08a3fa621d9842e0d3f6f9291aeb4677e0547817c10b12",
    "ghcr.io/dexidp/dex:v2.43.0": "b08a58c9731c693b8db02154d7afda798e1888dc76db30d34c4a0d0b8a26d913",
    "public.ecr.aws/docker/library/redis:8.2.3-alpine": "08ad0b1d280850169a790dba1393ff7a90aef951fc19632cf4d3ce4f78e679ba",
    "quay.io/argoproj/argocd:v3.3.8": "5d45dc6db21db32a0638ac9128462c6d9956a90fc81760146dada5a243ff7516",
    "envoyproxy/gateway:v1.8.1": "497df13b71f4e544c7e80414873041e291776c28cd788bcbee0d18421fa5db98",
    "docker.io/envoyproxy/envoy:distroless-v1.38.2": "098e2e3669e474c152a0e29cef368cbe73ca9d97951afad1fc74d77d9928013e",
    "docker.io/envoyproxy/ratelimit:ff287602": "f9df277f4c61459f6b26e06e0eb1f511e4da3c67ce133a39bd97a12dc5885eea",
    "ghcr.io/fluxcd/helm-controller:v1.5.3": "b150af0cd7a501dafe2374b1d22c39abf0572465df4fa1fb99b37927b0d95d75",
    "ghcr.io/fluxcd/image-automation-controller:v1.1.1": "43617c9fbb4cf32aed7458647f62589575237ccb810f45bd7cb31f24126d4f22",
    "ghcr.io/fluxcd/image-reflector-controller:v1.1.1": "4c12c4046dee6e32e11b7c6afeaf7910406b67ff0182d46eeedb128d367908cd",
    "ghcr.io/fluxcd/kustomize-controller:v1.8.3": "c59e81059330a55203bf60806229a052617134d8b557c1bd83cdc69a8ece7ea2",
    "ghcr.io/fluxcd/notification-controller:v1.8.3": "a9e22d4aeec507abb3abc0e6ad3aeb3b672fd03d5776c785399aedec263a603f",
    "ghcr.io/fluxcd/source-controller:v1.8.2": "f2f6fd483b9a8b8c69f8ebe9f2277be23093a2b552b3578a6db15710d736bb0e",
}


def pinned(ref):
    return f"{ref}@sha256:{IMAGES[ref]}"
