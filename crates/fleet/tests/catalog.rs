mod common;

#[path = "common/matrix.rs"]
mod matrix;
use common::{NOW, Test};
use fleet::catalog::Settings;
use matrix::matrix;

#[test]
fn one_revision_seven_disjoint_targets_and_two_staging_gates() -> Test {
    let (c, p, s) = matrix()?;
    let plan = c.resolve(&p, &s, NOW)?;
    assert_eq!(plan, c.resolve(&p, &s, NOW + 1)?);
    assert_eq!(plan.targets.len(), 7);
    assert_eq!(plan.targets["pre"].requires, ["stg-eu", "stg-us"]);
    assert_eq!(plan.targets["prod"].requires, ["pre"]);
    assert_eq!(plan.targets["stg-us"].requires, ["qa"]);
    assert_eq!(plan.targets["stg-us"].replica_origin, "target");
    assert_eq!(plan.targets["stg-us"].input.replicas, 3);
    assert_eq!(plan.targets["stg-eu"].replica_origin, "environment");
    assert_eq!(plan.targets["stg-eu"].input.replicas, 2);
    assert_eq!(
        plan.targets["stg-eu"].route.hostname,
        "shop.stg-eu.example.com"
    );
    assert_ne!(plan.targets["142"].input.image, c.image);
    assert_ne!(
        plan.targets["142"].route.hostname,
        plan.targets["143"].route.hostname
    );
    assert!(plan.targets["143"].requires.is_empty());
    assert_ne!(
        plan.targets["143"].candidate_digest,
        plan.targets["142"].candidate_digest
    );
    assert_ne!(plan.targets["143"].candidate_digest, plan.candidate_digest);
    assert_eq!(plan.targets["prod"].candidate_digest, plan.candidate_digest);
    let mut next_pr = p.clone();
    next_pr
        .targets
        .get_mut("143")
        .ok_or("143")?
        .preview
        .as_mut()
        .ok_or("preview")?
        .head = "f".repeat(40);
    let new_head = c.resolve(&next_pr, &s, NOW)?;
    assert_ne!(
        new_head.targets["143"].candidate_digest,
        plan.targets["143"].candidate_digest
    );
    assert_eq!(new_head.targets["142"], plan.targets["142"]);
    assert_eq!(new_head.candidate_digest, plan.candidate_digest);
    let mut changed = c;
    changed
        .targets
        .insert("stg-eu".into(), Settings { replicas: Some(4) });
    let revised = changed.resolve(&p, &s, NOW)?;
    for (id, t) in plan.targets {
        assert_eq!(t == revised.targets[&id], id != "stg-eu");
    }
    Ok(())
}

#[test]
fn prevent_skipping_a_required_wave_or_retargeting_a_preview() -> Test {
    let (c, p, s) = matrix()?;
    let mut missing = c.clone();
    missing.targets.remove("pre");
    assert!(missing.resolve(&p, &s, NOW).is_err());
    let mut narrowed = p.clone();
    narrowed.targets.remove("pre");
    assert!(missing.resolve(&narrowed, &s, NOW).is_err());
    let mut changed = p.clone();
    let preview = changed
        .targets
        .get_mut("142")
        .ok_or("preview")?
        .preview
        .as_mut()
        .ok_or("binding")?;
    preview.lifecycle += 1;
    assert!(c.resolve(&changed, &s, NOW).is_err());
    let mut expired = p;
    expired
        .targets
        .get_mut("142")
        .ok_or("preview")?
        .preview
        .as_mut()
        .ok_or("binding")?
        .expires_at = NOW;
    assert!(c.resolve(&expired, &s, NOW).is_err());
    Ok(())
}

#[test]
fn reject_overlapping_or_ambiguous_inputs() -> Test {
    let (mut c, p, s) = matrix()?;
    let mut bad = c.clone();
    bad.image = format!("registry.example/shop-@sha256:{}", "a".repeat(64));
    assert!(bad.resolve(&p, &s, NOW).is_err());
    let mut overlap = p.clone();
    overlap
        .targets
        .get_mut("stg-us")
        .ok_or("us")?
        .cluster_binding = "stg-eu".into();
    assert!(c.resolve(&overlap, &s, NOW).is_err());
    let mut stale = s.clone();
    stale.remove("prod");
    assert!(c.resolve(&p, &stale, NOW).is_err());
    c.targets
        .insert("qa".into(), Settings { replicas: Some(8) });
    assert!(c.resolve(&p, &s, NOW).is_err());
    c.targets.insert("qa".into(), Settings::default());
    c.sources
        .insert("manifests".into(), c.sources["application"].clone());
    assert!(c.resolve(&p, &s, NOW).is_err());
    c.sources.get_mut("manifests").ok_or("manifest")?.path = "production".into();
    c.resolve(&p, &s, NOW)?;
    c.sources.get_mut("manifests").ok_or("manifest")?.revision = "main".into();
    assert!(c.resolve(&p, &s, NOW).is_err());
    Ok(())
}
