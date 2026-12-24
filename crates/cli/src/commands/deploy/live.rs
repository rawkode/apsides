//! Finding a program's objects on a cluster by the labels its controller puts on
//! them. Only metadata is requested, so no value of a Secret is ever read.

use crate::Result;
use compiler_core::{ApiResourceScope, Domain, program_labels};
use kube::{
    Api, Client,
    api::{ApiResource, DynamicObject, GroupVersionKind, ListParams, PartialObjectMeta},
    core::discovery::v2::APIGroupDiscoveryList,
};
use serde::Serialize;
use std::collections::BTreeSet;
use tokio::task::JoinSet;

const PAGE: u32 = 500;
/// Lists that run at once.
const CONCURRENT: usize = 8;

/// A type the cluster serves.
#[derive(Clone, Debug)]
pub struct ServedType {
    pub resource: ApiResource,
    pub scope: ApiResourceScope,
}

impl ServedType {
    /// The objects in `namespace`, or all of them when it is empty.
    pub fn api(&self, client: &Client, namespace: &str) -> Api<DynamicObject> {
        if namespace.is_empty() {
            Api::all_with(client.clone(), &self.resource)
        } else {
            Api::namespaced_with(client.clone(), namespace, &self.resource)
        }
    }

    fn name(&self) -> String {
        if self.resource.group.is_empty() {
            self.resource.plural.clone()
        } else {
            format!("{}.{}", self.resource.plural, self.resource.group)
        }
    }
}

#[derive(Clone, Debug)]
pub struct Found {
    pub served: ServedType,
    pub object: PartialObjectMeta<DynamicObject>,
}

impl Found {
    pub fn namespace(&self) -> &str {
        self.object.metadata.namespace.as_deref().unwrap_or("")
    }

    pub fn name(&self) -> &str {
        self.object.metadata.name.as_deref().unwrap_or("")
    }

    pub fn uid(&self) -> &str {
        self.object.metadata.uid.as_deref().unwrap_or("")
    }

    /// Whether `manager` applied the object. Something that copied the labels
    /// from an object of the program, as Kubernetes itself does for an
    /// `EndpointSlice`, did not.
    pub fn applied_by(&self, manager: &str) -> bool {
        applied_by(&self.object.metadata, manager)
    }
}

pub fn applied_by(
    metadata: &k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta,
    manager: &str,
) -> bool {
    metadata.managed_fields.iter().flatten().any(|entry| {
        entry.manager.as_deref() == Some(manager)
            && entry.operation.as_deref() == Some("Apply")
            && entry.subresource.as_deref().is_none_or(str::is_empty)
    })
}

/// A type that may hold dropped objects nobody looked at.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotChecked {
    #[serde(rename = "type")]
    pub kind: String,
    pub reason: String,
}

#[derive(Default)]
pub struct Search {
    pub found: Vec<Found>,
    pub not_checked: BTreeSet<NotChecked>,
}

/// Every type the cluster serves whose objects can be listed and deleted.
pub async fn served_types(client: &Client) -> Result<(Vec<ServedType>, Vec<NotChecked>)> {
    let mut types = Vec::new();
    let mut stale = Vec::new();
    for groups in [
        client.list_core_api_versions_aggregated().await?,
        client.list_api_groups_aggregated().await?,
    ] {
        collect_types(groups, &mut types, &mut stale);
    }
    Ok((types, stale))
}

/// The first version that serves a type stands for all of them: they are views
/// of the same objects.
fn collect_types(
    groups: APIGroupDiscoveryList,
    types: &mut Vec<ServedType>,
    stale: &mut Vec<NotChecked>,
) {
    for group in groups.items {
        let name = group
            .metadata
            .and_then(|metadata| metadata.name)
            .unwrap_or_default();
        let mut seen = BTreeSet::new();
        for version in group.versions {
            let api_version = version.version.unwrap_or_default();
            if version.freshness.as_deref() == Some("Stale") {
                stale.push(NotChecked {
                    kind: format!("{name}/{api_version}"),
                    reason: "the server behind this API is not answering".into(),
                });
            }
            for resource in version.resources {
                let can = |verb: &str| resource.verbs.iter().any(|served| served == verb);
                let Some(plural) = &resource.resource else {
                    continue;
                };
                if !can("list") || !can("delete") || !seen.insert(plural.clone()) {
                    continue;
                }
                let kind = resource
                    .response_kind
                    .and_then(|kind| kind.kind)
                    .unwrap_or_default();
                types.push(ServedType {
                    resource: ApiResource::from_gvk_with_plural(
                        &GroupVersionKind::gvk(&name, &api_version, &kind),
                        plural,
                    ),
                    scope: if resource.scope.as_deref() == Some("Namespaced") {
                        ApiResourceScope::Namespaced
                    } else {
                        ApiResourceScope::Cluster
                    },
                });
            }
        }
    }
}

