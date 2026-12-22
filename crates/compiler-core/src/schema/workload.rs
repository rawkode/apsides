//! Additional constraints after Kubernetes structural and field validation.
use super::invalid;
use crate::{Result, validate::dns_label};
use serde_json::Value;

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
        && ["periodSeconds", "failureThreshold"]
            .iter()
            .all(|field| probe.get(field).is_none_or(positive_i32))
}

fn positive_i32(value: &Value) -> bool {
    value
        .as_i64()
        .is_some_and(|n| (1..=i64::from(i32::MAX)).contains(&n))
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

const PROBES: [&str; 3] = ["startupProbe", "readinessProbe", "livenessProbe"];

pub(super) fn validate(pod: &Value, source: &str) -> Result<()> {
    if pod
        .get("terminationGracePeriodSeconds")
        .is_some_and(|seconds| !positive_i32(seconds))
    {
        return Err(invalid(
            source,
            "terminationGracePeriodSeconds must be a positive integer",
        ));
    }
    if pod["initContainers"].as_array().is_some_and(|init| {
        init.iter()
            .any(|container| PROBES.iter().any(|field| container.get(field).is_some()))
    }) {
        return Err(invalid(source, "an init container cannot declare a probe"));
    }
    for container in super::pod_containers(pod) {
        for field in PROBES {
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
