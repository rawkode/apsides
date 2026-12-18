mod common;
use common::{Fixture, NOW, Test, signer};
use fleet::profile::Snapshot;

#[test]
fn signed_facts_are_bound_to_the_enrolled_cluster_and_expire_without_events() -> Test {
    let mut f = Fixture::new("eu")?;
    let original = f.snapshot("eu")?;
    let read = |now| Snapshot::verified(&original, "eu", &f.cluster, now);
    assert_eq!(read(NOW)?.routing.dns_zone, "eu.example.com");
    assert!(read(NOW + 301).is_err());
    assert!(read(NOW - 16).is_err());
    assert!(Snapshot::verified(&original, "us", &f.cluster, NOW).is_err());
    let mut tampered = original.clone();
    tampered.payload.observation.nodes_total += 1;
    assert!(Snapshot::verified(&tampered, "eu", &f.cluster, NOW).is_err());
    let other = f.key.sign("other-purpose", original.payload.clone())?;
    assert!(Snapshot::verified(&other, "eu", &f.cluster, NOW).is_err());
    let untrusted = signer()?.sign(fleet::profile::SNAPSHOT_PURPOSE, original.payload.clone())?;
    assert!(Snapshot::verified(&untrusted, "eu", &f.cluster, NOW).is_err());
    f.cluster.epoch += 1;
    assert!(Snapshot::verified(&original, "eu", &f.cluster, NOW).is_err());
    f.cluster.epoch -= 1;
    f.cluster.source_uid = "replaced".into();
    assert!(Snapshot::verified(&original, "eu", &f.cluster, NOW).is_err());
    Ok(())
}

#[test]
fn profile_json_is_strict_bounded_and_redacted() -> Test {
    let mut f = Fixture::new("eu")?;
    for bad in [
        r#"{"region":"secret-marker"}"#.to_owned(),
        "x".repeat(32769),
    ] {
        f.data.insert("profile.json".into(), bad);
        let Err(error) = f.snapshot("eu") else {
            return Err("invalid profile accepted".into());
        };
        assert!(!error.to_string().contains("secret-marker"));
    }
    let mut f = Fixture::new("eu")?;
    let valid = f.data.get("profile.json").ok_or("profile")?.clone();
    for injection in [
        r#""region":"eu","#,
        r#""revision":"main","#,
        r#""endpoint":"secret-marker","#,
    ] {
        f.data.insert(
            "profile.json".into(),
            valid.replacen('{', &format!("{{{injection}"), 1),
        );
        assert!(f.snapshot("eu").is_err());
    }
    Ok(())
}

#[test]
fn even_reviewed_facts_cannot_exceed_platform_policy() -> Test {
    let f = Fixture::new("eu")?;
    let profile = f.snapshot("eu")?.payload.profile;
    let mut policy = f.cluster;
    for index in 0..7 {
        let mut bad = profile.clone();
        match index {
            0 => bad.schema_version = 2,
            1 => bad.scaling.min = 4,
            2 => bad.scaling.max = 9,
            3 => bad.routing.dns_zone = "evilexample.com".into(),
            4 => bad.routing.default_class = "external".into(),
            5 => bad.routing.ingress_classes.push("internal".into()),
            _ => bad.routing.tls_profile = "other".into(),
        }
        policy.profile_digest = compiler_core::digest(&bad)?;
        assert!(bad.validate("eu", &policy).is_err());
    }
    Ok(())
}

#[test]
fn reject_mixed_samples_and_allow_telemetry_only_refresh() -> Test {
    let mut f = Fixture::new("eu")?;
    let before = f.snapshot("eu")?;
    let key = "observations.json";
    let original = f.data.get(key).ok_or("observation")?.clone();
    for (field, value) in [
        ("profileRevision", 1),
        ("nodesReadySchedulable", 8),
        ("nodesTotal", 0),
    ] {
        let mut sample: serde_json::Value = serde_json::from_str(&original)?;
        sample[field] = value.into();
        f.data.insert(key.into(), sample.to_string());
        assert!(f.snapshot("eu").is_err());
    }
    f.data
        .insert(key.into(), original.replace("12:00:00", "11:59:58"));
    let refreshed = f.snapshot("eu")?;
    assert_ne!(before.signature, refreshed.signature);
    assert_eq!(before.payload.profile, refreshed.payload.profile);
    Ok(())
}
