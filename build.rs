fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/zpack.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/zpack.ico");
        res.set("ProductName", "ZPack");
        res.set("FileDescription", "ZPack - Ultra-Light Multi-Format Archiver");
        res.compile().expect("failed to compile Windows icon resource");
    }
}
