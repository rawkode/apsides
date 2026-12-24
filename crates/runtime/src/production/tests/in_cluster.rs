//! The controller that runs from the graph in its own image.

use super::*;
use crate::production::in_cluster::check_graph;
use compiler_core::{DELETION_POLICY_ANNOTATION, PROGRAM_LABEL, PROGRAM_NAMESPACE_LABEL};

fn in_cluster(plan: &CompiledPlan, client: Client) -> TestResult<ProductionController> {
    let mut controller = controller(plan, &activation(plan, &policy(plan), None)?, client)?;
    controller.protection = None;
    Ok(controller)
}

/// What the controller did, without the reads.
fn writes(calls: &Calls) -> TestResult<Vec<(Method, Value)>> {
    let calls = calls.lock().map_err(|_| "wire call log is poisoned")?;
    let writes = calls.iter().filter(|(method, ..)| method != Method::GET);
    Ok(writes
        .map(|(method, _, body)| (method.clone(), body.clone()))
        .collect())
}

fn reasons(conditions: &[RuntimeCondition]) -> Vec<&str> {
    conditions
        .iter()
        .map(|condition| condition.reason_code.as_str())
        .collect()
}

fn labelled(mut object: Value, program: &str) -> Value {
    object["metadata"]["labels"] = json!({
        PROGRAM_LABEL: program,
        PROGRAM_NAMESPACE_LABEL: "control",
    });
    object
}

#[tokio::test]
async fn an_absent_object_is_created_with_the_program_labels() -> TestResult {
    let created = target_object("approved", "target-uid", "31");
    let (client, calls) = wire(vec![target_list(&[], "30"), created.clone(), created]);
    let controller = in_cluster(&plan()?, client)?;
    let Ok((conditions, deadline)) = controller.in_cluster_cycle().await else {
        return Err("the cycle failed".into());
    };
    assert_eq!(reasons(&conditions), Vec::<&str>::new());
    assert!(deadline.is_none());
    let writes = writes(&calls)?;
    assert!(!writes.is_empty());
    for (_, body) in writes {
        let labels = &body["metadata"]["labels"];
        assert_eq!(labels[PROGRAM_LABEL], "example");
        assert_eq!(labels[PROGRAM_NAMESPACE_LABEL], "control");
        assert_eq!(
            body["metadata"]["annotations"][DELETION_POLICY_ANNOTATION],
            "orphan"
        );
    }
    Ok(())
}

#[tokio::test]
async fn an_object_of_another_owner_is_reported_and_left_alone() -> TestResult {
    let mut created_by_hand = target_object("by-hand", "target-uid", "30");
    created_by_hand["metadata"]["managedFields"][0]["manager"] = json!("kubectl");
    let another_program = labelled(target_object("other", "target-uid", "30"), "another");
    for existing in [created_by_hand, another_program] {
        let (client, calls) = wire(vec![target_list(&[existing], "30")]);
        let controller = in_cluster(&plan()?, client)?;
        let Ok((conditions, _)) = controller.in_cluster_cycle().await else {
            return Err("the cycle failed".into());
        };
        assert_eq!(reasons(&conditions), ["object-owned-elsewhere"]);
        assert!(writes(&calls)?.is_empty());
    }
    Ok(())
}

#[test]
fn only_the_expected_graph_runs() -> TestResult {
    let plan = plan()?;
    check_graph(&plan, None)?;
    check_graph(&plan, Some(&plan.ir_digest))?;
    assert!(check_graph(&plan, Some("sha256:another")).is_err());
    let mut test_only = plan;
    test_only.ir.test_only = true;
    assert!(check_graph(&test_only, None).is_err());
    Ok(())
}