/// Every object of `types` that carries the program's labels.
///
/// A job that may not list a type across the cluster is asked about
/// `namespaces` instead.
pub async fn search(
    client: &Client,
    domain: &Domain,
    types: Vec<ServedType>,
    namespaces: &[String],
) -> Result<Search> {
    let selector = program_labels(domain)
        .map(|(key, value)| format!("{key}={value}"))
        .join(",");
    let mut search = Search::default();
    let mut types = types.into_iter();
    let mut running = JoinSet::new();
    loop {
        while running.len() < CONCURRENT
            && let Some(served) = types.next()
        {
            let (client, selector) = (client.clone(), selector.clone());
            let namespaces = namespaces.to_vec();
            running
                .spawn(async move { search_type(&client, served, &selector, &namespaces).await });
        }
        let Some(finished) = running.join_next().await else {
            return Ok(search);
        };
        let (found, not_checked) = finished?;
        search.found.extend(found);
        search.not_checked.extend(not_checked);
    }
}

async fn search_type(
    client: &Client,
    served: ServedType,
    selector: &str,
    namespaces: &[String],
) -> (Vec<Found>, Option<NotChecked>) {
    let refusal = match list(client, &served, "", selector).await {
        Ok(found) => return (found, None),
        Err(kube::Error::Api(status)) if status.code == 403 => "forbidden".to_owned(),
        Err(error) => return (Vec::new(), Some(not_checked(&served, error.to_string()))),
    };
    if served.scope == ApiResourceScope::Cluster {
        return (Vec::new(), Some(not_checked(&served, refusal)));
    }
    let mut found = Vec::new();
    let mut refused = Vec::new();
    for namespace in namespaces {
        match list(client, &served, namespace, selector).await {
            Ok(objects) => found.extend(objects),
            Err(_) => refused.push(namespace.as_str()),
        }
    }
    let reason = if refused.is_empty() {
        format!("forbidden outside {}", namespaces.join(", "))
    } else {
        format!("forbidden, also in {}", refused.join(", "))
    };
    (found, Some(not_checked(&served, reason)))
}

fn not_checked(served: &ServedType, reason: String) -> NotChecked {
    NotChecked {
        kind: served.name(),
        reason,
    }
}

async fn list(
    client: &Client,
    served: &ServedType,
    namespace: &str,
    selector: &str,
) -> kube::Result<Vec<Found>> {
    let api = served.api(client, namespace);
    let mut parameters = ListParams::default().labels(selector).limit(PAGE);
    let mut found = Vec::new();
    loop {
        let page = api.list_metadata(&parameters).await?;
        found.extend(page.items.into_iter().map(|object| Found {
            served: served.clone(),
            object,
        }));
        match page.metadata.continue_.filter(|token| !token.is_empty()) {
            Some(token) => parameters.continue_token = Some(token),
            None => return Ok(found),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_type_is_listed_once_whatever_versions_serve_it() -> Result<()> {
        let widget = json!({"resource": "widgets", "scope": "Namespaced",
            "responseKind": {"group": "example.dev", "version": "", "kind": "Widget"},
            "verbs": ["list", "delete", "get"]});
        let review = json!({"resource": "reviews", "scope": "Cluster",
            "responseKind": {"group": "example.dev", "version": "", "kind": "Review"},
            "verbs": ["create"]});
        let groups = serde_json::from_value(json!({"items": [
            {"metadata": {"name": "example.dev"}, "versions": [
                {"version": "v2", "resources": [widget, review], "freshness": "Current"},
                {"version": "v1", "resources": [widget], "freshness": "Current"},
            ]},
            {"metadata": {"name": "metrics.k8s.io"}, "versions": [
                {"version": "v1beta1", "resources": [], "freshness": "Stale"},
            ]},
        ]}))?;
        let (mut types, mut stale) = (Vec::new(), Vec::new());
        collect_types(groups, &mut types, &mut stale);
        let [only] = types.as_slice() else {
            return Err(format!("found {types:?}").into());
        };
        assert_eq!(only.resource.api_version, "example.dev/v2");
        assert_eq!(only.resource.kind, "Widget");
        assert_eq!(only.scope, ApiResourceScope::Namespaced);
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].kind, "metrics.k8s.io/v1beta1");
        Ok(())
    }
}
