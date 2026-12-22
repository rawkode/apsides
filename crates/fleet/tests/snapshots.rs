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

#[test]
fn named_fields_are_mandatory_even_when_serde_accepts_an_alternate_shape() -> Test {
    use serde_json::{Value, json};
    let mut f = Fixture::new("eu")?;
    let valid = f.snapshot("eu")?;
    let profile = serde_json::to_value(&valid.payload.profile)?;
    let array = json!([1, 17, "eu", "eu", profile["routing"], profile["scaling"]]);
    let mut nested = profile.clone();
    nested["scaling"] = json!(["fixed", 1, 2, 6]);
    let mut mode = profile;
    mode["scaling"]["mode"] = json!({"fixed":null});
    for invalid in [array, nested, mode] {
        f.data.insert("profile.json".into(), invalid.to_string());
        assert!(f.snapshot("eu").is_err());
    }
    f.data.insert(
        "profile.json".into(),
        serde_json::to_string_pretty(&valid.payload.profile)?,
    );
    assert_eq!(f.snapshot("eu")?, valid);
    f.data.insert(
        "observations.json".into(),
        json!([17, "2026-01-02T12:00:00Z", 5, 4]).to_string(),
    );
    assert!(f.snapshot("eu").is_err());
    let envelope: Value = json!([valid.payload, valid.signature]);
    assert!(
        fleet::decode::<fleet::signature::Signed<Snapshot>>(
            &envelope.to_string(),
            8192,
            "signature"
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn capture_cannot_extend_the_measurement_lifetime() -> Test {
    let mut f = Fixture::new("eu")?;
    let key = "observations.json";
    let value = f.data.get(key).ok_or("sample")?.clone();
    f.data
        .insert(key.into(), value.replace("12:00:00", "11:55:01"));
    let captured = f.snapshot("eu")?;
    Snapshot::verified(&captured, "eu", &f.cluster, NOW + 1)?;
    assert!(Snapshot::verified(&captured, "eu", &f.cluster, NOW + 2).is_err());
    for time in ["12:00:16", "12:00:15.999"] {
        f.data.insert(key.into(), value.replace("12:00:00", time));
        assert!(f.snapshot("eu").is_err());
    }
    Ok(())
}
