use oddly_core::plugin::preview_manifest_bytes;
use std::process::Command;

#[test]
#[ignore = "requires Node.js, run explicitly in Windows CI"]
fn documentation_manifests_import_in_host() {
    let output = Command::new("node")
        .arg("../../scripts/plugin-docs.mjs")
        .output()
        .expect("Node.js is required for the plugin documentation check");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let samples = String::from_utf8(output.stdout).unwrap();
    assert_eq!(samples.lines().count(), 12);
    for (i, line) in samples.lines().enumerate() {
        let pending = preview_manifest_bytes(line.as_bytes(), None, "docs".into(), None)
            .unwrap_or_else(|err| panic!("sample {i}: {err:#}"));
        if i < 8 {
            assert_eq!(
                pending.manifest.config_schema.len(),
                [2, 1, 0, 0, 0, 0, 0, 0][i]
            );
        }
    }
}
