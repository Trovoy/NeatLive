//! Release builds carry libmpv inside the executable (compressed by the build
//! script), so NeatLive ships as one file. On first start it is unpacked to
//! `%LOCALAPPDATA%\NeatLive\mpv\<hash>\libmpv-2.dll` and loaded from there;
//! later starts reuse it after checking its SHA-256 against the one recorded
//! at build time, and unpack it again if it differs. Only this copy is ever
//! loaded: a libmpv-2.dll left beside the exe by an older version is ignored.

// Only release builds unpack and check the DLL.
#[cfg(debug_assertions)]
use sha2 as _;
#[cfg(debug_assertions)]
use brotli as _;

#[cfg(not(debug_assertions))]
mod imp {
    use std::io::Read;
    use std::path::PathBuf;

    static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libmpv-2.dll.br"));
    const SHA256: &str = env!("NEATLIVE_MPV_SHA256");
    const SIZE: u64 = parse(env!("NEATLIVE_MPV_SIZE"));

    const fn parse(s: &str) -> u64 {
        let b = s.as_bytes();
        let mut i = 0;
        let mut n = 0u64;
        while i < b.len() {
            n = n * 10 + (b[i] - b'0') as u64;
            i += 1;
        }
        n
    }

    /// Where the DLL is (unpacking it first if needed); None if that failed,
    /// in which case the player reports the usual "cannot load" error.
    pub fn path() -> Option<PathBuf> {
        let folder = &SHA256[..16];
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("NeatLive").join("mpv").join(folder);
        let dll = dir.join("libmpv-2.dll");
        if verified(&dll) {
            return Some(dll);
        }
        std::fs::create_dir_all(&dir).ok()?;
        let mut bytes = Vec::with_capacity(SIZE as usize);
        brotli::Decompressor::new(PACKED, 1 << 16).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 != SIZE || sha256(&bytes) != SHA256 {
            return None;
        }
        // Write beside, then rename: a second copy starting at the same time
        // never loads a half-written file.
        let tmp = dir.join(format!("libmpv-2.dll.{}.tmp", std::process::id()));
        std::fs::write(&tmp, &bytes).ok()?;
        if std::fs::rename(&tmp, &dll).is_err() {
            let _ = std::fs::remove_file(&tmp);
            // Lost the race to another copy: use the one it wrote.
            if !verified(&dll) {
                // A bad copy that could not be replaced (in use?): try once more.
                let _ = std::fs::remove_file(&dll);
                std::fs::write(&dll, &bytes).ok()?;
            }
        }
        // Older unpacked versions are no longer needed.
        if let Some(parent) = dir.parent() {
            for e in std::fs::read_dir(parent).into_iter().flatten().flatten() {
                if e.file_name() != folder {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        Some(dll)
    }

    fn sha256(bytes: &[u8]) -> String {
        use sha2::Digest;
        sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The unpacked DLL is exactly the one this build carries.
    fn verified(dll: &std::path::Path) -> bool {
        dll.metadata().is_ok_and(|m| m.len() == SIZE) && std::fs::read(dll).is_ok_and(|b| sha256(&b) == SHA256)
    }
}

/// Tell the player where libmpv is. Debug builds use the copy in third_party.
pub fn install() {
    #[cfg(not(debug_assertions))]
    if let Some(p) = imp::path() {
        mpv_player::set_library_path(p);
    }
}
