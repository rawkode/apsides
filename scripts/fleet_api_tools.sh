#!/bin/sh
# Linux amd64, trusted CI host. Supply an absent output directory.
set -eu
umask 077
bin=${1:?choose a new private tools directory}
mkdir "$bin"
cache=$(mktemp -d)
trap 'rm -rf -- "$cache"' EXIT
fetch() {
    curl --fail --silent --show-error --location --retry 3 --proto '=https' --proto-redir '=https' \
        --max-time 240 "$1" --output "$cache/$2"
    printf '%s  %s\n' "$3" "$cache/$2" | sha256sum --check
}
kube="https://dl.k8s.io/release/v1.34.3/bin/linux/amd64"
fetch "$kube/kube-apiserver" kube-apiserver 3f676e71f2c933bc7cabb771f7c8d1c07803fcf1475affc9844587d780baee24
fetch "$kube/kube-scheduler" kube-scheduler 0432f37ce0e55367dc291f6da8d5a81d0d8cdb0047d20dfefb8d795911852acd
fetch "$kube/kube-controller-manager" kube-controller-manager 17fcb41d1dd2217b104d3069aeec173475a2cf06c26e69582ea3971093114df8
fetch "$kube/kubectl" kubectl ab60ca5f0fd60c1eb81b52909e67060e3ba0bd27e55a8ac147cbc2172ff14212
file=etcd-v3.6.5-linux-amd64
fetch "https://github.com/etcd-io/etcd/releases/download/v3.6.5/$file.tar.gz" etcd.tgz \
    66bad39ed920f6fc15fd74adcb8bfd38ba9a6412f8c7852d09eb11670e88cac3
tar -xOzf "$cache/etcd.tgz" "$file/etcd" > "$cache/etcd"
install -m 700 "$cache/kube-apiserver" "$cache/kube-scheduler" "$cache/kube-controller-manager" \
    "$cache/kubectl" "$cache/etcd" "$bin/"
