fn main() {
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=build.rs");
        let mut res = winres::WindowsResource::new();
        if std::path::Path::new("assets/app.ico").exists() {
            println!("cargo:rerun-if-changed=assets/app.ico");
            res.set_icon("assets/app.ico");
        }
        res.set("ProductName", "Attendance Register Pro");
        res.set("FileDescription", "Attendance Register Pro");
        res.set("InternalName", "attendance_register");
        res.set("OriginalFilename", "attendance_register.exe");
        if let Err(e) = res.compile() {
            println!("cargo:warning=winres failed: {e}");
        }
    }
}
