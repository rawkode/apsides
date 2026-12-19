mod common;
use common::{Fixture, NOW, Test};
use fleet::{
    catalog::{Enrollment, Platform, Stage},
    projection::{PROJECTION_KEY, PROJECTION_PURPOSE, Projection, TTL_SECONDS},
};
use std::collections::BTreeMap;

fn sample() -> Test<(Platform, Fixture)> {
    let mut platform = Platform {
        schema_version: 1,
        application: "shop".into(),
        repository: "example/shop".into(),
        targets: BTreeMap::new(),
        clusters: BTreeMap::new(),
    };
    let fixture = Fixture::new("stg")?;
    platform
        .clusters
        .insert("stg".into(), fixture.cluster.clone());
    for (target, stage) in [
        ("qa", Stage::Qa),
        ("eu", Stage::Staging),
        ("us", Stage::Staging),
        ("preprod", Stage::PreProduction),
        ("prod", Stage::Production),
    ] {
        platform.targets.insert(
            target.into(),
            Enrollment {
                stage,
                cluster_binding: "stg".into(),
                namespace: target.into(),
                namespace_uid: format!("ns-{target}"),
                projection_uid: format!("uid-{target}"),
                domain: target.into(),
                policy_ref: "shop/default".into(),
                dns_label: target.into(),
                preview: None,
            },
        );
    }
    Ok((platform, fixture))
}

#[test]
fn check_expiry_lagging_epoch_replacement_and_namespace() -> Test {
    let (platform, f) = sample()?;
    let signed = Projection::issue(&platform, "eu", &f.snapshot("stg")?, &f.key, NOW)?;
    let binding = platform.binding("eu")?;
    let data = BTreeMap::from([(PROJECTION_KEY.into(), serde_json::to_string(&signed)?)]);
    Projection::verify(&binding, "uid-eu", &data, NOW + TTL_SECONDS - 1)?;
    assert!(Projection::verify(&binding, "uid-eu", &data, NOW + TTL_SECONDS).is_err());
    assert!(Projection::verify(&binding, "replacement", &data, NOW).is_err());
    assert!(Projection::verify(&platform.binding("us")?, "uid-us", &data, NOW).is_err());
    let read = fleet::profile::Read {
        source_uid: &f.cluster.source_uid,
        kube_system_uid: &f.cluster.kube_system_uid,
        resource_version: "opaque/version",
        data: &f.data,
    };
    let checked = Projection::verify(&binding, "uid-eu", &data, NOW + TTL_SECONDS - 1)?;
    checked.check_source(&read, NOW + TTL_SECONDS - 1)?;
    // The final GET waited one second after the projection was verified.
    assert!(checked.check_source(&read, NOW + TTL_SECONDS).is_err());
    let mut stale = binding;
    stale.epoch += 1;
    assert!(Projection::verify(&stale, "uid-eu", &data, NOW).is_err());
    Ok(())
}

#[test]
fn earlier_telemetry_deadline_matches_verification_to_the_second() -> Test {
    let (platform, f) = sample()?;
    let binding = platform.binding("eu")?;
    let mut snapshot = f.snapshot("stg")?.payload;
    for stamp in ["2026-01-02T11:55:03Z", "2026-01-02T11:55:03.999Z"] {
        snapshot.observation.observed_at = stamp.into();
        let signed = f
            .key
            .sign(fleet::profile::SNAPSHOT_PURPOSE, snapshot.clone())?;
        let mut p = Projection::issue(&platform, "eu", &signed, &f.key, NOW)?.payload;
        assert_eq!(p.expires_at, NOW + 4);
        // Even a publisher signing a longer TTL cannot extend the underlying
        // evidence. The last accepted second must match readiness.
        p.expires_at = NOW + TTL_SECONDS;
        let projection = f.key.sign(PROJECTION_PURPOSE, p)?;
        let data = BTreeMap::from([(PROJECTION_KEY.into(), serde_json::to_string(&projection)?)]);
        let checked = Projection::verify(&binding, "uid-eu", &data, NOW + 3)?;
        assert_eq!(checked.valid_until()?, NOW + 4);
        assert!(Projection::verify(&binding, "uid-eu", &data, NOW + 4).is_err());
    }
    Ok(())
}

#[test]
fn even_correctly_signed_mismatched_or_expired_data_fails_closed() -> Test {
    let (platform, f) = sample()?;
    let mut source = f.snapshot("stg")?;
    let binding = platform.binding("eu")?;
    let mut value = Projection::issue(&platform, "eu", &source, &f.key, NOW)?.payload;
    let check = |p: Projection| -> Test {
        let signed = f.key.sign(PROJECTION_PURPOSE, p)?;
        let data = BTreeMap::from([(PROJECTION_KEY.into(), serde_json::to_string(&signed)?)]);
        assert!(Projection::verify(&binding, "uid-eu", &data, NOW).is_err());
        Ok(())
    };
    let mut extended = value.clone();
    extended.expires_at += 1;
    check(extended)?;
    let mut old = value.clone();
    old.snapshot.observation.observed_at = "2026-01-02T11:54:00Z".into();
    check(old)?;
    value.snapshot.profile.region = "us".into();
    check(value)?;
    assert!(Projection::issue(&platform, "eu", &source, &f.key, NOW + TTL_SECONDS).is_err());
    source.payload.profile.scaling.default += 1;
    assert!(Projection::issue(&platform, "eu", &source, &f.key, NOW).is_err());
    Ok(())
}
