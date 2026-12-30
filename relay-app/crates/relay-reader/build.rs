fn main() {
    println!("cargo:rerun-if-changed=../../assets/reader-app.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/reader-app.ico");
        res.set("ProductName", "ClipRelay Reader");
        res.set(
            "FileDescription",
            "ClipRelay Reader — 只读数据库查看与浏览器 Native Messaging 桥接助手 (CPUI)",
        );
        if let Err(err) = res.compile() {
            println!("cargo:warning=winresource compile failed: {err}");
        }
    }
}
