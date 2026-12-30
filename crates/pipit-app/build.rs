fn main() {
    #[cfg(windows)]
    {
        let icon_path = std::path::Path::new("../../assets/icons/pipit-term.ico");
        println!("cargo:rerun-if-changed={}", icon_path.display());

        let mut res = winresource::WindowsResource::new();
        if icon_path.exists() {
            res.set_icon(icon_path.to_str().expect("valid UTF-8 icon path"));
        }
        res.set("ProductName", "PipitTerm");
        res.set(
            "FileDescription",
            "PipitTerm - GPU-accelerated SSH, SFTP & Remote Desktop Workspace",
        );
        res.set("OriginalFilename", "PipitTerm.exe");
        res.set("InternalName", "PipitTerm");
        res.compile()
            .expect("failed to compile Windows icon and version resources");
    }
}
