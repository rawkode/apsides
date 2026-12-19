use super::*;

fn environment() -> Value {
    json!([
        {"name":"POD_UID","valueFrom":{"fieldRef":{"fieldPath":"metadata.uid"}}},
        {"name":"FLAGS_SCHEMA","valueFrom":{"configMapKeyRef":{"name":OUTPUT,"key":"FLAGS_SCHEMA"}}},
        {"name":"FEATURE_CHECKOUT","valueFrom":{"configMapKeyRef":{"name":OUTPUT,"key":"FEATURE_CHECKOUT"}}},
        {"name":"FEATURE_RECOMMENDATIONS","valueFrom":{"configMapKeyRef":{"name":OUTPUT,"key":"FEATURE_RECOMMENDATIONS"}}}
    ])
}

#[test]
fn only_the_reviewed_ready_replica_can_report_its_own_flags() -> Result {
    let wanted = json!({
        "securityContext":{"runAsUser":101},
        "volumes":[{"name":"scratch","emptyDir":{"medium":"Memory","sizeLimit":"4Mi"}}],
        "automountServiceAccountToken":false,
        "containers":[{
            "name":"storefront","command":["serve"],"image":"shop","env":environment(),
            "volumeMounts":[{"name":"scratch","mountPath":"/tmp"}],
            "readinessProbe":{"httpGet":{"path":"/flags","port":8080},"periodSeconds":3}
        }]
    });
    let mut pod = json!({
        "metadata":{"name":"shop-1","uid":"p","resourceVersion":"2",
            "ownerReferences":[{"kind":"ReplicaSet","controller":true,"uid":"rs"}],
            "annotations":{(REVISION_ANNOTATION):"r"}},
        "spec":wanted,
        "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}],
            "containerStatuses":[{"ready":true,"name":"storefront","restartCount":0,
                "containerID":"cid","imageID":"iid"}]}
    });
    pod["spec"]["containers"][0]["env"][0]["valueFrom"]["fieldRef"]["apiVersion"] = json!("v1");
    pod["spec"]["containers"][0]["readinessProbe"] = json!({
        "httpGet":{"path":"/flags","port":8080,"scheme":"HTTP"},
        "periodSeconds":3,"failureThreshold":3,"successThreshold":1,"timeoutSeconds":1
    });
    let check = |p: &Value| replica(p, "rs", "r", &wanted, Edit::Equivalent);
    let (uid, response) = check(&pod)?;
    served(&uid, &response, b"p\n1\ntrue\nfalse\n", Edit::Equivalent)?;
    for bad in [
        "q\n1\ntrue\nfalse\n",
        "p\n1\nfalse\nfalse\n",
        "p\n1\ntrue\nfalse\nextra",
        "",
    ] {
        assert!(served(&uid, &response, bad.as_bytes(), Edit::Equivalent).is_err());
    }
    for (path, value) in [
        ("/metadata/ownerReferences/0/uid", json!("foreign")),
        ("/status/phase", json!("Pending")),
        ("/status/containerStatuses/0/restartCount", json!(1)),
        ("/status/containerStatuses/0/ready", json!(false)),
        ("/status/containerStatuses/0/containerID", json!("")),
        ("/status/containerStatuses/0/imageID", Value::Null),
        ("/spec/automountServiceAccountToken", json!(true)),
        ("/spec/securityContext/runAsUser", json!(0)),
        ("/spec/volumes/0/emptyDir/medium", json!("")),
        ("/spec/volumes/0/emptyDir/sizeLimit", json!("1Gi")),
        (
            "/spec/containers/0/volumeMounts/0/mountPath",
            json!("/elsewhere"),
        ),
        (
            "/spec/containers/0/env/1/valueFrom/configMapKeyRef/name",
            json!("other-result"),
        ),
        ("/spec/containers/0/command/0", json!("changed")),
        ("/spec/containers/0/image", json!("other")),
        ("/spec/containers/0/readinessProbe/httpGet/path", json!("/")),
    ] {
        let mut changed = pod.clone();
        *changed
            .pointer_mut(path)
            .ok_or_else(|| Error::Input(path.into()))? = value;
        assert!(check(&changed).is_err(), "{path}");
    }
    let mut changed = pod.clone();
    changed["spec"]["containers"][0]["readinessProbe"]["httpGet"]["host"] = json!("other.example");
    assert!(check(&changed).is_err());
    let mut changed = pod.clone();
    changed["spec"]["containers"][0]["lifecycle"] =
        json!({"postStart":{"exec":{"command":["changed"]}}});
    assert!(check(&changed).is_err());
    pod["metadata"]["deletionTimestamp"] = json!("2026-01-01T00:00:00Z");
    assert!(check(&pod).is_err());
    Ok(())
}

