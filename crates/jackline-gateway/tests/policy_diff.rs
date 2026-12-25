//! `jackline-gateway policy diff`: semantic changes between configs, ignoring
//! comments/order/operational fields, with JSON and text output.

use std::process::Command;

use serde_json::Value;

const BASE: &str = r#"
mode = "shadow"
journal = "runs.db"
[upstream]
base_url = "https://api.openai.com/v1"
[policy.support]
allow_tools = ["refund_order"]
[policy.support.tool.refund_order]
requires_trusted = true
[[budget]]
scope = "agents/*"
usd = 2
[prices."gpt-test"]
input = 1.0
output = 10.0
"#;

fn run(args: &[String]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jackline-gateway"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn policy_diff_reports_semantic_changes_and_ignores_operational_ones() {
    let tag = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(format!("jlgw-policy-diff-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.toml");
    let b = dir.join("b.toml");
    let same = dir.join("same.toml");
    std::fs::write(&a, BASE).unwrap();
    let changed = BASE
        .replace("usd = 2", "usd = 5")
        .replace(
            "allow_tools = [\"refund_order\"]",
            "allow_tools = [\"refund_order\", \"send_email\"]",
        )
        .replace("input = 1.0", "input = 1.5");
    std::fs::write(&b, &changed).unwrap();
    // Operational changes and comments keep the semantic policy identical.
    let equivalent = format!(
        "# a comment\n{}{}",
        BASE.replace(
            "journal = \"runs.db\"",
            "journal = \"other.db\"\nlisten = \"127.0.0.1:9999\""
        )
        .replace("mode = \"shadow\"", "mode = \"enforce\""),
        "\n[admin]\nkey_env = \"OTHER_ADMIN\"\n"
    );
    std::fs::write(&same, equivalent).unwrap();

    let out = run(&[
        "policy".into(),
        "diff".into(),
        "--from".into(),
        a.display().to_string(),
        "--to".into(),
        b.display().to_string(),
        "--json".into(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let diff: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(diff["changed"], true);
    assert_ne!(diff["from_version"], diff["to_version"]);
    let paths: Vec<String> = diff["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap().to_string())
        .collect();
    assert!(paths.contains(&"budget".to_string()), "{paths:?}");
    assert!(
        paths.contains(&"policy.support.allow_tools".to_string()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"prices.gpt-test.input".to_string()),
        "{paths:?}"
    );

    // Semantically identical config: no changes and equal versions.
    let out = run(&[
        "policy".into(),
        "diff".into(),
        "--from".into(),
        a.display().to_string(),
        "--to".into(),
        same.display().to_string(),
        "--json".into(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let same_diff: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(same_diff["changed"], false);
    assert_eq!(same_diff["from_version"], same_diff["to_version"]);
    assert_eq!(same_diff["changes"].as_array().unwrap().len(), 0);

    // Text output names the changes.
    let out = run(&[
        "policy".into(),
        "diff".into(),
        "--from".into(),
        a.display().to_string(),
        "--to".into(),
        b.display().to_string(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("changed: true"), "{text}");
    assert!(text.contains("policy.support.allow_tools"), "{text}");
    assert!(text.contains("prices.gpt-test.input"), "{text}");

    let _ = std::fs::remove_dir_all(&dir);
}
