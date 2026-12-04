//! Adds the icon, version details and Windows manifest to the exe.

fn main() {
    println!("cargo:rerun-if-changed=assets/ferry.ico");
    println!("cargo:rerun-if-changed=assets/ferry.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/ferry.ico")
            .set_manifest_file("assets/ferry.manifest")
            .set("ProductName", "Ferry")
            .set("FileDescription", "Ferry - portable FTP, FTPS and SFTP server")
            .set("CompanyName", "Ferry contributors")
            .set("LegalCopyright", "MIT licence")
            .set("OriginalFilename", "Ferry.exe");
        if let Err(e) = res.compile() {
            panic!("couldn't add Windows resources: {e}");
        }
    }
}
