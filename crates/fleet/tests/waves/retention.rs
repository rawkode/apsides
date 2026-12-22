#[path = "replay_custody.rs"]
mod replay_custody;

use super::{Lab, Signer, Test, Ticket, digest, now, signer};
use fleet::{
    retention::{AVAILABILITY, Artifact, Availability, PIN, Pin, REBUILD, Rebuild, Reference},
    signature::Signed,
};

fn archive(lab: &Lab, key: &Signer, ticket: &Ticket) -> Test<Signed<Pin>> {
    let subject = &ticket.subject;
    let input = lab.review.resolution.checked_target(&subject.target)?;
    let release = &subject.release;
    Ok(key.sign(
        PIN,
        Pin {
            fleet_id: lab.policy.fleet_id.clone(),
            archived_at: ticket.issued_at,
            retained_until: lab.review.retain_until,
            archive: Reference {
                manifest_digest: digest(&"archive")?,
                target: subject.target.clone(),
                candidate_digest: subject.candidate_digest.clone(),
                input_digest: subject.input_digest.clone(),
                enrollment_digest: input.enrollment_digest.clone(),
                sources_digest: digest(&lab.review.resolution.sources)?,
                image: input.input.image.clone(),
                artifact: Some(Artifact {
                    release_digest: release.release_digest.clone(),
                    ir_digest: release.ir_digest.clone(),
                    surface_digest: release.surface_digest.clone(),
                    trust_policy_digest: release.trust_policy_digest.clone(),
                    provenance_digest: digest(&"bundle")?,
                }),
            },
            image_receipt_digest: digest(&"image")?,
            dependency_receipt_digest: digest(&"dependencies")?,
        },
    )?)
}

fn report(lab: &Lab, key: &Signer, ticket: &Ticket) -> Test<Availability> {
    let at = now()?;
    Ok(Availability {
        ticket_digest: digest(ticket)?,
        observed_at: at,
        expires_at: at + 300,
        readback_digest: digest(&"readback")?,
        current: archive(lab, key, ticket)?,
        previous: None,
        rebuild: None,
    })
}

#[test]
fn only_distinct_unexpired_custody_covers_the_exact_review() -> Test {
    let key = signer()?;
    let mut lab = Lab::with_custodian(false, key.public_key())?;
    lab.step("start 1 1")?;
    let ticket = lab.ticket("qa")?;
    let status = report(&lab, &key, &ticket)?;
    let now = status.observed_at;
    let check =
        |a: &Signed<Availability>, time| a.check(&lab.policy, &lab.review, &ticket, time).is_ok();
    let valid = key.sign(AVAILABILITY, status.clone())?;
    assert!(check(&valid, now));
    assert!(!check(&valid, now - 1));
    assert!(!check(&valid, now + 300));
    assert!(!check(&lab.owner.sign(AVAILABILITY, status.clone())?, now));
    assert!(!check(&key.sign(PIN, status.clone())?, now));
    let mut policy = lab.policy.clone();
    policy.observer_key.clone_from(&policy.retention_key);
    assert!(valid.check(&policy, &lab.review, &ticket, now).is_err());
    let mut wrong = status.clone();
    wrong.current = lab.owner.sign(PIN, wrong.current.payload)?;
    assert!(!check(&key.sign(AVAILABILITY, wrong)?, now));
    for alter in [
        |p: &mut Pin| p.retained_until -= 1,
        |p: &mut Pin| p.archive.image.push('x'),
        |p: &mut Pin| p.archive.target = "stg-us".into(),
        |p: &mut Pin| p.image_receipt_digest.clear(),
        |p: &mut Pin| p.dependency_receipt_digest.clear(),
        |p: &mut Pin| p.archive.sources_digest.clone_from(&p.archive.input_digest),
        |p: &mut Pin| p.archive.artifact = None,
    ] {
        let mut changed = status.clone();
        alter(&mut changed.current.payload);
        changed.current = key.sign(PIN, changed.current.payload)?;
        assert!(!check(&key.sign(AVAILABILITY, changed)?, now));
    }
    for alter in [
        |a: &mut Availability| a.expires_at += 1,
        |a: &mut Availability| a.readback_digest.clear(),
        |a: &mut Availability| a.ticket_digest.clone_from(&a.readback_digest),
        |a: &mut Availability| a.previous = Some(a.current.clone()),
    ] {
        let mut changed = status.clone();
        alter(&mut changed);
        assert!(!check(&key.sign(AVAILABILITY, changed)?, now));
    }
    assert!(
        status
            .current
            .archive(&lab.policy, "qa", lab.review.retain_until)
            .is_err()
    );
    assert!(status.current.archive(&lab.policy, "prod", now).is_err());
    Ok(())
}

