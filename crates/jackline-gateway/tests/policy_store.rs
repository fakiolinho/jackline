//! Signed policy bundle store: promote, list, rollback, tamper/wrong-key
//! refusal and current bundle copies for `serve`.

use std::process::Command;

use jackline_gateway::policy_bundle::{generate_keypair, sign_policy};
use serde_json::Value;

const A: &str = r#"
mode = "enforce"
journal = "runs.db"
[upstream]
base_url = "https://api.openai.com/v1"
[policy.support]
allow_tools = ["refund_order"]
[[budget]]
scope = "agents/*"
usd = 2
[prices."gpt-test"]
input = 1.0
output = 10.0
"#;

const B: &str = r#"
mode = "enforce"
journal = "runs.db"
[upstream]
base_url = "https://api.openai.com/v1"
[policy.support]
allow_tools = ["refund_order", "send_email"]
[[budget]]
scope = "agents/*"
usd = 5
[prices."gpt-test"]
input = 1.0
output = 10.0
"#;

fn run(args: &[String], env: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jackline-gateway"));
    cmd.args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[test]
fn promote_list_rollback_and_verify_bundles() {
    let tag = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(format!("jlgw-policy-store-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = dir.join("store");
    let (private, public) = generate_keypair().unwrap();
    let (_other_private, other_public) = generate_keypair().unwrap();
    let pub_env = format!("JLTEST_STORE_PUBLIC_{tag}");
    let a_cfg = dir.join("a.toml");
    let a_sig = dir.join("a.toml.sig");
    let b_cfg = dir.join("b.toml");
    let b_sig = dir.join("b.toml.sig");
    std::fs::write(&a_cfg, A).unwrap();
    std::fs::write(&b_cfg, B).unwrap();
    let sig_a = serde_json::to_string_pretty(&sign_policy(A, &private).unwrap()).unwrap();
    let sig_b = serde_json::to_string_pretty(&sign_policy(B, &private).unwrap()).unwrap();
    std::fs::write(&a_sig, &sig_a).unwrap();
    std::fs::write(&b_sig, &sig_b).unwrap();
    let version_a = sign_policy(A, &private).unwrap()["policy_version"]
        .as_str()
        .unwrap()
        .to_string();
    let version_b = sign_policy(B, &private).unwrap()["policy_version"]
        .as_str()
        .unwrap()
        .to_string();

    // Promote A as the first bundle.
    let out = run(
        &[
            "policy".into(),
            "promote".into(),
            "--config".into(),
            a_cfg.display().to_string(),
            "--signature".into(),
            a_sig.display().to_string(),
            "--store".into(),
            store.display().to_string(),
            "--public-key-env".into(),
            pub_env.clone(),
            "--by".into(),
            "alice".into(),
            "--json".into(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let promoted: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(promoted["policy_version"], version_a.as_str());
    assert_eq!(promoted["previous_version"], Value::Null);
    assert_eq!(
        std::fs::read_to_string(store.join("current.toml")).unwrap(),
        A
    );
    assert_eq!(
        std::fs::read_to_string(store.join("current"))
            .unwrap()
            .trim(),
        version_a
    );
    assert!(store.join("current.toml.sig").is_file());

    // Promote B; history and current advance.
    let out = run(
        &[
            "policy".into(),
            "promote".into(),
            "--config".into(),
            b_cfg.display().to_string(),
            "--signature".into(),
            b_sig.display().to_string(),
            "--store".into(),
            store.display().to_string(),
            "--public-key-env".into(),
            pub_env.clone(),
            "--by".into(),
            "bob".into(),
            "--json".into(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let promoted: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(promoted["policy_version"], version_b.as_str());
    assert_eq!(promoted["previous_version"], version_a.as_str());
    assert_eq!(
        std::fs::read_to_string(store.join("current.toml")).unwrap(),
        B
    );

    let listed = run(
        &[
            "policy".into(),
            "list".into(),
            "--store".into(),
            store.display().to_string(),
            "--json".into(),
        ],
        &[],
    );
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let list: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(list["current"], version_b.as_str());
    assert_eq!(list["bundles"].as_array().unwrap().len(), 2);
    assert_eq!(list["history"].as_array().unwrap().len(), 2);
    assert_eq!(list["history"][0]["by"], "alice");
    assert_eq!(list["history"][1]["by"], "bob");

    // Roll back to the previous bundle (A).
    let rolled = run(
        &[
            "policy".into(),
            "rollback".into(),
            "--store".into(),
            store.display().to_string(),
            "--public-key-env".into(),
            pub_env.clone(),
            "--by".into(),
            "carol".into(),
            "--json".into(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(
        rolled.status.success(),
        "{}",
        String::from_utf8_lossy(&rolled.stderr)
    );
    let rolled: Value = serde_json::from_slice(&rolled.stdout).unwrap();
    assert_eq!(rolled["policy_version"], version_a.as_str());
    assert_eq!(rolled["previous_version"], version_b.as_str());
    assert_eq!(
        std::fs::read_to_string(store.join("current.toml")).unwrap(),
        A
    );
    assert_eq!(
        std::fs::read_to_string(store.join("current"))
            .unwrap()
            .trim(),
        version_a
    );

    // Roll forward explicitly to B.
    let rolled = run(
        &[
            "policy".into(),
            "rollback".into(),
            "--store".into(),
            store.display().to_string(),
            "--to".into(),
            version_b.clone(),
            "--public-key-env".into(),
            pub_env.clone(),
            "--json".into(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(
        rolled.status.success(),
        "{}",
        String::from_utf8_lossy(&rolled.stderr)
    );
    let rolled: Value = serde_json::from_slice(&rolled.stdout).unwrap();
    assert_eq!(rolled["policy_version"], version_b.as_str());
    assert_eq!(
        std::fs::read_to_string(store.join("current.toml")).unwrap(),
        B
    );

    // Tampered config with a valid signature for the original bytes fails.
    let tampered_cfg = dir.join("tampered.toml");
    std::fs::write(&tampered_cfg, B.replace("usd = 5", "usd = 50")).unwrap();
    let rejected = run(
        &[
            "policy".into(),
            "promote".into(),
            "--config".into(),
            tampered_cfg.display().to_string(),
            "--signature".into(),
            b_sig.display().to_string(),
            "--store".into(),
            store.display().to_string(),
            "--public-key-env".into(),
            pub_env.clone(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(!rejected.status.success());
    // Wrong public key fails.
    let wrong_key = run(
        &[
            "policy".into(),
            "promote".into(),
            "--config".into(),
            a_cfg.display().to_string(),
            "--signature".into(),
            a_sig.display().to_string(),
            "--store".into(),
            store.display().to_string(),
            "--public-key-env".into(),
            pub_env.clone(),
        ],
        &[(pub_env.as_str(), other_public.as_str())],
    );
    assert!(!wrong_key.status.success());
    // Rollback to an unknown version fails.
    let missing = run(
        &[
            "policy".into(),
            "rollback".into(),
            "--store".into(),
            store.display().to_string(),
            "--to".into(),
            "blake3:0000000000000000000000000000000000000000000000000000000000000000".into(),
            "--public-key-env".into(),
            pub_env.clone(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(!missing.status.success());

    // A tampered stored bundle cannot be rolled back to.
    let hex_a = version_a.strip_prefix("blake3:").unwrap();
    let bundle_a = store.join("bundles").join(hex_a).join("jackline.toml");
    std::fs::write(&bundle_a, A.replace("usd = 2", "usd = 200")).unwrap();
    let tampered_rollback = run(
        &[
            "policy".into(),
            "rollback".into(),
            "--store".into(),
            store.display().to_string(),
            "--to".into(),
            version_a.clone(),
            "--public-key-env".into(),
            pub_env.clone(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(!tampered_rollback.status.success());
    assert_eq!(
        std::fs::read_to_string(store.join("current.toml")).unwrap(),
        B
    );

    // Text listing names the current bundle and history count.
    let text = run(
        &[
            "policy".into(),
            "list".into(),
            "--store".into(),
            store.display().to_string(),
        ],
        &[],
    );
    assert!(text.status.success());
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains(&format!("current: {version_b}")), "{text}");
    assert!(text.contains("history: 4 entries"), "{text}");

    // The current copies are ready for `serve --config current.toml --policy-signature current.toml.sig`.
    assert_eq!(
        std::fs::read_to_string(store.join("current.toml.sig")).unwrap(),
        sig_b
    );
    let _ = std::fs::remove_dir_all(&dir);
}
