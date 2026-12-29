use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() {
    // Track branch changes and detached CI checkouts, including linked worktrees.
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=../../assets/icons");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    for name in [
        Some("HEAD".to_owned()),
        git(&["symbolic-ref", "-q", "HEAD"]),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(path) = git(&["rev-parse", "--git-path", &name])
            && std::path::Path::new(&path).is_file()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let commit = git(&["rev-parse", "--short=7", "HEAD"]).unwrap_or_else(|| "—".into());
    let date = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|v| v.parse().ok())
        .and_then(|ts| time::OffsetDateTime::from_unix_timestamp(ts).ok())
        .unwrap_or_else(time::OffsetDateTime::now_utc)
        .date();
    println!("cargo:rustc-env=OV_COMMIT={commit}");
    println!("cargo:rustc-env=OV_BUILD_DATE={date}");
    println!("cargo:rustc-env=OV_BUILD_YEAR={}", date.year());
    #[cfg(windows)]
    {
        let icon = "../../assets/icons/app.ico";
        println!("cargo:rerun-if-changed={icon}");
        let version = env!("CARGO_PKG_VERSION");
        winres::WindowsResource::new()
            .set_icon(icon)
            .set("ProductName", "OddlyVoice")
            .set("FileDescription", "OddlyVoice - Smart Voice Input")
            .set("CompanyName", "OddlyLabs")
            .set("OriginalFilename", "OddlyVoice.exe")
            .set("InternalName", "OddlyVoice")
            .set("LegalCopyright", "Copyright (c) OddlyLabs")
            .set("ProductVersion", version)
            .set("FileVersion", version)
            .compile()
            .expect("无法生成 OddlyVoice Windows 资源");
    }
}