fn allocation(old: &Ticket) -> Test<deploy::GenerationAllocation> {
    let release = &old.subject.release;
    let names = deploy::allocation_names(&release.registry_uid, release.sequence)?;
    Ok(deploy::GenerationAllocation {
        registry_uid: release.registry_uid.clone(),
        sequence: release.sequence,
        generation_id: names.generation_id,
        service_account_name: names.service_account_name,
        transition_id: names.transition_id,
        artifact_digest: release.release_digest.clone(),
        ir_digest: release.ir_digest.clone(),
        inventory_metadata_digest: digest(&"inventory")?,
    })
}

#[test]
fn upgrade_needs_the_exact_physical_predecessor() -> Test {
    let key = signer()?;
    let mut lab = Lab::with_custodian(false, key.public_key())?;
    lab.step("start 1 1")?;
    let old = lab.ticket("qa")?;
    let first = report(&lab, &key, &old)?;
    first.check_baseline(&old, None)?;
    let release = &old.subject.release;
    let mut prior = allocation(&old)?;
    assert!(first.check_baseline(&old, Some(&prior)).is_err());
    lab.step("finish 1 1")?;
    lab.replace()?;
    lab.step("start 1 2")?;
    let ticket = lab.ticket("qa")?;
    let mut next = report(&lab, &key, &ticket)?;
    let check = |status: &Signed<Availability>| {
        status
            .check(&lab.policy, &lab.review, &ticket, next.observed_at)
            .is_ok()
    };
    assert!(!check(&key.sign(AVAILABILITY, next.clone())?));
    next.previous = Some(first.current);
    assert!(check(&key.sign(AVAILABILITY, next.clone())?));
    next.check_baseline(&ticket, Some(&prior))?;
    assert!(next.check_baseline(&ticket, None).is_err());
    prior
        .ir_digest
        .clone_from(&ticket.subject.release.ir_digest);
    assert!(next.check_baseline(&ticket, Some(&prior)).is_err());
    prior.ir_digest.clone_from(&release.ir_digest);
    prior
        .artifact_digest
        .clone_from(&ticket.subject.release.release_digest);
    assert!(next.check_baseline(&ticket, Some(&prior)).is_err());
    Ok(())
}

#[test]
fn publisher_of_any_peer_cannot_cover_storage() -> Test {
    let key = signer()?;
    let mut lab = Lab::with_custodian(false, key.public_key())?;
    lab.step("start 1 1")?;
    let mut ticket = lab.ticket("qa")?;
    lab.review
        .resolution
        .targets
        .get_mut("stg-us")
        .ok_or("missing peer")?
        .input
        .profile
        .publisher_key = key.public_key();
    ticket.subject = lab.review.subject("qa")?;
    let status = key.sign(AVAILABILITY, report(&lab, &key, &ticket)?)?;
    let error = status
        .check(&lab.policy, &lab.review, &ticket, now()?)
        .err()
        .ok_or("accepted publisher")?;
    assert!(error.to_string().contains("publishers cannot attest"));
    Ok(())
}

#[test]
fn trust_or_enrollment_change_requires_an_independently_approved_rebuild() -> Test {
    let key = signer()?;
    let mut lab = Lab::with_custodian(false, key.public_key())?;
    lab.step("start 1 1")?;
    let prior = archive(&lab, &key, &lab.ticket("qa")?)?;
    lab.step("finish 1 1")?;
    lab.replace()?;
    lab.step("start 1 2")?;
    let ticket = lab.ticket("qa")?;
    let check = |a: Availability| -> Test<bool> {
        let status = key.sign(AVAILABILITY, a)?;
        Ok(status
            .check(&lab.policy, &lab.review, &ticket, now()?)
            .is_ok())
    };
    for rotation in ["trust", "enrollment"] {
        let mut changed = prior.payload.clone();
        if rotation == "trust" {
            changed
                .archive
                .artifact
                .as_mut()
                .ok_or("missing artifact")?
                .trust_policy_digest = digest(&"old roots")?;
        } else {
            changed.archive.enrollment_digest = digest(&"old enrollment")?;
        }
        changed.archive.manifest_digest = digest(&rotation)?;
        let previous = key.sign(PIN, changed)?;
        let mut current = report(&lab, &key, &ticket)?;
        current.previous = Some(previous.clone());
        assert!(!check(current.clone())?);
        let mut approval = Rebuild {
            ticket_digest: current.ticket_digest.clone(),
            previous_digest: digest(&previous)?,
            replacement: prior.clone(),
        };
        current.rebuild = Some(key.sign(REBUILD, approval.clone())?);
        assert!(!check(current.clone())?);
        current.rebuild = Some(lab.owner.sign(REBUILD, approval.clone())?);
        assert!(check(current.clone())?);
        approval.replacement = current.current.clone();
        current.rebuild = Some(lab.owner.sign(REBUILD, approval)?);
        assert!(!check(current)?);
    }
    Ok(())
}
