//! Additional constraints after Kubernetes structural and field validation.
use super::invalid;
use crate::{Result, validate::dns_label};
use serde_json::Value;

fn single(value: &Value) -> Option<&Value> {
    match value.as_array()?.as_slice() {
        [item] => Some(item),
        _ => None,
    }
}

fn valid_scratch(volume: &Value) -> bool {
    let dir = &volume["emptyDir"];
    volume["name"].as_str().is_some_and(|s| dns_label(s, 63))
        && dir["medium"] == "Memory"
        && dir["sizeLimit"]
            .as_str()
            .and_then(|s| s.strip_suffix("Mi"))
            .is_some_and(|n| {
                (1..=9).contains(&n.len())
                    && !n.starts_with('0')
                    && n.bytes().all(|b| b.is_ascii_digit())
            })
}

// A probe resolves against its own container. Numeric strings are not
// service names and must not silently acquire the meaning of a number.
fn probe_port(target: &Value, container: &Value) -> bool {
    let Some(ports) = container["ports"].as_array() else {
        return false;
    };
    let key = match target.as_str() {
        Some(name)
            if dns_label(name, 15)
                && !name.contains("--")
                && name.bytes().any(|b| b.is_ascii_lowercase()) =>
        {
            "name"
        }
        None if target.as_u64().is_some_and(|n| (1..=65535).contains(&n)) => "containerPort",
        _ => return false,
    };
    let mut matches = ports.iter().filter(|p| &p[key] == target);
    matches.next().is_some_and(|p| {
        p["containerPort"]
            .as_u64()
            .is_some_and(|n| (1..=65535).contains(&n))
            && p.get("protocol").is_none_or(|v| v == "TCP")
    }) && matches.next().is_none()
}

fn valid_probe(probe: &Value, container: &Value) -> bool {
    let get = &probe["httpGet"];
    let local = get["path"].as_str().is_some_and(|path| {
        path == "/"
            || path.strip_prefix('/').is_some_and(|rest| {
                rest.split('/').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                })
            })
    });
    local
        && probe_port(&get["port"], container)
        && probe.get("periodSeconds").is_none_or(|p| {
            p.as_i64()
                .is_some_and(|n| (1..=i64::from(i32::MAX)).contains(&n))
        })
}

fn command_line(container: &Value, key: &str) -> bool {
    container.get(key).is_none_or(|v| {
        v.as_array().is_some_and(|words| {
            !words.is_empty()
                && words.iter().enumerate().all(|(i, word)| {
                    word.as_str().is_some_and(|s| {
                        !s.contains('\0') && (key != "command" || i != 0 || !s.is_empty())
                    })
                })
        })
    })
}

pub(super) fn validate(pod: &Value, containers: &[Value], source: &str) -> Result<()> {
    // Only a private, memory-backed /tmp is supported. No host or projected
    // inputs, sidecar sharing, subPath, or arbitrary image path replacement.
    let mut mounts = containers.iter().filter_map(|c| c.get("volumeMounts"));
    match (pod.get("volumes"), mounts.next()) {
        (None, None) => {}
        (Some(v), Some(m))
            if mounts.next().is_none()
                && single(v).is_some_and(|volume| {
                    valid_scratch(volume)
                        && single(m).is_some_and(|mount| {
                            volume["name"] == mount["name"] && mount["mountPath"] == "/tmp"
                        })
                }) => {}
        _ => {
            return Err(invalid(
                source,
                "expected one size-limited memory volume mounted once at /tmp",
            ));
        }
    }
    for container in containers {
        for field in ["readinessProbe", "livenessProbe"] {
            if container
                .get(field)
                .is_some_and(|p| !valid_probe(p, container))
            {
                return Err(invalid(
                    source,
                    &format!("{field} requires a local path and one declared TCP port"),
                ));
            }
        }
        if !command_line(container, "command") || !command_line(container, "args") {
            return Err(invalid(source, "invalid command or argument"));
        }
    }
    Ok(())
}
