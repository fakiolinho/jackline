//! Signed policy bundles: keygen, detached Ed25519 sign/verify, tamper and
//! wrong-key refusal, and `serve --policy-signature` gating.

use std::process::Command;

use serde_json::Value;

fn run(bin: &str, args: &[String], env: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[test]
fn policy_sign_verify_and_serve_gating() {
    let tag = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(format!("jlgw-policy-bundle-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config_path = dir.join("jackline.toml");
    let signature_path = dir.join("jackline.toml.sig");
    let config = "mode = \"enforce\"\njournal = \"j.db\"\n[upstream]\nbase_url = \"https://api.openai.com/v1\"\n[policy.support]\nallow_tools = [\"refund_order\"]\n";
    std::fs::write(&config_path, config).unwrap();
    let bin = env!("CARGO_BIN_EXE_jackline-gateway");

    // Keygen.
    let keygen = run(
        bin,
        &["policy".into(), "keygen".into(), "--json".into()],
        &[],
    );
    assert!(
        keygen.status.success(),
        "{}",
        String::from_utf8_lossy(&keygen.stderr)
    );
    let keys: Value = serde_json::from_slice(&keygen.stdout).unwrap();
    assert_eq!(keys["algorithm"], "ed25519");
    let private = keys["private_key"].as_str().unwrap().to_string();
    let public = keys["public_key"].as_str().unwrap().to_string();
    assert_eq!(private.len(), 64);
    assert_eq!(public.len(), 64);
    let key_env = format!("JLTEST_POLICY_SIGNING_KEY_{tag}");
    let pub_env = format!("JLTEST_POLICY_PUBLIC_KEY_{tag}");

    // Sign to stdout and to a file.
    let signed = run(
        bin,
        &[
            "policy".into(),
            "sign".into(),
            "--config".into(),
            config_path.display().to_string(),
            "--key-env".into(),
            key_env.clone(),
        ],
        &[(key_env.as_str(), private.as_str())],
    );
    assert!(
        signed.status.success(),
        "{}",
        String::from_utf8_lossy(&signed.stderr)
    );
    let sig: Value = serde_json::from_slice(&signed.stdout).unwrap();
    assert_eq!(sig["type"], "jackline-policy-signature/1");
    assert_eq!(sig["algorithm"], "ed25519");
    assert!(sig["policy_version"]
        .as_str()
        .unwrap()
        .starts_with("blake3:"));
    assert!(!String::from_utf8_lossy(&signed.stdout).contains(&private));

    let signed_file = run(
        bin,
        &[
            "policy".into(),
            "sign".into(),
            "--config".into(),
            config_path.display().to_string(),
            "--key-env".into(),
            key_env.clone(),
            "--out".into(),
            signature_path.display().to_string(),
        ],
        &[(key_env.as_str(), private.as_str())],
    );
    assert!(
        signed_file.status.success(),
        "{}",
        String::from_utf8_lossy(&signed_file.stderr)
    );
    assert!(signature_path.is_file());

    // Verify succeeds with the matching public key.
    let verified = run(
        bin,
        &[
            "policy".into(),
            "verify".into(),
            "--config".into(),
            config_path.display().to_string(),
            "--signature".into(),
            signature_path.display().to_string(),
            "--public-key-env".into(),
            pub_env.clone(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
    let out = String::from_utf8_lossy(&verified.stdout);
    assert!(out.contains("ok: policy signature verified for blake3:"));

    // A changed config fails verification (version mismatch or bad signature).
    let changed_path = dir.join("changed.toml");
    std::fs::write(&changed_path, config.replace("refund_order", "send_money")).unwrap();
    let changed = run(
        bin,
        &[
            "policy".into(),
            "verify".into(),
            "--config".into(),
            changed_path.display().to_string(),
            "--signature".into(),
            signature_path.display().to_string(),
            "--public-key-env".into(),
            pub_env.clone(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(!changed.status.success());
    let err = String::from_utf8_lossy(&changed.stderr);
    assert!(
        err.contains("signed policy version") || err.contains("signature"),
        "{err}"
    );

    // A wrong public key fails.
    let other = run(
        bin,
        &["policy".into(), "keygen".into(), "--json".into()],
        &[],
    );
    let other_keys: Value = serde_json::from_slice(&other.stdout).unwrap();
    let other_public = other_keys["public_key"].as_str().unwrap().to_string();
    let wrong_key = run(
        bin,
        &[
            "policy".into(),
            "verify".into(),
            "--config".into(),
            config_path.display().to_string(),
            "--signature".into(),
            signature_path.display().to_string(),
            "--public-key-env".into(),
            pub_env.clone(),
        ],
        &[(pub_env.as_str(), other_public.as_str())],
    );
    assert!(!wrong_key.status.success());

    // A tampered signature file fails.
    let tampered_path = dir.join("tampered.sig");
    let mut tampered = std::fs::read_to_string(&signature_path).unwrap();
    let pos = tampered.find("\"signature\": \"").unwrap() + "\"signature\": \"".len();
    let byte = tampered.as_bytes()[pos];
    let replacement = if byte == b'A' { 'B' } else { 'A' };
    tampered.replace_range(pos..pos + 1, &replacement.to_string());
    std::fs::write(&tampered_path, tampered).unwrap();
    let tampered = run(
        bin,
        &[
            "policy".into(),
            "verify".into(),
            "--config".into(),
            config_path.display().to_string(),
            "--signature".into(),
            tampered_path.display().to_string(),
            "--public-key-env".into(),
            pub_env.clone(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(!tampered.status.success());

    // Serving with --policy-signature refuses a mismatched config before listen.
    let serve = run(
        bin,
        &[
            "serve".into(),
            "--config".into(),
            changed_path.display().to_string(),
            "--policy-signature".into(),
            signature_path.display().to_string(),
            "--policy-public-key-env".into(),
            pub_env.clone(),
        ],
        &[(pub_env.as_str(), public.as_str())],
    );
    assert!(!serve.status.success());
    assert!(
        String::from_utf8_lossy(&serve.stderr).contains("policy signature check failed"),
        "{}",
        String::from_utf8_lossy(&serve.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
