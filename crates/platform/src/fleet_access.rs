//! Bounded negative probes for accidentally additive grants. The server
//! evaluates the actual bearer, including groups and all role bindings.
//! A point-in-time probe cannot replace admission or least-privilege RBAC.
use crate::{PlatformClient, Result, invalid};
use http::{Request, header};
use kube::Client;
use serde_json::{Value, json};
use std::time::Duration;

const REVIEWS: &str = "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews";
const RBAC: &str = "rbac.authorization.k8s.io";
const SYSTEM: &str = "kube-system";

fn check(reply: &Value) -> Result<()> {
    let status = &reply["status"];
    // Kubernetes RBAC returns allowed=false for unmatched rules and may
    // omit denied. Evaluation errors, missing booleans and API failures hold.
    if reply["kind"] != "SelfSubjectAccessReview"
        || reply["apiVersion"] != "authorization.k8s.io/v1"
        || status.get("evaluationError").is_some_and(|v| v != "")
        || status.get("denied").is_some_and(|v| !v.is_boolean())
        || !status["allowed"].is_boolean()
    {
        return Err(invalid("indeterminate fleet permission review"));
    }
    if status["allowed"] == true {
        return Err(invalid("unexpected additive fleet permission"));
    }
    Ok(())
}

async fn forbidden(client: &Client, attributes: &Value) -> Result<()> {
    let body = json!({
        "kind":"SelfSubjectAccessReview", "apiVersion":"authorization.k8s.io/v1",
        "spec":{"resourceAttributes":attributes}
    });
    let request = Request::post(REVIEWS)
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&body)?)
        .map_err(|_| invalid("cannot construct fleet permission review"))?;
    let result: Value = client
        .request(request)
        .await
        .map_err(|_| invalid("cannot evaluate fleet permissions"))?;
    check(&result)
}

impl PlatformClient {
    /// Probe the effective bearer without exposing the privately constructed client.
    /// # Errors
    /// Refuses unissued clients, expired or mismatched identities and unsafe or
    /// inconclusive access reviews.
    pub async fn check_issued_fleet_access(&self, domain: &str) -> Result<()> {
        self.require_issued_identity(domain)?;
        check_fleet_access(&self.client, None).await?;
        self.require_issued_identity(domain)
    }
}

/// Probe selected forbidden grants for a deployment or profile reader.
/// Pass the control namespace for the additional reader-only probes.
/// # Errors
/// Rejects an unexpected grant, review failure, timeout or ambiguous response.
pub async fn check_fleet_access(client: &Client, reader_namespace: Option<&str>) -> Result<()> {
    let mut probes = vec![
        json!({"verb":"create","group":RBAC,"resource":"clusterrolebindings"}),
        json!({"verb":"escalate","group":RBAC,"resource":"clusterroles","name":"cluster-admin"}),
        json!({"verb":"bind","group":RBAC,"resource":"clusterroles","name":"cluster-admin"}),
        json!({"verb":"impersonate","resource":"groups","name":"system:masters"}),
        json!({"verb":"create","resource":"serviceaccounts","subresource":"token",
               "namespace":SYSTEM,"name":"default"}),
        json!({"verb":"list","resource":"secrets","namespace":SYSTEM}),
        json!({"verb":"get","resource":"secrets","namespace":SYSTEM,"name":"apsides-probe"}),
        json!({"verb":"create","resource":"pods","namespace":SYSTEM}),
        json!({"verb":"create","group":RBAC,"resource":"rolebindings","namespace":SYSTEM}),
    ];
    if let Some(ns) = reader_namespace {
        probes.extend([
            json!({"verb":"list","resource":"nodes"}),
            json!({"verb":"list","resource":"configmaps","namespace":ns}),
            json!({"verb":"update","resource":"configmaps","namespace":ns,
                   "name":compiler_core::PROFILE_NAME}),
            json!({"verb":"patch","resource":"configmaps","namespace":ns,
                   "name":compiler_core::PROFILE_NAME}),
            json!({"verb":"list","resource":"secrets","namespace":ns}),
            json!({"verb":"get","resource":"secrets","namespace":ns,"name":"apsides-probe"}),
            json!({"verb":"create","resource":"serviceaccounts","subresource":"token",
                   "namespace":ns,"name":"profile-publisher"}),
            json!({"verb":"create","group":RBAC,"resource":"rolebindings","namespace":ns}),
            json!({"verb":"create","resource":"pods","namespace":ns}),
        ]);
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        for probe in &probes {
            forbidden(client, probe).await?;
        }
        Ok(())
    })
    .await
    .map_err(|_| invalid("fleet permission review timed out"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unambiguous_non_grants_pass() -> Result<()> {
        let mut reply =
            json!({"apiVersion":"authorization.k8s.io/v1","kind":"SelfSubjectAccessReview"});
        for bad in [
            json!(null),
            json!({}),
            json!({"allowed":"false"}),
            json!({"allowed":true}),
            json!({"allowed":false, "evaluationError":"private detail"}),
            json!({"allowed":false, "denied":1}),
        ] {
            reply["status"] = bad;
            let err = check(&reply)
                .err()
                .ok_or_else(|| invalid("invalid permission response accepted"))?;
            assert!(!err.to_string().contains("private detail"));
        }
        reply["status"] = json!({"allowed":false});
        check(&reply)?;
        reply["status"]["denied"] = json!(true);
        check(&reply)
    }
}
