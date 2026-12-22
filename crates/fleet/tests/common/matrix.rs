use crate::common::{Fixture, NOW, Test};
use fleet::catalog::{Catalog, Enrollment, Platform, Preview, Settings, Snapshots, Source, Stage};
use std::collections::BTreeMap;

pub fn matrix() -> Test<(Catalog, Platform, Snapshots)> {
    let mut clusters = BTreeMap::new();
    let mut snapshots = Snapshots::new();
    let mut targets = BTreeMap::new();
    let repository = "example/shop".to_owned();
    let application = "shop".to_owned();
    let image = format!("example.com/shop@sha256:{}", "a".repeat(64));
    for (id, cluster, stage) in [
        ("qa", "qa", Stage::Qa),
        ("stg-eu", "stg-eu", Stage::Staging),
        ("stg-us", "stg-us", Stage::Staging),
        ("pre", "pre", Stage::PreProduction),
        ("prod", "prod", Stage::Production),
        ("142", "preview", Stage::Preview),
        ("143", "preview", Stage::Preview),
    ] {
        if !clusters.contains_key(cluster) {
            let fixture = Fixture::new(cluster)?;
            snapshots.insert(cluster.into(), fixture.snapshot(cluster)?);
            clusters.insert(cluster.to_owned(), fixture.cluster);
        }
        let preview = if stage == Stage::Preview {
            Some(Preview {
                pull_request: id.parse()?,
                lifecycle: 1,
                head: "b".repeat(40),
                image: format!("example.com/shop@sha256:{}", "c".repeat(64)),
                expires_at: NOW + 3600,
            })
        } else {
            None
        };
        let name = preview.as_ref().map_or_else(
            || Ok(format!("shop-{id}")),
            |pr| pr.name(&repository, &application),
        )?;
        targets.insert(
            id.into(),
            Enrollment {
                stage,
                cluster_binding: cluster.into(),
                namespace: name.clone(),
                namespace_uid: format!("namespace-{id}"),
                projection_uid: format!("projection-{id}"),
                domain: name.clone(),
                policy_ref: "platform/shop".into(),
                dns_label: if preview.is_some() {
                    name
                } else {
                    application.clone()
                },
                preview,
            },
        );
    }
    let source = Source {
        repository: repository.clone(),
        revision: "a".repeat(40),
        lock_digest: format!("sha256:{}", "a".repeat(64)),
        path: "application".into(),
    };
    let platform = Platform {
        schema_version: 1,
        repository,
        application: application.clone(),
        clusters,
        targets,
    };
    let mut catalog = Catalog {
        schema_version: 1,
        application,
        image,
        sources: BTreeMap::from([("application".into(), source)]),
        environments: BTreeMap::from([(Stage::Staging, Settings { replicas: Some(2) })]),
        defaults: Settings::default(),
        targets: platform
            .targets
            .keys()
            .map(|name| (name.clone(), Settings::default()))
            .collect(),
    };
    catalog
        .targets
        .insert("stg-us".into(), Settings { replicas: Some(3) });
    Ok((catalog, platform, snapshots))
}
