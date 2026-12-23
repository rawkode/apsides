//! Translate the verified lint decision without opening any artifact source files.

use crate::{Result, cli};
use compiler_core::SourceLocation;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Component, Path};

#[derive(Deserialize)]
struct Finding {
    policy: String,
    resource: String,
    path: String,
    message: String,
    source: SourceLocation,
}

/// Encode each segment independently. An artifact cannot supply an external
/// URL or direct the code scanning client outside the checked-out repository.
fn uri(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for part in path.components() {
        if part == Component::CurDir {
            continue;
        }
        let Component::Normal(name) = part else {
            return Err("SARIF paths must be relative to the repository root without '..'".into());
        };
        let name = name.to_str().ok_or("expected a UTF-8 SARIF path")?;
        if name.contains('\\') || name.chars().any(char::is_control) {
            return Err("invalid SARIF path segment".into());
        }
        let encoded: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
        parts.push(encoded.replace('+', "%20"));
    }
    if parts.is_empty() {
        return Err("missing SARIF file name".into());
    }
    Ok(parts.join("/"))
}

fn location(args: &cli::Lint, file: &str) -> Result<Value> {
    let path = if let Some(input) = &args.file {
        if input == Path::new("-") {
            return Ok(json!({"uri": "apsides:stdin"}));
        }
        input.clone()
    } else {
        // Source names in the IR are relative to the project, including
        // components defined in sibling modules. Only the caller sets its root.
        let root = args
            .source_root
            .as_deref()
            .or_else(|| args.source.as_deref().and_then(Path::parent))
            .unwrap_or_else(|| Path::new("."));
        let relative = Path::new(file);
        if relative.is_absolute() {
            return Err("absolute source name in artifact".into());
        }
        root.join(relative)
    };
    let cwd = std::env::current_dir()?;
    let relative = path.strip_prefix(&cwd).unwrap_or(&path);
    Ok(json!({"uri": uri(relative)?, "uriBaseId": "%SRCROOT%"}))
}

fn result(finding: &Finding, args: &cli::Lint, rules: &[String]) -> Result<Value> {
    let index = rules
        .iter()
        .position(|id| id == &finding.policy)
        .ok_or("unknown rule in policy report")?;
    let SourceLocation { file, line, column } = &finding.source;
    if *line == 0 || *column == 0 {
        return Err("invalid policy location".into());
    }
    // SARIF message text treats braces as interpolation markers.
    let text = format!(
        "{} at {} on {}",
        finding.message, finding.path, finding.resource
    )
    .replace('{', "{{")
    .replace('}', "}}");
    Ok(json!({
        "ruleId": finding.policy, "ruleIndex": index, "level": "error",
        "message": {"text": text},
        "locations": [{"physicalLocation": {
            "artifactLocation": location(args, file)?,
            "region": {"startLine": line, "startColumn": column},
        }}],
        "properties": {"resource": finding.resource, "path": finding.path},
    }))
}

pub(super) fn convert(mut decision: Value, args: &cli::Lint) -> Result<Value> {
    let fields = decision.as_object_mut().ok_or("invalid lint decision")?;
    let rules: Vec<String> =
        serde_json::from_value(fields.remove("policies").ok_or("missing rules")?)?;
    let findings: Vec<Finding> =
        serde_json::from_value(fields.remove("findings").ok_or("missing findings")?)?;
    let descriptors: Vec<_> = rules
        .iter()
        .map(|id| {
            json!({
                "id": id, "defaultConfiguration": {"level": "error"},
            })
        })
        .collect();
    let results = findings
        .iter()
        .map(|finding| result(finding, args, &rules))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {"driver": {
                "name": "Apsides", "version": env!("CARGO_PKG_VERSION"),
                "informationUri": "https://github.com/rawkode/apsides",
                "rules": descriptors,
            }},
            "columnKind": "utf16CodeUnits",
            "originalUriBaseIds": {"%SRCROOT%": {
                "description": {"text": "The repository root where aps lint ran."}
            }},
            "properties": {"apsides": decision},
            "results": results,
        }],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    fn parse(options: &[&str]) -> Result<cli::Lint> {
        let args = ["aps", "lint", "--format", "sarif"]
            .into_iter()
            .chain(options.iter().copied());
        let Some(cli::Command::Lint(lint)) = cli::Cli::try_parse_from(args)?.command else {
            return Err("expected a lint invocation".into());
        };
        Ok(lint)
    }

    fn decision(findings: &Value) -> Value {
        json!({"policies": ["first", "platform/required"],
            "irDigest": "reviewed", "findings": findings, "limitReached": false})
    }

    #[test]
    fn reports_project_relative_files_and_the_same_policy_decision() -> Result<()> {
        let item = json!({
            "policy": "platform/required", "resource": "site", "path": "metadata.labels",
            "message": "Add {team}", "source": {"line": 8, "column": 5, "file": "lib/☁ #.tsx"}
        });
        for options in [
            parse(&["--source", "./my app/program.tsx"])?,
            parse(&["--artifact", "plan", "--source-root", "my app"])?,
        ] {
            let output = convert(decision(&json!([item])), &options)?;
            let run = &output["runs"][0];
            assert_eq!(run["properties"]["apsides"]["irDigest"], "reviewed");
            let finding = &run["results"][0];
            assert_eq!(finding["ruleIndex"], 1);
            assert_eq!(finding["ruleId"], run["tool"]["driver"]["rules"][1]["id"]);
            assert_eq!(
                finding["message"]["text"],
                "Add {{team}} at metadata.labels on site"
            );
            let physical = &finding["locations"][0]["physicalLocation"];
            assert_eq!(
                physical["artifactLocation"]["uri"],
                "my%20app/lib/%E2%98%81%20%23.tsx"
            );
            assert_eq!(
                physical["region"],
                json!({"startLine": 8, "startColumn": 5})
            );
            let clean = convert(decision(&json!([])), &options)?;
            assert_eq!(clean["runs"][0]["results"], json!([]));
        }
        Ok(())
    }

    #[test]
    fn manifest_locations_use_the_input_and_untrusted_paths_cannot_escape() -> Result<()> {
        let file = parse(&["--file", "deploy/a+b%?#.yaml"])?;
        assert_eq!(
            location(&file, "irrelevant")?["uri"],
            "deploy/a%2Bb%25%3F%23.yaml"
        );
        let stdin = parse(&["--file", "-"])?;
        assert_eq!(location(&stdin, "ignored")?["uri"], "apsides:stdin");
        let args = parse(&["--artifact", "plan", "--source-root", "apps/site"])?;
        for file in [
            "/absolute",
            "../outside",
            "a/../../../elsewhere",
            r"..\outside",
            "a\nb",
        ] {
            assert!(location(&args, file).is_err());
        }
        assert_eq!(
            location(&args, "https:example")?["uri"],
            "apps/site/https%3Aexample"
        );
        assert!(parse(&["--file", "app.yaml", "--source-root", "app"]).is_err());
        assert!(parse(&["--source", "program.tsx", "--source-root", "app"]).is_err());
        assert!(parse(&["--artifact", "plan", "--api-resources", "api.yaml"]).is_err());
        assert!(parse(&["--source", "program.tsx", "--normalize"]).is_err());
        assert!(parse(&["--artifact", "plan", "--namespace", "other"]).is_err());
        Ok(())
    }
}
