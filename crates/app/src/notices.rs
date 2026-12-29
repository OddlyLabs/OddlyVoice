//! Offline copies are available before singleton startup, including in portable builds.
use anyhow::{Result, ensure};
use std::{ffi::OsString, fs::File, io::Write};

const TEXTS: &[(&str, &str)] = &[
    ("OddlyVoice", include_str!("../../../LICENSE")),
    (
        "Third-party notices",
        include_str!("../../../THIRD_PARTY_NOTICES.md"),
    ),
    (
        "Apache 2.0",
        include_str!("../../../licenses/Apache-2.0.txt"),
    ),
    (
        "qoder-design-gpui",
        include_str!("../../../vendor/qoder-design-gpui/LICENSE"),
    ),
    (
        "Qoder Design Kit",
        include_str!("../../../vendor/qoder-design-gpui/licenses/MIT-Qoder-Design-Kit.txt"),
    ),
    (
        "Tabler Icons",
        include_str!("../../../vendor/qoder-design-gpui/licenses/MIT-Tabler-Icons.txt"),
    ),
    ("Audio", include_str!("../../../assets/sounds/LICENSE.md")),
    ("Fonts", include_str!("../../../assets/fonts/LICENSE.txt")),
];

pub fn export_if_requested(mut args: impl Iterator<Item = OsString>) -> Result<bool> {
    if !args.next().is_some_and(|flag| flag == "--export-licenses") {
        return Ok(false);
    }
    let path = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("请指定许可文本的输出路径"))?;
    ensure!(args.next().is_none(), "只接受一个输出路径");
    let mut file = File::create_new(path)?;
    for (component, body) in TEXTS {
        writeln!(file, "{component}\n{body}\n")?;
    }
    Ok(true)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn export_contains_upstream_notices_and_never_overwrites() {
        let path = std::env::temp_dir().join(format!(
            "oddly-licenses-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let args = || {
            [
                OsString::from("--export-licenses"),
                path.clone().into_os_string(),
            ]
            .into_iter()
        };
        assert!(export_if_requested(args()).unwrap());
        assert!(export_if_requested(args()).is_err());
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        for required in [
            "J3n5en",
            "END OF TERMS AND CONDITIONS",
            "wintopic",
            "Tabler Icons",
            "Kenney",
        ] {
            assert!(text.contains(required));
        }
    }
}
