//! Persistent volume claims, and the volumes a workload may mount.
use super::{data_key, invalid, pod_containers};
use crate::{
    Result,
    validate::{dns_label, object_name},
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// A whole number of the given binary units, without a leading zero.
fn whole_quantity(value: &Value, units: &[&str]) -> bool {
    value.as_str().is_some_and(|quantity| {
        units
            .iter()
            .find_map(|unit| quantity.strip_suffix(unit))
            .is_some_and(|n| {
                (1..=9).contains(&n.len())
                    && !n.starts_with('0')
                    && n.bytes().all(|b| b.is_ascii_digit())
            })
    })
}

pub(super) fn validate_claim(spec: &Value, source: &str) -> Result<()> {
    let mut seen = BTreeSet::new();
    if !spec["accessModes"].as_array().is_some_and(|modes| {
        !modes.is_empty()
            && modes.iter().all(|mode| {
                mode.as_str().is_some_and(|mode| {
                    matches!(
                        mode,
                        "ReadWriteOnce" | "ReadWriteOncePod" | "ReadOnlyMany" | "ReadWriteMany"
                    ) && seen.insert(mode)
                })
            })
    }) {
        return Err(invalid(
            source,
            "distinct supported accessModes are required",
        ));
    }
    if spec
        .get("storageClassName")
        .is_some_and(|class| !class.as_str().is_some_and(object_name))
    {
        return Err(invalid(
            source,
            "storageClassName must name a storage class",
        ));
    }
    if !whole_quantity(
        &spec["resources"]["requests"]["storage"],
        &["Mi", "Gi", "Ti"],
    ) {
        return Err(invalid(
            source,
            "storage request must be a whole number of Mi, Gi or Ti",
        ));
    }
    Ok(())
}

/// Segments that stay inside their root whatever the container's own files are.
fn relative_path(path: &str) -> bool {
    path.len() <= 512 && path.split('/').all(data_key)
}

fn valid_items(volume: &Value) -> bool {
    volume.get("items").is_none_or(|items| {
        let mut paths = BTreeSet::new();
        items.as_array().is_some_and(|items| {
            !items.is_empty()
                && items.iter().all(|item| {
                    item["key"].as_str().is_some_and(data_key)
                        && item["path"]
                            .as_str()
                            .is_some_and(|path| relative_path(path) && paths.insert(path))
                })
        })
    })
}

fn valid_volume(volume: &Value) -> bool {
    // The name and exactly one source.
    if volume.as_object().is_none_or(|fields| fields.len() != 2) {
        return false;
    }
    let named = |source: &Value, field: &str| source[field].as_str().is_some_and(object_name);
    if let Some(dir) = volume.get("emptyDir") {
        return dir["medium"] == "Memory" && whole_quantity(&dir["sizeLimit"], &["Mi"]);
    }
    if let Some(claim) = volume.get("persistentVolumeClaim") {
        return named(claim, "claimName");
    }
    if let Some(config) = volume.get("configMap") {
        return named(config, "name") && valid_items(config);
    }
    volume
        .get("secret")
        .is_some_and(|secret| named(secret, "secretName") && valid_items(secret))
}

/// One path contains the other, so one mount would hide the other's files.
fn overlaps(left: &str, right: &str) -> bool {
    let within = |path: &str, root: &str| {
        path.strip_prefix(root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    within(left, right) || within(right, left)
}

pub(super) fn validate_volumes(pod: &Value, source: &str) -> Result<()> {
    let mut volumes = BTreeMap::new();
    for volume in pod["volumes"].as_array().into_iter().flatten() {
        let name = volume["name"].as_str().filter(|name| dns_label(name, 63));
        let Some(name) = name.filter(|_| valid_volume(volume)) else {
            return Err(invalid(
                source,
                "a volume requires a name and one claim, ConfigMap, Secret or size-limited memory source",
            ));
        };
        if volumes.insert(name, volume).is_some() {
            return Err(invalid(source, "volume names must be unique"));
        }
    }
    let mut uses: BTreeMap<&str, usize> = BTreeMap::new();
    for container in pod_containers(pod) {
        let mut paths: Vec<&str> = Vec::new();
        for mount in container["volumeMounts"].as_array().into_iter().flatten() {
            let Some((name, volume)) = mount["name"]
                .as_str()
                .and_then(|name| volumes.get_key_value(name))
            else {
                return Err(invalid(source, "a mount must name a declared volume"));
            };
            let path = mount["mountPath"].as_str().filter(|path| {
                path.strip_prefix('/').is_some_and(relative_path)
                    && !paths.iter().any(|other| overlaps(path, other))
            });
            let Some(path) = path else {
                return Err(invalid(
                    source,
                    "mount paths must be absolute, normalized and separate",
                ));
            };
            if volume.get("emptyDir").is_some() && path != "/tmp" {
                return Err(invalid(source, "a memory volume mounts only at /tmp"));
            }
            paths.push(path);
            *uses.entry(name).or_default() += 1;
        }
    }
    let mut scratch = 0;
    for (name, volume) in &volumes {
        let count = uses.get(name).copied().unwrap_or(0);
        if count == 0 {
            return Err(invalid(source, "every volume must be mounted"));
        }
        if volume.get("emptyDir").is_some() {
            scratch += count;
        }
    }
    if scratch > 1 {
        return Err(invalid(
            source,
            "only one container may mount one memory volume",
        ));
    }
    Ok(())
}
