//! Independent validation of the four occurrence schemas and decision values
//! in examples/reactive/handlers. None of the fields selects an executor.

use super::{
    Data, Error, INPUT_PURPOSE, Input, MAX_SEQUENCE, MAX_TIME, Policy, Result, Scenario, Signed,
    digest, fresh, require, sha256,
};

const INVALID: Error = Error::Invalid("invalid occurrence input fields");
const COMMON: [&str; 8] = [
    "schemaVersion",
    "source",
    "sequence",
    "occurrenceId",
    "subjectDigest",
    "observedAt",
    "asOf",
    "expiresAt",
];

pub(super) struct Event {
    pub key: String,
    pub sequence: u64,
    pub expires: u64,
}

pub(super) fn verify(input: &Signed<Input>, policy: &Policy, now: u64) -> Result<Event> {
    let request = input.verify(INPUT_PURPOSE, &policy.ingress_key)?;
    require(request.scope == policy.scope, "wrong occurrence scope")?;
    let data = Fields(&request.data);
    let sequence = data.integer("sequence", 1, MAX_SEQUENCE)?;
    let expires = data.integer("expiresAt", 1, MAX_TIME)?;
    let observed = data.integer("observedAt", 1, MAX_TIME)?;
    let captured = data.integer("asOf", 1, MAX_TIME)?;
    fresh(observed, expires, now)?;
    require(
        observed <= captured && captured <= now,
        "invalid occurrence capture time",
    )?;
    let id = data.get("occurrenceId")?;
    let (scenario, source) = match policy.scope.scenario {
        Scenario::Promotion => ("promotion", "release-inbox"),
        Scenario::Incident => ("incident", "alert-inbox"),
        Scenario::Migration => ("migration", "migration-inbox"),
        Scenario::Workflow => ("workflow", "webhook-inbox"),
    };
    require(
        data.get("schemaVersion")? == "1"
            && data.get("source")? == source
            && data.get("subjectDigest")? == policy.scope.subject_digest
            && id.len() <= 96
            && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)),
        "invalid occurrence identity",
    )?;
    expected(request)?;
    Ok(Event {
        // Keep the sink key stable if an old ID is presented in a later
        // generation. The ticket separately commits to the complete input.
        key: digest(&(
            INPUT_PURPOSE,
            &policy.scope.tenant,
            &policy.scope.domain,
            scenario,
            source,
            id,
        ))?,
        sequence,
        expires,
    })
}

struct Fields<'a>(&'a Data);

impl<'a> Fields<'a> {
    fn get(&self, key: &str) -> Result<&'a str> {
        self.0.get(key).map(String::as_str).ok_or(INVALID)
    }

    fn choice(&self, key: &str, values: &[&str]) -> Result<&'a str> {
        let value = self.get(key)?;
        values.contains(&value).then_some(value).ok_or(INVALID)
    }

    fn flag(&self, key: &str) -> Result<bool> {
        Ok(self.choice(key, &["true", "false"])? == "true")
    }

    fn integer(&self, key: &str, min: u64, max: u64) -> Result<u64> {
        let raw = self.get(key)?;
        let value: u64 = raw.parse().map_err(|_| INVALID)?;
        ((min..=max).contains(&value) && raw == value.to_string())
            .then_some(value)
            .ok_or(INVALID)
    }

    fn count(&self, key: &str) -> Result<u64> {
        self.integer(key, 0, 1_000_000_000)
    }

    fn hash(&self, key: &str, optional: bool) -> Result<&'a str> {
        let value = self.get(key)?;
        (sha256(value) || (optional && value == "none"))
            .then_some(value)
            .ok_or(INVALID)
    }
}

// Construct an independent, closed expected result. The exact input key count
// plus mandatory typed reads reject both omissions and additional keys.
pub(super) fn expected(request: &Input) -> Result<Data> {
    let data = Fields(&request.data);
    let mut result = Data::new();
    for key in COMMON {
        result.insert(key.to_owned(), data.get(key)?.to_owned());
    }
    let (name, extra, decision) = match request.scope.scenario {
        Scenario::Promotion => ("promotion", 9, promotion(&data, &mut result)?),
        Scenario::Incident => ("incident", 8, incident(&data, &mut result)?),
        Scenario::Migration => ("migration", 11, migration(&data, &mut result)?),
        Scenario::Workflow => ("workflow", 7, workflow(&data)?),
    };
    require(
        data.0.len() == COMMON.len() + extra,
        "unexpected occurrence input fields",
    )?;
    for (key, value) in [
        ("policyVersion", "1"),
        ("scenario", name),
        ("decision", decision.0),
        ("reason", decision.1),
    ] {
        result.insert(key.to_owned(), value.to_owned());
    }
    Ok(result)
}

type Decision = (&'static str, &'static str);