fn object(name: &str, rv: &str) -> Version {
    Version {
        uid: name.into(),
        resource_version: rv.into(),
    }
}

fn snapshot_at(edit: Edit) -> Snapshot {
    let rv = match edit {
        Edit::Initial => "1",
        Edit::Equivalent => "2",
        Edit::Changed => "3",
        Edit::Reaffirmed => "4",
    };
    let mut sets = BTreeMap::from([("rs1".to_owned(), "r1".to_owned())]);
    let (generation, revision, current_set, pods) =
        if matches!(edit, Edit::Changed | Edit::Reaffirmed) {
            sets.insert("rs2".into(), "r2".into());
            (2, "r2", "rs2", ["c", "d"])
        } else {
            (1, "r1", "rs1", ["a", "b"])
        };
    Snapshot {
        inputs: BTreeMap::from([(INPUT.into(), object("i", rv))]),
        outputs: BTreeMap::from([
            (OUTPUT.into(), object("o", rv)),
            ("other".into(), object("other", "1")),
        ]),
        deployment_uid: "deployment".into(),
        generation,
        revision: revision.into(),
        sets,
        current_set: current_set.into(),
        pods: pods
            .into_iter()
            .map(|id| {
                (
                    id.into(),
                    Replica {
                        name: id.into(),
                        container: id.into(),
                        image_id: "iid".into(),
                        digest: digest(expected_body(id, edit).as_bytes()),
                    },
                )
            })
            .collect(),
    }
}

#[test]
fn an_equivalent_edit_updates_only_the_published_input_and_its_checkpoint() -> Result {
    let start = snapshot_at(Edit::Initial);
    let equal = snapshot_at(Edit::Equivalent);
    let check = |s: &Snapshot| expected_change(&start, s, Edit::Equivalent);
    check(&equal)?;
    assert!(check(&start).is_err());
    let mut bad = equal.clone();
    bad.inputs.clear();
    assert!(check(&bad).is_err());
    for (name, v) in [
        (OUTPUT, object("o", "1")),
        (OUTPUT, object("new", "2")),
        ("other", object("other", "2")),
    ] {
        let mut bad = equal.clone();
        bad.outputs.insert(name.into(), v);
        assert!(check(&bad).is_err());
    }
    assert!(check(&snapshot_at(Edit::Changed)).is_err());
    Ok(())
}

#[test]
fn require_exactly_one_generation_and_two_fresh_pods() -> Result {
    let before = snapshot_at(Edit::Equivalent);
    let changed = snapshot_at(Edit::Changed);
    let check = |s: &Snapshot| expected_change(&before, s, Edit::Changed);
    check(&changed)?;
    let resumed = snapshot_at(Edit::Reaffirmed);
    expected_change(&changed, &resumed, Edit::Reaffirmed)?;
    assert!(expected_change(&changed, &changed, Edit::Reaffirmed).is_err());
    assert!(expected_change(&before, &resumed, Edit::Reaffirmed).is_err());
    let mut bad = changed.clone();
    bad.generation += 1;
    assert!(check(&bad).is_err());
    let mut bad = changed.clone();
    bad.sets.remove("rs1");
    assert!(check(&bad).is_err());
    let mut bad = changed;
    bad.pods.remove("c");
    assert!(check(&bad).is_err());
    bad.pods.insert("a".into(), before.pods["a"].clone());
    assert!(check(&bad).is_err());
    Ok(())
}
