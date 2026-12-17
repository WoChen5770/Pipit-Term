fn main() {
    #[cfg(windows)]
    {
        let icon_path = std::path::Path::new("../../assets/icons/pipit-term.ico");
        println!("cargo:rerun-if-changed={}", icon_path.display());

        let mut res = winresource::WindowsResource::new();
        if icon_path.exists() {
            res.set_icon(icon_path.to_str().expect("valid UTF-8 icon path"));
        }
        res.set("ProductName", "Pipit Term");
        res.set(
            "FileDescription",
            "Pipit Term - GPU-accelerated SSH, SFTP & Remote Desktop Workspace",
        );
        res.set("OriginalFilename", "pipit-term.exe");
        res.set("InternalName", "pipit-term");
        res.compile()
            .expect("failed to compile Windows icon and version resources");
    }
}
