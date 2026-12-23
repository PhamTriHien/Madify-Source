fn main() {
    // Client ID Google (opsional) ditanam bila google.json ada di folder ini.
    println!("cargo:rerun-if-changed=google.json");
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("google.json");
    std::fs::write(out, std::fs::read("google.json").unwrap_or_default()).unwrap();
    println!("cargo:rerun-if-changed=assets/madify.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/madify.ico");
    // Metadata PE lengkap: peramban antivirus lebih jarang salah-tandai berkas yang
    // identitasnya jelas (nama perusahaan, hak cipta, versi) ketimbang berkas kosong.
    res.set("ProductName", "Madify");
    res.set("FileDescription", "Madify Browser");
    res.set("CompanyName", "Madriztra");
    res.set("LegalCopyright", "Copyright (C) 2026 Madriztra. Lisensi MIT.");
    res.set("OriginalFilename", "Madify.exe");
    // Manifest aplikasi: asInvoker (tanpa minta admin) + daftar OS yang didukung.
    // Tidak menyetel dpiAware di sini; DPI tetap diatur lewat kode (main.rs) agar
    // perilaku penskalaan tidak berubah.
    res.set_manifest(MANIFEST);
    res.compile().expect("gagal menanam resource ke exe");
}

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Madriztra.Madify" version="1.2.0.0" processorArchitecture="*"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
  </requestedPrivileges></security></trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
    <supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}"/>
    <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
    <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
    <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
  </application></compatibility>
</assembly>"#;
