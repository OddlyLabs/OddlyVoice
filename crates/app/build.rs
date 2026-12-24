fn main() {
    #[cfg(windows)]
    {
        let icon = "../../assets/icons/app.ico";
        println!("cargo:rerun-if-changed={icon}");
        winres::WindowsResource::new()
            .set_icon(icon)
            .set("ProductName", "OddlyVoice")
            .set("FileDescription", "OddlyVoice")
            .compile()
            .expect("无法生成 OddlyVoice Windows 资源");
    }
}
