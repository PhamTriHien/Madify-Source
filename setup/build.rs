fn main() {
    println!("cargo:rerun-if-changed=../assets/madify.ico");
    println!("cargo:rerun-if-changed=../dist/Madify.exe");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../assets/madify.ico");
    res.set("ProductName", "Madify");
    res.set("FileDescription", "Madify Setup");
    res.set("CompanyName", "Madriztra");
    res.set("LegalCopyright", "Copyright (C) 2026 Madriztra. Lisensi MIT.");
    res.set("OriginalFilename", "Madify-Setup.exe");
    // Tanpa manifest ini Windows menebak "setup" butuh hak admin; Madify dipasang per pengguna.
    // Daftar supportedOS juga menguatkan identitas berkas supaya tak gampang salah-tandai.
    res.set_manifest(
        r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
<trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
<requestedExecutionLevel level="asInvoker" uiAccess="false"/>
</requestedPrivileges></security></trustInfo>
<compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
<supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}"/>
<supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
<supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
<supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
</application></compatibility></assembly>"#,
    );
    res.compile().expect("gagal menanam resource ke exe");
}
