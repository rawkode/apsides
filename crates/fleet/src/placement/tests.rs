use super::{Demand, Headroom, Resources, Result};
use serde_json::{Value, json};

fn workload() -> Value {
    json!({
        "replicas": 3,
        "template": { "spec": { "containers": [{
            "name": "shop", "resources": {
                "requests": { "cpu": "500m", "memory": "128Mi" },
                "limits": { "cpu": "750m", "memory": "256Mi" }
            }
        }] } }
    })
}

#[test]
fn supports_explicit_single_container_budgets() -> Result<()> {
    let demand = Demand::parse(&workload())?;
    assert_eq!(demand.replicas, 3);
    assert_eq!(
        demand.requests,
        Resources {
            cpu_milli: 500,
            memory_mi: 128,
            pods: 1
        }
    );
    assert_eq!(
        demand.limits,
        Resources {
            cpu_milli: 750,
            memory_mi: 256,
            pods: 1
        }
    );
    Ok(())
}

#[test]
fn refuses_unsupported_units_and_invalid_ranges() {
    for invalid in [
        json!(0),
        json!("0m"),
        json!("1"),
        json!("+1m"),
        json!("1.5m"),
        json!("0001m"),
        json!("4294967296m"),
        json!("751m"),
    ] {
        let mut spec = workload();
        spec["template"]["spec"]["containers"][0]["resources"]["requests"]["cpu"] = invalid;
        assert!(Demand::parse(&spec).is_err());
    }
    for memory in ["1Gi", "0Mi", "127Mi", "1.0Mi", "128M"] {
        let mut spec = workload();
        spec["template"]["spec"]["containers"][0]["resources"]["limits"]["memory"] = json!(memory);
        assert!(Demand::parse(&spec).is_err());
    }
    for replicas in [json!(0), json!(-1), json!(1.5), json!(10_001), Value::Null] {
        let mut spec = workload();
        spec["replicas"] = replicas;
        assert!(Demand::parse(&spec).is_err());
    }
}

#[test]
fn refuses_unaccounted_costs_and_scheduling_constraints() {
    for (key, value) in [
        ("tolerations", json!([])),
        ("nodeSelector", json!({"zone": "b"})),
        ("initContainers", json!([{}])),
        ("overhead", json!({})),
        ("containers", json!([{}, {}])),
    ] {
        let mut spec = workload();
        spec["template"]["spec"][key] = value;
        assert!(Demand::parse(&spec).is_err());
    }
    let mut spec = workload();
    spec["strategy"] = json!({"type": "Recreate"});
    assert!(Demand::parse(&spec).is_err());
    let mut spec = workload();
    spec["template"]["spec"]["containers"][0]["resources"]["requests"]["hugepages-2Mi"] =
        json!("2Mi");
    assert!(Demand::parse(&spec).is_err());
}

#[test]
fn deducts_each_queue_without_underflow() -> Result<()> {
    let demand = Demand::parse(&workload())?;
    let both = Resources {
        cpu_milli: 1500,
        memory_mi: 384,
        pods: 4,
    };
    let mut room = Headroom {
        remaining: both,
        pending: demand.requests,
    };
    assert_eq!(room.slots(demand.requests), 2);
    assert_eq!(room.slots(demand.limits), 1);
    for pending in [
        Resources {
            cpu_milli: u32::MAX,
            ..demand.requests
        },
        Resources {
            memory_mi: u32::MAX,
            ..demand.requests
        },
        Resources {
            pods: u32::MAX,
            ..demand.requests
        },
    ] {
        room.pending = pending;
        assert_eq!(room.slots(demand.requests), 0);
    }
    Ok(())
}
