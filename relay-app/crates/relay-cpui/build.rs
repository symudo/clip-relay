fn main() {
    println!("cargo:rerun-if-changed=../../assets/app.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/app.ico");
        res.set("ProductName", "ClipRelay");
        res.set(
            "FileDescription",
            "ClipRelay — 全媒体高速剪贴板中转站 (CPUI)",
        );
        if let Err(err) = res.compile() {
            println!("cargo:warning=winresource compile failed: {err}");
        }
    }
}
