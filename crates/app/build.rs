fn main() {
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
