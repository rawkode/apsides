//! A field-level supplement to the deployment surface. Operate only on
//! verified plans. Never print before/after values or keys within payload maps.

use crate::Result;
use compiler_core::{CompiledPlan, Resource, SourceLocation, resolve_resource_api};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;

#[derive(Clone, PartialOrd, Ord, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    api_group: String,
    plural: String,
    namespace: String,
    name: String,
}

fn index(resources: &[Resource]) -> Result<BTreeMap<Identity, &Resource>> {
    let mut rows = BTreeMap::new();
    for resource in resources {
        let api = resolve_resource_api(resource)?;
        let key = Identity {
            api_group: api.api_group,
            plural: api.plural,
            namespace: resource.namespace.clone(),
            name: resource.name.clone(),
        };
        if rows.insert(key, resource).is_some() {
            return Err("duplicate REST identity in desired objects".into());
        }
    }
    Ok(rows)
}

#[derive(Default, Serialize)]
struct Fields {
    paths: Vec<String>,
    truncated: bool,
}

// A field present on both sides must be visited exactly once. Object
// insertion order must not affect which pointers fit in a bounded report.
fn union<'a, T: Ord>(keys: impl Iterator<Item = &'a T>) -> BTreeSet<&'a T> {
    keys.collect()
}

impl Fields {
    fn push(&mut self, path: String) {
        // A large chart or CRD can change thousands of leaves. Retain the
        // object in the summary even when its list of pointers is incomplete.
        if self.paths.len() >= 64 || path.len() > 1024 {
            self.truncated = true;
        } else {
            self.paths.push(path);
        }
    }

    fn compare(&mut self, path: &str, before: &Value, after: &Value) {
        if self.truncated || before == after {
            return;
        }
        if matches!(
            path,
            "/data" | "/binaryData" | "/stringData" | "/metadata/annotations"
        ) {
            self.push(path.to_owned());
            return;
        }
        match (before, after) {
            (Value::Object(a), Value::Object(b)) => {
                for name in union(a.keys().chain(b.keys())) {
                    let escaped = name.replace('~', "~0").replace('/', "~1");
                    let child = format!("{path}/{escaped}");
                    match (a.get(name), b.get(name)) {
                        (Some(left), Some(right)) => self.compare(&child, left, right),
                        _ => self.push(child),
                    }
                    if self.truncated {
                        break;
                    }
                }
            }
            (Value::Array(a), Value::Array(b)) => {
                for i in 0..a.len().max(b.len()) {
                    let child = format!("{path}/{i}");
                    match (a.get(i), b.get(i)) {
                        (Some(left), Some(right)) => self.compare(&child, left, right),
                        _ => self.push(child),
                    }
                    if self.truncated {
                        break;
                    }
                }
            }
            _ => self.push(path.to_owned()),
        }
    }
}

#[derive(Serialize)]
struct ResourceDelta {
    #[serde(flatten)]
    identity: Identity,
    kind: String,
    change: &'static str,
    source: SourceLocation,
    #[serde(flatten)]
    fields: Fields,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Report {
    schema_version: &'static str,
    base_ir_digest: String,
    head_ir_digest: String,
    changes: Vec<ResourceDelta>,
}

pub(super) fn compare(base: &CompiledPlan, head: &CompiledPlan) -> Result<Report> {
    if base.ir.test_only || head.ir.test_only {
        return Err("use compiled application artifacts, not synthetic fixtures".into());
    }
    let before = index(&base.ir.resources)?;
    let after = index(&head.ir.resources)?;
    let mut changes = Vec::new();
    for key in union(before.keys().chain(after.keys())) {
        let mut fields = Fields::default();
        let (change, resource) = match (before.get(key), after.get(key)) {
            (None, Some(resource)) => ("added", resource),
            (Some(resource), None) => ("removed", resource),
            (Some(left), Some(right)) if left.desired != right.desired => {
                fields.compare("", &left.desired, &right.desired);
                ("changed", right)
            }
            _ => continue,
        };
        changes.push(ResourceDelta {
            identity: key.clone(),
            kind: resource.kind.clone(),
            change,
            source: resource.source.clone(),
            fields,
        });
    }
    Ok(Report {
        schema_version: "apsides.dev/desired-diff/v1",
        base_ir_digest: base.ir_digest.clone(),
        head_ir_digest: head.ir_digest.clone(),
        changes,
    })
}

impl Report {
    pub(super) fn markdown(&self) -> Result<()> {
        let mut writer = std::io::stdout().lock();
        writeln!(writer, "\n## Desired Kubernetes objects\n")?;
        if self.changes.is_empty() {
            writeln!(writer, "No desired fields changed.")?;
        } else {
            // Use an indented code block and escape arbitrary keys and paths.
            for change in &self.changes {
                let key = &change.identity;
                let scope = if key.namespace.is_empty() {
                    "(cluster)"
                } else {
                    &key.namespace
                };
                let group = if key.api_group.is_empty() {
                    "core"
                } else {
                    &key.api_group
                };
                let source = &change.source;
                writeln!(
                    writer,
                    "    {} {}/{} {}/{}  {}:{}:{}",
                    change.change,
                    group,
                    key.plural,
                    scope,
                    key.name,
                    source.file.escape_debug(),
                    source.line,
                    source.column
                )?;
                for path in &change.fields.paths {
                    writeln!(writer, "        {}", path.escape_debug())?;
                }
                if change.fields.truncated {
                    writeln!(writer, "        (additional paths omitted)")?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pointers_distinguish_null_from_absence_and_conceal_data() {
        let mut fields = Fields::default();
        fields.compare("", &json!({"spec":{"a~/b":[1,2]}, "data":{"old-key":"a"}, "metadata":{"annotations":{"x":"y"}}}),
            &json!({"spec":{"a~/b":[1,3,null]}, "data":{"new-key":"b"}, "metadata":{"annotations":{}}}));
        assert_eq!(
            fields.paths,
            [
                "/data",
                "/metadata/annotations",
                "/spec/a~0~1b/1",
                "/spec/a~0~1b/2"
            ]
        );
        assert!(!fields.truncated);
    }

    #[test]
    fn oversized_changes_remain_visible() {
        let mut fields = Fields::default();
        fields.compare("", &json!([]), &json!(vec![0; 65]));
        assert_eq!(fields.paths.len(), 64);
        assert!(fields.truncated);
    }
}
