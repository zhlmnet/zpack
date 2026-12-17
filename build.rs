fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/newrar.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/newrar.ico");
        res.set("ProductName", "NewRAR");
        res.set("FileDescription", "NewRAR - Ultra-Light Multi-Format Archiver");
        res.compile().expect("failed to compile Windows icon resource");
    }
}