fn promotion(d: &Fields<'_>, result: &mut Data) -> Result<Decision> {
    let candidate = d.get("subjectDigest")?;
    let requested = d.choice("requested", &["staging", "pre-production", "production"])?;
    let tests = d.flag("testsPassed")?;
    let slo = d.choice("slo", &["proceed", "hold", "freeze"])?;
    let qa = d.hash("qaDigest", true)?;
    let eu = d.hash("stgEuDigest", true)?;
    let us = d.hash("stgUsDigest", true)?;
    let preprod = d.hash("preprodDigest", true)?;
    let production = d.hash("productionDigest", true)?;
    let approval = d.hash("productionApproval", true)?;
    let staged = eu != "none" && us != "none";
    let next = if !staged {
        "staging"
    } else if preprod == "none" {
        "pre-production"
    } else {
        "production"
    };
    let decision = if !tests || slo != "proceed" {
        ("hold", "release-gates")
    } else if [qa, eu, us, preprod, production]
        .iter()
        .any(|h| *h != "none" && *h != candidate)
    {
        ("hold", "wrong-release")
    } else if qa == "none" {
        ("hold", "missing-qa")
    } else if production != "none" {
        ("hold", "already-deployed")
    } else if !staged && preprod != "none" {
        ("hold", "missing-staging")
    } else if next != requested {
        ("hold", "wrong-wave")
    } else if next == "production" && approval != candidate {
        ("hold", "approval-required")
    } else {
        ("propose", "predecessors-verified")
    };
    result.insert(
        "next".into(),
        if decision.0 == "hold" { "none" } else { next }.into(),
    );
    Ok(decision)
}

fn incident(d: &Fields<'_>, result: &mut Data) -> Result<Decision> {
    let fingerprint = d.hash("fingerprint", false)?;
    let active = d.hash("activeDigest", false)?;
    let diagnostics = d.hash("diagnosticsDigest", false)?;
    let known = d.flag("alreadyRecorded")?;
    let requests = d.count("requests")?;
    let failures = d.count("failures")?;
    let duration = d.count("durationSeconds")?;
    let rollout = d.flag("rolloutInProgress")?;
    let candidate = d.get("subjectDigest")?;
    let (decision, reason, severity) = if active != candidate || diagnostics != candidate {
        ("hold", "release-mismatch", "none")
    } else if known {
        ("duplicate", "case-recorded", "none")
    } else if failures > requests {
        return Err(INVALID);
    } else if requests < 100 || duration < 60 {
        ("hold", "insufficient-evidence", "none")
    } else if failures * 100 >= requests * 5 {
        ("page", "high-error-rate", "critical")
    } else {
        ("record", "below-page-threshold", "warning")
    };
    let remediation = if decision == "page" && rollout {
        "freeze-promotions"
    } else {
        "none"
    };
    result.insert("caseKey".into(), fingerprint.into());
    result.insert("severity".into(), severity.into());
    result.insert("remediation".into(), remediation.into());
    Ok((decision, reason))
}

fn migration(d: &Fields<'_>, result: &mut Data) -> Result<Decision> {
    let phase = d.choice("phase", &["expand", "contract"])?;
    let version = d.integer("version", 1, 1_000_000_000)?;
    let checksum = d.hash("checksum", false)?;
    let current = d.count("currentVersion")?;
    let applied = d.hash("appliedChecksum", true)?;
    let ambiguous = d.flag("ambiguous")?;
    let restore = d.flag("restoreTested")?;
    let compatible = d.flag("compatible")?;
    let expanded = d.flag("expansionComplete")?;
    let readers = d.count("oldReaders")?;
    let approval = d.hash("destructiveApproval", true)?;
    result.insert("phase".into(), phase.into());
    result.insert("version".into(), version.to_string());
    result.insert("checksum".into(), checksum.into());
    Ok(if ambiguous {
        ("manual", "uncertain-completion")
    } else if applied != "none" || version <= current {
        if applied == checksum && version <= current {
            ("already-applied", "matching-ledger")
        } else {
            ("manual", "ledger-conflict")
        }
    } else if version != current + 1 {
        ("hold", "version-gap")
    } else if !restore || !compatible {
        ("hold", "recovery-or-compatibility")
    } else if phase == "contract" && (!expanded || readers != 0) {
        ("hold", "expansion-incomplete")
    } else if phase == "contract" && approval != checksum {
        ("hold", "approval-required")
    } else {
        ("propose", "ready-for-runner")
    })
}

fn workflow(d: &Fields<'_>) -> Result<Decision> {
    let authenticated = d.flag("authenticated")?;
    let branch = d.choice("branch", &["main", "release", "other"])?;
    let checkpoint = d.hash("checkpointDigest", false)?;
    let states = ["queued", "running", "succeeded", "failed", "unknown"];
    let jobs = [d.choice("tests", &states)?, d.choice("scan", &states)?];
    let attempts = d.integer("attempts", 0, 3)?;
    let resources = d.choice("temporaryResources", &["none", "reversible", "unknown"])?;
    Ok(
        if !authenticated || branch == "other" || checkpoint != d.get("subjectDigest")? {
            ("hold", "untrusted-checkpoint")
        } else if jobs.contains(&"unknown") || resources == "unknown" {
            ("manual", "uncertain-state")
        } else if attempts == 0 {
            if jobs == ["queued", "queued"] && resources == "none" {
                ("fan-out", "authorized-request")
            } else {
                ("manual", "inconsistent-checkpoint")
            }
        } else if jobs.contains(&"queued") || jobs.contains(&"running") {
            ("wait", "join-pending")
        } else if !jobs.contains(&"failed") {
            ("complete", "checks-passed")
        } else if attempts < 3 {
            ("retry", "retry-failed-checks")
        } else if resources == "reversible" {
            ("compensate", "exhausted")
        } else {
            ("manual", "exhausted")
        },
    )
}
