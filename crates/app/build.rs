use std::path::{Path, PathBuf};

fn main() {
    slint_build::compile("ui/app.slint").expect("compile slint ui");

    // App icon and file description for Explorer, the taskbar and Alt+Tab.
    println!("cargo:rerun-if-changed=assets/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/app.ico");
        res.set("FileDescription", "NeatLive");
        res.set("ProductName", "NeatLive");
        res.set("Comments", "简洁、轻快的多平台直播聚合客户端");
        res.compile().expect("embed windows resources");
    }

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let mpv = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/mpv");

    // Release: pack libmpv into the executable (see src/bundled_mpv.rs), so
    // NeatLive is a single file. Brotli at its strongest setting packs it to
    // under a third (17.2 MB to 5.2 MB; deflate managed 6.6 MB). Only the build
    // pays for that: unpacking takes a fraction of a second, on first start.
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        use std::io::Write;
        let src = mpv.join("libmpv-2.dll");
        println!("cargo:rerun-if-changed={}", src.display());
        let bytes = std::fs::read(&src).expect("third_party/mpv/libmpv-2.dll (see third_party/mpv/README.md)");
        let mut packed = Vec::new();
        {
            // Quality 11, 16 MiB window.
            let mut z = brotli::CompressorWriter::new(&mut packed, 1 << 20, 11, 24);
            z.write_all(&bytes).unwrap();
        }
        std::fs::write(out.join("libmpv-2.dll.br"), packed).unwrap();
        // SHA-256: the app checks the unpacked copy against it before every
        // load, and names the unpack folder after it.
        use sha2::Digest;
        let hash: String = sha2::Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        println!("cargo:rustc-env=NEATLIVE_MPV_SHA256={hash}");
        println!("cargo:rustc-env=NEATLIVE_MPV_SIZE={}", bytes.len());
        return;
    }

    // Debug: put libmpv next to the executable (target/<profile>/).
    // OUT_DIR sits somewhere under target/<profile>/build/; the exe lives in target/<profile>/.
    let Some(profile_dir) = out.ancestors().find(|p| p.file_name().is_some_and(|n| n == "build")).and_then(Path::parent)
    else {
        return;
    };
    for name in ["libmpv-2.dll"] {
        let src = mpv.join(name);
        println!("cargo:rerun-if-changed={}", src.display());
        let dst = profile_dir.join(name);
        let stale = match (src.metadata(), dst.metadata()) {
            (Ok(s), Ok(d)) => s.len() != d.len(),
            (Ok(_), Err(_)) => true,
            _ => false,
        };
        if stale {
            let _ = std::fs::copy(&src, &dst);
        }
    }
}
